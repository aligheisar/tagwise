#![cfg(target_os = "linux")]
use std::fs;
use tagwise_core::{
    BatchStatus, ExecutionStatus, Operation, OperationBatch, OperationKind, ReviewStatus,
};
use tagwise_operations::{capture_state, execute_batch};

fn proposal(root: &std::path::Path, id: &str, target: &str, kind: OperationKind) -> Operation {
    Operation {
        id: id.into(),
        library_id: "lib".into(),
        target: target.into(),
        file_id: None,
        producer_id: "producer".into(),
        kind,
        expected: capture_state(&root.join(target), true).unwrap(),
        review: ReviewStatus::Accepted,
        execution: ExecutionStatus::Pending,
        previous_tags: None,
        backup_reference: None,
        conflict: None,
    }
}

#[test]
fn applies_title_to_both_id3_tags_before_dependent_rename() {
    use tagwise_metadata::{LoftyMetadata, MetadataStore};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    let source = root.join("song.mp3");
    let tagged = tmp.path().join("tagged.mp3");
    LoftyMetadata
        .write_copy(
            std::path::Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../tagwise-metadata/tests/fixtures/silence.mp3"
            )),
            &tagged,
            &tagwise_metadata::MetadataEdit {
                tags: vec![tagwise_metadata::TagEdit::Set {
                    field: "title".into(),
                    values: vec!["An original title too long for the ID3v1 footer".into()],
                }],
                ..Default::default()
            },
        )
        .unwrap();
    let mut audio = fs::read(tagged).unwrap();
    let mut footer = [0; 128];
    footer[..3].copy_from_slice(b"TAG");
    footer[3..6].copy_from_slice(b"Old");
    footer[33..39].copy_from_slice(b"Artist");
    footer[93..97].copy_from_slice(b"2020");
    audio.extend_from_slice(&footer);
    fs::write(&source, &audio).unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![
            proposal(
                &root,
                "title",
                "song.mp3",
                OperationKind::UpdateTags {
                    tags: [("title".into(), vec!["Eye for an Eye (Remix)".into()])].into(),
                },
            ),
            proposal(
                &root,
                "rename",
                "song.mp3",
                OperationKind::RenameFile {
                    destination: "song (Remix).mp3".into(),
                },
            ),
        ],
    };
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    tagwise_database::synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let file = tagwise_database::indexed_files(&conn, "lib")
        .unwrap()
        .remove(0);
    for operation in &mut batch.operations {
        operation.file_id = Some(file.id.clone());
    }
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(
        batch.status,
        BatchStatus::Applied,
        "{:?}",
        tagwise_database::operation_store::history(&conn, "batch").unwrap()
    );
    assert!(!source.exists());
    let output = root.join("song (Remix).mp3");
    assert_eq!(
        LoftyMetadata.read(&output).unwrap().tags["title"],
        ["Eye for an Eye (Remix)"]
    );
    let output_bytes = fs::read(output).unwrap();
    let output_footer = &output_bytes[output_bytes.len() - 128..];
    assert_eq!(&output_footer[3..25], b"Eye for an Eye (Remix)");
    assert_eq!(&output_footer[33..], &audio[audio.len() - 95..]);
    let undo =
        tagwise_operations::rollback_batch(&mut conn, "batch", None, "undo", "later").unwrap();
    assert_eq!(undo.status, BatchStatus::Applied);
    let restored = fs::read(&source).unwrap();
    assert_eq!(&restored[restored.len() - 128..], &footer);
    assert_eq!(
        LoftyMetadata.read(&source).unwrap().tags["title"],
        ["An original title too long for the ID3v1 footer"]
    );
}

#[test]
fn conflict_does_not_stop_independent_move_and_results_survive_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        root.join("a.mp3"),
    )
    .unwrap();
    fs::copy(root.join("a.mp3"), root.join("b.mp3")).unwrap();
    let first = proposal(
        &root,
        "first",
        "a.mp3",
        OperationKind::MoveFile {
            destination: "new-a.mp3".into(),
            remove_empty_source_folders: false,
        },
    );
    let second = proposal(
        &root,
        "second",
        "b.mp3",
        OperationKind::RenameFile {
            destination: "new-b.mp3".into(),
        },
    );
    fs::write(root.join("a.mp3"), b"externally modified").unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![first, second],
    };
    let db = tmp.path().join("db.sqlite");
    let mut conn = tagwise_database::open(&db).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.status, BatchStatus::PartiallyApplied);
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Conflict);
    assert_eq!(batch.operations[1].execution, ExecutionStatus::Applied);
    assert_eq!(
        fs::read(root.join("a.mp3")).unwrap(),
        b"externally modified"
    );
    assert!(!root.join("b.mp3").exists());
    assert!(root.join("new-b.mp3").is_file());
    drop(conn);
    let mut conn = tagwise_database::open(&db).unwrap();
    let history = tagwise_database::operation_store::history(&conn, "batch").unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].operation_id, "first");
    assert_eq!(history[0].event, "conflict");
    assert_eq!(history[1].operation_id, "second");
    assert_eq!(history[1].event, "applied");
    assert!(
        tagwise_database::operation_store::history(&conn, "other")
            .unwrap()
            .is_empty()
    );
    let count: i64 = conn
        .query_row("SELECT count(*) FROM operation_history", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 2);
    let state: String = conn
        .query_row(
            "SELECT state FROM operation_batches WHERE id='batch'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "partially_applied");
    let undo =
        tagwise_operations::rollback_batch(&mut conn, "batch", None, "undo", "later").unwrap();
    assert_eq!(undo.status, BatchStatus::Applied);
    assert!(root.join("b.mp3").is_file());
    assert!(!root.join("new-b.mp3").exists());
    let historical = tagwise_database::operation_store::load(&conn, "batch")
        .unwrap()
        .unwrap();
    assert_eq!(historical.status, BatchStatus::Reverted);
    assert_eq!(
        historical.operations[1].execution,
        ExecutionStatus::Reverted
    );
    let history = tagwise_database::operation_store::history(&conn, "batch").unwrap();
    assert_eq!(history.last().unwrap().event, "reverted");
}

