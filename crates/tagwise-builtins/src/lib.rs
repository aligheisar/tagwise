use std::path::Path;

use tagwise_sdk::{
    ArgumentKind, ArgumentValue, Arguments, FileSnapshot, LibrarySnapshot, OperationKind, Producer,
    ProducerArgument, ProducerMetadata, ProducerOutput, Proposal, ProposalTarget,
};

const REMIX_SUFFIX: &str = " (Remix)";
const DEFAULT_SEPARATOR: &str = ", ";

#[derive(Clone, Copy)]
pub enum Builtin {
    SplitArtistTags,
    CombineArtistTags,
    SetAlbumArtist,
    RemixTag,
    RemoveRemixTag,
    Renamer,
}

impl Producer for Builtin {
    fn metadata(&self) -> ProducerMetadata {
        use Builtin::*;
        let (name, title, description, tags) = match self {
            SplitArtistTags => (
                "split-artist-tags",
                "Split Artist Tags",
                "Split artist and album artist values by format.",
                vec!["metadata", "artist"],
            ),
            CombineArtistTags => (
                "combine-artist-tags",
                "Combine Artist Tags",
                "Join multiple artist and album artist values.",
                vec!["metadata", "artist"],
            ),
            SetAlbumArtist => (
                "set-album-artist",
                "Set Album Artist",
                "Set the album artist from the first artist.",
                vec!["metadata", "artist"],
            ),
            RemixTag => (
                "remix-tag",
                "Remix Tag",
                "Append (Remix) to the title.",
                vec!["metadata", "title"],
            ),
            RemoveRemixTag => (
                "remove-remix-tag",
                "Remove Remix Tag",
                "Remove a trailing (Remix) from the title.",
                vec!["metadata", "title"],
            ),
            Renamer => (
                "renamer",
                "Renamer",
                "Rename files from their title tags.",
                vec!["filesystem"],
            ),
        };
        let arguments = if matches!(self, CombineArtistTags) {
            vec![ProducerArgument {
                name: "separator".into(),
                description: "Text inserted between artist values.".into(),
                required: false,
                kind: ArgumentKind::String { choices: None },
                value: Some(ArgumentValue::String(DEFAULT_SEPARATOR.into())),
            }]
        } else if matches!(self, SetAlbumArtist) {
            vec![ProducerArgument {
                name: "separators".into(),
                description: "Characters used to split combined artist names.".into(),
                required: false,
                kind: ArgumentKind::MultiSelect {
                    choices: [",", ";", "&", "/"].map(str::to_owned).into(),
                },
                value: Some(ArgumentValue::MultiSelect(
                    [",", ";"].map(str::to_owned).into(),
                )),
            }]
        } else {
            vec![]
        };
        ProducerMetadata {
            id: name.into(),
            name: name.into(),
            title: title.into(),
            description: description.into(),
            tags: tags.into_iter().map(str::to_owned).collect(),
            arguments,
            version: "1.0.0".into(),
        }
    }

    fn run(
        &self,
        library: LibrarySnapshot,
        arguments: Arguments,
    ) -> Result<ProducerOutput, String> {
        let arguments = self
            .metadata()
            .resolve_arguments(arguments)
            .map_err(|e| e.to_string())?;
        let separator = match arguments.get("separator") {
            Some(ArgumentValue::String(separator)) => separator.as_str(),
            _ => DEFAULT_SEPARATOR,
        };
        if separator.contains('\0') {
            return Err("separator must not contain NUL".into());
        }
        let mut proposals = Vec::new();
        for file in library.files {
            let kind = match self {
                Self::SplitArtistTags | Self::CombineArtistTags => {
                    self.artist_changes(&file, separator)
                }
                Self::SetAlbumArtist => {
                    let Some(ArgumentValue::MultiSelect(separators)) = arguments.get("separators")
                    else {
                        return Err("missing artist separators".into());
                    };
                    album_artist(&file, separators)
                }
                _ => self.title_change(&file),
            };
            if let Some(kind) = kind {
                proposals.push(Proposal {
                    target: ProposalTarget::File {
                        id: file.id.clone(),
                    },
                    kind,
                });
            }
        }
        Ok(ProducerOutput {
            proposals,
            ..ProducerOutput::default()
        })
    }
}

