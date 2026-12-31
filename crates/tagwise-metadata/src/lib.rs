//! Reading and editing audio metadata through TagWise-owned types.
//!
//! Edits are written to a new file, leaving the input untouched. The operation
//! engine must perform conflict checks, backups and installation separately.
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;

use lofty::config::{ParseOptions, ParsingMode, WriteOptions};
use lofty::file::{FileType, TaggedFile, TaggedFileExt};
use lofty::id3::v2::Id3v2Tag;
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use lofty::probe::Probe;
use lofty::tag::{ItemKey, ItemValue, Tag, TagExt, TagItem, TagType};
use tagwise_core::{Artwork, MetadataSnapshot, Tags};
use tempfile::NamedTempFile;
use thiserror::Error;

pub mod repair;
mod synced_lyrics;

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
    ("release_type", ItemKey::MusicBrainzReleaseType),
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
    ("bpm", ItemKey::Bpm),
    ("initial_key", ItemKey::InitialKey),
    ("mood", ItemKey::Mood),
    ("grouping", ItemKey::ContentGroup),
    ("track_subtitle", ItemKey::TrackSubtitle),
    ("disc_subtitle", ItemKey::SetSubtitle),
    ("conductor", ItemKey::Conductor),
    ("lyricist", ItemKey::Lyricist),
    ("producer", ItemKey::Producer),
    ("engineer", ItemKey::Engineer),
    ("remixer", ItemKey::Remixer),
    ("label", ItemKey::Label),
    ("release_date", ItemKey::ReleaseDate),
    ("original_release_date", ItemKey::OriginalReleaseDate),
    ("release_country", ItemKey::ReleaseCountry),
    ("isrc", ItemKey::Isrc),
    ("barcode", ItemKey::Barcode),
    ("catalog_number", ItemKey::CatalogNumber),
    ("language", ItemKey::Language),
    ("compilation", ItemKey::FlagCompilation),
    ("artist_url", ItemKey::TrackArtistUrl),
    ("publisher_url", ItemKey::PublisherUrl),
    ("original_filename", ItemKey::OriginalFileName),
    ("tagging_time", ItemKey::TaggingTime),
    ("radio_station_name", ItemKey::InternetRadioStationName),
    ("radio_station_owner", ItemKey::InternetRadioStationOwner),
    ("rating", ItemKey::Popularimeter),
    ("performer", ItemKey::Performer),
    ("arranger", ItemKey::Arranger),
    ("publisher", ItemKey::Publisher),
    ("description", ItemKey::Description),
    ("license", ItemKey::License),
    ("r128_track_gain", ItemKey::R128TrackGain),
    ("r128_album_gain", ItemKey::R128AlbumGain),
    ("podcast", ItemKey::FlagPodcast),
    ("podcast_description", ItemKey::PodcastDescription),
    ("podcast_category", ItemKey::PodcastSeriesCategory),
    ("podcast_url", ItemKey::PodcastUrl),
    ("podcast_episode_id", ItemKey::PodcastGlobalUniqueId),
    ("podcast_keywords", ItemKey::PodcastKeywords),
    ("parental_advisory", ItemKey::ParentalAdvisory),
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
    parse_with_mode(file, ParsingMode::Strict, true)
}

const ID3V1_YEAR_PARSE_ERROR: &str = "failed to parse Id3v1 tag: expected 4 digit year field";

