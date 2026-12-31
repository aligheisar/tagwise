use tagwise_core::{
    BatchStatus, Conflict, ExecutionStatus, ExpectedFileState, Operation, OperationBatch,
    OperationKind, ReviewStatus,
};
use tagwise_database::{open, operation_store};

fn operation(id: &str) -> Operation {
    Operation {
        id: id.into(),
        library_id: "lib".into(),
        target: format!("{id}.mp3"),
        file_id: None,
        producer_id: "producer".into(),
        kind: OperationKind::MoveFile {
            destination: format!("{id}-new.mp3"),
            remove_empty_source_folders: false,
        },
        expected: ExpectedFileState {
            size: 2,
            modified_unix_nanos: 1,
            content_hash: None,
            scan_stamp: None,
        },
        review: ReviewStatus::Accepted,
        execution: ExecutionStatus::Pending,
        previous_tags: None,
        backup_reference: None,
        conflict: None,
    }
}

#[test]
fn results_are_durable_independent_and_transactional() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("database.sqlite");
    let mut conn = open(&db).unwrap();
    conn.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES ('lib','Library','/music','now')", []).unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut first = operation("first");
    let mut second = operation("second");
    let batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![first.clone(), second.clone()],
    };
    operation_store::prepare(&mut conn, &batch, "now").unwrap();
    operation_store::begin(&mut conn, "batch", &first).unwrap();
    first.execution = ExecutionStatus::Conflict;
    first.conflict = Some(Conflict {
        reason: "changed".into(),
        expected: first.expected.clone(),
        actual: None,
    });
    operation_store::record_result(&mut conn, "batch", &first, "event", "now", "changed").unwrap();
    operation_store::begin(&mut conn, "batch", &second).unwrap();
    second.execution = ExecutionStatus::Applied;
    // Duplicate event ID must roll back both the operation update and history.
    assert!(
        operation_store::record_result(&mut conn, "batch", &second, "event", "now", "").is_err()
    );
    let state: String = conn
        .query_row(
            "SELECT execution_status FROM operations WHERE id='second'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "applying");
    assert!(operation_store::finish(&mut conn, "batch").is_err());
    operation_store::record_result(&mut conn, "batch", &second, "event2", "now", "").unwrap();
    assert_eq!(
        operation_store::finish(&mut conn, "batch").unwrap(),
        BatchStatus::PartiallyApplied
    );
    drop(conn);
    let conn = open(&db).unwrap();
    let (review, execution, stored): (String, String, String) = conn
        .query_row(
            "SELECT review_status,execution_status,operation_json FROM operations WHERE id='first'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (review.as_str(), execution.as_str()),
        ("accepted", "conflict")
    );
    assert_eq!(serde_json::from_str::<Operation>(&stored).unwrap(), first);
    let events: i64 = conn
        .query_row("SELECT count(*) FROM operation_history", [], |r| r.get(0))
        .unwrap();
    assert_eq!(events, 2);
}

#[test]
fn result_cannot_modify_proposal() {
    let mut conn = tagwise_database::open_in_memory().unwrap();
    conn.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES ('lib','Library','/music','now')", []).unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut op = operation("op");
    let batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op.clone()],
    };
    operation_store::prepare(&mut conn, &batch, "now").unwrap();
    operation_store::begin(&mut conn, "batch", &op).unwrap();
    op.target = "other.mp3".into();
    op.execution = ExecutionStatus::Failed;
    assert!(
        operation_store::record_result(&mut conn, "batch", &op, "event", "now", "error").is_err()
    );
    let count: i64 = conn
        .query_row("SELECT count(*) FROM operation_history", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn only_one_batch_per_library_can_apply_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let mut first_conn = open(&path).unwrap();
    first_conn.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES ('lib','Library','/music','now')", []).unwrap();
    first_conn
        .execute(
            "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
            [],
        )
        .unwrap();
    let mut second_conn = open(&path).unwrap();
    let mut a = operation("a");
    let b = operation("b");
    for (id, op) in [("batch-a", &a), ("batch-b", &b)] {
        operation_store::prepare(
            &mut first_conn,
            &OperationBatch {
                id: id.into(),
                library_id: "lib".into(),
                status: BatchStatus::Prepared,
                operations: vec![op.clone()],
            },
            "now",
        )
        .unwrap();
    }
    operation_store::begin(&mut first_conn, "batch-a", &a).unwrap();
    assert!(
        tagwise_database::LibraryService::new(&mut second_conn)
            .remove("lib")
            .is_err()
    );
    assert!(operation_store::begin(&mut second_conn, "batch-b", &b).is_err());
    let state: String = second_conn
        .query_row(
            "SELECT execution_status FROM operations WHERE id='b'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "pending");
    a.execution = ExecutionStatus::Failed;
    operation_store::record_result(&mut first_conn, "batch-a", &a, "event", "now", "failed")
        .unwrap();
    operation_store::finish(&mut first_conn, "batch-a").unwrap();
    operation_store::begin(&mut second_conn, "batch-b", &b).unwrap();
}

#[test]
fn version_three_migrates_with_applying_batch_guard() {
    let mut conn = tagwise_database::open_in_memory().unwrap();
    conn.execute_batch("DROP INDEX one_applying_batch_per_library; PRAGMA user_version=3;")
        .unwrap();
    tagwise_database::migrate(&mut conn).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 22);
    conn.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES ('lib','Library','/music','now')", []).unwrap();
    conn.execute("INSERT INTO operation_batches(id,library_id,state,created_at) VALUES ('a','lib','applying','now')", []).unwrap();
    assert!(conn.execute("INSERT INTO operation_batches(id,library_id,state,created_at) VALUES ('b','lib','applying','now')", []).is_err());
}