impl Builtin {
    fn artist_changes(self, file: &FileSnapshot, separator: &str) -> Option<OperationKind> {
        let extension = Path::new(&file.path)
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(extension.as_str(), "flac" | "mp3" | "m4a" | "mp4") {
            return None;
        }
        let mut tags = tagwise_sdk::Tags::new();
        for field in ["artist", "album_artist"] {
            let Some(values) = file.tags.get(field).filter(|values| !values.is_empty()) else {
                continue;
            };
            let next = match self {
                Self::SplitArtistTags => split(values, extension == "mp3"),
                Self::CombineArtistTags if values.len() > 1 => {
                    let joined = values.join(separator);
                    if joined.is_empty() {
                        vec![]
                    } else {
                        vec![joined]
                    }
                }
                _ => continue,
            };
            if &next == values {
                continue;
            }
            tags.insert(field.into(), next);
        }
        (!tags.is_empty()).then_some(OperationKind::UpdateTags { tags })
    }

    fn title_change(self, file: &FileSnapshot) -> Option<OperationKind> {
        let title = trim(file.tags.get("title")?.first()?);
        if title.is_empty() {
            return None;
        }
        let updated = match self {
            Self::RemixTag if !title.ends_with(REMIX_SUFFIX) => format!("{title}{REMIX_SUFFIX}"),
            Self::RemoveRemixTag => trim(title.strip_suffix(REMIX_SUFFIX)?).to_owned(),
            Self::Renamer => return rename(&file.path, title),
            _ => return None,
        };
        (!updated.is_empty()).then(|| OperationKind::UpdateTags {
            tags: [("title".into(), vec![updated])].into(),
        })
    }
}

fn album_artist(file: &FileSnapshot, separators: &[String]) -> Option<OperationKind> {
    let artist = trim(file.tags.get("artist")?.first()?);
    let end = separators
        .iter()
        .filter_map(|separator| artist.find(separator))
        .min();
    let first = trim(&artist[..end.unwrap_or(artist.len())]);
    let current = file
        .tags
        .get("album_artist")
        .and_then(|values| values.first());
    if first.is_empty() || current.is_some_and(|value| trim(value) == first) {
        return None;
    }
    Some(OperationKind::UpdateTags {
        tags: [("album_artist".into(), vec![first.into()])].into(),
    })
}