// ID3v1 is a fallback. Only its copy of an edited value is shortened.
fn legacy_id3v1_value(key: ItemKey, value: Option<&str>, width: usize) -> Option<String> {
    match key {
        ItemKey::Year => {
            let year = value
                .and_then(|value| value.get(..4))
                .filter(|year| year.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|year| year.parse::<u16>().ok())
                .unwrap_or(0);
            Some(year.to_string())
        }
        ItemKey::TrackNumber => value?
            .split('/')
            .next()?
            .parse::<std::num::NonZeroU8>()
            .ok()
            .map(|track| track.to_string()),
        ItemKey::Genre => {
            let value = value?;
            let genres = lofty::id3::v1::GENRES;
            genres
                .iter()
                .copied()
                .find(|genre| genre.eq_ignore_ascii_case(value))
                .or_else(|| genres.get(value.parse::<u8>().ok()? as usize).copied())
                .map(str::to_owned)
        }
        _ => value
            .map(|value| {
                value
                    .chars()
                    .take(width)
                    .map(|ch| {
                        if ('\u{1}'..='\u{ff}').contains(&ch) {
                            ch
                        } else {
                            '?'
                        }
                    })
                    .collect::<String>()
            })
            .filter(|value| !value.is_empty()),
    }
}

fn parse_for_write(
    file: &mut File,
    edit: &MetadataEdit,
) -> Result<(TaggedFile, Option<[u8; 4]>), MetadataError> {
    let parse_error = match parse(file) {
        Err(MetadataError::Parse(message)) if message.contains(ID3V1_YEAR_PARSE_ERROR) => message,
        result => return result.map(|tagged| (tagged, None)),
    };
    let edits_date = edit.tags.iter().any(|operation| {
        let field = match operation {
            TagEdit::Set { field, .. } | TagEdit::Remove { field } => field,
        };
        canonical_field(field).ok() == Some("date")
    });

    file.seek(SeekFrom::End(-128))?;
    let mut footer = [0; 128];
    file.read_exact(&mut footer)?;
    let original_year: [u8; 4] = footer[93..97].try_into().unwrap();
    if &footer[..3] != b"TAG" || !original_year.iter().all(|byte| matches!(byte, 0 | b' ')) {
        return Err(MetadataError::Parse(parse_error));
    }

    // Use a valid year for strict verification on the staged copy.
    // Restore the original bytes after verification unless the edit sets a date.
    file.seek(SeekFrom::End(-35))?;
    file.write_all(b"0000")?;
    Ok((parse(file)?, (!edits_date).then_some(original_year)))
}

// Allow indexing when the strict parser encounters an invalid ID3v1 year.
fn parse_for_read(
    file: &mut (impl Read + Seek),
    properties: bool,
) -> Result<TaggedFile, MetadataError> {
    match parse_with_mode(file, ParsingMode::Strict, properties) {
        Err(MetadataError::Parse(message)) if message.contains(ID3V1_YEAR_PARSE_ERROR) => {
            parse_with_mode(file, ParsingMode::BestAttempt, properties)
        }
        other => other,
    }
}

fn parse_with_mode(
    file: &mut (impl Read + Seek),
    mode: ParsingMode,
    properties: bool,
) -> Result<TaggedFile, MetadataError> {
    file.seek(SeekFrom::Start(0))?;
    let mut options = ParseOptions::new();
    options.parsing_mode(mode).read_properties(properties);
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

fn snapshot_tags(tag: Option<&Tag>) -> Tags {
    let mut tags = Tags::new();
    if let Some(tag) = tag {
        for &(name, key) in FIELDS {
            let item_key = format_key(key, tag.tag_type());
            let values: Vec<_> = tag
                .get_strings(item_key)
                .chain(tag.get_locators(item_key))
                .map(str::to_owned)
                .collect();
            if !values.is_empty() {
                tags.insert(name.to_owned(), values);
            }
        }
        if tag.tag_type() == TagType::Id3v2 && tag.has_format_specific_items() {
            let mut remainder = tag.clone();
            remainder.clear();
            let values = synced_lyrics::values(&remainder.into());
            if !values.is_empty() {
                tags.insert(synced_lyrics::FIELD.into(), values);
            }
        }
    }
    tags
}

fn snapshot(tag: Option<&Tag>) -> MetadataSnapshot {
    let artwork = tag
        .into_iter()
        .flat_map(Tag::pictures)
        .map(|p| Artwork {
            mime_type: p
                .mime_type()
                .map_or("application/octet-stream", MimeType::as_str)
                .to_owned(),
            description: p.description().map(str::to_owned),
            data: p.data().to_vec(),
        })
        .collect();
    MetadataSnapshot {
        tags: snapshot_tags(tag),
        artwork,
    }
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

/// Canonical fields available for a supported audio filename.
pub fn editable_fields(path: &Path) -> Vec<&'static str> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let format = match extension.to_ascii_lowercase().as_str() {
        "mp3" => Some(TagType::Id3v2),
        "flac" => Some(TagType::VorbisComments),
        "m4a" | "mp4" => Some(TagType::Mp4Ilst),
        _ => None,
    };
    let mut names: Vec<_> = FIELDS
        .iter()
        .filter(|&&(_, key)| {
            format.is_none_or(|format| format_key(key, format).map_key(format).is_some())
        })
        .map(|&(name, _)| name)
        .collect();
    if format.is_none_or(|format| format == TagType::Id3v2) {
        names.push(synced_lyrics::FIELD);
    }
    names.sort_unstable();
    names
}

