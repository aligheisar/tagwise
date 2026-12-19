//! SQLite persistence and versioned schema migrations for TagWise.
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::path::Path;
use thiserror::Error;

const SCHEMA_VERSION: i64 = 2;

#[derive(Debug, Error)]
pub enum DatabaseError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database schema version {found} is newer than supported version {supported}")]
    NewerSchema { found: i64, supported: i64 },
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Invalid(String),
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
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()?;
    }
    if version < 2 {
        let tx = conn.transaction()?;
        tx.execute_batch("ALTER TABLE libraries ADD COLUMN active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1));")?;
        tx.pragma_update(None, "user_version", 2)?;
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

/// A registered library. Removed libraries remain in storage to preserve history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredLibrary {
    pub id: String,
    pub name: String,
    pub root: String,
    pub created_at: String,
}

/// Application service for registration, selection and filesystem discovery.
pub struct LibraryService<'a> {
    conn: &'a mut Connection,
}

impl<'a> LibraryService<'a> {
    pub fn new(conn: &'a mut Connection) -> Self {
        Self { conn }
    }

    /// Register a canonical, existing directory. IDs and creation timestamps are
    /// supplied by the caller. A previously removed root can be restored using
    /// its original ID, preserving its file and history references.
    pub fn register(
        &mut self,
        id: &str,
        name: &str,
        root: &Path,
        created_at: &str,
    ) -> Result<RegisteredLibrary> {
        if [id, name, created_at].iter().any(|v| v.trim().is_empty()) {
            return Err(DatabaseError::Invalid(
                "library ID, name and creation time must be nonempty".into(),
            ));
        }
        let root = tagwise_filesystem::normalize_root(root)?;
        let root = root
            .to_str()
            .ok_or_else(|| DatabaseError::Invalid("library root must be UTF-8".into()))?;
        let existing: Option<(String, bool)> = self
            .conn
            .query_row(
                "SELECT id, active FROM libraries WHERE root_path=?1",
                [root],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match existing {
            Some((old_id, false)) if old_id == id => { self.conn.execute("UPDATE libraries SET active=1, name=?1 WHERE id=?2", params![name, id])?; }
            Some(_) => return Err(DatabaseError::Invalid("library root is already registered or belongs to a removed library with a different ID".into())),
            None => { self.conn.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES (?1,?2,?3,?4)", params![id,name,root,created_at])?; }
        }
        self.get(id)?
            .ok_or_else(|| DatabaseError::Invalid("registered library disappeared".into()))
    }

    pub fn list(&self) -> Result<Vec<RegisteredLibrary>> {
        let mut statement = self.conn.prepare(
            "SELECT id,name,root_path,created_at FROM libraries WHERE active=1 ORDER BY name,id",
        )?;
        let rows = statement.query_map([], |r| {
            Ok(RegisteredLibrary {
                id: r.get(0)?,
                name: r.get(1)?,
                root: r.get(2)?,
                created_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn get(&self, id: &str) -> Result<Option<RegisteredLibrary>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id,name,root_path,created_at FROM libraries WHERE id=?1 AND active=1",
                [id],
                |r| {
                    Ok(RegisteredLibrary {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        root: r.get(2)?,
                        created_at: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Select an active library and persist the choice across restarts.
    pub fn select(&mut self, id: &str) -> Result<()> {
        if self.get(id)?.is_none() {
            return Err(DatabaseError::Invalid("library is not registered".into()));
        }
        self.conn.execute("INSERT INTO settings(key,value_json) VALUES ('selected_library',json_quote(?1)) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json", [id])?;
        Ok(())
    }

    pub fn selected(&self) -> Result<Option<RegisteredLibrary>> {
        let id: Option<String> = self
            .conn
            .query_row(
                "SELECT json_extract(value_json,'$') FROM settings WHERE key='selected_library'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => self.get(&id),
            None => Ok(None),
        }
    }

    /// Unregister without deleting the library, files, or history.
    pub fn remove(&mut self, id: &str) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE libraries SET active=0 WHERE id=?1 AND active=1",
            [id],
        )?;
        tx.execute(
            "DELETE FROM settings WHERE key='selected_library' AND json_extract(value_json,'$')=?1",
            [id],
        )?;
        tx.commit()?;
        Ok(changed != 0)
    }

    /// Store inexpensive attributes for an identified file. Paths are relative
    /// UTF-8 paths, and an existing ID is never reassigned to another file.
    pub fn record_file(
        &mut self,
        library_id: &str,
        file_id: &str,
        relative: &Path,
        size: u64,
        modified_unix_nanos: i64,
    ) -> Result<()> {
        if file_id.trim().is_empty() {
            return Err(DatabaseError::Invalid("file ID must be nonempty".into()));
        }
        let library = self
            .get(library_id)?
            .ok_or_else(|| DatabaseError::Invalid("library is not registered".into()))?;
        tagwise_filesystem::validate_target(Path::new(&library.root), relative)?;
        let path = relative
            .to_str()
            .ok_or_else(|| DatabaseError::Invalid("file path must be UTF-8".into()))?;
        let size = i64::try_from(size)
            .map_err(|_| DatabaseError::Invalid("file size exceeds SQLite integer range".into()))?;
        self.conn.execute("INSERT INTO files(id,library_id,path,size,modified_at,missing) VALUES (?1,?2,?3,?4,?5,0) ON CONFLICT(id) DO UPDATE SET size=excluded.size,modified_at=excluded.modified_at,missing=0 WHERE files.library_id=excluded.library_id AND files.path=excluded.path", params![file_id,library_id,path,size,modified_unix_nanos.to_string()])
            .and_then(|n| if n == 0 { Err(rusqlite::Error::QueryReturnedNoRows) } else { Ok(n) })?;
        Ok(())
    }

    /// Mark a known file missing without deleting its identity or history.
    /// Call only after a complete scan or another authoritative check.
    pub fn mark_missing(&mut self, library_id: &str, file_id: &str) -> Result<bool> {
        if self.get(library_id)?.is_none() {
            return Err(DatabaseError::Invalid("library is not registered".into()));
        }
        Ok(self.conn.execute(
            "UPDATE files SET missing=1 WHERE library_id=?1 AND id=?2",
            params![library_id, file_id],
        )? != 0)
    }

    /// Scan a registered library. This read-only operation does not change the index.
    pub fn scan(&self, id: &str) -> Result<tagwise_filesystem::ScanResult> {
        let library = self
            .get(id)?
            .ok_or_else(|| DatabaseError::Invalid("library is not registered".into()))?;
        Ok(tagwise_filesystem::scan(Path::new(&library.root))?)
    }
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