#[test]
fn tag_undo_keeps_no_audio_backup_and_artwork_edits_are_rejected() {
    use std::collections::BTreeMap;
    use tagwise_core::Artwork;
    use tagwise_metadata::{LoftyMetadata, MetadataStore};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        root.join("song.mp3"),
    )
    .unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    fs::copy(root.join("song.mp3"), root.join("artwork.mp3")).unwrap();
    let artwork = Artwork {
        mime_type: "image/png".into(),
        description: None,
        data: include_bytes!("../../tagwise-metadata/tests/fixtures/cover.png").to_vec(),
    };
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![
            proposal(
                &root,
                "edit",
                "song.mp3",
                OperationKind::UpdateTags {
                    tags: BTreeMap::from([
                        ("title".into(), vec!["Example".into()]),
                        ("bpm".into(), vec!["128".into()]),
                        (
                            "artist_url".into(),
                            vec!["https://example.com/artist".into()],
                        ),
                    ]),
                },
            ),
            proposal(
                &root,
                "artwork",
                "artwork.mp3",
                OperationKind::UpdateArtwork { artwork },
            ),
        ],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Applied);
    assert_eq!(batch.operations[1].execution, ExecutionStatus::Failed);
    assert!(batch.operations[0].backup_reference.is_none());
    let tags = LoftyMetadata.read(&root.join("song.mp3")).unwrap().tags;
    assert_eq!(tags["title"], ["Example"]);
    assert_eq!(tags["bpm"], ["128"]);
    assert_eq!(tags["artist_url"], ["https://example.com/artist"]);
    let undo =
        tagwise_operations::rollback_batch(&mut conn, "batch", None, "undo", "later").unwrap();
    assert_eq!(undo.status, BatchStatus::Applied);
    let tags = LoftyMetadata.read(&root.join("song.mp3")).unwrap().tags;
    for field in ["title", "bpm", "artist_url"] {
        assert!(!tags.contains_key(field));
    }
    assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
}

#[test]
fn indexed_file_identity_survives_move_and_metadata_refresh() {
    use std::collections::BTreeMap;
    use tagwise_database::{LibraryService, indexed_files, synchronize};
    use tagwise_metadata::LoftyMetadata;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        root.join("song.mp3"),
    )
    .unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let original = indexed_files(&conn, "lib").unwrap().remove(0);
    let mut op = proposal(
        &root,
        "move",
        "song.mp3",
        OperationKind::MoveFile {
            destination: "renamed.mp3".into(),
            remove_empty_source_folders: false,
        },
    );
    op.file_id = Some(original.id.clone());
    let mut batch = OperationBatch {
        id: "move-batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    let moved = indexed_files(&conn, "lib").unwrap().remove(0);
    assert_eq!(moved.id, original.id);
    assert_eq!(moved.path, "renamed.mp3");
    let mut op = proposal(
        &root,
        "edit",
        "renamed.mp3",
        OperationKind::UpdateTags {
            tags: BTreeMap::from([("title".into(), vec!["Changed".into()])]),
        },
    );
    op.file_id = Some(original.id.clone());
    let mut batch = OperationBatch {
        id: "edit-batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert!(indexed_files(&conn, "lib").unwrap().is_empty());
    synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let refreshed = indexed_files(&conn, "lib").unwrap().remove(0);
    assert_eq!(refreshed.id, original.id);
    assert_eq!(refreshed.metadata.tags["title"], ["Changed"]);
}

#[test]
fn conflict_skips_dependent_operation_but_continues_an_independent_one() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.mp3"), b"initial").unwrap();
    fs::write(root.join("b.mp3"), b"other").unwrap();
    let conflict = proposal(
        &root,
        "conflict",
        "a.mp3",
        OperationKind::RenameFile {
            destination: "c.mp3".into(),
        },
    );
    let dependent = proposal(
        &root,
        "dependent",
        "a.mp3",
        OperationKind::RenameFile {
            destination: "d.mp3".into(),
        },
    );
    let independent = proposal(
        &root,
        "independent",
        "b.mp3",
        OperationKind::RenameFile {
            destination: "e.mp3".into(),
        },
    );
    fs::write(root.join("c.mp3"), b"existing").unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![conflict, dependent, independent],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(
        batch
            .operations
            .iter()
            .map(|op| &op.execution)
            .collect::<Vec<_>>(),
        vec![
            &ExecutionStatus::Conflict,
            &ExecutionStatus::Failed,
            &ExecutionStatus::Applied
        ]
    );
    assert_eq!(fs::read(root.join("a.mp3")).unwrap(), b"initial");
    assert_eq!(fs::read(root.join("c.mp3")).unwrap(), b"existing");
    assert!(!root.join("d.mp3").exists());
    assert_eq!(fs::read(root.join("e.mp3")).unwrap(), b"other");
}

#[test]
fn directory_rename_and_move_preserve_nested_indexed_file_identity() {
    use tagwise_database::{LibraryService, indexed_files, synchronize};
    use tagwise_metadata::LoftyMetadata;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir_all(root.join("album/sub")).unwrap();
    fs::create_dir(root.join("destination")).unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        root.join("album/sub/song.mp3"),
    )
    .unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let id = indexed_files(&conn, "lib").unwrap()[0].id.clone();
    for (number, source, kind, expected) in [
        (
            1,
            "album",
            OperationKind::RenameDirectory {
                destination: "renamed".into(),
            },
            "renamed/sub/song.mp3",
        ),
        (
            2,
            "renamed",
            OperationKind::MoveDirectory {
                destination: "destination/renamed".into(),
            },
            "destination/renamed/sub/song.mp3",
        ),
    ] {
        let op = Operation {
            id: format!("op{number}"),
            library_id: "lib".into(),
            target: source.into(),
            file_id: None,
            producer_id: "producer".into(),
            kind,
            expected: capture_state(&root.join(source), true).unwrap(),
            review: ReviewStatus::Accepted,
            execution: ExecutionStatus::Pending,
            previous_tags: None,
            backup_reference: None,
            conflict: None,
        };
        let mut batch = OperationBatch {
            id: format!("batch{number}"),
            library_id: "lib".into(),
            status: BatchStatus::Prepared,
            operations: vec![op],
        };
        execute_batch(&mut conn, &mut batch, "now").unwrap();
        assert_eq!(
            batch.operations[0].execution,
            ExecutionStatus::Applied,
            "{batch:?}"
        );
        let indexed = indexed_files(&conn, "lib").unwrap();
        assert_eq!(indexed[0].id, id);
        assert_eq!(indexed[0].path, expected);
        assert!(root.join(expected).exists());
    }
}

