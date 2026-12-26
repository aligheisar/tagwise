use std::fs;
use std::path::Path;
use tagwise_core::Artwork;
use tagwise_metadata::{
    ArtworkEdit, LoftyMetadata, MetadataEdit, MetadataError, MetadataStore, TagEdit,
};

fn fixture(ext: &str) -> String {
    format!(
        "{}/tests/fixtures/silence.{ext}",
        env!("CARGO_MANIFEST_DIR")
    )
}
fn set(field: &str, values: &[&str]) -> TagEdit {
    TagEdit::Set {
        field: field.into(),
        values: values.iter().map(|s| (*s).into()).collect(),
    }
}
fn art() -> Artwork {
    Artwork {
        mime_type: "image/png".into(),
        description: None,
        data: include_bytes!("fixtures/cover.png").to_vec(),
    }
}

#[test]
fn real_audio_round_trip_workflow() {
    let store = LoftyMetadata;
    for ext in ["mp3", "flac", "m4a", "mp4"] {
        let temp = tempfile::tempdir().unwrap();
        let input = fixture(ext);
        let initial_bytes = fs::read(&input).unwrap();
        let first = temp.path().join(format!("first.{ext}"));
        let second = temp.path().join(format!("second.{ext}"));
        let third = temp.path().join(format!("third.{ext}"));
        let fourth = temp.path().join(format!("fourth.{ext}"));
        let long_title = "A long title with Unicode 日本語 and enough text for a modern tag";
        store
            .write_copy(
                Path::new(&input),
                &first,
                &MetadataEdit {
                    tags: vec![
                        set("title", &[long_title]),
                        set("album", &["Album"]),
                        set("artist", &["Alice", "Bob"]),
                        set("albumartist", &["Carol", "Dan"]),
                    ],
                    artwork: ArtworkEdit::Replace(art()),
                },
            )
            .unwrap_or_else(|e| panic!("{ext} initial write: {e}"));
        let snapshot = store.read(&first).unwrap();
        assert_eq!(snapshot.tags["title"], [long_title], "{ext}");
        assert_eq!(snapshot.tags["artist"], ["Alice", "Bob"], "{ext}");
        assert_eq!(snapshot.tags["album_artist"], ["Carol", "Dan"], "{ext}");
        assert_eq!(snapshot.artwork, [art()], "{ext}");
        store
            .write_copy(
                &first,
                &second,
                &MetadataEdit {
                    tags: vec![set("title", &["Changed"])],
                    ..Default::default()
                },
            )
            .unwrap();
        let changed = store.read(&second).unwrap();
        assert_eq!(changed.tags["title"], ["Changed"]);
        assert_eq!(changed.tags["artist"], snapshot.tags["artist"]);
        assert_eq!(changed.tags["album_artist"], snapshot.tags["album_artist"]);
        assert_eq!(changed.tags["album"], snapshot.tags["album"]);
        assert_eq!(changed.artwork, snapshot.artwork);
        store
            .write_copy(
                &second,
                &third,
                &MetadataEdit {
                    tags: vec![TagEdit::Remove {
                        field: "title".into(),
                    }],
                    artwork: ArtworkEdit::Remove,
                },
            )
            .unwrap();
        let removed = store.read(&third).unwrap();
        assert!(!removed.tags.contains_key("title"));
        assert!(removed.artwork.is_empty());
        assert_eq!(removed.tags["artist"], snapshot.tags["artist"]);
        store
            .write_copy(
                &third,
                &fourth,
                &MetadataEdit {
                    artwork: ArtworkEdit::Replace(art()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(store.read(&fourth).unwrap().artwork, [art()]);
        assert_eq!(fs::read(input).unwrap(), initial_bytes);
    }
}

#[test]
fn invalid_and_colliding_outputs_do_not_overwrite_files() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("output.mp3");
    fs::write(&target, b"existing").unwrap();
    let source = fixture("mp3");
    let bytes = fs::read(&source).unwrap();
    let edit = MetadataEdit {
        tags: vec![set("title", &["new"])],
        ..Default::default()
    };
    assert!(
        LoftyMetadata
            .write_copy(Path::new(&source), &target, &edit)
            .is_err()
    );
    assert_eq!(fs::read(&target).unwrap(), b"existing");
    assert!(
        LoftyMetadata
            .write_copy(Path::new(&source), Path::new(&source), &edit)
            .is_err()
    );
    assert_eq!(fs::read(&source).unwrap(), bytes);
    let absent = temp.path().join("absent.mp3");
    let bad = MetadataEdit {
        tags: vec![set("made_up", &["x"])],
        ..Default::default()
    };
    assert!(matches!(
        LoftyMetadata.write_copy(Path::new(&source), &absent, &bad),
        Err(MetadataError::UnsupportedField(_))
    ));
    assert!(!absent.exists());
}

#[test]
fn unknown_vorbis_comments_survive_an_unrelated_edit() {
    use lofty::config::WriteOptions;
    use lofty::file::TaggedFileExt;
    use lofty::ogg::tag::VorbisComments;
    use lofty::tag::TagExt;
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.flac");
    let output = dir.path().join("output.flac");
    fs::copy(fixture("flac"), &source).unwrap();
    let parsed = lofty::read_from_path(&source).unwrap();
    let mut native: VorbisComments = parsed.primary_tag().unwrap().clone().into();
    native.insert("X_TAGWISE_PRIVATE".into(), "untouched".into());
    native
        .save_to_path(&source, WriteOptions::default())
        .unwrap();
    LoftyMetadata
        .write_copy(
            &source,
            &output,
            &MetadataEdit {
                tags: vec![set("title", &["new"])],
                ..Default::default()
            },
        )
        .unwrap();
    let parsed = lofty::read_from_path(output).unwrap();
    let native: VorbisComments = parsed.primary_tag().unwrap().clone().into();
    assert_eq!(native.get("X_TAGWISE_PRIVATE"), Some("untouched"));
}

#[test]
fn artwork_replacement_is_independent_of_tags_and_reports_details() {
    let dir = tempfile::tempdir().unwrap();
    for ext in ["mp3", "flac", "m4a", "mp4"] {
        let first = dir.path().join(format!("one.{ext}"));
        let second = dir.path().join(format!("two.{ext}"));
        let cover = Artwork {
            mime_type: "image/jpeg".into(),
            description: None,
            data: include_bytes!("fixtures/cover.jpg").to_vec(),
        };
        LoftyMetadata
            .write_copy(
                Path::new(&fixture(ext)),
                &first,
                &MetadataEdit {
                    tags: vec![set("title", &["kept"])],
                    artwork: ArtworkEdit::Replace(art()),
                },
            )
            .unwrap();
        LoftyMetadata
            .write_copy(
                &first,
                &second,
                &MetadataEdit {
                    artwork: ArtworkEdit::Replace(cover.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        let read = LoftyMetadata.read(&second).unwrap();
        assert_eq!(read.tags["title"], ["kept"]);
        assert_eq!(read.artwork, [cover]);
        let details = LoftyMetadata.read_artwork_details(&second).unwrap();
        assert_eq!((details[0].width, details[0].height), (Some(2), Some(2)));
        assert_eq!(
            details[0].picture_type,
            if ext == "mp3" || ext == "flac" { 3 } else { 0 }
        );
    }
}

#[test]
fn invalid_edits_and_unsupported_formats_leave_no_output() {
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("out");
    let source = fixture("mp3");
    for edit in [
        MetadataEdit {
            tags: vec![set("title", &[])],
            ..Default::default()
        },
        MetadataEdit {
            tags: vec![set("title", &["bad\0value"])],
            ..Default::default()
        },
        MetadataEdit {
            tags: vec![set("title", &["a"]), set("title", &["b"])],
            ..Default::default()
        },
        MetadataEdit {
            artwork: ArtworkEdit::Replace(Artwork {
                mime_type: "image/jpeg".into(),
                ..art()
            }),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            LoftyMetadata.write_copy(Path::new(&source), &output, &edit),
            Err(MetadataError::InvalidEdit(_))
        ));
        assert!(!output.exists());
    }
    let unsupported = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/unsupported.ogg");
    assert!(matches!(
        LoftyMetadata.read(&unsupported),
        Err(MetadataError::UnsupportedFormat(_))
    ));
    assert!(matches!(
        LoftyMetadata.write_copy(&unsupported, &output, &MetadataEdit::default()),
        Err(MetadataError::UnsupportedFormat(_))
    ));
    assert!(!output.exists());
    let bad = temp.path().join("bad.mp3");
    fs::write(&bad, b"not audio").unwrap();
    assert!(LoftyMetadata.read(&bad).is_err());
}

#[test]
fn common_fields_round_trip_when_supported_by_format() {
    for ext in ["mp3", "flac", "m4a", "mp4"] {
        let dir = tempfile::tempdir().unwrap();
        for (field, value) in [
            ("title", "title"),
            ("album", "album"),
            ("genre", "genre"),
            ("date", "2025"),
            ("track", "2"),
            ("disc", "1"),
            ("composer", "composer"),
            ("comment", "comment"),
            ("lyrics", "words"),
            ("copyright", "copyright"),
        ] {
            let dest = dir.path().join(format!("{field}.{ext}"));
            LoftyMetadata
                .write_copy(
                    Path::new(&fixture(ext)),
                    &dest,
                    &MetadataEdit {
                        tags: vec![set(field, &[value])],
                        ..Default::default()
                    },
                )
                .unwrap_or_else(|e| panic!("{ext} {field}: {e}"));
            assert_eq!(
                LoftyMetadata.read(&dest).unwrap().tags[field],
                [value],
                "{ext} {field}"
            );
        }
    }
}

#[test]
fn track_and_disc_totals_round_trip_with_numbers() {
    for ext in ["mp3", "flac", "m4a", "mp4"] {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join(format!("result.{ext}"));
        let edit = MetadataEdit {
            tags: vec![
                set("track", &["2"]),
                set("track_total", &["9"]),
                set("disc", &["1"]),
                set("disc_total", &["3"]),
            ],
            ..Default::default()
        };
        LoftyMetadata
            .write_copy(Path::new(&fixture(ext)), &output, &edit)
            .unwrap_or_else(|e| panic!("{ext}: {e}"));
        let got = LoftyMetadata.read(&output).unwrap();
        for (field, value) in [
            ("track", "2"),
            ("track_total", "9"),
            ("disc", "1"),
            ("disc_total", "3"),
        ] {
            assert_eq!(got.tags[field], [value], "{ext} {field}");
        }
    }
}

#[test]
fn synchronizes_secondary_id3v1_fields() {
    use lofty::config::WriteOptions;
    use lofty::id3::v1::Id3v1Tag;
    use lofty::tag::{Accessor, TagExt};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("with-id3v1.mp3");
    let output = dir.path().join("output.mp3");
    fs::copy(fixture("mp3"), &input).unwrap();
    let mut tag = Id3v1Tag::default();
    tag.set_title("Old title".into());
    tag.set_artist("Old artist".into());
    tag.set_album("Old album".into());
    tag.set_comment("Old comment".into());
    tag.track_number = Some(2);
    tag.genre = Some(17);
    tag.year = Some(2020);
    tag.save_to_path(&input, WriteOptions::default()).unwrap();
    let before = fs::read(&input).unwrap();
    let fields = [
        ("title", "New title"),
        ("artist", "New artist"),
        ("album", "New album"),
        ("comment", "New comment"),
        ("track", "4"),
        ("genre", "Jazz"),
        ("date", "2024"),
    ];
    LoftyMetadata
        .write_copy(
            &input,
            &output,
            &MetadataEdit {
                tags: fields
                    .iter()
                    .map(|(field, value)| set(field, &[*value]))
                    .collect(),
                ..Default::default()
            },
        )
        .unwrap();
    let tags = LoftyMetadata.read(&output).unwrap().tags;
    for (field, value) in fields {
        assert_eq!(tags[field], [value], "{field}");
    }
    let removed = dir.path().join("removed.mp3");
    LoftyMetadata
        .write_copy(
            &output,
            &removed,
            &MetadataEdit {
                tags: ["title", "artist", "album", "comment", "track", "genre"]
                    .into_iter()
                    .map(|field| TagEdit::Remove {
                        field: field.into(),
                    })
                    .collect(),
                ..Default::default()
            },
        )
        .unwrap();
    let legacy = dir.path().join("legacy.mp3");
    let title = "Call Me Revenge (Call of Duty: Modern Warfare 3) (Remix)";
    let artist = "É".repeat(31);
    let album = format!("日{}", "A".repeat(30));
    let comment = "x".repeat(31);
    let edits = [
        set("title", &[title]),
        set("artist", &[&artist, "Second"]),
        set("album", &[&album]),
        set("comment", &[&comment]),
        set("track", &["256"]),
        set("genre", &["Custom genre"]),
        set("date", &["2024-06-01"]),
    ];
    LoftyMetadata
        .write_copy(
            &input,
            &legacy,
            &MetadataEdit {
                tags: edits.to_vec(),
                ..Default::default()
            },
        )
        .unwrap();
    let tags = LoftyMetadata.read(&legacy).unwrap().tags;
    for edit in edits {
        let TagEdit::Set { field, values } = edit else {
            unreachable!()
        };
        assert_eq!(tags[&field], values, "{field}");
    }
    let bytes = fs::read(&legacy).unwrap();
    let footer = &bytes[bytes.len() - 128..];
    assert_eq!(&footer[3..33], &title.as_bytes()[..30]);
    assert_eq!(&footer[33..63], &[0xc9; 30]);
    assert_eq!(footer[63], b'?');
    assert_eq!(&footer[64..93], &[b'A'; 29]);
    assert_eq!(&footer[93..97], b"2024");
    assert_eq!(&footer[97..125], &[b'x'; 28]);
    assert_eq!(&footer[125..], &[0, 0, 255]);
    assert_eq!(fs::read(input).unwrap(), before);
}

#[test]
fn impossible_round_trip_does_not_create_output() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("out.mp3");
    let input = fixture("mp3");
    let before = fs::read(&input).unwrap();
    let edit = MetadataEdit {
        tags: vec![set("track_total", &["9"])],
        ..Default::default()
    };
    assert!(matches!(
        LoftyMetadata.write_copy(Path::new(&input), &output, &edit),
        Err(MetadataError::RoundTrip(_))
    ));
    assert!(!output.exists());
    assert_eq!(fs::read(input).unwrap(), before);
}

#[test]
fn unknown_id3_user_frame_survives_an_unrelated_edit() {
    use lofty::TextEncoding;
    use lofty::config::WriteOptions;
    use lofty::file::TaggedFileExt;
    use lofty::id3::v2::{ExtendedTextFrame, Frame, Id3v2Tag};
    use lofty::tag::TagExt;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.mp3");
    let output = dir.path().join("output.mp3");
    fs::copy(fixture("mp3"), &input).unwrap();
    let file = lofty::read_from_path(&input).unwrap();
    let mut tag: Id3v2Tag = file.primary_tag().unwrap().clone().into();
    tag.insert(Frame::UserText(ExtendedTextFrame::new(
        TextEncoding::UTF8,
        "TAGWISE_PRIVATE",
        "untouched",
    )));
    tag.save_to_path(&input, WriteOptions::default()).unwrap();
    LoftyMetadata
        .write_copy(
            &input,
            &output,
            &MetadataEdit {
                tags: vec![set("title", &["new"])],
                ..Default::default()
            },
        )
        .unwrap();
    let file = lofty::read_from_path(&output).unwrap();
    let tag: Id3v2Tag = file.primary_tag().unwrap().clone().into();
    assert!(tag.into_iter().any(|frame| matches!(frame, Frame::UserText(value) if value.description == "TAGWISE_PRIVATE" && value.content == "untouched")));
}

#[test]
fn unknown_mp4_atom_survives_an_unrelated_edit() {
    use lofty::config::WriteOptions;
    use lofty::file::TaggedFileExt;
    use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst};
    use lofty::tag::TagExt;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.m4a");
    let output = dir.path().join("output.m4a");
    fs::copy(fixture("m4a"), &input).unwrap();
    let file = lofty::read_from_path(&input).unwrap();
    let mut tag: Ilst = file.primary_tag().unwrap().clone().into();
    let id = AtomIdent::Freeform {
        mean: "org.tagwise.test".into(),
        name: "private".into(),
    };
    tag.insert(Atom::new(id.clone(), AtomData::UTF8("untouched".into())));
    tag.save_to_path(&input, WriteOptions::default()).unwrap();
    LoftyMetadata
        .write_copy(
            &input,
            &output,
            &MetadataEdit {
                tags: vec![set("title", &["new"])],
                ..Default::default()
            },
        )
        .unwrap();
    let file = lofty::read_from_path(&output).unwrap();
    let tag: Ilst = file.primary_tag().unwrap().clone().into();
    assert!(
        tag.get(&id)
            .unwrap()
            .data()
            .any(|d| d == &AtomData::UTF8("untouched".into()))
    );
}

#[test]
fn repairs_blank_id3v1_year_when_setting_date() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("blank-year.mp3");
    let output = dir.path().join("output.mp3");
    let mut bytes = fs::read(fixture("mp3")).unwrap();
    let mut footer = [0; 128];
    footer[..3].copy_from_slice(b"TAG");
    footer[33..39].copy_from_slice(b"Artist");
    bytes.extend_from_slice(&footer);
    fs::write(&input, &bytes).unwrap();

    let artist_output = dir.path().join("artist.mp3");
    LoftyMetadata
        .write_copy(
            &input,
            &artist_output,
            &MetadataEdit {
                tags: vec![set("artist", &["ali, reza"])],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        LoftyMetadata.read(&artist_output).unwrap().tags["artist"],
        ["ali, reza"]
    );
    let artist_bytes = fs::read(artist_output).unwrap();
    let mut expected_footer = footer;
    expected_footer[33..63].fill(0);
    expected_footer[33..42].copy_from_slice(b"ali, reza");
    assert_eq!(&artist_bytes[artist_bytes.len() - 128..], &expected_footer);

    LoftyMetadata
        .write_copy(
            &input,
            &output,
            &MetadataEdit {
                tags: vec![set("year", &["2024"])],
                ..Default::default()
            },
        )
        .unwrap();

    assert_eq!(LoftyMetadata.read(&output).unwrap().tags["date"], ["2024"]);
    assert_eq!(fs::read(input).unwrap(), bytes);
    let output = fs::read(output).unwrap();
    footer[93..97].copy_from_slice(b"2024");
    assert_eq!(&output[output.len() - 128..], &footer);
}

#[test]
fn malformed_id3v1_year_is_read_but_not_silently_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("malformed.mp3");
    let output = dir.path().join("output.mp3");
    let mut bytes = fs::read(fixture("mp3")).unwrap();
    let mut tag = [0u8; 128];
    tag[..3].copy_from_slice(b"TAG");
    tag[3..8].copy_from_slice(b"Title");
    tag[93..97].copy_from_slice(b"bad!");
    bytes.extend_from_slice(&tag);
    fs::write(&input, &bytes).unwrap();
    let snapshot = LoftyMetadata.read(&input).unwrap();
    // The primary ID3v2 tag takes precedence; the malformed secondary tag
    // must not prevent indexing or change the source bytes.
    assert_eq!(
        snapshot,
        LoftyMetadata.read(Path::new(&fixture("mp3"))).unwrap()
    );
    assert_eq!(fs::read(&input).unwrap(), bytes);
    assert!(matches!(
        LoftyMetadata.write_copy(&input, &output, &MetadataEdit::default()),
        Err(MetadataError::Parse(_))
    ));
    assert!(!output.exists());
}

#[test]
fn id3_url_frame_survives_unrelated_metadata_edit() {
    use lofty::config::WriteOptions;
    use lofty::file::TaggedFileExt;
    use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, UrlLinkFrame};
    use lofty::tag::{ItemKey, ItemValue, TagExt};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.mp3");
    let output = dir.path().join("output.mp3");
    fs::copy(fixture("mp3"), &input).unwrap();
    let file = lofty::read_from_path(&input).unwrap();
    let mut tag: Id3v2Tag = file.primary_tag().unwrap().clone().into();
    tag.insert(Frame::Url(UrlLinkFrame::new(
        FrameId::new("WOAR").unwrap(),
        "https://example.com/artist",
    )));
    tag.save_to_path(&input, WriteOptions::default()).unwrap();
    LoftyMetadata
        .write_copy(
            &input,
            &output,
            &MetadataEdit {
                tags: vec![set("title", &["new"])],
                ..Default::default()
            },
        )
        .unwrap();
    let output = lofty::read_from_path(&output).unwrap();
    let url = output
        .primary_tag()
        .unwrap()
        .items()
        .find(|item| item.key() == ItemKey::TrackArtistUrl)
        .unwrap();
    assert_eq!(
        url.value(),
        &ItemValue::Locator("https://example.com/artist".into())
    );
}

