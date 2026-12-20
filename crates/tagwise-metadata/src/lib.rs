//! Reading and editing audio metadata through TagWise-owned types.
//!
//! Edits are written to a new file, leaving the input untouched. The operation
//! engine must perform conflict checks, backups and installation separately.
use std::fs::File;
use std::io::{self, Cursor, Seek, SeekFrom};
use std::path::Path;

use lofty::config::{ParseOptions, ParsingMode, WriteOptions};
use lofty::file::{FileType, TaggedFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use lofty::probe::Probe;
use lofty::tag::{ItemKey, ItemValue, Tag, TagExt, TagItem};
use tagwise_core::{Artwork, MetadataSnapshot, Tags};
use tempfile::NamedTempFile;
use thiserror::Error;

/// Errors surfaced by the metadata adapter without exposing Lofty types.
#[derive(Debug, Error)]
pub enum MetadataError {
    #[error("filesystem error: {0}")]
    Io(#[from] io::Error),
    #[error("cannot parse audio metadata: {0}")]
    Parse(String),
    #[error("cannot write audio metadata: {0}")]
    Write(String),
    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),
    #[error("unsupported metadata field: {0}")]
    UnsupportedField(String),
    #[error("invalid metadata edit: {0}")]
    InvalidEdit(String),
    #[error("metadata could not be preserved during round trip: {0}")]
    RoundTrip(String),
}

/// A field update or removal. Field names are listed in `docs/metadata.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagEdit {
    Set { field: String, values: Vec<String> },
    Remove { field: String },
}

/// Artwork edits operate on all pictures in the primary tag.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ArtworkEdit {
    #[default]
    Keep,
    Replace(Artwork),
    Remove,
}

/// A collection of changes applied together to a newly created output file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetadataEdit {
    pub tags: Vec<TagEdit>,
    pub artwork: ArtworkEdit,
}

/// Additional information about an embedded picture. `picture_type` uses the
/// ID3 APIC numeric codes; containers without a type report zero (other).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtworkDetails {
    pub artwork: Artwork,
    pub picture_type: u8,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Application-facing metadata interface.
pub trait MetadataStore {
    fn read_artwork_details(&self, path: &Path) -> Result<Vec<ArtworkDetails>, MetadataError>;
    fn read(&self, path: &Path) -> Result<MetadataSnapshot, MetadataError>;
    fn write_copy(
        &self,
        source: &Path,
        destination: &Path,
        edit: &MetadataEdit,
    ) -> Result<(), MetadataError>;
}

/// Lofty-backed implementation for MP3, FLAC and MP4 audio containers.
#[derive(Debug, Default, Clone, Copy)]
pub struct LoftyMetadata;

const FIELDS: &[(&str, ItemKey)] = &[
    ("title", ItemKey::TrackTitle),
    ("artist", ItemKey::TrackArtist),
    ("album", ItemKey::AlbumTitle),
    ("album_artist", ItemKey::AlbumArtist),
    ("genre", ItemKey::Genre),
    ("date", ItemKey::RecordingDate),
    ("track", ItemKey::TrackNumber),
    ("track_total", ItemKey::TrackTotal),
    ("disc", ItemKey::DiscNumber),
    ("disc_total", ItemKey::DiscTotal),
    ("composer", ItemKey::Composer),
    ("comment", ItemKey::Comment),
    ("lyrics", ItemKey::Lyrics),
    ("copyright", ItemKey::CopyrightMessage),
];