#[test]
fn invalid_metadata_edit_is_recorded_and_other_file_moves() {
    use std::collections::BTreeMap;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        root.join("song.mp3"),
    )
    .unwrap();
    let original = fs::read(root.join("song.mp3")).unwrap();
    fs::write(root.join("other.mp3"), b"content").unwrap();
    let invalid = proposal(
        &root,
        "invalid",
        "song.mp3",
        OperationKind::UpdateTags {
            tags: BTreeMap::from([("not-a-tag".into(), vec!["value".into()])]),
        },
    );
    let valid = proposal(
        &root,
        "valid",
        "other.mp3",
        OperationKind::MoveFile {
            destination: "moved.mp3".into(),
            remove_empty_source_folders: false,
        },
    );
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![invalid, valid],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Failed);
    assert_eq!(batch.operations[1].execution, ExecutionStatus::Applied);
    assert_eq!(fs::read(root.join("song.mp3")).unwrap(), original);
    let detail: String = conn
        .query_row(
            "SELECT details_json FROM operation_history WHERE operation_id='invalid'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(detail.contains("not-a-tag"));
}

#[test]
fn only_accepted_proposals_are_executed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    for name in ["accepted", "rejected", "pending"] {
        fs::write(root.join(name), name.as_bytes()).unwrap();
    }
    let accepted = proposal(
        &root,
        "accepted",
        "accepted",
        OperationKind::RenameFile {
            destination: "done".into(),
        },
    );
    let mut rejected = proposal(
        &root,
        "rejected",
        "rejected",
        OperationKind::RenameFile {
            destination: "not-done".into(),
        },
    );
    rejected.review = ReviewStatus::Rejected;
    let mut pending = proposal(
        &root,
        "pending",
        "pending",
        OperationKind::RenameFile {
            destination: "also-not-done".into(),
        },
    );
    pending.review = ReviewStatus::Pending;
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![accepted, rejected, pending],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.status, BatchStatus::Applied);
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Applied);
    assert_eq!(batch.operations[1].execution, ExecutionStatus::Pending);
    assert_eq!(batch.operations[2].execution, ExecutionStatus::Pending);
    assert!(root.join("done").exists());
    assert!(root.join("rejected").exists());
    assert!(root.join("pending").exists());
    let rows: Vec<(String, String)> = conn
        .prepare("SELECT review_status,execution_status FROM operations ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        rows,
        vec![
            ("accepted".into(), "applied".into()),
            ("pending".into(), "pending".into()),
            ("rejected".into(), "pending".into())
        ]
    );
}

#[test]
fn recording_failure_leaves_applying_marker_and_stops_before_next_operation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("first"), b"one").unwrap();
    fs::write(root.join("second"), b"two").unwrap();
    let first = proposal(
        &root,
        "first",
        "first",
        OperationKind::RenameFile {
            destination: "first-moved".into(),
        },
    );
    let second = proposal(
        &root,
        "second",
        "second",
        OperationKind::RenameFile {
            destination: "second-moved".into(),
        },
    );
    let db = tmp.path().join("db.sqlite");
    let mut conn = tagwise_database::open(&db).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    conn.execute_batch("CREATE TRIGGER fail_history BEFORE INSERT ON operation_history BEGIN SELECT RAISE(FAIL, 'test failure'); END;").unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![first, second],
    };
    assert!(matches!(
        execute_batch(&mut conn, &mut batch, "now"),
        Err(tagwise_operations::ExecuteError::Uncertain(_))
    ));
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Applying);
    assert!(root.join("first-moved").exists());
    assert!(root.join("second").exists());
    assert!(!root.join("second-moved").exists());
    drop(conn);
    let conn = tagwise_database::open(&db).unwrap();
    let (state, json): (String, String) = conn
        .query_row(
            "SELECT execution_status,operation_json FROM operations WHERE id='first'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "applying");
    assert_eq!(
        serde_json::from_str::<Operation>(&json).unwrap().execution,
        ExecutionStatus::Applying
    );
    let state: String = conn
        .query_row(
            "SELECT execution_status FROM operations WHERE id='second'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "pending");
}

#[test]
fn metadata_journal_retains_original_when_result_recording_fails() {
    use std::collections::BTreeMap;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        root.join("song.mp3"),
    )
    .unwrap();
    use tagwise_metadata::{LoftyMetadata, MetadataStore};
    let original_tags = LoftyMetadata.read(&root.join("song.mp3")).unwrap();
    let original = fs::read(root.join("song.mp3")).unwrap();
    let op = proposal(
        &root,
        "edit",
        "song.mp3",
        OperationKind::UpdateTags {
            tags: BTreeMap::from([("title".into(), vec!["Changed".into()])]),
        },
    );
    let db = tmp.path().join("db.sqlite");
    let mut conn = tagwise_database::open(&db).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    conn.execute_batch("CREATE TRIGGER fail_history BEFORE INSERT ON operation_history BEGIN SELECT RAISE(FAIL, 'test failure'); END;").unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    assert!(execute_batch(&mut conn, &mut batch, "now").is_err());
    drop(conn);
    let mut conn = tagwise_database::open(&db).unwrap();
    let json: String = conn
        .query_row(
            "SELECT operation_json FROM operations WHERE id='edit'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let staged: Operation = serde_json::from_str(&json).unwrap();
    assert_eq!(staged.execution, ExecutionStatus::Applying);
    assert_eq!(
        fs::read(staged.backup_reference.unwrap()).unwrap(),
        original
    );
    assert_ne!(fs::read(root.join("song.mp3")).unwrap(), original);
    conn.execute_batch("DROP TRIGGER fail_history").unwrap();
    let recovered = tagwise_operations::reconcile_batch(&mut conn, "batch", "later").unwrap();
    assert_eq!(recovered.status, BatchStatus::Applied);
    assert_eq!(recovered.operations[0].execution, ExecutionStatus::Applied);
    assert_eq!(
        tagwise_operations::reconcile_batch(&mut conn, "batch", "later").unwrap(),
        recovered,
    );
    conn.execute_batch(
        "CREATE TRIGGER fail_undo_history BEFORE INSERT ON operation_history
        BEGIN SELECT RAISE(FAIL, 'interrupted undo'); END;",
    )
    .unwrap();
    assert!(
        tagwise_operations::rollback_batch(&mut conn, "batch", Some("edit"), "undo", "later",)
            .is_err()
    );
    assert_eq!(
        LoftyMetadata.read(&root.join("song.mp3")).unwrap(),
        original_tags
    );
    drop(conn);

    let mut conn = tagwise_database::open(&db).unwrap();
    conn.execute_batch("DROP TRIGGER fail_undo_history")
        .unwrap();
    let undo = tagwise_operations::reconcile_batch(&mut conn, "undo", "restart").unwrap();
    assert_eq!(undo.status, BatchStatus::Applied);
    let history = tagwise_database::operation_store::history(&conn, "batch").unwrap();
    assert_eq!(history.last().unwrap().event, "reverted");
    assert_eq!(
        LoftyMetadata.read(&root.join("song.mp3")).unwrap(),
        original_tags
    );
}

#[test]
fn staging_journal_failure_does_not_exchange_original() {
    use std::collections::BTreeMap;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        root.join("song.mp3"),
    )
    .unwrap();
    let original = fs::read(root.join("song.mp3")).unwrap();
    let op = proposal(
        &root,
        "edit",
        "song.mp3",
        OperationKind::UpdateTags {
            tags: BTreeMap::from([("title".into(), vec!["Changed".into()])]),
        },
    );
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    conn.execute_batch("CREATE TRIGGER fail_stage BEFORE UPDATE OF operation_json ON operations WHEN json_extract(NEW.operation_json, '$.backup_reference') IS NOT NULL BEGIN SELECT RAISE(FAIL, 'stage failure'); END;").unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Failed);
    assert!(batch.operations[0].backup_reference.is_none());
    assert_eq!(fs::read(root.join("song.mp3")).unwrap(), original);
    assert!(fs::read_dir(&root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".tagwise-")
    }));
}