fn trim(value: &str) -> &str {
    // Match JavaScript trim, including BOM and excluding NEL.
    value.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

fn split(values: &[String], mp3: bool) -> Vec<String> {
    let mut result: Vec<_> = values
        .iter()
        .flat_map(|value| {
            value
                .split(|c| c == ',' || (mp3 && c == ';'))
                .map(trim)
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
        })
        .collect();
    if mp3 {
        result.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        result.dedup();
    }
    result
}

fn rename(path: &str, title: &str) -> Option<OperationKind> {
    let path = Path::new(path);
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map_or_else(String::new, |ext| format!(".{ext}"));
    let mut stem: String = title.chars().filter(|&c| {
        !matches!(c, '/' | '?' | '<' | '>' | '\\' | ':' | '*' | '|' | '"' | '\0'..='\u{1f}' | '\u{80}'..='\u{9f}')
    }).collect();
    if reserved(&stem) {
        return None;
    }
    let limit = 255usize.saturating_sub(extension.len());
    stem.truncate(stem.floor_char_boundary(limit));
    let stem = stem.trim_end_matches([' ', '.']);
    if stem.is_empty() || reserved(stem) || path.file_stem()?.to_str()? == stem {
        return None;
    }
    let destination = path.with_file_name(format!("{stem}{extension}"));
    Some(OperationKind::RenameFile {
        destination: destination.to_str()?.into(),
    })
}

fn reserved(stem: &str) -> bool {
    let device = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(device.as_str(), "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|prefix| {
            device.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tagwise_sdk::Tags;

    fn run(
        builtin: Builtin,
        path: &str,
        data: &[(&str, &[&str])],
        args: Arguments,
    ) -> Vec<OperationKind> {
        let tags: Tags = data
            .iter()
            .map(|(key, values)| {
                (
                    (*key).into(),
                    values.iter().map(|value| (*value).into()).collect(),
                )
            })
            .collect();
        builtin
            .run(
                LibrarySnapshot {
                    id: "lib".into(),
                    name: "Music".into(),
                    files: vec![FileSnapshot {
                        id: "file".into(),
                        path: path.into(),
                        tags,
                    }],
                },
                args,
            )
            .unwrap()
            .proposals
            .into_iter()
            .map(|proposal| proposal.kind)
            .collect()
    }

    fn update(field: &str, values: &[&str]) -> OperationKind {
        OperationKind::UpdateTags {
            tags: [(
                field.into(),
                values.iter().map(|value| (*value).into()).collect(),
            )]
            .into(),
        }
    }

    #[test]
    fn splits_by_format_and_preserves_non_mp3_duplicates() {
        let input = &[("artist", &[" B; A, B ", ",,C"] as &[_])];
        for extension in ["flac", "m4a", "MP4"] {
            assert_eq!(
                run(
                    Builtin::SplitArtistTags,
                    &format!("song.{extension}"),
                    input,
                    Arguments::new()
                ),
                [update("artist", &["B; A", "B", "C"])]
            );
        }
        assert_eq!(
            run(
                Builtin::SplitArtistTags,
                "song.MP3",
                input,
                Arguments::new()
            ),
            [update("artist", &["A", "B", "C"])]
        );
        assert!(
            run(
                Builtin::SplitArtistTags,
                "song.ogg",
                input,
                Arguments::new()
            )
            .is_empty()
        );
        assert_eq!(
            run(
                Builtin::SplitArtistTags,
                "song.mp3",
                &[("album_artist", &[" , ; "])],
                Arguments::new()
            ),
            [update("album_artist", &[])]
        );
        assert!(
            run(
                Builtin::SplitArtistTags,
                "song.mp3",
                &[("artist", &["A", "B"])],
                Arguments::new()
            )
            .is_empty()
        );
    }

    #[test]
    fn combines_with_default_custom_and_empty_separators() {
        let tags = &[("album_artist", &["B", "A"] as &[_])];
        assert_eq!(
            run(
                Builtin::CombineArtistTags,
                "song.m4a",
                tags,
                Arguments::new()
            ),
            [update("album_artist", &["B, A"])]
        );
        for (separator, joined) in [(" / ", "B / A"), ("", "BA")] {
            let args = [("separator".into(), ArgumentValue::String(separator.into()))].into();
            assert_eq!(
                run(Builtin::CombineArtistTags, "song.flac", tags, args),
                [update("album_artist", &[joined])]
            );
        }
        assert!(
            run(
                Builtin::CombineArtistTags,
                "song.ogg",
                tags,
                Arguments::new()
            )
            .is_empty()
        );
    }

    #[test]
    fn remix_uses_first_title_and_one_case_sensitive_suffix() {
        for (builtin, source, expected) in [
            (Builtin::RemixTag, " Song  ", Some("Song (Remix)")),
            (Builtin::RemixTag, "Song (Remix) ", None),
            (
                Builtin::RemixTag,
                "Song (remix)",
                Some("Song (remix) (Remix)"),
            ),
            (Builtin::RemixTag, " ", None),
            (
                Builtin::RemoveRemixTag,
                " Song (Remix) (Remix) ",
                Some("Song (Remix)"),
            ),
            (Builtin::RemoveRemixTag, " (Remix)", None),
            (Builtin::RemoveRemixTag, "Song (remix)", None),
        ] {
            assert_eq!(
                run(
                    builtin,
                    "song.flac",
                    &[("title", &[source, "ignored"])],
                    Arguments::new()
                ),
                expected
                    .map(|title| update("title", &[title]))
                    .into_iter()
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn renames_in_place_and_sanitizes_title() {
        for title in ["", "???", "CON.txt", "LPT¹", "..", "old"] {
            assert!(
                run(
                    Builtin::Renamer,
                    "dir/old.MP3",
                    &[("title", &[title])],
                    Arguments::new()
                )
                .is_empty(),
                "{title}"
            );
        }
        assert_eq!(
            run(
                Builtin::Renamer,
                "dir/old.MP3",
                &[("title", &["  A:/B?.  "])],
                Arguments::new()
            ),
            [OperationKind::RenameFile {
                destination: "dir/AB.MP3".into()
            }]
        );
        let title = "é".repeat(150);
        assert_eq!(
            run(
                Builtin::Renamer,
                "old.mp3",
                &[("title", &[&title])],
                Arguments::new()
            ),
            [OperationKind::RenameFile {
                destination: format!("{}.mp3", "é".repeat(125))
            }]
        );
    }
}
