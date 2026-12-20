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
fn edits_real_tags_and_artwork_and_retains_originals() {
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
    let artwork = Artwork {
        mime_type: "image/png".into(),
        description: None,
        data: include_bytes!("../../tagwise-metadata/tests/fixtures/cover.png").to_vec(),
    };
    let changes = vec![
        OperationKind::UpdateTags {
            tags: BTreeMap::from([("title".into(), vec!["Example".into()])]),
        },
        OperationKind::UpdateArtwork {
            artwork: artwork.clone(),
        },
        OperationKind::RemoveTags {
            fields: vec!["title".into()],
        },
        OperationKind::RemoveArtwork {},
    ];
    for (index, kind) in changes.into_iter().enumerate() {
        let op = proposal(&root, &format!("op{index}"), "song.mp3", kind);
        let mut batch = OperationBatch {
            id: format!("batch{index}"),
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
        assert!(
            std::path::Path::new(batch.operations[0].backup_reference.as_ref().unwrap()).is_file()
        );
        if matches!(index, 1 | 3) {
            let (path, checksum): (String, String) = conn
                .query_row(
                    "SELECT path,checksum FROM backups WHERE operation_id=?1",
                    [&batch.operations[0].id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            let backup = capture_state(std::path::Path::new(&path), true).unwrap();
            assert_eq!(backup.content_hash.as_deref(), Some(checksum.as_str()));
            assert_eq!(
                backup.content_hash,
                batch.operations[0].expected.content_hash
            );
        }
        let snapshot = LoftyMetadata.read(&root.join("song.mp3")).unwrap();
        match index {
            0 => assert_eq!(snapshot.tags["title"], ["Example"]),
            1 => {
                assert_eq!(snapshot.tags["title"], ["Example"]);
                assert_eq!(snapshot.artwork.as_slice(), std::slice::from_ref(&artwork));
            }
            2 => {
                assert!(!snapshot.tags.contains_key("title"));
                assert_eq!(snapshot.artwork.as_slice(), std::slice::from_ref(&artwork));
            }
            3 => assert!(snapshot.artwork.is_empty()),
            _ => unreachable!(),
        }
    }
    let backup_path: String = conn
        .query_row(
            "SELECT path FROM backups WHERE operation_id='op3'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let backup = fs::read(&backup_path).unwrap();
    let without_art = fs::read(root.join("song.mp3")).unwrap();
    fs::write(&backup_path, b"corrupted backup").unwrap();
    let rejected = tagwise_operations::rollback_batch(
        &mut conn,
        "batch3",
        Some("op3"),
        "corrupt-artwork",
        "later",
    )
    .unwrap();
    assert_eq!(rejected.status, BatchStatus::Failed);
    assert_eq!(fs::read(root.join("song.mp3")).unwrap(), without_art);
    fs::write(backup_path, backup).unwrap();
    let rollback = tagwise_operations::rollback_batch(
        &mut conn,
        "batch3",
        Some("op3"),
        "undo-artwork",
        "later",
    )
    .unwrap();
    assert_eq!(rollback.status, BatchStatus::Applied, "{rollback:?}");
    assert_eq!(
        LoftyMetadata.read(&root.join("song.mp3")).unwrap().artwork,
        [artwork]
    );
    for index in (0..3).rev() {
        let rollback = tagwise_operations::rollback_batch(
            &mut conn,
            &format!("batch{index}"),
            None,
            &format!("undo-{index}"),
            "later",
        )
        .unwrap();
        assert_eq!(rollback.status, BatchStatus::Applied, "{rollback:?}");
    }
    let restored = LoftyMetadata.read(&root.join("song.mp3")).unwrap();
    assert!(!restored.tags.contains_key("title"));
    assert!(restored.artwork.is_empty());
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
    assert_eq!(fs::read(root.join("song.mp3")).unwrap(), original);
    drop(conn);

    let mut conn = tagwise_database::open(&db).unwrap();
    conn.execute_batch("DROP TRIGGER fail_undo_history")
        .unwrap();
    let undo = tagwise_operations::reconcile_batch(&mut conn, "undo", "restart").unwrap();
    assert_eq!(undo.status, BatchStatus::Applied);
    let history = tagwise_database::operation_store::history(&conn, "batch").unwrap();
    assert_eq!(history.last().unwrap().event, "reverted");
    assert_eq!(fs::read(root.join("song.mp3")).unwrap(), original);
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
    let old_backup = edit_batch.operations[0].backup_reference.clone().unwrap();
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
fn removed_library_cannot_start_prepared_batch() {
    use tagwise_database::{LibraryService, operation_store};
    use tagwise_operations::execute_prepared_batch;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let op = proposal(
        &root,
        "op",
        "source",
        OperationKind::RenameFile {
            destination: "new".into(),
        },
    );
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    operation_store::prepare(&mut conn, &batch, "now").unwrap();
    LibraryService::new(&mut conn).remove("lib").unwrap();
    assert!(execute_prepared_batch(&mut conn, &mut batch, "now").is_err());
    assert!(root.join("source").exists());
    assert!(!root.join("new").exists());
}

#[test]
fn metadata_operations_work_on_all_supported_audio_fixtures() {
    use std::collections::BTreeMap;
    use tagwise_core::Artwork;
    use tagwise_metadata::{LoftyMetadata, MetadataStore};
    let art = Artwork {
        mime_type: "image/png".into(),
        description: None,
        data: include_bytes!("../../tagwise-metadata/tests/fixtures/cover.png").to_vec(),
    };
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
            OperationKind::UpdateArtwork {
                artwork: art.clone(),
            },
            OperationKind::RemoveTags {
                fields: vec!["title".into()],
            },
            OperationKind::RemoveArtwork {},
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
                1 => {
                    assert_eq!(snapshot.tags["title"], ["Example"]);
                    assert_eq!(snapshot.artwork.as_slice(), std::slice::from_ref(&art));
                }
                2 => {
                    assert!(!snapshot.tags.contains_key("title"));
                    assert_eq!(snapshot.artwork.as_slice(), std::slice::from_ref(&art));
                }
                3 => assert!(snapshot.artwork.is_empty()),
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
fn missing_indexed_destination_is_a_conflict_without_mutation() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    let op = proposal(
        &root,
        "move",
        "source",
        OperationKind::RenameFile {
            destination: "missing".into(),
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
    conn.execute(
        "INSERT INTO files(id,library_id,path,size,missing) VALUES ('old','lib','missing',0,1)",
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
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Conflict);
    assert_eq!(fs::read(root.join("source")).unwrap(), b"content");
    assert!(!root.join("missing").exists());
}

#[test]
fn registered_root_replaced_before_batch_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let op = proposal(
        &root,
        "op",
        "source",
        OperationKind::RenameFile {
            destination: "renamed".into(),
        },
    );
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    fs::rename(&root, tmp.path().join("old-music")).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(root.join("source"), b"content").unwrap();
    assert!(execute_batch(&mut conn, &mut batch, "now").is_err());
    assert_eq!(fs::read(root.join("source")).unwrap(), b"content");
    assert!(!root.join("renamed").exists());
    assert!(tmp.path().join("old-music/source").exists());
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
            assert_eq!(
                fs::read(batch.operations[1].backup_reference.as_ref().unwrap()).unwrap(),
                input_bytes
            );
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
fn indexed_proposals_detect_changes_even_before_proposal_generation() {
    use tagwise_database::{LibraryService, indexed_files, synchronize};
    use tagwise_metadata::LoftyMetadata;
    use tagwise_operations::propose_indexed_file;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir(&root).unwrap();
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../tagwise-metadata/tests/fixtures/silence.mp3"
    );
    fs::copy(fixture, root.join("a.mp3")).unwrap();
    fs::copy(fixture, root.join("b.mp3")).unwrap();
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
    let a = indexed.iter().find(|f| f.path == "a.mp3").unwrap();
    let b = indexed.iter().find(|f| f.path == "b.mp3").unwrap();
    fs::write(root.join("a.mp3"), b"externally changed").unwrap();
    let mut first = propose_indexed_file(
        &conn,
        "lib",
        &a.id,
        "first",
        "producer",
        OperationKind::RenameFile {
            destination: "new-a.mp3".into(),
        },
    )
    .unwrap();
    let mut second = propose_indexed_file(
        &conn,
        "lib",
        &b.id,
        "second",
        "producer",
        OperationKind::RenameFile {
            destination: "new-b.mp3".into(),
        },
    )
    .unwrap();
    assert_eq!(first.expected, a.state);
    assert_eq!(first.review, ReviewStatus::Pending);
    first.review = ReviewStatus::Accepted;
    second.review = ReviewStatus::Accepted;
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![first, second],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Conflict);
    assert_eq!(batch.operations[1].execution, ExecutionStatus::Applied);
    assert_eq!(fs::read(root.join("a.mp3")).unwrap(), b"externally changed");
    assert!(root.join("new-b.mp3").exists());
}

#[test]
fn indexed_proposals_reject_missing_hashes_missing_files_and_unsafe_paths() {
    use tagwise_database::{LibraryService, indexed_files, synchronize};
    use tagwise_metadata::LoftyMetadata;
    use tagwise_operations::propose_indexed_file;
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
    let mut conn = tagwise_database::open_in_memory().unwrap();
    LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    synchronize(&mut conn, "lib", &LoftyMetadata, |_| {}).unwrap();
    let id = indexed_files(&conn, "lib").unwrap()[0].id.clone();
    assert!(
        propose_indexed_file(
            &conn,
            "lib",
            &id,
            "op",
            "producer",
            OperationKind::MoveFile {
                destination: "../escape".into()
            }
        )
        .is_err()
    );
    assert!(
        propose_indexed_file(
            &conn,
            "other",
            &id,
            "op",
            "producer",
            OperationKind::RemoveArtwork {}
        )
        .is_err()
    );
    conn.execute("DELETE FROM file_content_hashes WHERE file_id=?1", [&id])
        .unwrap();
    assert!(
        propose_indexed_file(
            &conn,
            "lib",
            &id,
            "op",
            "producer",
            OperationKind::RemoveArtwork {}
        )
        .is_err()
    );
    conn.execute("UPDATE files SET missing=1 WHERE id=?1", [&id])
        .unwrap();
    assert!(
        propose_indexed_file(
            &conn,
            "lib",
            &id,
            "op",
            "producer",
            OperationKind::RemoveArtwork {}
        )
        .is_err()
    );
}

#[test]
fn directory_proposal_captures_nested_state_at_generation() {
    use tagwise_operations::propose_directory;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("music");
    fs::create_dir_all(root.join("album/sub")).unwrap();
    fs::write(root.join("album/sub/song"), b"original").unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    tagwise_database::LibraryService::new(&mut conn)
        .register("lib", "Library", &root, "now")
        .unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut op = propose_directory(
        &mut conn,
        "lib",
        "album",
        "op",
        "producer",
        OperationKind::RenameDirectory {
            destination: "renamed".into(),
        },
    )
    .unwrap();
    assert_eq!(op.review, ReviewStatus::Pending);
    assert!(
        op.expected
            .content_hash
            .as_ref()
            .unwrap()
            .starts_with("sha256-tree-v1:")
    );
    fs::write(root.join("album/sub/song"), b"changed!").unwrap();
    op.review = ReviewStatus::Accepted;
    let mut batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    execute_batch(&mut conn, &mut batch, "now").unwrap();
    assert_eq!(batch.operations[0].execution, ExecutionStatus::Conflict);
    assert_eq!(fs::read(root.join("album/sub/song")).unwrap(), b"changed!");
    assert!(!root.join("renamed").exists());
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
    let flag_fd = fs::File::open(&source).unwrap();
    let flags = rustix::fs::ioctl_getflags(&flag_fd).unwrap();
    rustix::fs::ioctl_setflags(&flag_fd, flags | rustix::fs::IFlags::NODUMP).unwrap();
    drop(flag_fd);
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
    assert!(
        rustix::fs::ioctl_getflags(fs::File::open(&source).unwrap())
            .unwrap()
            .contains(rustix::fs::IFlags::NODUMP)
    );
    assert!(attribute(&source, "user.tagwise-empty").is_empty());
    if let Some(acl) = acl {
        assert_eq!(attribute(&source, "system.posix_acl_access"), acl);
    }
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
    fs::write(root.join("second-moved.mp3"), b"external edit").unwrap();
    let undo =
        tagwise_operations::rollback_batch(&mut conn, "moves", None, "undo", "later").unwrap();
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