#[test]
fn moving_directory_updates_retained_original_references() {
    use std::collections::BTreeMap;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir_all(root.join("album")).unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        root.join("album/song.mp3"),
    )
    .unwrap();
    let original = fs::read(root.join("album/song.mp3")).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let edit = proposal(
        &root,
        "edit",
        "album/song.mp3",
        OperationKind::UpdateTags {
            tags: BTreeMap::from([("title".into(), vec!["Changed".into()])]),
        },
    );
    let mut edit_batch = OperationBatch {
        id: "edit-batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![edit],
    };
    execute_batch(&mut conn, &mut edit_batch, "now").unwrap();
    let backup_dir = root.join("album/.tagwise-legacy");
    fs::create_dir(&backup_dir).unwrap();
    let old_backup = backup_dir.join("replacement").to_str().unwrap().to_owned();
    fs::write(&old_backup, &original).unwrap();
    conn.execute(
        "UPDATE operations SET operation_json=json_set(operation_json,'$.backup_reference',?1) WHERE id='edit'",
        [&old_backup],
    ).unwrap();
    conn.execute(
        "INSERT INTO backups(id,operation_id,path,created_at) VALUES ('backup','edit',?1,'now')",
        [&old_backup],
    )
    .unwrap();
    let move_op = Operation {
        id: "move".into(),
        library_id: "lib".into(),
        target: "album".into(),
        file_id: None,
        producer_id: "producer".into(),
        kind: OperationKind::RenameDirectory {
            destination: "renamed".into(),
        },
        expected: capture_state(&root.join("album"), true).unwrap(),
        review: ReviewStatus::Accepted,
        execution: ExecutionStatus::Pending,
        previous_tags: None,
        backup_reference: None,
        conflict: None,
    };
    let mut move_batch = OperationBatch {
        id: "move-batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![move_op],
    };
    execute_batch(&mut conn, &mut move_batch, "now").unwrap();
    assert_eq!(move_batch.status, BatchStatus::Applied);
    let json: String = conn
        .query_row(
            "SELECT operation_json FROM operations WHERE id='edit'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let stored: Operation = serde_json::from_str(&json).unwrap();
    let new_backup = stored.backup_reference.unwrap();
    assert!(!std::path::Path::new(&old_backup).exists());
    assert_eq!(fs::read(&new_backup).unwrap(), original);
    let backup_path: String = conn
        .query_row("SELECT path FROM backups WHERE id='backup'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(backup_path, new_backup);

    // If result recording fails after a second move, all database reference
    // updates roll back together and the operation remains applying.
    conn.execute_batch("CREATE TRIGGER fail_second_move BEFORE INSERT ON operation_history WHEN NEW.operation_id='move2' BEGIN SELECT RAISE(FAIL, 'test failure'); END;").unwrap();
    let move_op = Operation {
        id: "move2".into(),
        library_id: "lib".into(),
        target: "renamed".into(),
        file_id: None,
        producer_id: "producer".into(),
        kind: OperationKind::RenameDirectory {
            destination: "final".into(),
        },
        expected: capture_state(&root.join("renamed"), true).unwrap(),
        review: ReviewStatus::Accepted,
        execution: ExecutionStatus::Pending,
        previous_tags: None,
        backup_reference: None,
        conflict: None,
    };
    let mut batch = OperationBatch {
        id: "move2-batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![move_op],
    };
    assert!(execute_batch(&mut conn, &mut batch, "now").is_err());
    let json: String = conn
        .query_row(
            "SELECT operation_json FROM operations WHERE id='edit'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let stored: Operation = serde_json::from_str(&json).unwrap();
    assert_eq!(
        stored.backup_reference.as_deref(),
        Some(new_backup.as_str())
    );
    let backup_path: String = conn
        .query_row("SELECT path FROM backups WHERE id='backup'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(backup_path, new_backup);
    let status: String = conn
        .query_row(
            "SELECT execution_status FROM operations WHERE id='move2'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "applying");
    assert!(root.join("final").exists());
}

#[test]
fn blocked_prepared_batch_can_be_loaded_and_started_after_other_batch_finishes() {
    use tagwise_database::operation_store;
    use tagwise_operations::execute_prepared_batch;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("first"), b"one").unwrap();
    fs::write(root.join("second"), b"two").unwrap();
    let first = proposal(
        &root,
        "first",
        "first",
        OperationKind::RenameFile {
            destination: "first-moved".into(),
        },
    );
    let second = proposal(
        &root,
        "second",
        "second",
        OperationKind::RenameFile {
            destination: "second-moved".into(),
        },
    );
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let active = OperationBatch {
        id: "active".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![first.clone()],
    };
    operation_store::prepare(&mut conn, &active, "now").unwrap();
    operation_store::begin(&mut conn, "active", &first).unwrap();
    let mut blocked = OperationBatch {
        id: "blocked".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![second],
    };
    assert!(execute_batch(&mut conn, &mut blocked, "now").is_err());
    assert_eq!(blocked.status, BatchStatus::Prepared);
    assert!(root.join("second").exists());
    let stored = operation_store::load(&conn, "blocked").unwrap().unwrap();
    let mut changed = stored.clone();
    changed.operations[0].target = "first".into();
    assert!(execute_prepared_batch(&mut conn, &mut changed, "now").is_err());
    let mut failed = first;
    failed.execution = ExecutionStatus::Failed;
    operation_store::record_result(&mut conn, "active", &failed, "event", "now", "cancelled")
        .unwrap();
    operation_store::finish(&mut conn, "active").unwrap();
    let mut loaded = operation_store::load(&conn, "blocked").unwrap().unwrap();
    execute_prepared_batch(&mut conn, &mut loaded, "now").unwrap();
    assert_eq!(loaded.status, BatchStatus::Applied);
    assert_eq!(fs::read(root.join("second-moved")).unwrap(), b"two");
    assert!(execute_prepared_batch(&mut conn, &mut loaded, "now").is_err());
}

#[test]
fn metadata_operations_work_on_all_supported_audio_fixtures() {
    use std::collections::BTreeMap;
    use tagwise_metadata::{LoftyMetadata, MetadataStore};
    for extension in ["mp3", "flac", "m4a", "mp4"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("music");
        fs::create_dir(&root).unwrap();
        let name = format!("song.{extension}");
        let fixture = format!(
            "{}/../tagwise-metadata/tests/fixtures/silence.{extension}",
            env!("CARGO_MANIFEST_DIR")
        );
        fs::copy(fixture, root.join(&name)).unwrap();
        let mut conn = tagwise_database::open_in_memory().unwrap();
        tagwise_database::LibraryService::new(&mut conn)
            .register("lib", "Library", &root, "now")
            .unwrap();
        conn.execute(
            "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
            [],
        )
        .unwrap();
        let edits = [
            OperationKind::UpdateTags {
                tags: BTreeMap::from([("title".into(), vec!["Example".into()])]),
            },
            OperationKind::RemoveTags {
                fields: vec!["title".into()],
            },
        ];
        for (index, kind) in edits.into_iter().enumerate() {
            let op = proposal(&root, &format!("op{index}"), &name, kind);
            let mut batch = OperationBatch {
                id: format!("batch{index}"),
                library_id: "lib".into(),
                status: BatchStatus::Prepared,
                operations: vec![op],
            };
            execute_batch(&mut conn, &mut batch, "now").unwrap();
            assert_eq!(batch.status, BatchStatus::Applied, "{extension}: {batch:?}");
            let snapshot = LoftyMetadata.read(&root.join(&name)).unwrap();
            match index {
                0 => assert_eq!(snapshot.tags["title"], ["Example"]),
                1 => assert!(!snapshot.tags.contains_key("title")),
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn cross_filesystem_move_fails_without_losing_source_and_independent_move_continues() {
    use std::os::unix::fs::MetadataExt;
    let source_dir = tempfile::tempdir_in("/tmp").unwrap();
    let destination_dir = match tempfile::tempdir_in("/dev/shm") {
        Ok(dir) => dir,
        Err(_) => return,
    };
    if fs::metadata(source_dir.path()).unwrap().dev()
        == fs::metadata(destination_dir.path()).unwrap().dev()
    {
        return;
    }
    let source = source_dir.path().join("source");
    let independent = source_dir.path().join("independent");
    let destination = destination_dir.path().join("destination");
    let renamed = source_dir.path().join("renamed");
    fs::write(&source, b"cross-device content").unwrap();
    fs::write(&independent, b"independent content").unwrap();
    let relative =
        |path: &std::path::Path| path.strip_prefix("/").unwrap().to_str().unwrap().to_owned();
    let first = proposal(
        std::path::Path::new("/"),
        "first",
        &relative(&source),
        OperationKind::MoveFile {
            destination: relative(&destination),
            remove_empty_source_folders: false,
        },
    );
    let second = proposal(
        std::path::Path::new("/"),
        "second",
        &relative(&independent),
        OperationKind::RenameFile {
            destination: relative(&renamed),
        },
    );
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", std::path::Path::new("/"), "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![first, second],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Failed);
    assert_eq!(batch.operations[1].execution, ExecutionStatus::Applied);
    assert_eq!(fs::read(&source).unwrap(), b"cross-device content");
    assert!(!destination.exists());
    assert_eq!(fs::read(&renamed).unwrap(), b"independent content");
    let detail: String = conn
        .query_row(
            "SELECT details_json FROM operation_history WHERE operation_id='first'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(detail.contains("cross-filesystem"));
}

#[test]
fn symlink_substitution_is_recorded_as_conflict_and_independent_operation_runs() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    let outside = tmp.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    fs::write(root.join("independent"), b"other").unwrap();
    fs::write(outside.join("valuable"), b"outside content").unwrap();
    let first = proposal(
        &root,
        "first",
        "source",
        OperationKind::RenameFile {
            destination: "renamed".into(),
        },
    );
    let second = proposal(
        &root,
        "second",
        "independent",
        OperationKind::RenameFile {
            destination: "independent-renamed".into(),
        },
    );
    fs::remove_file(root.join("source")).unwrap();
    symlink(outside.join("valuable"), root.join("source")).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![first, second],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Conflict);
    assert_eq!(batch.operations[1].execution, ExecutionStatus::Applied);
    assert_eq!(
        fs::read(outside.join("valuable")).unwrap(),
        b"outside content"
    );
    assert_eq!(
        fs::read(root.join("independent-renamed")).unwrap(),
        b"other"
    );
    let event: String = conn
        .query_row(
            "SELECT event FROM operation_history WHERE operation_id='first'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(event, "conflict");
}

#[test]
fn metadata_edit_rejects_hard_links_and_preserves_both_names() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        root.join("song.mp3"),
    )
    .unwrap();
    fs::hard_link(root.join("song.mp3"), root.join("alias.mp3")).unwrap();
    fs::write(root.join("independent"), b"other").unwrap();
    let original = fs::read(root.join("song.mp3")).unwrap();
    let first = proposal(
        &root,
        "edit",
        "song.mp3",
        OperationKind::UpdateTags {
            tags: BTreeMap::from([("title".into(), vec!["Changed".into()])]),
        },
    );
    let alias = proposal(
        &root,
        "alias",
        "alias.mp3",
        OperationKind::RenameFile {
            destination: "alias-renamed.mp3".into(),
        },
    );
    let second = proposal(
        &root,
        "move",
        "independent",
        OperationKind::RenameFile {
            destination: "renamed".into(),
        },
    );
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![first, alias, second],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Conflict);
    assert_eq!(batch.operations[1].execution, ExecutionStatus::Failed);
    assert_eq!(batch.operations[2].execution, ExecutionStatus::Applied);
    assert!(!root.join("alias-renamed.mp3").exists());
    let detail: String = conn
        .query_row(
            "SELECT details_json FROM operation_history WHERE operation_id='alias'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(detail.contains("depends on"));
    assert_eq!(fs::read(root.join("song.mp3")).unwrap(), original);
    assert_eq!(fs::read(root.join("alias.mp3")).unwrap(), original);
    assert_eq!(
        fs::metadata(root.join("song.mp3")).unwrap().ino(),
        fs::metadata(root.join("alias.mp3")).unwrap().ino()
    );
}

#[test]
#[ignore = "requires TAGWISE_E2E_AUDIO pointing to a real audio file; operates only on copies"]
fn real_library_file_copy_conflict_and_metadata_workflow() {
    use std::collections::BTreeMap;
    use tagwise_metadata::{LoftyMetadata, MetadataStore};
    let input = std::env::var_os("TAGWISE_E2E_AUDIO").expect("TAGWISE_E2E_AUDIO is required");
    let input = std::path::Path::new(&input);
    let input_bytes = fs::read(input).unwrap();
    let extension = input.extension().unwrap().to_str().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    let changed = format!("changed.{extension}");
    let edited = format!("edited.{extension}");
    let independent = format!("independent.{extension}");
    let renamed = format!("renamed.{extension}");
    fs::copy(input, root.join(&changed)).unwrap();
    fs::copy(input, root.join(&edited)).unwrap();
    fs::copy(input, root.join(&independent)).unwrap();
    let first = proposal(
        &root,
        "conflict",
        &changed,
        OperationKind::RenameFile {
            destination: format!("moved.{extension}"),
        },
    );
    let second = proposal(
        &root,
        "edit",
        &edited,
        OperationKind::UpdateTags {
            tags: BTreeMap::from([("composer".into(), vec!["TagWise E2E".into()])]),
        },
    );
    let third = proposal(
        &root,
        "move",
        &independent,
        OperationKind::RenameFile {
            destination: renamed.clone(),
        },
    );
    fs::write(root.join(&changed), b"external change").unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![first, second, third],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Conflict);
    let detail: String = conn
        .query_row(
            "SELECT details_json FROM operation_history WHERE operation_id='edit'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    match batch.operations[1].execution {
        ExecutionStatus::Applied => {
            assert_eq!(
                LoftyMetadata.read(&root.join(&edited)).unwrap().tags["composer"],
                ["TagWise E2E"]
            );
            assert!(batch.operations[1].backup_reference.is_none());
        }
        ExecutionStatus::Failed => {
            // Some real files contain fields Lofty cannot preserve; rejecting
            // the edit is expected and must leave the entire copy intact.
            assert!(detail.contains("metadata"), "{detail}");
            assert_eq!(fs::read(root.join(&edited)).unwrap(), input_bytes);
            eprintln!("metadata edit safely rejected: {detail}");
        }
        ref status => panic!("unexpected metadata outcome {status:?}: {detail}"),
    }
    assert_eq!(batch.operations[2].execution, ExecutionStatus::Applied);
    assert_eq!(fs::read(root.join(&renamed)).unwrap(), input_bytes);
    assert_eq!(fs::read(input).unwrap(), input_bytes);
    let undo =
        tagwise_operations::rollback_batch(&mut conn, "batch", None, "undo", "later").unwrap();
    assert_eq!(undo.status, BatchStatus::Applied, "{undo:?}");
    assert_eq!(fs::read(root.join(&independent)).unwrap(), input_bytes);
    assert!(!root.join(&renamed).exists());
    assert_eq!(
        LoftyMetadata.read(&root.join(&edited)).unwrap(),
        LoftyMetadata.read(input).unwrap(),
    );
    assert_eq!(fs::read(input).unwrap(), input_bytes);
}

#[test]
fn metadata_edit_preserves_filesystem_attributes_and_acl() {
    use rustix::fs::{XattrFlags, getxattr, getxattr_query, setxattr};
    use std::collections::BTreeMap;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    fn attribute(path: &std::path::Path, name: &str) -> Vec<u8> {
        let len = getxattr_query(path, name).unwrap();
        let mut bytes = vec![0; len];
        if len != 0 {
            let count = getxattr(path, name, &mut bytes[..]).unwrap();
            bytes.truncate(count);
        }
        bytes
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    let source = root.join("song.mp3");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        &source,
    )
    .unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).unwrap();
    if let Err(error) = setxattr(
        &source,
        "user.tagwise-test",
        b"\x00\x01value\xff",
        XattrFlags::empty(),
    ) {
        if error == rustix::io::Errno::NOTSUP {
            return;
        }
        panic!("cannot set test xattr: {error}");
    }
    setxattr(&source, "user.tagwise-empty", b"", XattrFlags::empty()).unwrap();
    let acl_supported = std::process::Command::new("setfacl")
        .args(["-m", "u:12345:r--"])
        .arg(&source)
        .status()
        .is_ok_and(|status| status.success());
    let acl = acl_supported.then(|| attribute(&source, "system.posix_acl_access"));
    let before = fs::metadata(&source).unwrap();
    let op = proposal(
        &root,
        "edit",
        "song.mp3",
        OperationKind::UpdateTags {
            tags: BTreeMap::from([("title".into(), vec!["Changed".into()])]),
        },
    );
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(
        batch.operations[0].execution,
        ExecutionStatus::Applied,
        "{batch:?}"
    );
    let after = fs::metadata(&source).unwrap();
    assert_eq!(
        (after.uid(), after.gid(), after.mode() & 0o7777),
        (before.uid(), before.gid(), before.mode() & 0o7777)
    );
    assert_eq!(
        attribute(&source, "user.tagwise-test"),
        b"\x00\x01value\xff"
    );
    assert!(attribute(&source, "user.tagwise-empty").is_empty());
    if let Some(acl) = acl {
        assert_eq!(attribute(&source, "system.posix_acl_access"), acl);
    }

    let file = fs::File::open(&source).unwrap();
    let Ok(flags) = rustix::fs::ioctl_getflags(&file) else {
        return;
    };
    if rustix::fs::ioctl_setflags(&file, flags | rustix::fs::IFlags::NODUMP).is_err() {
        return;
    }

    let before = fs::read(&source).unwrap();
    batch.id = "flagged-batch".into();
    batch.status = BatchStatus::Prepared;
    batch.operations = vec![proposal(
        &root,
        "flagged-edit",
        "song.mp3",
        OperationKind::UpdateTags {
            tags: BTreeMap::from([("title".into(), vec!["Second change".into()])]),
        },
    )];
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Applied);
    assert_ne!(fs::read(&source).unwrap(), before);
    assert!(
        rustix::fs::ioctl_getflags(fs::File::open(&source).unwrap())
            .unwrap()
            .contains(rustix::fs::IFlags::NODUMP)
    );
}

#[test]
fn deleted_source_is_a_conflict_and_independent_operation_continues() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    fs::write(root.join("independent"), b"other").unwrap();
    let first = proposal(
        &root,
        "first",
        "source",
        OperationKind::RenameFile {
            destination: "renamed".into(),
        },
    );
    let second = proposal(
        &root,
        "second",
        "independent",
        OperationKind::RenameFile {
            destination: "independent-renamed".into(),
        },
    );
    fs::remove_file(root.join("source")).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![first, second],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Conflict);
    assert!(
        batch.operations[0]
            .conflict
            .as_ref()
            .unwrap()
            .reason
            .contains("no longer exists")
    );
    assert_eq!(batch.operations[1].execution, ExecutionStatus::Applied);
    assert_eq!(
        fs::read(root.join("independent-renamed")).unwrap(),
        b"other"
    );
}

