#![cfg(target_os = "linux")]

use std::{fs, process::Command};

use tagwise_core::{BatchStatus, ReviewStatus};
use tagwise_metadata::{LoftyMetadata, MetadataEdit, MetadataStore, TagEdit};
use tagwise_producer_manager::ProducerManager;

#[test]
fn builtins_project_in_order_and_prepared_split_changes_audio_only_after_review() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let root = data.join("music");
    fs::create_dir(&root).unwrap();
    let fixture = data.join("source.mp3");
    fs::write(
        &fixture,
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();
    let song = root.join("original.MP3");
    LoftyMetadata
        .write_copy(
            &fixture,
            &song,
            &MetadataEdit {
                tags: [
                    ("artist", "B; A, B"),
                    ("album_artist", ",;"),
                    ("title", "Song"),
                ]
                .into_iter()
                .map(|(field, value)| TagEdit::Set {
                    field: field.into(),
                    values: vec![value.into()],
                })
                .collect(),
                ..MetadataEdit::default()
            },
        )
        .unwrap();
    let original = fs::read(&song).unwrap();

    let mut conn = tagwise_database::open(data.join("tagwise.sqlite3")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("music", "Music", &root, "now")
        .unwrap();
    tagwise_database::synchronize(&mut conn, "music", &LoftyMetadata, |_| {}).unwrap();

    let command = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tagwise"))
            .args(args)
            .env("TAGWISE_DATA_DIR", data)
            .env("TAGWISE_PLUGIN_DIR", data.join("plugins"))
            .env_remove("TAGWISE_BUILTIN_PLUGIN_DIRS")
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = command(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };

    let preview = |ids: &[&str]| {
        let mut args = vec!["preview-producers", "music"];
        args.extend(ids);
        let output: serde_json::Value = serde_json::from_slice(&run(&args)).unwrap();
        output["files"][0].clone()
    };
    let projected = preview(&[
        "split-artist-tags",
        "combine-artist-tags",
        "remix-tag",
        "renamer",
        "remove-remix-tag",
    ]);
    assert_eq!(projected["path"], "Song (Remix).MP3");
    assert_eq!(projected["tags"]["title"], serde_json::json!(["Song"]));
    assert_eq!(projected["tags"]["artist"], serde_json::json!(["A, B"]));
    assert!(projected["tags"].get("album_artist").is_none());
    let reversed = preview(&[
        "renamer",
        "remix-tag",
        "combine-artist-tags",
        "split-artist-tags",
    ]);
    assert_eq!(reversed["path"], "Song.MP3");
    assert_eq!(reversed["tags"]["artist"], serde_json::json!(["A", "B"]));

    conn.execute(
        "INSERT INTO producer_arguments (producer_id, name, value_json) VALUES ('combine-artist-tags', 'separator', ?1)",
        [r#"{"type":"boolean","value":true}"#],
    ).unwrap();
    let invalid = command(&["preview-producers", "music", "combine-artist-tags"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("separator"));

    run(&["run-producer", "split-artist-tags", "music", "split"]);
    let mut batch = tagwise_database::operation_store::load(&conn, "split")
        .unwrap()
        .unwrap();
    assert_eq!(batch.operations.len(), 1);
    assert_eq!(batch.operations[0].review, ReviewStatus::Pending);
    assert_eq!(fs::read(&song).unwrap(), original);
    assert!(!root.join("Song (Remix).MP3").exists());

    batch.id = "accepted-split".into();
    batch.operations[0].id = "accepted-split:0".into();
    batch.operations[0].review = ReviewStatus::Accepted;
    tagwise_operations::execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.status, BatchStatus::Applied);
    let tags = tagwise_metadata::read_common_tags(&song).unwrap();
    assert_eq!(tags["artist"], ["A", "B"]);
    assert!(!tags.contains_key("album_artist"));
    let second = root.join("second.MP3");
    fs::copy(&song, &second).unwrap();
    // Distinct projected filenames let the two files share the same producer run.
    let edited = data.join("second.MP3");
    LoftyMetadata
        .write_copy(
            &second,
            &edited,
            &MetadataEdit {
                tags: vec![TagEdit::Set {
                    field: "title".into(),
                    values: vec!["Second".into()],
                }],
                ..MetadataEdit::default()
            },
        )
        .unwrap();
    fs::rename(edited, &second).unwrap();
    tagwise_database::synchronize(&mut conn, "music", &LoftyMetadata, |_| {}).unwrap();
    let manager = ProducerManager {
        installed: data.join("plugins"),
        built_in: vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins")],
        builds: data.join("plugin-builds"),
        cargo: "cargo".into(),
    };
    let registry = manager.refresh(&conn);
    let mut batch = registry
        .run_ordered(
            &mut conn,
            &[
                "remix-tag",
                "renamer",
                "remove-remix-tag",
                "set-album-artist",
            ]
            .map(str::to_owned),
            "music",
            "ordered",
        )
        .unwrap()
        .batch;
    assert_eq!(batch.operations.len(), 8);
    assert!(root.join("original.MP3").exists());
    for operation in &mut batch.operations {
        operation.review = ReviewStatus::Accepted;
    }
    tagwise_database::operation_store::prepare(&mut conn, &batch, "now").unwrap();
    tagwise_operations::execute_prepared_batch_tuned(&mut conn, &mut batch, "now", 16, 2, |_| {})
        .unwrap();
    assert_eq!(
        batch.status,
        BatchStatus::Applied,
        "{:#?}",
        batch.operations
    );
    let renamed = root.join("Song (Remix).MP3");
    let tags = tagwise_metadata::read_common_tags(&renamed).unwrap();
    assert_eq!(tags["title"], ["Song"]);
    assert_eq!(tags["album_artist"], ["A"]);
    assert!(root.join("Second (Remix).MP3").exists());
    let undo =
        tagwise_operations::rollback_batch(&mut conn, "ordered", None, "undo-ordered", "now")
            .unwrap();
    assert_eq!(undo.status, BatchStatus::Applied, "{:#?}", undo.operations);
    assert!(song.exists());
    assert!(second.exists());
    assert!(
        !tagwise_metadata::read_common_tags(&song)
            .unwrap()
            .contains_key("album_artist")
    );
}

#[test]
fn organizer_creates_only_approved_destinations_and_reports_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(root.join("Inbox/Album")).unwrap();
    fs::write(root.join("Inbox/cover.jpg"), b"cover").unwrap();
    let fixture = dir.path().join("source.mp3");
    fs::write(
        &fixture,
        include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
    )
    .unwrap();
    for (file, release_type) in [
        ("Inbox/Album/album.mp3", "album"),
        ("single.mp3", "single"),
        ("blocked.mp3", "single"),
    ] {
        LoftyMetadata
            .write_copy(
                &fixture,
                &root.join(file),
                &MetadataEdit {
                    tags: [
                        ("artist", "Track Artist"),
                        ("album_artist", "Album Artist"),
                        ("album", "Collection"),
                        ("release_type", release_type),
                    ]
                    .into_iter()
                    .map(|(field, value)| TagEdit::Set {
                        field: field.into(),
                        values: vec![value.into()],
                    })
                    .collect(),
                    ..MetadataEdit::default()
                },
            )
            .unwrap();
    }
    fs::create_dir(root.join("Track Artist")).unwrap();
    let mut conn = tagwise_database::open(dir.path().join("tagwise.sqlite3")).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("music", "Music", &root, "now")
        .unwrap();
    tagwise_database::synchronize(&mut conn, "music", &LoftyMetadata, |_| {}).unwrap();
    fs::write(root.join("Track Artist/blocked.mp3"), b"occupied").unwrap();
    let registry = ProducerManager {
        installed: dir.path().join("plugins"),
        built_in: vec![],
        builds: dir.path().join("plugin-builds"),
        cargo: "cargo".into(),
    }
    .refresh_with_bundled(&conn);
    conn.execute(
        "INSERT INTO producer_arguments (producer_id, name, value_json) VALUES ('organize-by-artist', 'skip_single_track_albums', ?1), ('organize-by-artist', 'remove_empty_source_folders', ?2)",
        [r#"{"type":"boolean","value":false}"#, r#"{"type":"boolean","value":true}"#],
    ).unwrap();
    let mut run = registry
        .run(&mut conn, "organize-by-artist", "music", "organizer")
        .unwrap();
    assert_eq!(run.batch.operations.len(), 2);
    assert!(
        run.diagnostics
            .iter()
            .any(|entry| entry.message.contains("blocked.mp3"))
    );
    assert!(!root.join("Album Artist").exists());
    for operation in &mut run.batch.operations {
        let tagwise_core::OperationKind::MoveFile { destination, .. } = &operation.kind else {
            panic!("expected a file move");
        };
        if operation.target == "Inbox/Album/album.mp3" {
            assert_eq!(destination, "Album Artist/Collection/album.mp3");
            operation.review = ReviewStatus::Accepted;
        } else {
            assert_eq!(destination, "Track Artist/single.mp3");
        }
    }
    tagwise_operations::execute_batch(&mut conn, &mut run.batch, "now").unwrap();
    assert!(root.join("Album Artist/Collection/album.mp3").is_file());
    assert!(root.join("single.mp3").is_file());
    assert!(!root.join("Inbox/Album").exists());
    assert!(root.join("Inbox/cover.jpg").is_file());
    assert!(!root.join("Track Artist/single.mp3").exists());
    assert_eq!(
        fs::read(root.join("Track Artist/blocked.mp3")).unwrap(),
        b"occupied"
    );
    let undo =
        tagwise_operations::rollback_batch(&mut conn, "organizer", None, "undo-organizer", "later")
            .unwrap();
    assert_eq!(undo.status, BatchStatus::Applied);
    assert!(root.join("Inbox/Album/album.mp3").is_file());
    assert!(!root.join("Album Artist").exists());
}
