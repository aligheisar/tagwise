//! Exercise the current storage schema with validated domain contracts.
//! Operation execution and repository APIs are not implemented yet.
use rusqlite::params;
use std::{collections::BTreeMap, fs, path::Path};
use tagwise_core::{
    BatchStatus, Conflict, ExecutionStatus, ExpectedFileState, Operation, OperationBatch,
    OperationKind, ReviewStatus,
};
use tagwise_database::{LibraryService, open};

#[test]
fn domain_operation_and_history_survive_reopen_and_library_removal() {
    let tmp = tempfile::tempdir().unwrap();
    let music = tmp.path().join("music");
    fs::create_dir(&music).unwrap();
    fs::write(music.join("track.mp3"), b"audio").unwrap();
    let db = tmp.path().join("database.sqlite");
    let state = ExpectedFileState {
        size: 5,
        modified_unix_nanos: 42,
        content_hash: None,
        scan_stamp: None,
    };
    let op = Operation {
        id: "op".into(),
        library_id: "lib".into(),
        target: "track.mp3".into(),
        file_id: Some("file".into()),
        producer_id: "producer".into(),
        kind: OperationKind::UpdateTags {
            tags: BTreeMap::from([("artist".into(), vec!["One".into(), "Two".into()])]),
        },
        expected: state.clone(),
        review: ReviewStatus::Accepted,
        execution: ExecutionStatus::Conflict,
        previous_tags: None,
        backup_reference: None,
        conflict: Some(Conflict {
            reason: "File changed".into(),
            expected: state,
            actual: None,
        }),
    };
    let batch = OperationBatch {
        id: "batch".into(),
        library_id: "lib".into(),
        status: BatchStatus::PartiallyApplied,
        operations: vec![op.clone()],
    };
    batch.validate().unwrap();
    {
        let mut connection = open(&db).unwrap();
        let mut service = LibraryService::new(&mut connection);
        service.register("lib", "Music", &music, "now").unwrap();
        service
            .record_file("lib", "file", Path::new("track.mp3"), 5, 42)
            .unwrap();
        let transaction = connection.transaction().unwrap();
        transaction
            .execute(
                "INSERT INTO producers(id,name,version) VALUES ('producer','Producer','1')",
                [],
            )
            .unwrap();
        transaction.execute("INSERT INTO operation_batches(id,library_id,state,created_at) VALUES ('batch','lib','partially_applied','now')", []).unwrap();
        transaction.execute("INSERT INTO operations(id,batch_id,file_id,producer_id,operation_json,review_status,execution_status) VALUES ('op','batch','file','producer',?1,'accepted','conflict')", [serde_json::to_string(&op).unwrap()]).unwrap();
        transaction.execute("INSERT INTO operation_history(id,operation_id,event,details_json,created_at) VALUES ('history','op','conflict',?1,'now')", [serde_json::to_string(&op.conflict).unwrap()]).unwrap();
        transaction.execute("INSERT INTO operation_history(id,operation_id,event,details_json,created_at) VALUES ('earlier-id','op','diagnostic','{}','now')", []).unwrap();
        transaction.commit().unwrap();
        assert!(LibraryService::new(&mut connection).remove("lib").unwrap());
        connection
            .execute_batch(
                "DROP INDEX operations_batch_idx;
                 DROP INDEX operation_history_operation_idx;
                 DROP INDEX operations_file_idx;
                 PRAGMA user_version=16;",
            )
            .unwrap();
    }
    let connection = open(&db).unwrap();
    let (json, review, execution, reason): (String, String, String, String) = connection.query_row(
        "SELECT o.operation_json,o.review_status,o.execution_status,json_extract(h.details_json,'$.reason') FROM operations o JOIN operation_history h ON h.operation_id=o.id JOIN files f ON f.id=o.file_id JOIN libraries l ON l.id=f.library_id WHERE l.id='lib' AND l.active=0 AND h.id='history'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    ).unwrap();
    let events = tagwise_database::operation_store::history(&connection, "batch").unwrap();
    assert_eq!(
        events
            .iter()
            .map(|event| event.id.as_str())
            .collect::<Vec<_>>(),
        ["history", "earlier-id"]
    );
    let restored: Operation = serde_json::from_str(&json).unwrap();
    restored.validate().unwrap();
    assert_eq!(restored, op);
    assert_eq!(
        (review.as_str(), execution.as_str(), reason.as_str()),
        ("accepted", "conflict", "File changed")
    );
    assert!(
        connection
            .execute("DELETE FROM libraries WHERE id=?1", params!["lib"])
            .is_err()
    );
}

#[test]
fn failed_history_transaction_leaves_no_partial_batch() {
    let mut connection = tagwise_database::open_in_memory().unwrap();
    connection.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES ('lib','Music','/music','now')", []).unwrap();
    {
        let transaction = connection.transaction().unwrap();
        transaction.execute("INSERT INTO operation_batches(id,library_id,state,created_at) VALUES ('batch','lib','prepared','now')", []).unwrap();
        assert!(transaction.execute("INSERT INTO operation_history(id,operation_id,event,details_json,created_at) VALUES ('history','missing','conflict','{}','now')", []).is_err());
        // Dropping the failed transaction rolls back its earlier insert.
    }
    let count: i64 = connection
        .query_row("SELECT count(*) FROM operation_batches", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}