#[test]
fn result_write_failure_records_uncertain_when_database_remains_writable() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    let op = proposal(
        &root,
        "move",
        "source",
        OperationKind::RenameFile {
            destination: "renamed".into(),
        },
    );
    let db = tmp.path().join("db.sqlite");
    let mut conn = tagwise_database::open(&db).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    conn.execute_batch("CREATE TRIGGER fail_applied BEFORE INSERT ON operation_history WHEN NEW.event='applied' BEGIN SELECT RAISE(FAIL, 'test failure'); END;").unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    assert!(matches!(
        execute_batch(&mut conn, &mut batch, "now"),
        Err(tagwise_operations::ExecuteError::Uncertain(_))
    ));
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Uncertain);
    assert!(root.join("renamed").exists());
    assert!(tagwise_database::indexed_files(&conn, "lib").is_err());
    drop(conn);
    let conn = tagwise_database::open(&db).unwrap();
    let stored = tagwise_database::operation_store::load(&conn, "batch")
        .unwrap()
        .unwrap();
    assert_eq!(stored.operations[0].execution, ExecutionStatus::Uncertain);
    assert!(tagwise_database::indexed_files(&conn, "lib").is_err());
    let detail: String = conn
        .query_row(
            "SELECT details_json FROM operation_history WHERE operation_id='move'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(detail.contains("result could not be recorded"));
}