/// Resolve producer field names to the canonical names used in snapshots.
pub fn canonical_field(name: &str) -> Result<&'static str, MetadataError> {
    let compact = |name: &str| {
        name.chars()
            .filter(|ch| !matches!(ch, '_' | '-' | ' '))
            .map(|ch| ch.to_ascii_lowercase())
            .collect::<String>()
    };
    let normalized = compact(name.trim());
    match normalized.as_str() {
        "synchronizedlyrics" => return Ok(synced_lyrics::FIELD),
        "year" => return Ok("date"),
        "tracknumber" => return Ok("track"),
        "discnumber" => return Ok("disc"),
        "totaltracks" => return Ok("track_total"),
        "totaldiscs" => return Ok("disc_total"),
        _ => {}
    }
    FIELDS
        .iter()
        .find(|(field, _)| compact(field) == normalized)
        .map(|(field, _)| *field)
        .ok_or_else(|| MetadataError::UnsupportedField(name.to_owned()))
}

fn format_key(key: ItemKey, tag_type: TagType) -> ItemKey {
    match (key, tag_type) {
        (ItemKey::Lyrics, TagType::Id3v2) => ItemKey::UnsyncLyrics,
        (ItemKey::Label, TagType::Id3v2) => ItemKey::Publisher,
        (ItemKey::Bpm, TagType::Id3v2 | TagType::Mp4Ilst) => ItemKey::IntegerBpm,
        _ => key,
    }
}

fn key_for(name: &str, tag_type: TagType) -> Result<ItemKey, MetadataError> {
    Ok(format_key(key(name)?, tag_type))
}

fn key(name: &str) -> Result<ItemKey, MetadataError> {
    let name = canonical_field(name)?;
    FIELDS
        .iter()
        .find(|(field, _)| *field == name)
        .map(|(_, key)| *key)
        .ok_or_else(|| MetadataError::UnsupportedField(name.to_owned()))
}

// In MPEG files, ID3v2 is the primary tag. Parse a bounded prefix for
// conventional files that lead with it. Lofty still checks the MPEG frames,
// and unusual layouts fall back to the whole container.
fn leading_mpeg_tag(reader: &mut (impl Read + Seek)) -> Option<Tag> {
    const MAX_TAG_BYTES: u64 = 4 * 1024 * 1024;
    const AUDIO_PREFIX_BYTES: u64 = 8192;
    let mut header = [0; 10];
    reader.read_exact(&mut header).ok()?;
    if &header[..3] != b"ID3"
        || !(2..=4).contains(&header[3])
        || header[6..].iter().any(|byte| byte & 0x80 != 0)
    {
        return None;
    }
    let tag_size = header[6..]
        .iter()
        .fold(0u64, |size, &byte| (size << 7) | u64::from(byte));
    if tag_size > MAX_TAG_BYTES {
        return None;
    }
    let mut prefix = Vec::with_capacity((10 + tag_size + AUDIO_PREFIX_BYTES) as usize);
    prefix.extend_from_slice(&header);
    reader
        .take(tag_size + AUDIO_PREFIX_BYTES)
        .read_to_end(&mut prefix)
        .ok()?;
    let mut tagged = parse_for_read(&mut Cursor::new(prefix), true).ok()?;
    if tagged.file_type() != FileType::Mpeg {
        return None;
    }
    tagged.remove(TagType::Id3v2)
}