#[test]
fn id3_leading_zero_track_and_disc_numbers_survive_unrelated_edit() {
    use lofty::config::WriteOptions;
    use lofty::file::TaggedFileExt;
    use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
    use lofty::tag::TagExt;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.mp3");
    let output = dir.path().join("output.mp3");
    fs::copy(fixture("mp3"), &input).unwrap();
    let file = lofty::read_from_path(&input).unwrap();
    let mut tag: Id3v2Tag = file.primary_tag().unwrap().clone().into();
    for (id, value) in [("TRCK", "01/012"), ("TPOS", "02/03")] {
        tag.insert(Frame::Text(TextInformationFrame::new(
            FrameId::new(id).unwrap(),
            lofty::TextEncoding::UTF8,
            value,
        )));
    }
    tag.save_to_path(&input, WriteOptions::default()).unwrap();
    let before = LoftyMetadata.read(&input).unwrap();
    LoftyMetadata
        .write_copy(
            &input,
            &output,
            &MetadataEdit {
                tags: vec![set("composer", &["TagWise E2E"])],
                ..Default::default()
            },
        )
        .unwrap();
    let after = LoftyMetadata.read(&output).unwrap();
    for name in ["track", "track_total", "disc", "disc_total"] {
        assert_eq!(after.tags.get(name), before.tags.get(name), "{name}");
    }
    assert_eq!(after.tags["composer"], ["TagWise E2E"]);
}