#[test]
fn noncanonical_operation_paths_are_rejected_without_stale_index_entries() {
    use std::collections::BTreeMap;
    use tagwise_database::{LibraryService, indexed_files, synchronize};
    use tagwise_metadata::LoftyMetadata;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir_all(root.join("album")).unwrap();
    let source = root.join("album/song.mp3");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tagwise-metadata/tests/fixtures/silence.mp3"
        ),
        &source,
    )
    .unwrap();
    let original = fs::read(&source).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let indexed = indexed_files(&conn, "lib").unwrap();

    for (id, kind, target) in [
        (
            "edit",
            OperationKind::UpdateTags {
                tags: BTreeMap::from([("title".into(), vec!["Changed".into()])]),
            },
            "album//song.mp3",
        ),
        (
            "source",
            OperationKind::RenameFile {
                destination: "album/moved.mp3".into(),
            },
            "album//song.mp3",
        ),
        (
            "destination",
            OperationKind::RenameFile {
                destination: "album//moved.mp3".into(),
            },
            "album/song.mp3",
        ),
    ] {
        let mut op = proposal(&root, id, "album/song.mp3", kind);
        op.target = target.into();
        let mut batch = OperationBatch {
            id: format!("batch-{id}"),
            library_id: "lib".into(),
            status: BatchStatus::Prepared,
            operations: vec![op],
        };
        execute_batch(&mut conn, &mut batch, "now").unwrap();
        assert_eq!(batch.operations[0].execution, ExecutionStatus::Failed);
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(indexed_files(&conn, "lib").unwrap(), indexed);
        assert!(!root.join("album/moved.mp3").exists());
    }
}

