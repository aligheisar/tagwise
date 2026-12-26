use lofty::TextEncoding;
use lofty::config::{ParsingMode, WriteOptions};
use lofty::id3::v2::{
    BinaryFrame, Frame, FrameId, Id3v2Tag, SyncTextContentType, SynchronizedTextFrame,
    TimestampFormat,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::{MetadataError, TagEdit};

pub(crate) const FIELD: &str = "synchronized_lyrics";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Lyrics {
    language: String,
    description: String,
    unit: TimeUnit,
    lines: Vec<(u32, String)>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TimeUnit {
    Milliseconds,
    MpegFrames,
}

fn parse(frame: &Frame<'_>) -> Option<SynchronizedTextFrame<'static>> {
    let Frame::Binary(frame) = frame else {
        return None;
    };
    if frame.id().as_str() != "SYLT" {
        return None;
    }
    let lyrics =
        SynchronizedTextFrame::parse(&frame.data, ParsingMode::Strict, frame.flags()).ok()?;
    (lyrics.content_type == SyncTextContentType::Lyrics).then_some(lyrics)
}

pub(crate) fn values(tag: &Id3v2Tag) -> Vec<String> {
    tag.into_iter()
        .filter_map(parse)
        .map(|frame| Lyrics {
            language: String::from_utf8_lossy(&frame.language).into_owned(),
            description: frame.description.unwrap_or_default(),
            unit: match frame.timestamp_format {
                TimestampFormat::MS => TimeUnit::Milliseconds,
                TimestampFormat::MPEG => TimeUnit::MpegFrames,
            },
            lines: frame.content,
        })
        .map(|lyrics| serde_json::to_string(&lyrics).expect("serializable lyrics"))
        .collect()
}

pub(crate) fn apply(tag: &mut Id3v2Tag, edit: &TagEdit) -> Result<Vec<String>, MetadataError> {
    let invalid = |message: &str| MetadataError::InvalidEdit(format!("{FIELD}: {message}"));
    let mut identities = BTreeSet::new();
    let mut frames = Vec::new();
    let mut expected = Vec::new();
    if let TagEdit::Set { values, .. } = edit {
        for value in values {
            let lyrics: Lyrics =
                serde_json::from_str(value).map_err(|error| invalid(&error.to_string()))?;
            let language: [u8; 3] = lyrics
                .language
                .as_bytes()
                .try_into()
                .map_err(|_| invalid("language must be a three-letter code"))?;
            if !language.iter().all(u8::is_ascii_alphabetic)
                || lyrics.description.contains('\0')
                || lyrics.lines.is_empty()
                || lyrics.lines.iter().any(|(_, text)| text.contains('\0'))
                || !lyrics.lines.is_sorted_by_key(|(time, _)| *time)
            {
                return Err(invalid(
                    "provide a valid language, nonempty lines in timestamp order, and text without NULs",
                ));
            }
            if !identities.insert((language, lyrics.description.clone())) {
                return Err(invalid("language and description pairs must be unique"));
            }
            expected.push(serde_json::to_string(&lyrics).expect("serializable lyrics"));
            let frame = SynchronizedTextFrame::new(
                TextEncoding::UTF8,
                language,
                match lyrics.unit {
                    TimeUnit::Milliseconds => TimestampFormat::MS,
                    TimeUnit::MpegFrames => TimestampFormat::MPEG,
                },
                SyncTextContentType::Lyrics,
                Some(lyrics.description),
                lyrics.lines,
            );
            let bytes = frame
                .as_bytes(WriteOptions::new())
                .map_err(|error| invalid(&error.to_string()))?;
            frames.push(Frame::Binary(BinaryFrame::new(
                FrameId::new("SYLT").expect("valid ID3 identifier"),
                bytes,
            )));
        }
    }

    tag.retain(|frame| parse(frame).is_none());
    for frame in frames {
        tag.insert(frame);
    }
    Ok(expected)
}