#[test]
fn persistent_database_uses_full_synchronous_commits() {
    let dir = tempfile::tempdir().unwrap();
    let conn = open(dir.path().join("db.sqlite")).unwrap();
    let synchronous: i64 = conn
        .pragma_query_value(None, "synchronous", |r| r.get(0))
        .unwrap();
    assert_eq!(synchronous, 2);
}

#[test]
fn prepared_proposal_cannot_forge_execution_artifacts() {
    let mut conn = tagwise_database::open_in_memory().unwrap();
    conn.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES ('lib','Library','/music','now')", []).unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut op = operation("op");
    op.backup_reference = Some("/some/existing/file".into());
    let batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op],
    };
    assert!(operation_store::prepare(&mut conn, &batch, "now").is_err());
    let count: i64 = conn
        .query_row("SELECT count(*) FROM operation_batches", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[cfg(unix)]
#[test]
fn migration_binds_available_legacy_root_and_leaves_missing_root_unbound() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("music");
    std::fs::create_dir(&root).unwrap();
    let mut conn = tagwise_database::open_in_memory().unwrap();
    conn.execute(
        "INSERT INTO libraries(id,name,root_path,created_at) VALUES (?1,'Library',?2,'now')",
        rusqlite::params!["live", root.to_str().unwrap()],
    )
    .unwrap();
    conn.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES ('missing','Missing','/unlikely/tagwise-missing-root','now')", []).unwrap();
    conn.execute_batch("DROP TABLE library_root_identities; PRAGMA user_version=4;")
        .unwrap();
    tagwise_database::migrate(&mut conn).unwrap();
    let metadata = std::fs::metadata(&root).unwrap();
    assert_eq!(
        tagwise_database::registered_root_identity(&conn, "live").unwrap(),
        Some((metadata.dev(), metadata.ino()))
    );
    assert_eq!(
        tagwise_database::registered_root_identity(&conn, "missing").unwrap(),
        None
    );
}

#[test]
fn uncertain_result_survives_reopen_and_blocks_completion_and_index_reads() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("database.sqlite");
    let mut conn = open(&db).unwrap();
    conn.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES ('lib','Library','/music','now')", []).unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut op = operation("uncertain");
    let batch = OperationBatch {
        id: "uncertain-batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op.clone()],
    };
    operation_store::prepare(&mut conn, &batch, "now").unwrap();
    operation_store::begin(&mut conn, &batch.id, &op).unwrap();
    op.execution = ExecutionStatus::Uncertain;
    operation_store::record_result(
        &mut conn,
        &batch.id,
        &op,
        "uncertain-event",
        "now",
        "verification failed",
    )
    .unwrap();
    assert!(operation_store::finish(&mut conn, &batch.id).is_err());
    assert!(tagwise_database::indexed_files(&conn, "lib").is_err());
    drop(conn);
    let mut conn = open(&db).unwrap();
    let stored = operation_store::load(&conn, &batch.id).unwrap().unwrap();
    assert_eq!(stored.status, BatchStatus::Applying);
    assert_eq!(stored.operations[0].execution, ExecutionStatus::Uncertain);
    assert_eq!(
        operation_store::interrupted_batches(&conn).unwrap(),
        vec![stored]
    );
    let detail: String = conn
        .query_row(
            "SELECT details_json FROM operation_history WHERE id='uncertain-event'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(detail.contains("verification failed"));
    assert!(operation_store::finish(&mut conn, &batch.id).is_err());
    assert!(tagwise_database::indexed_files(&conn, "lib").is_err());
    let mut other = batch.clone();
    other.id = "another-batch".into();
    other.operations[0].id = "another-operation".into();
    operation_store::prepare(&mut conn, &other, "now").unwrap();
    assert!(operation_store::begin(&mut conn, &other.id, &other.operations[0]).is_err());
}

#[test]
fn review_edits_reject_stale_snapshots_and_started_batches() {
    let mut conn = tagwise_database::open_in_memory().unwrap();
    conn.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES ('lib','Library','/music','now')", []).unwrap();
    conn.execute(
        "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
        [],
    )
    .unwrap();
    let mut op = operation("op");
    op.review = ReviewStatus::Pending;
    let batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::Prepared,
        operations: vec![op.clone()],
    };
    operation_store::prepare(&mut conn, &batch, "now").unwrap();
    let kind = OperationKind::MoveFile {
        destination: "edited.mp3".into(),
        remove_empty_source_folders: false,
    };
    let accepted =
        operation_store::save_review(&conn, "batch", &op, kind, ReviewStatus::Accepted).unwrap();
    assert_eq!(accepted.expected, op.expected);
    assert_eq!(
        operation_store::load(&conn, "batch")
            .unwrap()
            .unwrap()
            .operations
            .as_slice(),
        std::slice::from_ref(&accepted)
    );
    assert!(
        operation_store::save_review(&conn, "batch", &op, op.kind.clone(), ReviewStatus::Rejected)
            .is_err()
    );
    assert!(operation_store::claim_prepared(&mut conn, &batch).is_err());
    let latest = operation_store::load(&conn, "batch").unwrap().unwrap();
    operation_store::claim_prepared(&mut conn, &latest).unwrap();
    assert!(operation_store::claim_prepared(&mut conn, &latest).is_err());
    assert!(
        operation_store::save_review(
            &conn,
            "batch",
            &accepted,
            accepted.kind.clone(),
            ReviewStatus::Rejected,
        )
        .is_err()
    );
    operation_store::begin(&mut conn, "batch", &accepted).unwrap();
    assert!(
        operation_store::save_review(
            &conn,
            "batch",
            &accepted,
            accepted.kind.clone(),
            ReviewStatus::Rejected
        )
        .is_err()
    );
}
