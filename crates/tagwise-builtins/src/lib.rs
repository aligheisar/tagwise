pub mod catalog;

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use tagwise_sdk::{
    ArgumentKind, ArgumentValue, Arguments, Diagnostic, FileSnapshot, LibrarySnapshot,
    OperationKind, PlacementNotice, Producer, ProducerArgument, ProducerChange, ProducerImpact,
    ProducerMetadata, ProducerOutput, Proposal, ProposalTarget, Severity, Tags,
};

const REMIX_SUFFIX: &str = " (Remix)";
const DEFAULT_SEPARATOR: &str = ", ";
const SKIP_SINGLE_TRACK_ALBUMS: &str = "skip_single_track_albums";

#[derive(Clone, Copy)]
pub enum Builtin {
    SplitArtistTags,
    CombineArtistTags,
    SetAlbumArtist,
    RemixTag,
    RemoveRemixTag,
    Renamer,
    OrganizeByArtist,
    OnlineTags,
}

impl Producer for Builtin {
    fn metadata(&self) -> ProducerMetadata {
        use Builtin::*;
        if matches!(self, OnlineTags) {
            return catalog::metadata();
        }
        let (name, title, description, tags) = match self {
            OnlineTags => unreachable!(),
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
            OrganizeByArtist => (
                "organize-by-artist",
                "Organize by Artist",
                "Move tracks into artist and album folders.",
                vec!["filesystem", "artist"],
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
        } else if matches!(self, SplitArtistTags | SetAlbumArtist) {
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
        } else if matches!(self, OrganizeByArtist) {
            vec![ProducerArgument {
                name: SKIP_SINGLE_TRACK_ALBUMS.into(),
                description:
                    "Skip the album folder when only one track from the album is in the library."
                        .into(),
                required: false,
                kind: ArgumentKind::Boolean,
                value: Some(ArgumentValue::Boolean(true)),
            }, ProducerArgument {
                name: "remove_empty_source_folders".into(),
                description: "Remove empty source folders after moving tracks.".into(),
                required: false,
                kind: ArgumentKind::Boolean,
                value: Some(ArgumentValue::Boolean(false)),
            }]
        } else {
            vec![]
        };
        let (uses, changes): (&[_], &[_]) = match self {
            OnlineTags => unreachable!(),
            SplitArtistTags => (
                &[
                    "artist tag",
                    "album_artist tag",
                    "file extension",
                    "separators argument",
                ],
                &["Split artist and album_artist tags"],
            ),
            CombineArtistTags => (
                &[
                    "artist tag",
                    "album_artist tag",
                    "file extension",
                    "separator argument",
                ],
                &["Combine artist and album_artist tags"],
            ),
            SetAlbumArtist => (
                &["artist tag", "album_artist tag", "separators argument"],
                &["Set the album_artist tag from the first artist"],
            ),
            RemixTag => (&["title tag"], &["Append (Remix) to the title tag"]),
            RemoveRemixTag => (
                &["title tag"],
                &["Remove a trailing (Remix) from the title tag"],
            ),
            Renamer => (
                &["title tag", "relative file path"],
                &["Rename files from the title tag"],
            ),
            OrganizeByArtist => (
                &[
                    "artist tag",
                    "album_artist tag",
                    "album tag",
                    "release_type tag",
                    "relative file paths",
                    "skip_single_track_albums argument",
                    "remove_empty_source_folders argument",
                ],
                &["Move files into artist and album folders"],
            ),
        };
        let mut changes: Vec<_> = changes
            .iter()
            .map(|&description| ProducerChange::new(description))
            .collect();
        if matches!(self, OrganizeByArtist) {
            changes.push(ProducerChange::when_enabled(
                "Remove empty source folders after moving files",
                "remove_empty_source_folders",
            ));
        }
        ProducerMetadata {
            impact: Some(ProducerImpact {
                uses: uses.iter().map(|&field| field.into()).collect(),
                changes,
            }),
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
        if matches!(self, Self::OnlineTags) {
            return catalog::run(library, &arguments, None, || false, || false, |_| {})
                .map_err(|error| error.to_string());
        }
        if matches!(self, Self::OrganizeByArtist) {
            let skip_single_track_albums = !matches!(
                arguments.get(SKIP_SINGLE_TRACK_ALBUMS),
                Some(ArgumentValue::Boolean(false))
            );
            let remove_empty_source_folders = matches!(
                arguments.get("remove_empty_source_folders"),
                Some(ArgumentValue::Boolean(true))
            );
            return Ok(organize(
                &library.files,
                skip_single_track_albums,
                remove_empty_source_folders,
            ));
        }
        let separator = match arguments.get("separator") {
            Some(ArgumentValue::String(separator)) => separator.as_str(),
            _ => DEFAULT_SEPARATOR,
        };
        if separator.contains('\0') {
            return Err("separator must not contain NUL".into());
        }
        let separators = match arguments.get("separators") {
            Some(ArgumentValue::MultiSelect(separators)) => separators.as_slice(),
            _ => &[],
        };
        let mut proposals = Vec::new();
        for file in library.files {
            let kind = match self {
                Self::SplitArtistTags | Self::CombineArtistTags => {
                    self.artist_changes(&file, separator, separators)
                }
                Self::SetAlbumArtist => album_artist(&file, separators),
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
    fn artist_changes(
        self,
        file: &FileSnapshot,
        separator: &str,
        separators: &[String],
    ) -> Option<OperationKind> {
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
                Self::SplitArtistTags => split(values, extension == "mp3", separators),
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
            if matches!(self, Self::SplitArtistTags) && next.len() == values.len() {
                let mut current: Vec<_> = values.iter().collect();
                let mut proposed: Vec<_> = next.iter().collect();
                current.sort_unstable();
                proposed.sort_unstable();
                if current == proposed {
                    continue;
                }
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
            Self::Renamer => return rename_from_title(&file.path, title),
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

fn split(values: &[String], mp3: bool, separators: &[String]) -> Vec<String> {
    let is_separator = |character: char| {
        separators
            .iter()
            .any(|separator| separator.starts_with(character))
    };
    let mut result: Vec<_> = values
        .iter()
        .flat_map(|value| {
            value
                .split(is_separator)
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

pub fn organization_tags(tags: &Tags) -> Option<(&'static str, &str, Option<&str>, bool)> {
    let first = |field: &str| {
        tags.get(field)?
            .iter()
            .map(|value| value.trim())
            .find(|value| !value.is_empty())
    };
    let single = tags.get("release_type").is_some_and(|values| {
        values
            .iter()
            .any(|value| value.trim().eq_ignore_ascii_case("single"))
    });
    let album = if single { None } else { first("album") };
    if album.is_some()
        && let Some(artist) = first("album_artist")
    {
        return Some(("album_artist", artist, album, single));
    }
    Some(("artist", first("artist")?, album, single))
}

fn folder_component(value: &str) -> Option<String> {
    let mut name = safe_name(value);
    name.truncate(name.floor_char_boundary(255));
    let name = name.trim().trim_end_matches([' ', '.']);
    (!name.is_empty() && !reserved(name) && !name.starts_with(".tagwise-")).then(|| name.to_owned())
}

/// Build a relative artist folder and optional album subfolder using organizer rules.
pub fn artist_folder(
    artist: &str,
    album: Option<&str>,
) -> Result<std::path::PathBuf, &'static str> {
    let mut folder = std::path::PathBuf::from(
        folder_component(artist).ok_or("artist cannot form a safe folder name")?,
    );
    if let Some(album) = album {
        folder.push(folder_component(album).ok_or("album cannot form a safe folder name")?);
    }
    Ok(folder)
}

fn organize(
    files: &[FileSnapshot],
    skip_single_track_albums: bool,
    remove_empty_source_folders: bool,
) -> ProducerOutput {
    let mut album_counts = HashMap::new();
    if skip_single_track_albums {
        for file in files {
            if let Some((_, artist, Some(album), _)) = organization_tags(&file.tags) {
                *album_counts.entry((artist, album)).or_insert(0) += 1;
            }
        }
    }
    let mut output = ProducerOutput::default();
    let occupied: HashSet<_> = files.iter().map(|file| file.path.as_str()).collect();
    let candidates: Vec<_> = files
        .iter()
        .filter_map(|file| {
            let path = Path::new(&file.path);
            let destination = (|| {
                let (_, artist_tag, album, _) =
                    organization_tags(&file.tags).ok_or("missing artist tag")?;
                let album =
                    album.filter(|album| album_counts.get(&(artist_tag, *album)) != Some(&1));
                let mut destination = artist_folder(artist_tag, album)?;
                destination.push(path.file_name().ok_or("missing filename")?);
                destination
                    .into_os_string()
                    .into_string()
                    .map_err(|_| "invalid destination")
            })();
            match destination {
                Ok(destination) if destination != file.path => Some((file, destination)),
                Ok(_) => None,
                Err(reason) => {
                    output.diagnostics.push(Diagnostic {
                        severity: Severity::Warning,
                        message: format!("Skipped {} · {reason}", file.path),
                        placement: Some(PlacementNotice {
                            source: file.path.clone(),
                            destination: None,
                            reason: reason.into(),
                        }),
                    });
                    None
                }
            }
        })
        .collect();
    let mut counts = HashMap::new();
    for (_, destination) in &candidates {
        *counts.entry(destination.as_str()).or_insert(0) += 1;
    }
    let destination_folders: HashSet<_> = candidates
        .iter()
        .flat_map(|(_, destination)| Path::new(destination).ancestors().skip(1))
        .collect();
    for (file, destination) in &candidates {
        let path = Path::new(destination);
        let reason = if occupied.contains(destination.as_str()) {
            Some("destination already exists")
        } else if counts[destination.as_str()] > 1 {
            Some("multiple tracks have the same destination")
        } else if destination_folders.contains(path)
            || path.ancestors().skip(1).any(|parent| {
                parent
                    .to_str()
                    .is_some_and(|parent| counts.contains_key(parent))
            })
        {
            Some("destination conflicts with a planned folder")
        } else {
            None
        };
        if let Some(reason) = reason {
            output.diagnostics.push(Diagnostic {
                severity: Severity::Warning,
                message: format!("Blocked {} → {destination} · {reason}", file.path),
                placement: Some(PlacementNotice {
                    source: file.path.clone(),
                    destination: Some(destination.clone()),
                    reason: reason.into(),
                }),
            });
        } else {
            output.proposals.push(Proposal {
                target: ProposalTarget::File {
                    id: file.id.clone(),
                },
                kind: OperationKind::MoveFile {
                    destination: destination.clone(),
                    remove_empty_source_folders,
                },
            });
        }
    }
    output
}

pub fn rename_from_title(path: &str, title: &str) -> Option<OperationKind> {
    let path = Path::new(path);
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map_or_else(String::new, |ext| format!(".{ext}"));
    let mut stem = safe_name(trim(title));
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

fn safe_name(value: &str) -> String {
    value.chars().filter(|&c| {
        !matches!(c, '/' | '?' | '<' | '>' | '\\' | ':' | '*' | '|' | '"' | '\0'..='\u{1f}' | '\u{80}'..='\u{9f}')
    }).collect()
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

    #[test]
    fn organizer_skips_single_track_albums_by_default() {
        let file = |path: &str, artist: &str| FileSnapshot {
            id: path.into(),
            path: path.into(),
            tags: [
                ("artist".into(), vec![artist.into()]),
                ("album".into(), vec!["Collection".into()]),
            ]
            .into(),
        };
        let run = |arguments| {
            Builtin::OrganizeByArtist
                .run(
                    LibrarySnapshot {
                        id: "music".into(),
                        name: "Music".into(),
                        files: vec![
                            file("one.mp3", "Artist"),
                            file("Band/Collection/two.mp3", "Band"),
                            file("three.mp3", "Band"),
                        ],
                    },
                    arguments,
                )
                .unwrap()
                .proposals
                .into_iter()
                .map(|proposal| {
                    let OperationKind::MoveFile { destination, .. } = proposal.kind else {
                        panic!("expected a file move");
                    };
                    destination
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(
            run(Arguments::new()),
            ["Artist/one.mp3", "Band/Collection/three.mp3"]
        );
        assert_eq!(
            run([(
                SKIP_SINGLE_TRACK_ALBUMS.into(),
                ArgumentValue::Boolean(false)
            )]
            .into()),
            ["Artist/Collection/one.mp3", "Band/Collection/three.mp3"]
        );
    }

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
                [update("artist", &["B", "A", "B", "C"])]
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
                &[("artist", &["B", "A"]), ("album_artist", &["D", "C"])],
                Arguments::new()
            )
            .is_empty()
        );
        assert_eq!(
            run(
                Builtin::SplitArtistTags,
                "song.mp3",
                &[("artist", &["B", "A", "B"])],
                Arguments::new()
            ),
            [update("artist", &["A", "B"])]
        );
    }

    #[test]
    fn splits_both_artist_fields_on_selected_separators() {
        let tags = [
            ("artist", &["B, C & A"] as &[_]),
            ("album_artist", &["D / E; F"] as &[_]),
        ];
        for (path, artist, album_artist) in [
            ("song.flac", ["B, C", "A"], ["D", "E; F"]),
            ("song.mp3", ["A", "B, C"], ["D", "E; F"]),
        ] {
            let arguments = [(
                "separators".into(),
                ArgumentValue::MultiSelect(vec!["&".into(), "/".into()]),
            )]
            .into();
            assert_eq!(
                run(Builtin::SplitArtistTags, path, &tags, arguments),
                [OperationKind::UpdateTags {
                    tags: [
                        ("artist".into(), artist.map(str::to_owned).into()),
                        (
                            "album_artist".into(),
                            album_artist.map(str::to_owned).into()
                        ),
                    ]
                    .into(),
                }]
            );
        }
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