#[test]
fn interrupted_move_rollback_reconciles_after_reopening() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("before.mp3"), b"original").unwrap();
    let database = tmp.path().join("state.sqlite");
    let mut conn = tagwise_database::open(&database).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![proposal(
            &root,
            "move",
            "before.mp3",
            OperationKind::MoveFile {
                destination: "after.mp3".into(),
                remove_empty_source_folders: false,
            },
        )],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_history BEFORE INSERT ON operation_history
        BEGIN SELECT RAISE(FAIL, 'interrupted undo'); END;",
    )
    .unwrap();
    assert!(tagwise_operations::rollback_batch(&mut conn, "batch", None, "undo", "later").is_err());
    assert_eq!(fs::read(root.join("before.mp3")).unwrap(), b"original");
    assert!(!root.join("after.mp3").exists());
    drop(conn);

    let mut conn = tagwise_database::open(&database).unwrap();
    conn.execute_batch("DROP TRIGGER fail_history").unwrap();
    let recovered = tagwise_operations::reconcile_batch(&mut conn, "undo", "restart").unwrap();
    assert_eq!(recovered.status, BatchStatus::Applied);
    assert_eq!(
        tagwise_operations::reconcile_batch(&mut conn, "undo", "restart").unwrap(),
        recovered
    );
    let original = tagwise_database::operation_store::load(&conn, "batch")
        .unwrap()
        .unwrap();
    assert_eq!(original.status, BatchStatus::Reverted);
    assert_eq!(original.operations[0].execution, ExecutionStatus::Reverted);
}

#[test]
fn rollback_preserves_external_changes_and_continues_independent_moves() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let operations = ["first", "second"]
        .into_iter()
        .map(|name| {
            let target = format!("{name}.mp3");
            fs::write(root.join(&target), name).unwrap();
            proposal(
                root,
                name,
                &target,
                OperationKind::MoveFile {
                    destination: format!("{name}-moved.mp3"),
                    remove_empty_source_folders: false,
                },
            )
        })
        .collect();
    let mut batch = OperationBatch {
        id: "moves".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations,
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    let moved = root.join("second-moved.mp3");
    let original_modified = fs::metadata(&moved).unwrap().modified().unwrap();
    fs::write(&moved, b"external edit").unwrap();
    let mut progress = Vec::new();
    let undo = tagwise_operations::rollback_batch_with_progress(
        &mut conn,
        "moves",
        None,
        "undo",
        "later",
        |completed, total| progress.push((completed, total)),
    )
    .unwrap();
    assert_eq!(progress, [(0, 2), (1, 2), (2, 2)]);
    assert_eq!(undo.status, BatchStatus::PartiallyApplied);
    assert_eq!(undo.operations[0].execution, ExecutionStatus::Conflict);
    assert_eq!(undo.operations[1].execution, ExecutionStatus::Applied);
    assert_eq!(
        fs::read(root.join("second-moved.mp3")).unwrap(),
        b"external edit"
    );
    assert!(!root.join("second.mp3").exists());
    assert_eq!(fs::read(root.join("first.mp3")).unwrap(), b"first");
    let original = tagwise_database::operation_store::load(&conn, "moves")
        .unwrap()
        .unwrap();
    assert_eq!(original.status, BatchStatus::PartiallyReverted);

    // Rebuild the index as an upgrade with existing undo links, including
    // the conflicted attempt that must allow a retry.
    conn.execute_batch(
        "DROP INDEX operation_undos_original_idx;
         PRAGMA user_version=17;",
    )
    .unwrap();
    tagwise_database::migrate(&mut conn).unwrap();
    fs::write(&moved, b"second").unwrap();
    fs::File::open(&moved)
        .unwrap()
        .set_modified(original_modified)
        .unwrap();
    let retry =
        tagwise_operations::rollback_batch(&mut conn, "moves", None, "retry", "later").unwrap();
    assert_eq!(retry.status, BatchStatus::Applied);
    assert_eq!(retry.operations.len(), 1);
    assert_eq!(fs::read(root.join("second.mp3")).unwrap(), b"second");
    let original = tagwise_database::operation_store::load(&conn, "moves")
        .unwrap()
        .unwrap();
    assert_eq!(original.status, BatchStatus::Reverted);
}