#[test]
fn expanded_fields_can_be_set_and_removed() {
    for ext in ["mp3", "flac", "m4a", "mp4"] {
        let common = [
            ("release_type", "album"),
            ("bpm", if ext == "flac" { "128.5" } else { "128" }),
            ("initial_key", "Am"),
            ("mood", "Calm"),
            ("grouping", "Group"),
            ("track_subtitle", "Subtitle"),
            ("disc_subtitle", "Disc"),
            ("conductor", "Conductor"),
            ("lyricist", "Lyricist"),
            ("producer", "Producer"),
            ("engineer", "Engineer"),
            ("remixer", "Remixer"),
            ("label", "Label"),
            ("release_date", "2025-03-01"),
            ("original_release_date", "2024-02-01"),
            ("release_country", "US"),
            ("isrc", "USABC2400001"),
            ("barcode", "123456789012"),
            ("catalog_number", "ABC123"),
            ("language", "eng"),
            ("compilation", "1"),
        ];
        let specific: &[(&str, &str)] = match ext {
            "mp3" => &[
                ("artist_url", "https://example.com/artist"),
                ("publisher_url", "https://example.com/publisher"),
                ("original_filename", "original.mp3"),
                ("tagging_time", "2025-03-01"),
                ("radio_station_name", "Station"),
                ("radio_station_owner", "Owner"),
                ("rating", "user@example.com|3|42"),
                (
                    "synchronized_lyrics",
                    r#"{"language":"eng","description":"","unit":"milliseconds","lines":[[100,"First"],[250,"Second"]]}"#,
                ),
            ],
            "flac" => &[
                ("performer", "Performer"),
                ("arranger", "Arranger"),
                ("publisher", "Publisher"),
                ("description", "Description"),
                ("license", "License"),
                ("r128_track_gain", "-128"),
                ("r128_album_gain", "-256"),
            ],
            _ => &[
                ("podcast", "1"),
                ("podcast_description", "Description"),
                ("podcast_category", "Music"),
                ("podcast_url", "https://example.com/feed"),
                ("podcast_episode_id", "episode-1"),
                ("podcast_keywords", "Music"),
                ("parental_advisory", "1"),
            ],
        };
        let dir = tempfile::tempdir().unwrap();
        let mut failures = Vec::new();
        for &(field, value) in common.iter().chain(specific) {
            let dest = dir.path().join(format!("{field}.{ext}"));
            let removed = dir.path().join(format!("{field}-removed.{ext}"));
            let result = LoftyMetadata.write_copy(
                Path::new(&fixture(ext)),
                &dest,
                &MetadataEdit {
                    tags: vec![set(field, &[value])],
                    ..Default::default()
                },
            );
            if let Err(error) = result {
                failures.push(format!("{field}: {error}"));
                continue;
            }
            assert_eq!(
                LoftyMetadata.read(&dest).unwrap().tags[field],
                [value],
                "{ext} {field}"
            );
            LoftyMetadata
                .write_copy(
                    &dest,
                    &removed,
                    &MetadataEdit {
                        tags: vec![TagEdit::Remove {
                            field: field.into(),
                        }],
                        ..Default::default()
                    },
                )
                .unwrap_or_else(|error| panic!("{ext} removing {field}: {error}"));
            assert!(
                !LoftyMetadata
                    .read(&removed)
                    .unwrap()
                    .tags
                    .contains_key(field)
            );
        }
        assert!(failures.is_empty(), "{ext}: {failures:#?}");
    }
}