impl LoftyMetadata {
    /// Index the primary tags and count embedded pictures without copying
    /// artwork into a snapshot or computing playback properties.
    pub fn read_summary(&self, file: &mut File) -> Result<(Tags, usize), MetadataError> {
        let mut reader = BufReader::new(file);
        let tag = match leading_mpeg_tag(&mut reader) {
            Some(tag) => Some(tag),
            None => {
                let mut tagged = parse_for_read(&mut reader, false)?;
                let tag_type = tagged
                    .primary_tag()
                    .or_else(|| tagged.first_tag())
                    .map(Tag::tag_type);
                tag_type.and_then(|tag_type| tagged.remove(tag_type))
            }
        };
        let Some(mut tag) = tag else {
            return Ok((Tags::new(), 0));
        };
        let count = tag.pictures().len();
        for index in (0..count).rev() {
            tag.remove_picture(index);
        }
        Ok((snapshot_tags(Some(&tag)), count))
    }
}

impl MetadataStore for LoftyMetadata {
    fn read_artwork_details(&self, path: &Path) -> Result<Vec<ArtworkDetails>, MetadataError> {
        let tagged = parse_for_read(&mut File::open(path)?, true)?;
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
        let tagged = parse_for_read(&mut File::open(path)?, true)?;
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
        self.write_copy_restoring_footer(source, destination, edit, None)
    }
}

/// Check individual tag values. Callers handle field removal separately.
pub fn valid_tag_values(values: &[String]) -> bool {
    values
        .iter()
        .all(|value| !value.is_empty() && !value.contains('\0'))
}