#[test]
fn reconciliation_cancels_operations_interrupted_before_mutation() {
    use tagwise_database::operation_store;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    fs::write(root.join("before.mp3"), b"original").unwrap();
    let operation = proposal(
        root,
        "move",
        "before.mp3",
        OperationKind::MoveFile {
            destination: "after.mp3".into(),
            remove_empty_source_folders: false,
        },
    );
    let batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![operation.clone()],
    };
    operation_store::prepare(&mut conn, &batch, "now").unwrap();
    operation_store::begin(&mut conn, &batch.id, &operation).unwrap();
    let recovered = tagwise_operations::reconcile_batch(&mut conn, &batch.id, "restart").unwrap();
    assert_eq!(recovered.status, BatchStatus::Failed);
    assert_eq!(fs::read(root.join("before.mp3")).unwrap(), b"original");
    assert!(!root.join("after.mp3").exists());
    assert_eq!(operation_store::history(&conn, &batch.id).unwrap().len(), 1);
}

#[test]
fn undo_prunes_generated_folders_only_after_the_last_track_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("Artist")).unwrap();
    for file in ["first.mp3", "second.mp3", "third.mp3"] {
        fs::write(root.join(file), file).unwrap();
    }
    let database = tempfile::tempdir().unwrap();
    let db = database.path().join("state.sqlite");
    let mut conn = tagwise_database::open(&db).unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();

    let operations = [
        ("first.mp3", "Artist/Album/first.mp3"),
        ("second.mp3", "Artist/Album/second.mp3"),
        ("third.mp3", "Other/Album/third.mp3"),
    ]
    .into_iter()
    .map(|(file, destination)| {
        proposal(
            root,
            file,
            file,
            OperationKind::MoveFile {
                destination: destination.into(),
                remove_empty_source_folders: false,
            },
        )
    })
    .collect();
    let mut batch = OperationBatch {
        id: "organize".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations,
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.status, BatchStatus::Applied);
    fs::write(root.join("Other/Album/cover.jpg"), b"cover").unwrap();
    drop(conn);
    let mut conn = tagwise_database::open(&db).unwrap();
    let undo = |conn: &mut _, file: &str| {
        let batch = tagwise_operations::rollback_batch(
            conn,
            "organize",
            Some(file),
            &format!("undo-{file}"),
            "later",
        )
        .unwrap();
        assert_eq!(batch.status, BatchStatus::Applied);
        assert!(root.join(file).is_file());
    };
    undo(&mut conn, "first.mp3");
    assert!(root.join("Artist/Album/second.mp3").is_file());
    undo(&mut conn, "second.mp3");
    assert!(!root.join("Artist/Album").exists());
    assert!(root.join("Artist").is_dir());
    undo(&mut conn, "third.mp3");
    assert_eq!(
        fs::read(root.join("Other/Album/cover.jpg")).unwrap(),
        b"cover"
    );
}

#[test]
fn file_moves_block_active_index_entries_and_reuse_missing_paths() {
    use tagwise_database::LibraryService;

    let root = tempfile::tempdir().unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("lib", "Library", root.path(), "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO files(id,library_id,path,size,missing) VALUES
          ('active','lib','active.mp3',0,0), ('missing','lib','missing.mp3',0,1);",
    )
    .unwrap();

    let operations = ["active", "missing"]
        .into_iter()
        .map(|destination| {
            let source = format!("{destination}-source.mp3");
            fs::write(root.path().join(&source), b"audio").unwrap();
            proposal(
                root.path(),
                destination,
                &source,
                OperationKind::MoveFile {
                    destination: format!("{destination}.mp3"),
                    remove_empty_source_folders: false,
                },
            )
        })
        .collect();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations,
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();

    assert_eq!(batch.operations[0].execution, ExecutionStatus::Conflict);
    assert!(root.path().join("active-source.mp3").exists());
    assert_eq!(batch.operations[1].execution, ExecutionStatus::Applied);
    assert_eq!(fs::read(root.path().join("missing.mp3")).unwrap(), b"audio");
}

#[test]
fn parallel_tag_edits_in_library_root_are_recorded_and_installed() {
    use std::collections::BTreeMap;
    use tagwise_database::{LibraryService, operation_store};
    use tagwise_metadata::{LoftyMetadata, MetadataStore};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("music");
    fs::create_dir(&root).unwrap();
    let mut conn = tagwise_database::open(temp.path().join("db.sqlite")).unwrap();
    LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let operations = (0..32)
        .map(|index| {
            let path = format!("track-{index}.mp3");
            fs::write(
                root.join(&path),
                include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3"),
            )
            .unwrap();
            proposal(
                &root,
                &format!("op-{index}"),
                &path,
                OperationKind::UpdateTags {
                    tags: BTreeMap::from([("title".into(), vec![path.clone()])]),
                },
            )
        })
        .collect();
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations,
    };
    operation_store::prepare(&mut conn, &batch, "now").unwrap();
    tagwise_operations::execute_prepared_batch_tuned(&mut conn, &mut batch, "now", 16, 8, |_| {})
        .unwrap();

    assert_eq!(batch.status, BatchStatus::Applied);
    assert_eq!(
        operation_store::load(&conn, &batch.id).unwrap(),
        Some(batch.clone())
    );
    for op in batch.operations {
        assert_eq!(op.execution, ExecutionStatus::Applied);
        assert_eq!(
            LoftyMetadata.read(&root.join(&op.target)).unwrap().tags["title"],
            [op.target]
        );
    }
}