#[test]
fn synchronized_lyrics_are_independent_of_plain_lyrics_and_reject_invalid_timings() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.mp3");
    let second = dir.path().join("second.mp3");
    let invalid = dir.path().join("invalid.mp3");
    let english =
        r#"{"language":"eng","description":"","unit":"milliseconds","lines":[[100,"First"]]}"#;
    let french =
        r#"{"language":"fra","description":"","unit":"mpeg_frames","lines":[[50,"Premier"]]}"#;
    let backwards = r#"{"language":"eng","description":"","unit":"milliseconds","lines":[[100,"First"],[50,"Second"]]}"#;

    LoftyMetadata
        .write_copy(
            Path::new(&fixture("mp3")),
            &first,
            &MetadataEdit {
                tags: vec![
                    set("synchronized_lyrics", &[english, french]),
                    set("lyrics", &["Plain lyrics"]),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    LoftyMetadata
        .write_copy(
            &first,
            &second,
            &MetadataEdit {
                tags: vec![set("lyrics", &["Revised plain lyrics"])],
                ..Default::default()
            },
        )
        .unwrap();
    let tags = LoftyMetadata.read(&second).unwrap().tags;
    assert_eq!(tags["synchronized_lyrics"], [english, french]);
    assert_eq!(tags["lyrics"], ["Revised plain lyrics"]);

    let result = LoftyMetadata.write_copy(
        &second,
        &invalid,
        &MetadataEdit {
            tags: vec![set("synchronized_lyrics", &[backwards])],
            ..Default::default()
        },
    );
    assert!(matches!(result, Err(MetadataError::InvalidEdit(_))));
    assert!(!invalid.exists());
}

#[test]
fn title_edit_repairs_blank_id3v2_lyrics_language() {
    use lofty::id3::v2::{Frame, Id3v2Tag, UnsynchronizedTextFrame};
    use lofty::tag::TagExt;

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("blank-lyrics.mp3");
    let output = dir.path().join("output.mp3");
    fs::copy(fixture("mp3"), &input).unwrap();
    let mut tag = Id3v2Tag::default();
    for (lang, description, text) in [
        (*b"eng", "Blank language fixture", "Preserve these lyrics"),
        (*b"fra", "French", "Preserve the valid language"),
    ] {
        tag.insert(Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
            lofty::TextEncoding::UTF8,
            lang,
            description,
            text,
        )));
    }
    tag.save_to_path(&input, Default::default()).unwrap();
    let mut bytes = fs::read(&input).unwrap();
    let marker = b"engBlank language fixture";
    let offset = bytes
        .windows(marker.len())
        .position(|window| window == marker)
        .unwrap();
    bytes[offset..offset + 3].copy_from_slice(b"   ");
    fs::write(&input, bytes).unwrap();

    LoftyMetadata
        .write_copy(
            &input,
            &output,
            &MetadataEdit {
                tags: vec![set("title", &["Interstellar (Full Mix) (Remix)"])],
                ..Default::default()
            },
        )
        .unwrap();

    use lofty::file::TaggedFileExt;
    let written = lofty::read_from_path(&output).unwrap();
    let id3: Id3v2Tag = written.primary_tag().unwrap().clone().into();
    let lyrics: Vec<_> = id3
        .unsync_text()
        .map(|frame| {
            (
                frame.language,
                frame.description.as_ref(),
                frame.content.as_ref(),
            )
        })
        .collect();
    assert!(lyrics.contains(&(*b"und", "Blank language fixture", "Preserve these lyrics")));
    assert!(lyrics.contains(&(*b"fra", "French", "Preserve the valid language")));
    assert_eq!(lyrics.len(), 2);
    assert_eq!(
        LoftyMetadata.read(&output).unwrap().tags["title"],
        ["Interstellar (Full Mix) (Remix)"]
    );
}