fn error_chain(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

fn parse(file: &mut File) -> Result<TaggedFile, MetadataError> {
    parse_with_mode(file, ParsingMode::Strict)
}

// Tolerate an invalid ID3v1 year only when reading. Writes remain strict so
// an unparseable secondary tag can never be silently rewritten or lost.
fn parse_for_read(file: &mut File) -> Result<TaggedFile, MetadataError> {
    match parse(file) {
        Err(MetadataError::Parse(message))
            if message.contains("failed to parse Id3v1 tag: expected 4 digit year field") =>
        {
            parse_with_mode(file, ParsingMode::BestAttempt)
        }
        other => other,
    }
}

fn parse_with_mode(file: &mut File, mode: ParsingMode) -> Result<TaggedFile, MetadataError> {
    file.seek(SeekFrom::Start(0))?;
    let mut options = ParseOptions::new();
    options.parsing_mode(mode);
    let tagged = Probe::new(file)
        .options(options)
        .guess_file_type()
        .map_err(|e| MetadataError::Parse(error_chain(&e)))?
        .read()
        .map_err(|e| MetadataError::Parse(error_chain(&e)))?;
    match tagged.file_type() {
        FileType::Mpeg | FileType::Flac | FileType::Mp4 => Ok(tagged),
        other => Err(MetadataError::UnsupportedFormat(format!("{other:?}"))),
    }
}

fn snapshot(tag: Option<&Tag>) -> MetadataSnapshot {
    let mut tags = Tags::new();
    let mut artwork = Vec::new();
    if let Some(tag) = tag {
        for (name, key) in FIELDS {
            let item_key = if *name == "lyrics" && tag.tag_type() == lofty::tag::TagType::Id3v2 {
                ItemKey::UnsyncLyrics
            } else {
                *key
            };
            let values: Vec<_> = tag.get_strings(item_key).map(str::to_owned).collect();
            if !values.is_empty() {
                tags.insert((*name).to_owned(), values);
            }
        }
        artwork = tag
            .pictures()
            .iter()
            .map(|p| Artwork {
                mime_type: p
                    .mime_type()
                    .map_or("application/octet-stream", MimeType::as_str)
                    .to_owned(),
                description: p.description().map(str::to_owned),
                data: p.data().to_vec(),
            })
            .collect();
    }
    MetadataSnapshot { tags, artwork }
}

// Compare as a multiset: container encoders may reorder items, but cannot
// silently discard unexposed fields, duplicate values, or item descriptions.
fn items_equal(expected: Option<&Tag>, actual: Option<&Tag>) -> bool {
    let mut remaining: Vec<_> = actual.into_iter().flat_map(Tag::items).collect();
    for item in expected.into_iter().flat_map(Tag::items) {
        if let Some(index) = remaining.iter().position(|candidate| *candidate == item) {
            remaining.swap_remove(index);
        } else {
            return false;
        }
    }
    remaining.is_empty()
}

// Compare Lofty's format-specific remainder independently of the public
// fields. This detects a dropped unknown frame or atom on the staged copy.
fn remainder(tag: &Tag) -> Result<Vec<u8>, MetadataError> {
    let mut tag = tag.clone();
    tag.clear();
    let mut bytes = Vec::new();
    tag.dump_to(&mut bytes, WriteOptions::new()).map_err(|e| {
        MetadataError::RoundTrip(format!("cannot verify format-specific metadata: {e}"))
    })?;
    Ok(bytes)
}

fn key_for(name: &str, tag_type: lofty::tag::TagType) -> Result<ItemKey, MetadataError> {
    if name == "lyrics" && tag_type == lofty::tag::TagType::Id3v2 {
        return Ok(ItemKey::UnsyncLyrics);
    }
    key(name)
}

fn key(name: &str) -> Result<ItemKey, MetadataError> {
    FIELDS
        .iter()
        .find(|(field, _)| *field == name)
        .map(|(_, key)| *key)
        .ok_or_else(|| MetadataError::UnsupportedField(name.to_owned()))
}

impl MetadataStore for LoftyMetadata {
    fn read_artwork_details(&self, path: &Path) -> Result<Vec<ArtworkDetails>, MetadataError> {
        let tagged = parse_for_read(&mut File::open(path)?)?;
        let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
        Ok(tag
            .into_iter()
            .flat_map(Tag::pictures)
            .map(|p| {
                let info = PictureInformation::from_picture(p).ok();
                ArtworkDetails {
                    artwork: Artwork {
                        mime_type: p
                            .mime_type()
                            .map_or("application/octet-stream", MimeType::as_str)
                            .to_owned(),
                        description: p.description().map(str::to_owned),
                        data: p.data().to_vec(),
                    },
                    picture_type: p.pic_type().as_u8(),
                    width: info.as_ref().and_then(|i| (i.width > 0).then_some(i.width)),
                    height: info
                        .as_ref()
                        .and_then(|i| (i.height > 0).then_some(i.height)),
                }
            })
            .collect())
    }

    fn read(&self, path: &Path) -> Result<MetadataSnapshot, MetadataError> {
        let tagged = parse_for_read(&mut File::open(path)?)?;
        Ok(snapshot(
            tagged.primary_tag().or_else(|| tagged.first_tag()),
        ))
    }

    fn write_copy(
        &self,
        source: &Path,
        destination: &Path,
        edit: &MetadataEdit,
    ) -> Result<(), MetadataError> {
        // Validate before creating output; duplicate edits are ambiguous.
        let mut names = std::collections::HashSet::new();
        for operation in &edit.tags {
            let name = match operation {
                TagEdit::Set { field, values } => {
                    if values.is_empty() || values.iter().any(|v| v.is_empty() || v.contains('\0'))
                    {
                        return Err(MetadataError::InvalidEdit(format!(
                            "{field}: values must be nonempty and contain no NUL"
                        )));
                    }
                    field
                }
                TagEdit::Remove { field } => field,
            };
            key(name)?;
            if !names.insert(name) {
                return Err(MetadataError::InvalidEdit(format!(
                    "duplicate field {name}"
                )));
            }
        }
        if let ArtworkEdit::Replace(art) = &edit.artwork {
            if !matches!(art.mime_type.as_str(), "image/jpeg" | "image/png") || art.data.is_empty()
            {
                return Err(MetadataError::InvalidEdit(
                    "artwork must contain JPEG or PNG data".into(),
                ));
            }
            let picture = Picture::from_reader(&mut Cursor::new(&art.data))
                .map_err(|e| MetadataError::InvalidEdit(format!("invalid artwork: {e}")))?;
            if picture.mime_type().map(MimeType::as_str) != Some(art.mime_type.as_str()) {
                return Err(MetadataError::InvalidEdit(
                    "artwork MIME type does not match image data".into(),
                ));
            }
        }
        let mut input = File::open(source)?;
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut output = NamedTempFile::new_in(parent)?;
        io::copy(&mut input, output.as_file_mut())?;
        let tagged = parse(output.as_file_mut())?;
        // A secondary tag with the edited value would continue to expose a
        // stale copy after writing the primary tag. Refuse ambiguous edits.
        for secondary in tagged
            .tags()
            .iter()
            .filter(|t| t.tag_type() != tagged.primary_tag_type())
        {
            if edit.tags.iter().any(|op| {
                let name = match op {
                    TagEdit::Set { field, .. } | TagEdit::Remove { field } => field,
                };
                key_for(name, secondary.tag_type())
                    .is_ok_and(|k| secondary.items().any(|item| item.key() == k))
            }) || (!matches!(edit.artwork, ArtworkEdit::Keep)
                && !secondary.pictures().is_empty())
            {
                return Err(MetadataError::InvalidEdit(
                    "edited data is also present in a secondary tag".into(),
                ));
            }
        }
        let mut tag = tagged
            .primary_tag()
            .cloned()
            .unwrap_or_else(|| Tag::new(tagged.primary_tag_type()));
        for operation in &edit.tags {
            let (name, values) = match operation {
                TagEdit::Set { field, values } => (field, Some(values)),
                TagEdit::Remove { field } => (field, None),
            };
            let item_key = key_for(name, tag.tag_type())?;
            if item_key.map_key(tag.tag_type()).is_none() {
                return Err(MetadataError::UnsupportedField(name.clone()));
            }
            tag.remove_key(item_key);
            if let Some(values) = values {
                for value in values {
                    if !tag.push(TagItem::new(item_key, ItemValue::Text(value.clone()))) {
                        return Err(MetadataError::UnsupportedField(name.clone()));
                    }
                }
            }
        }
        match &edit.artwork {
            ArtworkEdit::Keep => (),
            ArtworkEdit::Remove | ArtworkEdit::Replace(_) => {
                while !tag.pictures().is_empty() {
                    tag.remove_picture(0);
                }
                if let ArtworkEdit::Replace(art) = &edit.artwork {
                    let mut builder = Picture::unchecked(art.data.clone())
                        .pic_type(if tagged.file_type() == FileType::Mp4 {
                            PictureType::Other
                        } else {
                            PictureType::CoverFront
                        })
                        .mime_type(MimeType::from_str(&art.mime_type));
                    if let Some(description) = &art.description {
                        builder = builder.description(description.clone());
                    }
                    tag.push_picture(builder.build());
                }
            }
        }
        let expected = snapshot(Some(&tag));
        output.as_file_mut().seek(SeekFrom::Start(0))?;
        let mut opts = ParseOptions::new();
        opts.parsing_mode(ParsingMode::Strict);
        let mut write_options = WriteOptions::new();
        write_options.parse_options(opts);
        // Lofty 0.26 reads ID3 URL frames as Locator values but its generic
        // ID3 writer accepts only Text values for those frames. Convert only
        // the temporary write representation; verify against the original tag
        // below, where the re-read values must still be Locators.
        let mut write_tag = tag.clone();
        if tag.tag_type() == lofty::tag::TagType::Id3v2 {
            let url_items: Vec<_> = tag
                .items()
                .filter_map(|item| {
                    let ItemValue::Locator(value) = item.value() else {
                        return None;
                    };
                    let mapped = item.key().map_key(lofty::tag::TagType::Id3v2)?;
                    if mapped.len() != 4 || !mapped.starts_with('W') {
                        return None;
                    }
                    let mut converted = TagItem::new(item.key(), ItemValue::Text(value.clone()));
                    converted.set_lang(*item.lang());
                    converted.set_description(item.description().to_owned());
                    Some(converted)
                })
                .collect();
            write_tag.retain(|item| {
                !(matches!(item.value(), ItemValue::Locator(_))
                    && item
                        .key()
                        .map_key(lofty::tag::TagType::Id3v2)
                        .is_some_and(|mapped| mapped.len() == 4 && mapped.starts_with('W')))
            });
            for item in url_items {
                write_tag.push_unchecked(item);
            }
        }
        if write_tag.tag_type() == lofty::tag::TagType::Id3v2 {
            use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
            // Lofty's generic ID3 writer parses number pairs as integers,
            // losing leading zeros. Preserve their textual representation.
            let mut id3: Id3v2Tag = write_tag.clone().into();
            for (id, number, total) in [
                ("TRCK", ItemKey::TrackNumber, ItemKey::TrackTotal),
                ("TPOS", ItemKey::DiscNumber, ItemKey::DiscTotal),
            ] {
                let numbers: Vec<_> = tag.get_strings(number).collect();
                let totals: Vec<_> = tag.get_strings(total).collect();
                if let ([number], totals) = (numbers.as_slice(), totals.as_slice()) {
                    let value = match totals {
                        [] if number.parse::<u32>().is_ok() => Some((*number).to_owned()),
                        [total]
                            if number.parse::<u32>().is_ok() && total.parse::<u32>().is_ok() =>
                        {
                            Some(format!("{number}/{total}"))
                        }
                        _ => None,
                    };
                    if let Some(value) = value {
                        id3.insert(Frame::Text(TextInformationFrame::new(
                            FrameId::new(id).expect("valid ID3 frame identifier"),
                            lofty::TextEncoding::UTF8,
                            value,
                        )));
                    }
                }
            }
            id3.save_to(output.as_file_mut(), write_options)
                .map_err(|e| MetadataError::Write(error_chain(&e)))?;
        } else {
            write_tag
                .save_to(output.as_file_mut(), write_options)
                .map_err(|e| MetadataError::Write(error_chain(&e)))?;
        }
        let written = parse(output.as_file_mut())?;
        let actual = snapshot(written.primary_tag());
        if actual != expected {
            return Err(MetadataError::RoundTrip(
                "requested or unrelated common tags or artwork changed".into(),
            ));
        }
        let written_tag = written.primary_tag();
        if !items_equal(Some(&tag), written_tag) {
            return Err(MetadataError::RoundTrip(
                "tag items changed or were lost".into(),
            ));
        }
        if let Some(after) = written_tag {
            if remainder(&tag)? != remainder(after)? {
                return Err(MetadataError::RoundTrip(
                    "format-specific metadata changed or was lost".into(),
                ));
            }
        } else if tag.has_format_specific_items() {
            return Err(MetadataError::RoundTrip(
                "format-specific metadata was lost".into(),
            ));
        }
        if tag.pictures() != written_tag.map_or(&[][..], Tag::pictures) {
            return Err(MetadataError::RoundTrip(format!(
                "picture properties changed or were lost: expected {:?}, actual {:?}",
                tag.pictures()
                    .iter()
                    .map(|p| p.pic_type())
                    .collect::<Vec<_>>(),
                written_tag.map(|t| t
                    .pictures()
                    .iter()
                    .map(|p| p.pic_type())
                    .collect::<Vec<_>>())
            )));
        }
        for original in tagged
            .tags()
            .iter()
            .filter(|t| t.tag_type() != tagged.primary_tag_type())
        {
            let after = written.tag(original.tag_type());
            if !items_equal(Some(original), after)
                || original.pictures() != after.map_or(&[][..], Tag::pictures)
                || match after {
                    Some(after) => remainder(original)? != remainder(after)?,
                    None => original.has_format_specific_items(),
                }
            {
                return Err(MetadataError::RoundTrip(
                    "secondary tags changed or were lost".into(),
                ));
            }
        }
        output
            .as_file()
            .set_permissions(input.metadata()?.permissions())?;
        output.as_file().sync_all()?;
        output
            .persist_noclobber(destination)
            .map_err(|e| MetadataError::Io(e.error))?;
        Ok(())
    }
}

/// Read the supported common fields from the primary tag.
pub fn read_common_tags(path: &Path) -> Result<Tags, MetadataError> {
    Ok(LoftyMetadata.read(path)?.tags)
}
