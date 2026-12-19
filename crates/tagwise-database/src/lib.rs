//! SQLite persistence and versioned schema migrations for TagWise.
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::path::Path;
use thiserror::Error;

const SCHEMA_VERSION: i64 = 1;

#[derive(Debug, Error)]
pub enum DatabaseError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database schema version {found} is newer than supported version {supported}")]
    NewerSchema { found: i64, supported: i64 },
}

pub type Result<T> = std::result::Result<T, DatabaseError>;

/// Open a database, apply connection pragmas, and migrate it to the latest schema.
pub fn open(path: impl AsRef<Path>) -> Result<Connection> {
    let mut conn = Connection::open(path)?;
    configure(&conn)?;
    migrate(&mut conn)?;
    Ok(conn)
}

/// Open an in-memory database for tests and ephemeral use.
pub fn open_in_memory() -> Result<Connection> {
    let mut conn = Connection::open_in_memory()?;
    configure(&conn)?;
    migrate(&mut conn)?;
    Ok(conn)
}

fn configure(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    // SQLite's in-memory databases cannot use WAL; persistent databases can.
    if conn.path().is_some() {
        conn.pragma_update(None, "journal_mode", "WAL")?;
    }
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(())
}

/// Apply all migrations atomically. User version tracks the applied migration number.
pub fn migrate(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(DatabaseError::NewerSchema {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    if version == 0 {
        let tx = conn.transaction()?;
        create_schema(&tx)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    }
    Ok(())
}

fn create_schema(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(r#"
      CREATE TABLE libraries (id TEXT PRIMARY KEY, name TEXT NOT NULL, root_path TEXT NOT NULL UNIQUE, created_at TEXT NOT NULL);
      CREATE TABLE files (id TEXT PRIMARY KEY, library_id TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE, path TEXT NOT NULL, size INTEGER NOT NULL, modified_at TEXT, missing INTEGER NOT NULL DEFAULT 0 CHECK(missing IN (0,1)), UNIQUE(library_id,path));
      CREATE INDEX files_library_idx ON files(library_id);
      CREATE TABLE file_metadata (file_id TEXT PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE, snapshot_json TEXT NOT NULL, captured_at TEXT NOT NULL);
      CREATE TABLE producers (id TEXT PRIMARY KEY, name TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1)), version TEXT NOT NULL);
      CREATE TABLE producer_arguments (producer_id TEXT NOT NULL REFERENCES producers(id) ON DELETE CASCADE, name TEXT NOT NULL, value_json TEXT NOT NULL, PRIMARY KEY(producer_id,name));
      CREATE TABLE producer_order (producer_id TEXT PRIMARY KEY REFERENCES producers(id) ON DELETE CASCADE, position INTEGER NOT NULL UNIQUE);
      CREATE TABLE operation_batches (id TEXT PRIMARY KEY, library_id TEXT NOT NULL REFERENCES libraries(id), state TEXT NOT NULL, created_at TEXT NOT NULL);
      CREATE TABLE operations (id TEXT PRIMARY KEY, batch_id TEXT NOT NULL REFERENCES operation_batches(id) ON DELETE CASCADE, file_id TEXT REFERENCES files(id), producer_id TEXT REFERENCES producers(id), operation_json TEXT NOT NULL, review_status TEXT NOT NULL, execution_status TEXT NOT NULL);
      CREATE TABLE operation_history (id TEXT PRIMARY KEY, operation_id TEXT NOT NULL REFERENCES operations(id), event TEXT NOT NULL, details_json TEXT NOT NULL, created_at TEXT NOT NULL);
      CREATE TABLE backups (id TEXT PRIMARY KEY, operation_id TEXT REFERENCES operations(id), path TEXT NOT NULL, checksum TEXT, created_at TEXT NOT NULL, retained INTEGER NOT NULL DEFAULT 1 CHECK(retained IN (0,1)));
      CREATE TABLE settings (key TEXT PRIMARY KEY, value_json TEXT NOT NULL);
    "#)?;
    Ok(())
}

/// Insert a library and its initial file rows atomically; any invalid row rolls back the entire operation.
pub fn insert_library_with_files(
    conn: &mut Connection,
    id: &str,
    name: &str,
    root: &str,
    created: &str,
    files: &[(&str, &str, i64)],
) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO libraries(id,name,root_path,created_at) VALUES (?1,?2,?3,?4)",
        params![id, name, root, created],
    )?;
    for (file_id, path, size) in files {
        tx.execute(
            "INSERT INTO files(id,library_id,path,size) VALUES (?1,?2,?3,?4)",
            params![file_id, id, path, size],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Look up a registered library by its stable identifier.
pub fn library(conn: &Connection, id: &str) -> Result<Option<(String, String, String)>> {
    Ok(conn
        .query_row(
            "SELECT name,root_path,created_at FROM libraries WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_and_enforces_foreign_keys() {
        let conn = open_in_memory().unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(
            conn.pragma_query_value::<i64, _>(None, "foreign_keys", |r| r.get(0))
                .unwrap(),
            1
        );
        assert!(
            conn.execute(
                "INSERT INTO files(id,library_id,path,size) VALUES ('f','missing','p',0)",
                []
            )
            .is_err()
        );
    }

    #[test]
    fn persists_after_reopen_and_rolls_back_multi_step_failure() {
        let path = std::env::temp_dir().join(format!("tagwise-db-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let mut conn = open(&path).unwrap();
            assert!(
                insert_library_with_files(
                    &mut conn,
                    "l",
                    "Music",
                    "/music",
                    "now",
                    &[("f1", "a.mp3", 7), ("f2", "a.mp3", 8)]
                )
                .is_err()
            );
            assert_eq!(library(&conn, "l").unwrap(), None);
            insert_library_with_files(
                &mut conn,
                "l",
                "Music",
                "/music",
                "now",
                &[("f1", "a.mp3", 7)],
            )
            .unwrap();
        }
        let conn = open(&path).unwrap();
        assert_eq!(library(&conn, "l").unwrap().unwrap().0, "Music");
        drop(conn);
        let _ = std::fs::remove_file(path);
    }
}
