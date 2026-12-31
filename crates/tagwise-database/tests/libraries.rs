use std::{fs, path::Path};
use tagwise_database::{LibraryService, open};

#[test]
fn libraries_persist_and_removal_preserves_files() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    fs::write(a.join("song.mp3"), b"song").unwrap();
    let db = tmp.path().join("db.sqlite");
    {
        let mut conn = open(&db).unwrap();
        let mut service = LibraryService::new(&mut conn);
        service.register("a", "A", &a, "now").unwrap();
        service.register("b", "B", &b, "now").unwrap();
        assert!(service.register("c", "C", &a.join("."), "now").is_err());
        assert_eq!(service.list().unwrap().len(), 2);
        service.select("a").unwrap();
        assert_eq!(service.scan("a").unwrap().files.len(), 1);
        service
            .record_file("a", "f", Path::new("song.mp3"), 4, 42)
            .unwrap();
        assert!(service.mark_missing("a", "f").unwrap());
    }
    let mut conn = open(&db).unwrap();
    {
        let mut service = LibraryService::new(&mut conn);
        assert_eq!(service.selected().unwrap().unwrap().id, "a");
        assert!(service.remove("a").unwrap());
        assert!(service.selected().unwrap().is_none());
        assert_eq!(service.list().unwrap().len(), 1);
        assert!(service.scan("a").is_err());
        service.register("a", "A restored", &a, "later").unwrap();
        service
            .record_file("a", "f", Path::new("song.mp3"), 4, 43)
            .unwrap();
        assert!(
            service
                .record_file("b", "f", Path::new("other.mp3"), 1, 1)
                .is_err()
        );
    }
    let stored: (i64, String, i64) = conn
        .query_row(
            "SELECT size,modified_at,missing FROM files WHERE id='f'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(stored, (4, "43".into(), 0));
}

#[test]
fn upgrades_version_one_database() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE libraries(id TEXT PRIMARY KEY, name TEXT NOT NULL, root_path TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL);
         INSERT INTO libraries VALUES('x','X','/x','now');
         CREATE TABLE files(
             id TEXT PRIMARY KEY,
             library_id TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
             path TEXT NOT NULL,
             size INTEGER NOT NULL,
             modified_at TEXT,
             missing INTEGER NOT NULL DEFAULT 0 CHECK(missing IN (0,1)),
             UNIQUE(library_id,path)
         );
         CREATE TABLE operation_batches(id TEXT PRIMARY KEY, library_id TEXT NOT NULL, state TEXT NOT NULL, created_at TEXT NOT NULL);
         CREATE TABLE operations (
             id TEXT PRIMARY KEY,
             batch_id TEXT NOT NULL REFERENCES operation_batches(id) ON DELETE CASCADE,
             file_id TEXT REFERENCES files(id),
             producer_id TEXT REFERENCES producers(id),
             operation_json TEXT NOT NULL,
             review_status TEXT NOT NULL,
             execution_status TEXT NOT NULL
         );
         CREATE TABLE operation_history (
             id TEXT PRIMARY KEY,
             operation_id TEXT NOT NULL REFERENCES operations(id),
             event TEXT NOT NULL,
             details_json TEXT NOT NULL,
             created_at TEXT NOT NULL
         );
         PRAGMA user_version=1;",
    )
    .unwrap();
    tagwise_database::migrate(&mut conn).unwrap();
    let service = LibraryService::new(&mut conn);
    assert_eq!(service.list().unwrap()[0].id, "x");
}