impl LoftyMetadata {
    pub fn write_copy_restoring_footer(
        &self,
        source: &Path,
        destination: &Path,
        edit: &MetadataEdit,
        footer: Option<&[u8]>,
    ) -> Result<(), MetadataError> {
        // Validate before creating output; duplicate edits are ambiguous.
        let mut names = std::collections::HashSet::new();
        for operation in &edit.tags {
            let name = match operation {
                TagEdit::Set { field, values } => {
                    if values.is_empty() || !valid_tag_values(values) {
                        return Err(MetadataError::InvalidEdit(format!(
                            "{field}: values must be nonempty and contain no NUL"
                        )));
                    }
                    field
                }
                TagEdit::Remove { field } => field,
            };
            if !names.insert(canonical_field(name)?) {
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
        if let Some(footer) = footer {
            if footer.len() != 128 || !footer.starts_with(b"TAG") {
                return Err(MetadataError::InvalidEdit(
                    "invalid stored ID3v1 footer".into(),
                ));
            }
            let file = output.as_file_mut();
            file.seek(SeekFrom::End(-128))?;
            let mut current = [0; 128];
            file.read_exact(&mut current)?;
            if !current.starts_with(b"TAG") {
                return Err(MetadataError::InvalidEdit(
                    "current ID3v1 footer is missing".into(),
                ));
            }
            file.set_len(file.metadata()?.len() - 128)?;
            file.seek(SeekFrom::Start(0))?;
        }
        let (tagged, original_year) = parse_for_write(output.as_file_mut(), edit)?;
        let mut legacy_edit = None;
        for secondary in tagged
            .tags()
            .iter()
            .filter(|t| t.tag_type() != tagged.primary_tag_type())
        {
            let mut expected = secondary.clone();
            let mut ranges = Vec::new();
            for op in &edit.tags {
                let (name, values) = match op {
                    TagEdit::Set { field, values } => (field, Some(values)),
                    TagEdit::Remove { field } => (field, None),
                };
                if canonical_field(name)? == synced_lyrics::FIELD {
                    continue;
                }
                let key =
                    if canonical_field(name)? == "date" && secondary.tag_type() == TagType::Id3v1 {
                        ItemKey::Year
                    } else {
                        key_for(name, secondary.tag_type())?
                    };
                if !secondary.items().any(|item| item.key() == key) {
                    continue;
                }
                let range = match (secondary.tag_type(), key) {
                    (TagType::Id3v1, ItemKey::TrackTitle) => 3..33,
                    (TagType::Id3v1, ItemKey::TrackArtist) => 33..63,
                    (TagType::Id3v1, ItemKey::AlbumTitle) => 63..93,
                    (TagType::Id3v1, ItemKey::Year) => 93..97,
                    (TagType::Id3v1, ItemKey::Comment) => 97..125,
                    (TagType::Id3v1, ItemKey::TrackNumber) => 125..127,
                    (TagType::Id3v1, ItemKey::Genre) => 127..128,
                    _ => {
                        return Err(MetadataError::InvalidEdit(format!(
                            "{name} is also present in a secondary {:?} tag",
                            secondary.tag_type()
                        )));
                    }
                };
                expected.remove_key(key);
                if let Some(value) = values.and_then(|values| values.first()) {
                    expected.push_unchecked(TagItem::new(key, ItemValue::Text(value.clone())));
                }
                ranges.push((name, range));
            }
            if !ranges.is_empty() {
                legacy_edit = Some((expected, ranges));
            }
            if !matches!(edit.artwork, ArtworkEdit::Keep) && !secondary.pictures().is_empty() {
                return Err(MetadataError::InvalidEdit(
                    "artwork is also present in a secondary tag".into(),
                ));
            }
        }
        let mut tag = tagged
            .primary_tag()
            .cloned()
            .unwrap_or_else(|| Tag::new(tagged.primary_tag_type()));
        let mut lyrics_edit = None;
        for operation in &edit.tags {
            let (name, values) = match operation {
                TagEdit::Set { field, values } => (field, Some(values)),
                TagEdit::Remove { field } => (field, None),
            };
            if canonical_field(name)? == synced_lyrics::FIELD {
                if tag.tag_type() != TagType::Id3v2 {
                    return Err(MetadataError::UnsupportedField(name.clone()));
                }
                lyrics_edit = Some(operation);
                continue;
            }
            let item_key = key_for(name, tag.tag_type())?;
            if item_key.map_key(tag.tag_type()).is_none() {
                return Err(MetadataError::UnsupportedField(name.clone()));
            }
            tag.remove_key(item_key);
            if let Some(values) = values {
                for value in values {
                    let value = if tag.tag_type() == TagType::Id3v2
                        && matches!(item_key, ItemKey::TrackArtistUrl | ItemKey::PublisherUrl)
                    {
                        ItemValue::Locator(value.clone())
                    } else {
                        ItemValue::Text(value.clone())
                    };
                    if !tag.push(TagItem::new(item_key, value)) {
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
        let repaired_lyrics = tag.tag_type() == TagType::Id3v2
            && tag.items().any(|item| {
                item.key() == ItemKey::UnsyncLyrics
                    && item.lang().iter().all(u8::is_ascii_whitespace)
            });
        if repaired_lyrics {
            let lyrics: Vec<_> = tag.take(ItemKey::UnsyncLyrics).collect();
            for mut item in lyrics {
                if item.lang().iter().all(u8::is_ascii_whitespace) {
                    item.set_lang(*b"und");
                }
                tag.push_unchecked(item);
            }
        }
        let mut expected = snapshot(Some(&tag));
        let mut expected_remainder = remainder(&tag)?;
        let mut has_expected_remainder = tag.has_format_specific_items();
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
            use lofty::id3::v2::{Frame, FrameId, TextInformationFrame};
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
            if let Some(edit) = lyrics_edit {
                let values = synced_lyrics::apply(&mut id3, edit)?;
                let updated: Tag = id3.clone().into();
                expected_remainder = remainder(&updated)?;
                has_expected_remainder = updated.has_format_specific_items();
                expected.tags.remove(synced_lyrics::FIELD);
                if !values.is_empty() {
                    expected.tags.insert(synced_lyrics::FIELD.into(), values);
                }
            }
            id3.save_to(output.as_file_mut(), write_options)
                .map_err(|e| MetadataError::Write(error_chain(&e)))?;
        } else {
            write_tag
                .save_to(output.as_file_mut(), write_options)
                .map_err(|e| MetadataError::Write(error_chain(&e)))?;
        }
        if let Some((expected, ranges)) = &mut legacy_edit {
            let file = output.as_file_mut();
            file.seek(SeekFrom::End(-128))?;
            let mut footer = [0; 128];
            file.read_exact(&mut footer)?;
            if &footer[..3] != b"TAG" {
                return Err(MetadataError::RoundTrip("ID3v1 footer was lost".into()));
            }
            let has_track = footer[125] == 0 && footer[126] != 0;
            // Encode one edited field at a time and preserve every unrelated byte.
            for (name, range) in ranges {
                let mut range = range.clone();
                let key = if canonical_field(name)? == "date" {
                    ItemKey::Year
                } else {
                    key(name)?
                };
                if key == ItemKey::Comment && !has_track {
                    range.end = 127;
                }
                let value = legacy_id3v1_value(key, expected.get_string(key), range.len());
                expected.remove_key(key);
                let mut encoded = vec![0; 128];
                if let Some(value) = &value {
                    expected.push_unchecked(TagItem::new(key, ItemValue::Text(value.clone())));
                }
                if key == ItemKey::Comment {
                    if let Some(value) = value {
                        for (byte, ch) in encoded[range.clone()].iter_mut().zip(value.chars()) {
                            *byte = ch as u8;
                        }
                    }
                } else {
                    let mut field = Tag::new(TagType::Id3v1);
                    if let Some(value) = value {
                        field.push_unchecked(TagItem::new(key, ItemValue::Text(value)));
                    }
                    encoded.clear();
                    field
                        .dump_to(
                            &mut encoded,
                            WriteOptions::new()
                                .implicit_truncation(false)
                                .lossy_text_encoding(false),
                        )
                        .map_err(|error| {
                            MetadataError::InvalidEdit(format!("ID3v1 {name}: {error}"))
                        })?;
                }
                footer[range.clone()].copy_from_slice(&encoded[range]);
            }
            file.seek(SeekFrom::End(-128))?;
            file.write_all(&footer)?;
        }
        let written = parse(output.as_file_mut())?;
        let mut actual = snapshot(written.primary_tag());
        if repaired_lyrics {
            // Lofty may reorder lyrics frames by language and description.
            for snapshot in [&mut expected, &mut actual] {
                if let Some(lyrics) = snapshot.tags.get_mut("lyrics") {
                    lyrics.sort_unstable();
                }
            }
        }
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
            if expected_remainder != remainder(after)? {
                return Err(MetadataError::RoundTrip(
                    "format-specific metadata changed or was lost".into(),
                ));
            }
        } else if has_expected_remainder {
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
            let original = legacy_edit
                .as_ref()
                .map(|(expected, _)| expected)
                .filter(|expected| expected.tag_type() == original.tag_type())
                .unwrap_or(original);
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
        if let Some(year) = original_year {
            let file = output.as_file_mut();
            file.seek(SeekFrom::End(-35))?;
            file.write_all(&year)?;
        }
        if let Some(footer) = footer {
            let file = output.as_file_mut();
            file.seek(SeekFrom::End(0))?;
            file.write_all(footer)?;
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
