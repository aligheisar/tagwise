//! SQLite persistence and versioned schema migrations for TagWise.
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::path::Path;
use thiserror::Error;

pub mod review_store;

#[cfg(target_os = "linux")]
mod scan_io;

const SCHEMA_VERSION: i64 = 23;
const TAG_INDEX_FIELD_SET_VERSION: i64 = 2;

#[derive(Debug, Error)]
pub enum DatabaseError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("database schema version {found} is newer than supported version {supported}")]
    NewerSchema { found: i64, supported: i64 },
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    ScanMetadata(#[from] tagwise_metadata::MetadataError),
    #[error("scan cancelled")]
    ScanCancelled,
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, DatabaseError>;

/// Open a database, apply connection pragmas, and migrate it to the latest schema.
pub fn open(path: impl AsRef<Path>) -> Result<Connection> {
    let mut conn = Connection::open(path)?;
    configure(&conn)?;
    migrate(&mut conn)?;
    reclaim_index_space(&conn)?;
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
    // The applying marker must reach durable storage before a filesystem edit.
    conn.pragma_update(None, "synchronous", "FULL")?;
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
    if version < 3 {
        let tx = conn.transaction()?;
        tx.execute_batch("CREATE TABLE file_content_hashes (file_id TEXT PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE, content_hash TEXT NOT NULL);")?;
        tx.pragma_update(None, "user_version", 3)?;
        tx.commit()?;
    }
    if version < 4 {
        let tx = conn.transaction()?;
        tx.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS one_applying_batch_per_library ON operation_batches(library_id) WHERE state='applying';")?;
        tx.pragma_update(None, "user_version", 4)?;
        tx.commit()?;
    }
    if version < 5 {
        let tx = conn.transaction()?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS library_root_identities (library_id TEXT PRIMARY KEY REFERENCES libraries(id) ON DELETE CASCADE, device TEXT NOT NULL, inode TEXT NOT NULL);")?;
        let roots: Vec<(String, String)> = {
            let mut statement = tx.prepare("SELECT id,root_path FROM libraries")?;
            let rows = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (id, root) in roots {
            if let Ok(Some((device, inode))) = root_identity(Path::new(&root)) {
                tx.execute("INSERT OR IGNORE INTO library_root_identities(library_id,device,inode) VALUES (?1,?2,?3)", params![id,device.to_string(),inode.to_string()])?;
            }
        }
        tx.pragma_update(None, "user_version", 5)?;
        tx.commit()?;
    }
    if version < 6 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS operation_checkpoints (
            operation_id TEXT PRIMARY KEY REFERENCES operations(id) ON DELETE CASCADE,
            installed_state TEXT NOT NULL
        );",
        )?;
        tx.pragma_update(None, "user_version", 6)?;
        tx.commit()?;
    }
    if version < 7 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS operation_undos (
            inverse_id TEXT PRIMARY KEY REFERENCES operations(id),
            original_id TEXT NOT NULL REFERENCES operations(id),
            CHECK (inverse_id <> original_id)
        );",
        )?;
        tx.pragma_update(None, "user_version", 7)?;
        tx.commit()?;
    }
    if version < 8 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS move_checkpoints (
            operation_id TEXT PRIMARY KEY REFERENCES operations(id) ON DELETE CASCADE,
            device TEXT NOT NULL, inode TEXT NOT NULL
        );",
        )?;
        tx.pragma_update(None, "user_version", 8)?;
        tx.commit()?;
    }
    if version < 9 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS recoverable_attempts (
            operation_id TEXT PRIMARY KEY REFERENCES operations(id) ON DELETE CASCADE
        );",
        )?;
        tx.pragma_update(None, "user_version", 9)?;
        tx.commit()?;
    }
    if version < 10 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS file_tag_index (
                file_id TEXT PRIMARY KEY REFERENCES file_metadata(file_id) ON DELETE CASCADE,
                tags_json TEXT NOT NULL,
                artwork_count INTEGER NOT NULL
            );",
        )?;
        let has_metadata: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='file_metadata' AND type='table')",
            [],
            |row| row.get(0),
        )?;
        if has_metadata {
            tx.execute_batch(
                "INSERT OR IGNORE INTO file_tag_index(file_id, tags_json, artwork_count)
                 SELECT file_id, json_extract(snapshot_json, '$.tags'),
                        json_array_length(snapshot_json, '$.artwork')
                 FROM file_metadata
                 WHERE json_valid(snapshot_json);",
            )?;
        }
        tx.pragma_update(None, "user_version", 10)?;
        tx.commit()?;
    }
    if version < 11 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS operation_batch_notices (
                batch_id TEXT PRIMARY KEY REFERENCES operation_batches(id) ON DELETE CASCADE,
                notices_json TEXT NOT NULL
            );",
        )?;
        let has_tag_index_version: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('file_tag_index') WHERE name IN ('includes_release_type', 'field_set_version'))",
            [],
            |row| row.get(0),
        )?;
        if !has_tag_index_version {
            tx.execute_batch(
                "ALTER TABLE file_tag_index ADD COLUMN includes_release_type INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        tx.pragma_update(None, "user_version", 11)?;
        tx.commit()?;
    }
    if version < 12 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS replaced_root_batches (
                batch_id TEXT PRIMARY KEY REFERENCES operation_batches(id) ON DELETE CASCADE
            );",
        )?;
        tx.pragma_update(None, "user_version", 12)?;
        tx.commit()?;
    }
    if version < 13 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS generated_move_folders (
                library_id TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
                path TEXT NOT NULL,
                device TEXT NOT NULL,
                inode TEXT NOT NULL,
                PRIMARY KEY (library_id, path)
            );",
        )?;
        tx.pragma_update(None, "user_version", 13)?;
        tx.commit()?;
    }
    if version < 14 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS retired_file_paths (
                file_id TEXT PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
                original_path TEXT NOT NULL
            );",
        )?;
        tx.pragma_update(None, "user_version", 14)?;
        tx.commit()?;
    }
    if version < 15 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS metadata_undo (
                operation_id TEXT PRIMARY KEY REFERENCES operations(id) ON DELETE CASCADE,
                id3v1_footer BLOB
            );",
        )?;
        tx.pragma_update(None, "user_version", 15)?;
        tx.commit()?;
    }
    if version < 16 {
        let tx = conn.transaction()?;
        let has_legacy_version: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('file_tag_index') WHERE name='includes_release_type')",
            [],
            |row| row.get(0),
        )?;
        if has_legacy_version {
            tx.execute_batch(
                "ALTER TABLE file_tag_index RENAME COLUMN includes_release_type TO field_set_version;",
            )?;
        }
        tx.pragma_update(None, "user_version", 16)?;
        tx.commit()?;
    }
    if version < 17 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS operations_batch_idx ON operations(batch_id);
             CREATE INDEX IF NOT EXISTS operation_history_operation_idx ON operation_history(operation_id);
             CREATE INDEX IF NOT EXISTS operations_file_idx ON operations(file_id) WHERE file_id IS NOT NULL;",
        )?;
        tx.pragma_update(None, "user_version", 17)?;
        tx.commit()?;
    }
    if version < 18 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS operation_undos_original_idx ON operation_undos(original_id);",
        )?;
        tx.pragma_update(None, "user_version", 18)?;
        tx.commit()?;
    }
    if version < 19 {
        let tx = conn.transaction()?;
        review_store::migrate(&tx)?;
        tx.pragma_update(None, "user_version", 19)?;
        tx.commit()?;
    }
    if version < 20 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "ALTER TABLE review_positions RENAME TO old_review_positions;
             CREATE TABLE review_positions (
                 batch_id TEXT NOT NULL REFERENCES review_sessions(batch_id) ON DELETE CASCADE,
                 revision INTEGER NOT NULL, generation INTEGER NOT NULL, turn INTEGER,
                 PRIMARY KEY(batch_id,revision,generation)
             );
             INSERT INTO review_positions SELECT * FROM old_review_positions;
             DROP TABLE old_review_positions;",
        )?;
        tx.pragma_update(None, "user_version", 20)?;
        tx.commit()?;
    }
    if version < 21 {
        let tx = conn.transaction()?;
        let has_scan_error: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('files') WHERE name='scan_error')",
            [],
            |row| row.get(0),
        )?;
        if !has_scan_error {
            tx.execute("ALTER TABLE files ADD COLUMN scan_error TEXT", [])?;
        }
        tx.pragma_update(None, "user_version", 21)?;
        tx.commit()?;
    }
    if version < 22 {
        let tx = conn.transaction()?;
        let has_stamp: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('files') WHERE name='scan_stamp')",
            [],
            |row| row.get(0),
        )?;
        if !has_stamp {
            tx.execute_batch(
                "ALTER TABLE files ADD COLUMN scan_stamp TEXT;
                              ALTER TABLE files ADD COLUMN scan_inode TEXT;",
            )?;
        }
        let has_metadata: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='file_metadata')",
            [],
            |row| row.get(0),
        )?;
        if has_metadata {
            // The tag index already contains the searchable metadata and cover
            // counts. Replace redundant snapshots without reading their blobs.
            let secure_delete: i64 =
                tx.pragma_query_value(None, "secure_delete", |row| row.get(0))?;
            tx.pragma_update(None, "secure_delete", "OFF")?;
            tx.execute(
                "UPDATE file_metadata SET snapshot_json='{}'
                 WHERE length(CAST(snapshot_json AS BLOB)) > 2
                   AND EXISTS(SELECT 1 FROM file_tag_index t WHERE t.file_id=file_metadata.file_id)",
                [],
            )?;
            tx.pragma_update(None, "secure_delete", secure_delete)?;
        }
        tx.pragma_update(None, "user_version", 22)?;
        tx.commit()?;
    }
    if version < 23 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS producer_last_runs (
                library_id TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
                producer_id TEXT NOT NULL REFERENCES producers(id) ON DELETE CASCADE,
                batch_id TEXT NOT NULL REFERENCES operation_batches(id) ON DELETE CASCADE,
                summary_json TEXT NOT NULL,
                PRIMARY KEY (library_id, producer_id)
            );",
        )?;
        tx.pragma_update(None, "user_version", 23)?;
        tx.commit()?;
    }
    Ok(())
}

fn reclaim_index_space(conn: &Connection) -> Result<()> {
    let free: u64 = conn.pragma_query_value(None, "freelist_count", |row| row.get(0))?;
    if free >= 16_384 {
        let total: u64 = conn.pragma_query_value(None, "page_count", |row| row.get(0))?;
        if free > total / 2 {
            conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
        }
    }
    Ok(())
}

/// Capture an existing canonical root's stable filesystem identity when the
/// platform supports it. A missing or redirected legacy root is not bound.
fn root_identity(path: &Path) -> std::io::Result<Option<(u64, u64)>> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_type().is_symlink() || std::fs::canonicalize(path)? != path {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "library root is not a canonical directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Some((meta.dev(), meta.ino())))
    }
    #[cfg(not(unix))]
    {
        Ok(None)
    }
}

/// Return the root identity recorded at registration or migration.
pub fn registered_root_identity(conn: &Connection, library_id: &str) -> Result<Option<(u64, u64)>> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT device,inode FROM library_root_identities WHERE library_id=?1",
            [library_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(device, inode)| {
        Ok((
            device
                .parse()
                .map_err(|e: std::num::ParseIntError| DatabaseError::Invalid(e.to_string()))?,
            inode
                .parse()
                .map_err(|e: std::num::ParseIntError| DatabaseError::Invalid(e.to_string()))?,
        ))
    })
    .transpose()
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

pub fn active_library(conn: &Connection, id: &str) -> Result<Option<RegisteredLibrary>> {
    Ok(conn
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
        let identity = root_identity(Path::new(root))?;
        let tx = self.conn.transaction()?;
        let existing: Option<(String, bool)> = tx
            .query_row(
                "SELECT id, active FROM libraries WHERE root_path=?1",
                [root],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match existing {
            Some((old_id, false)) if old_id == id => { tx.execute("UPDATE libraries SET active=1, name=?1 WHERE id=?2", params![name, id])?; }
            Some(_) => return Err(DatabaseError::Invalid("library root is already registered or belongs to a removed library with a different ID".into())),
            None => { tx.execute("INSERT INTO libraries(id,name,root_path,created_at) VALUES (?1,?2,?3,?4)", params![id,name,root,created_at])?; }
        }
        if let Some((device, inode)) = identity {
            // A restored registration retains its prior binding until a scan
            // indexes the current directory and retires the old batches.
            tx.execute("INSERT OR IGNORE INTO library_root_identities(library_id,device,inode) VALUES (?1,?2,?3)", params![id,device.to_string(),inode.to_string()])?;
        }
        tx.commit()?;
        self.get(id)?
            .ok_or_else(|| DatabaseError::Invalid("registered library disappeared".into()))
    }

    /// Open an existing directory, registering or restoring it when needed.
    pub fn open_folder(&mut self, path: &Path) -> Result<RegisteredLibrary> {
        let library = self.register_folder(path)?;
        self.select(&library.id)?;
        Ok(library)
    }

    /// Register a folder without changing the user’s selected library.
    pub fn register_folder(&mut self, path: &Path) -> Result<RegisteredLibrary> {
        let root = tagwise_filesystem::normalize_root(path)?;
        let root_text = root
            .to_str()
            .ok_or_else(|| DatabaseError::Invalid("library root must be UTF-8".into()))?;
        let existing: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT id,name FROM libraries WHERE root_path=?1",
                [root_text],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (id, name) = match existing {
            Some((id, name)) => {
                if let Some(library) = self.get(&id)? {
                    return Ok(library);
                }
                (id, name)
            }
            None => {
                let id = self
                    .conn
                    .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
                let name = root
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(root_text);
                (id, name.to_owned())
            }
        };
        let timestamp: String =
            self.conn
                .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
                    row.get(0)
                })?;
        self.register(&id, &name, &root, &timestamp)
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
        active_library(self.conn, id)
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
        let applying: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM operation_batches WHERE library_id=?1 AND state='applying')", [id], |r| r.get(0))?;
        if applying {
            return Err(DatabaseError::Invalid(
                "cannot remove a library with an applying batch".into(),
            ));
        }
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

/// Progress emitted during a synchronization. Only `Finished` indicates a commit.
#[derive(Debug)]
pub enum SyncEvent {
    Discovered(usize),
    Reading(std::path::PathBuf),
    Processed(usize),
    Finished {
        indexed: usize,
        unchanged: usize,
        missing: usize,
        failed: usize,
    },
    Error(String),
}

/// Index a library atomically, recording unreadable files alongside successful reads.
pub fn synchronize(
    conn: &mut Connection,
    library_id: &str,
    metadata: &(impl tagwise_metadata::MetadataStore + Sync),
    event: impl FnMut(SyncEvent),
) -> Result<()> {
    synchronize_cancellable(conn, library_id, metadata, 1, || false, event)
}

/// Check whether cached paths refer to the current registered root directory.
pub fn library_root_matches_index(conn: &Connection, library: &RegisteredLibrary) -> Result<bool> {
    Ok(registered_root_identity(conn, &library.id)? == root_identity(Path::new(&library.root))?)
}

/// Check whether the saved index matches the library's file attributes.
pub fn library_index_is_current(conn: &Connection, library: &RegisteredLibrary) -> Result<bool> {
    let root = Path::new(&library.root);
    let identity = root_identity(root)?;
    if registered_root_identity(conn, &library.id)? != identity {
        return Ok(false);
    }
    let scan = tagwise_filesystem::scan(root)?;
    Ok(discovery_matches_index(conn, library, &scan, &|| false)?
        && root_identity(root)? == identity)
}

fn discovery_matches_index(
    conn: &Connection,
    library: &RegisteredLibrary,
    scan: &tagwise_filesystem::ScanResult,
    cancelled: &impl Fn() -> bool,
) -> Result<bool> {
    let root = Path::new(&library.root);
    let count: usize = conn.query_row(
        "SELECT count(*) FROM files WHERE library_id=?1 AND missing=0",
        [&library.id],
        |row| row.get(0),
    )?;
    if !scan.errors.is_empty() || scan.files.len() != count {
        return Ok(false);
    }
    let mut matches_index = conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM files f
         JOIN file_tag_index t ON t.file_id=f.id
         LEFT JOIN file_content_hashes h ON h.file_id=f.id
         WHERE f.library_id=?1 AND f.path=?2 AND f.size=?3 AND f.modified_at=?4
         AND f.missing=0 AND f.scan_error IS NULL AND t.field_set_version=?5
         AND ((f.scan_stamp IS NULL AND h.content_hash IS NOT NULL) OR f.scan_stamp=?6))",
    )?;
    for file in &scan.files {
        if cancelled() {
            return Err(DatabaseError::ScanCancelled);
        }
        let Some(path) = file.path.strip_prefix(root).ok().and_then(Path::to_str) else {
            return Ok(false);
        };
        let Ok(size) = i64::try_from(file.size) else {
            return Ok(false);
        };
        let modified = unix_nanos(file.modified)?.to_string();
        if !matches_index.query_row(
            params![
                library.id,
                path,
                size,
                modified,
                TAG_INDEX_FIELD_SET_VERSION,
                file_stamp(&file.metadata).map(|stamp| stamp.version)
            ],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn synchronize_cancellable(
    conn: &mut Connection,
    library_id: &str,
    metadata: &(impl tagwise_metadata::MetadataStore + Sync),
    concurrency: usize,
    cancelled: impl Fn() -> bool + Sync,
    mut event: impl FnMut(SyncEvent),
) -> Result<()> {
    report_scan_result(
        synchronize_inner(
            conn,
            library_id,
            ScanMetadata::Full(metadata),
            concurrency,
            false,
            &cancelled,
            &mut event,
        ),
        &mut event,
    )
    .map(|_| ())
}

/// Check and, if stale, synchronize using the same filesystem discovery.
/// Returns whether a synchronization committed.
pub fn synchronize_if_stale(
    conn: &mut Connection,
    library_id: &str,
    metadata: &(impl tagwise_metadata::MetadataStore + Sync),
    concurrency: usize,
    cancelled: impl Fn() -> bool + Sync,
    mut event: impl FnMut(SyncEvent),
) -> Result<bool> {
    report_scan_result(
        synchronize_inner(
            conn,
            library_id,
            ScanMetadata::Full(metadata),
            concurrency,
            true,
            &cancelled,
            &mut event,
        ),
        &mut event,
    )
}

/// Scan the application library with deferred content hashing where a precise
/// file identity is available. Other files use the eager verification path.
pub fn synchronize_library(
    conn: &mut Connection,
    library_id: &str,
    concurrency: usize,
    only_if_stale: bool,
    cancelled: impl Fn() -> bool + Sync,
    mut event: impl FnMut(SyncEvent),
) -> Result<bool> {
    report_scan_result(
        synchronize_inner(
            conn,
            library_id,
            ScanMetadata::Summary,
            concurrency,
            only_if_stale,
            &cancelled,
            &mut event,
        ),
        &mut event,
    )
}

enum ScanMetadata<'a> {
    Full(&'a (dyn tagwise_metadata::MetadataStore + Sync)),
    Summary,
}

fn report_scan_result(result: Result<bool>, event: &mut impl FnMut(SyncEvent)) -> Result<bool> {
    if let Err(error) = &result {
        event(SyncEvent::Error(error.to_string()));
    }
    result
}

struct ScanInput<'a> {
    file: &'a tagwise_filesystem::DiscoveredFile,
    path: &'a str,
    id: Option<String>,
    size: i64,
    modified: String,
    current: bool,
    stamp: Option<FileStamp>,
    missing: bool,
}

fn scan_input<'a>(
    tx: &Transaction<'_>,
    root: &Path,
    library_id: &str,
    file: &'a tagwise_filesystem::DiscoveredFile,
    compact: bool,
) -> Result<ScanInput<'a>> {
    let path = file
        .path
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .ok_or_else(|| DatabaseError::Invalid("file path must be relative and UTF-8".into()))?;
    let size = i64::try_from(file.size)
        .map_err(|_| DatabaseError::Invalid("file size exceeds SQLite integer range".into()))?;
    let modified = unix_nanos(file.modified)?.to_string();
    tx.prepare_cached("INSERT INTO sync_seen(path) VALUES (?1)")?
        .execute([path])?;
    let stamp = if compact {
        file_stamp(&file.metadata)
    } else {
        None
    };
    let current: Option<(String, bool, bool)> = tx
        .prepare_cached(
            "SELECT f.id, COALESCE(f.scan_error IS NULL AND f.size=?3 AND f.modified_at=?4
           AND t.field_set_version=?5 AND
           ((f.scan_stamp IS NULL AND h.content_hash IS NOT NULL) OR f.scan_stamp=?6), 0), f.missing
         FROM files f LEFT JOIN file_tag_index t ON t.file_id=f.id
         LEFT JOIN file_content_hashes h ON h.file_id=f.id WHERE f.library_id=?1 AND f.path=?2",
        )?
        .query_row(
            params![
                library_id,
                path,
                size,
                modified,
                TAG_INDEX_FIELD_SET_VERSION,
                stamp.as_ref().map(|s| &s.version)
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (id, current, missing) = match current {
        Some((id, current, missing)) => (Some(id), current, missing),
        None => (None, false, false),
    };
    Ok(ScanInput {
        file,
        path,
        id,
        size,
        modified,
        current,
        stamp,
        missing,
    })
}

struct IndexedMetadata {
    snapshot_json: String,
    tags_json: String,
    artwork_count: usize,
    hash: Option<String>,
}

fn read_scan_input(
    input: &ScanInput<'_>,
    metadata: &ScanMetadata<'_>,
    cancelled: &impl Fn() -> bool,
) -> Result<Option<IndexedMetadata>> {
    if cancelled() {
        return Err(DatabaseError::ScanCancelled);
    }
    let file = input.file;
    if input.current {
        check_scan_file(input, &std::fs::symlink_metadata(&file.path)?)?;
        return Ok(None);
    }
    let mut audio = std::fs::File::open(&file.path)?;
    #[cfg(target_os = "linux")]
    if input.stamp.is_some() {
        let _ = rustix::fs::fadvise(&audio, 0, None, rustix::fs::Advice::Random);
    }
    let before = audio.metadata()?;
    check_scan_file(input, &before)?;
    check_scan_file(input, &std::fs::symlink_metadata(&file.path)?)?;
    let hash = if input.stamp.is_none() {
        Some(hash_file(&mut audio, cancelled)?)
    } else {
        None
    };
    let summary = match metadata {
        ScanMetadata::Full(metadata) => metadata.read(&file.path).map(|snapshot| {
            let count = snapshot.artwork.len();
            let json = serde_json::to_string(&snapshot);
            (snapshot.tags, count, json)
        }),
        ScanMetadata::Summary => tagwise_metadata::LoftyMetadata
            .read_summary(&mut audio)
            .map(|(tags, count)| (tags, count, Ok("{}".to_owned()))),
    };
    let after = std::fs::symlink_metadata(&file.path)?;
    check_scan_file(input, &after)?;

    // A precise Unix change time detects writes even when a writer restores
    // the modification time. Check both the open inode and the indexed path.
    #[cfg(unix)]
    let verified = {
        use std::os::unix::fs::MetadataExt;
        let identity = |state: &std::fs::Metadata| {
            (state.dev(), state.ino(), state.ctime(), state.ctime_nsec())
        };
        if identity(&before) != identity(&audio.metadata()?)
            || identity(&before) != identity(&after)
        {
            return Err(file_changed_during_scan(file));
        }
        before.ctime_nsec() != 0
    };
    #[cfg(not(unix))]
    let verified = false;

    if !verified {
        let mut current = std::fs::File::open(&file.path)?;
        if Some(hash_file(&mut current, cancelled)?) != hash {
            return Err(file_changed_during_scan(file));
        }
        ensure_unchanged(file, &std::fs::symlink_metadata(&file.path)?)?;
    }
    let (tags, artwork_count, snapshot_json) = summary?;
    Ok(Some(IndexedMetadata {
        snapshot_json: snapshot_json.map_err(|e| DatabaseError::Invalid(e.to_string()))?,
        tags_json: serde_json::to_string(&tags)
            .map_err(|e| DatabaseError::Invalid(e.to_string()))?,
        artwork_count,
        hash,
    }))
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    version: String,
    inode: Option<String>,
}

#[cfg(unix)]
fn file_stamp(metadata: &std::fs::Metadata) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    if metadata.ctime_nsec() == 0 {
        return None;
    }
    let device = metadata.dev();
    let inode = metadata.ino();
    let created = metadata
        .created()
        .ok()
        .and_then(|time| unix_nanos(time).ok());
    Some(FileStamp {
        version: format!(
            "{device}:{inode}:{created:?}:{}:{}",
            metadata.ctime(),
            metadata.ctime_nsec()
        ),
        inode: created.map(|created| format!("{device}:{inode}:{created}")),
    })
}

#[cfg(not(unix))]
fn file_stamp(_: &std::fs::Metadata) -> Option<FileStamp> {
    None
}

fn check_scan_file(input: &ScanInput<'_>, current: &std::fs::Metadata) -> Result<()> {
    ensure_unchanged(input.file, current)?;
    if input.stamp.is_some() && input.stamp != file_stamp(current) {
        return Err(file_changed_during_scan(input.file));
    }
    Ok(())
}

fn synchronize_inner(
    conn: &mut Connection,
    library_id: &str,
    metadata: ScanMetadata<'_>,
    concurrency: usize,
    only_if_stale: bool,
    cancelled: &(impl Fn() -> bool + Sync),
    event: &mut impl FnMut(SyncEvent),
) -> Result<bool> {
    let library = active_library(conn, library_id)?
        .ok_or_else(|| DatabaseError::Invalid("library is not registered".into()))?;
    let root = Path::new(&library.root);
    let identity = root_identity(root)?;
    let check_root = || -> Result<()> {
        if root_identity(root)? != identity {
            return Err(DatabaseError::Invalid(
                "library directory changed during scan".into(),
            ));
        }
        Ok(())
    };
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    check_root()?;
    if !active_library(&tx, library_id)?.is_some_and(|active| active.root == library.root) {
        return Err(DatabaseError::Invalid(
            "library registration changed during scan".into(),
        ));
    }
    let applying: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_batches WHERE library_id=?1 AND state='applying')",
        [library_id],
        |row| row.get(0),
    )?;
    if applying {
        return Err(DatabaseError::Invalid(
            "cannot scan while a batch requires completion or reconciliation".into(),
        ));
    }
    let discovery = std::time::Instant::now();
    let mut scan = tagwise_filesystem::scan_cancellable(root, cancelled)?
        .ok_or(DatabaseError::ScanCancelled)?;
    if let Some(error) = scan.errors.first() {
        return Err(DatabaseError::Invalid(format!(
            "scan failed at {}: {}",
            error.path.display(),
            error.error
        )));
    }
    tracing::info!(target: "tagwise::scan", library_id, files = scan.files.len(), duration_ms = discovery.elapsed().as_secs_f64() * 1000.0, "discovery finished");
    event(SyncEvent::Discovered(scan.files.len()));
    let indexing = std::time::Instant::now();
    let previous_identity = registered_root_identity(&tx, library_id)?;
    if only_if_stale
        && previous_identity == identity
        && discovery_matches_index(&tx, &library, &scan, cancelled)?
    {
        if cancelled() {
            return Err(DatabaseError::ScanCancelled);
        }
        check_root()?;
        return Ok(false);
    }
    if let Some((device, inode)) = identity
        && previous_identity != identity
    {
        if previous_identity.is_some() {
            tx.execute(
                "INSERT OR IGNORE INTO replaced_root_batches(batch_id)
                 SELECT id FROM operation_batches WHERE library_id=?1",
                [library_id],
            )?;
            tx.execute(
                "DELETE FROM generated_move_folders WHERE library_id=?1",
                [library_id],
            )?;
            tx.execute(
                "DELETE FROM file_content_hashes WHERE file_id IN (SELECT id FROM files WHERE library_id=?1)",
                [library_id],
            )?;
            tx.execute(
                "UPDATE files SET scan_stamp=NULL,scan_inode=NULL WHERE library_id=?1",
                [library_id],
            )?;
        }
        tx.execute(
            "INSERT INTO library_root_identities(library_id,device,inode) VALUES (?1,?2,?3)
             ON CONFLICT(library_id) DO UPDATE SET device=excluded.device,inode=excluded.inode",
            params![library_id, device.to_string(), inode.to_string()],
        )?;
    }
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS sync_seen(path TEXT PRIMARY KEY); DELETE FROM sync_seen; CREATE TEMP TABLE IF NOT EXISTS sync_new(id TEXT PRIMARY KEY); DELETE FROM sync_new;",
    )?;
    #[cfg(unix)]
    if matches!(metadata, ScanMetadata::Summary) {
        use std::os::unix::fs::MetadataExt;
        // Physical order keeps prefix reads local on rotational media.
        // Filesystems without extent discovery fall back to inode order.
        scan.files.sort_by_cached_key(|file| {
            #[cfg(target_os = "linux")]
            let block = if cancelled() {
                None
            } else {
                scan_io::first_block(&file.path)
            };
            #[cfg(not(target_os = "linux"))]
            let block: Option<u64> = None;
            (
                file.metadata.dev(),
                block.is_none(),
                block.unwrap_or_else(|| file.metadata.ino()),
            )
        });
    }
    let mut readers = None;
    let mut indexed = 0;
    let mut unchanged = 0;
    let mut failed = 0;
    let mut added_files = false;
    let workers = concurrency.clamp(1, 256);
    let batch_size = if matches!(metadata, ScanMetadata::Summary) {
        workers * 4
    } else {
        workers
    };
    for files in scan.files.chunks(batch_size) {
        if cancelled() {
            return Err(DatabaseError::ScanCancelled);
        }
        let inputs = files
            .iter()
            .map(|file| {
                scan_input(
                    &tx,
                    root,
                    library_id,
                    file,
                    matches!(metadata, ScanMetadata::Summary),
                )
            })
            .collect::<Result<Vec<_>>>()?;
        #[cfg(target_os = "linux")]
        if matches!(metadata, ScanMetadata::Summary) && inputs.len() > 1 {
            for input in inputs.iter().filter(|input| !input.current) {
                if cancelled() {
                    return Err(DatabaseError::ScanCancelled);
                }
                scan_io::prefetch_prefix(&input.file.path);
            }
        }
        for input in &inputs {
            if !input.current {
                event(SyncEvent::Reading(input.file.path.clone()));
            }
        }
        let results = if inputs.len() == 1 || inputs.iter().all(|input| input.current) {
            inputs
                .iter()
                .map(|input| read_scan_input(input, &metadata, cancelled))
                .collect::<Vec<_>>()
        } else {
            use rayon::prelude::*;

            let pool = match &readers {
                Some(pool) => pool,
                None => readers.insert(
                    rayon::ThreadPoolBuilder::new()
                        .num_threads(workers.min(scan.files.len()))
                        .thread_name(|index| format!("tagwise-scan-reader-{index}"))
                        .build()
                        .map_err(|error| DatabaseError::Invalid(error.to_string()))?,
                ),
            };
            pool.install(|| {
                inputs
                    .par_iter()
                    .map(|input| read_scan_input(input, &metadata, cancelled))
                    .collect()
            })
        };
        for (input, result) in inputs.into_iter().zip(results) {
            let ScanInput {
                path,
                id,
                size,
                modified,
                missing,
                stamp,
                ..
            } = input;
            let (metadata, scan_error) = match result {
                Ok(None) => {
                    if missing {
                        tx.prepare_cached("UPDATE files SET missing=0 WHERE id=?1")?
                            .execute([id])?;
                    }
                    unchanged += 1;
                    continue;
                }
                Ok(Some(metadata)) => (Some(metadata), None),
                Err(error @ (DatabaseError::Io(_) | DatabaseError::ScanMetadata(_))) => {
                    tracing::warn!(target: "tagwise::scan", library_id, path, %error, "file could not be indexed");
                    failed += 1;
                    (None, Some(error.to_string()))
                }
                Err(error) => return Err(error),
            };
            let id = match id {
                Some(id) => id,
                None => {
                    let id: String =
                        tx.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
                    tx.prepare_cached("INSERT INTO sync_new VALUES (?1)")?
                        .execute([&id])?;
                    added_files = true;
                    id
                }
            };
            tx.prepare_cached(
                "INSERT INTO files(id,library_id,path,size,modified_at,missing,scan_error,scan_stamp,scan_inode)
                 VALUES (?1,?2,?3,?4,?5,0,?6,?7,?8)
                 ON CONFLICT(id) DO UPDATE SET size=excluded.size,modified_at=excluded.modified_at,
                     missing=0,scan_error=excluded.scan_error,
                     scan_stamp=excluded.scan_stamp,scan_inode=excluded.scan_inode",
            )?
            .execute(params![id, library_id, path, size, modified, scan_error,
                 stamp.as_ref().map(|s| &s.version), stamp.as_ref().and_then(|s| s.inode.as_ref())])?;
            let Some(metadata) = metadata else {
                continue;
            };
            tx.prepare_cached("INSERT INTO file_metadata(file_id,snapshot_json,captured_at) VALUES (?1,?2,datetime('now')) ON CONFLICT(file_id) DO UPDATE SET snapshot_json=excluded.snapshot_json,captured_at=excluded.captured_at")?.execute(params![id,metadata.snapshot_json])?;
            tx.prepare_cached("INSERT INTO file_tag_index(file_id,tags_json,artwork_count,field_set_version) VALUES (?1,?2,?3,?4) ON CONFLICT(file_id) DO UPDATE SET tags_json=excluded.tags_json,artwork_count=excluded.artwork_count,field_set_version=excluded.field_set_version")?.execute(params![id,metadata.tags_json,metadata.artwork_count,TAG_INDEX_FIELD_SET_VERSION])?;
            if let Some(hash) = metadata.hash {
                tx.prepare_cached("INSERT INTO file_content_hashes(file_id,content_hash) VALUES (?1,?2) ON CONFLICT(file_id) DO UPDATE SET content_hash=excluded.content_hash")?.execute(params![id,hash])?;
            } else {
                tx.prepare_cached("DELETE FROM file_content_hashes WHERE file_id=?1")?
                    .execute([id])?;
            }
            indexed += 1;
        }
        event(SyncEvent::Processed(indexed + unchanged + failed));
    }
    if added_files && previous_identity == identity {
        reconcile_scanned_moves(&tx, library_id)?;
    }
    let missing = tx.execute("UPDATE files SET missing=1 WHERE library_id=?1 AND missing=0 AND path NOT IN (SELECT path FROM sync_seen)", [library_id])?;
    if cancelled() {
        return Err(DatabaseError::ScanCancelled);
    }
    check_root()?;
    tx.commit()?;
    tracing::info!(target: "tagwise::scan", library_id, indexed, unchanged, missing, failed, duration_ms = indexing.elapsed().as_secs_f64() * 1000.0, "indexing finished");
    event(SyncEvent::Finished {
        indexed,
        unchanged,
        missing,
        failed,
    });
    Ok(true)
}

fn reconcile_scanned_moves(tx: &Transaction<'_>, library_id: &str) -> Result<()> {
    // Match unique verified digests or stable identities across the full scan.
    let mut statement = tx.prepare(
        "WITH candidates AS (
           SELECT f.id,COALESCE(f.scan_inode || ':' || f.size || ':' || f.modified_at || ':' || t.tags_json,
                                h.content_hash) AS fingerprint,
                  s.path IS NOT NULL AS seen,n.id IS NOT NULL AS new
           FROM files f JOIN file_tag_index t ON t.file_id=f.id
           LEFT JOIN file_content_hashes h ON h.file_id=f.id
           LEFT JOIN sync_seen s ON s.path=f.path LEFT JOIN sync_new n ON n.id=f.id
           WHERE f.library_id=?1 AND f.scan_error IS NULL AND NOT EXISTS(SELECT 1 FROM retired_file_paths r WHERE r.file_id=f.id)
         ), unique_matches AS (
           SELECT max(CASE WHEN NOT seen THEN id END) AS old_id,
                  max(CASE WHEN new THEN id END) AS new_id
           FROM candidates WHERE fingerprint IS NOT NULL GROUP BY fingerprint HAVING sum(seen)=1 AND sum(NOT seen)=1 AND sum(new)=1
         ) SELECT old_id,new_id FROM unique_matches",
    )?;
    let pairs = statement
        .query_map([library_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (old, new) in pairs {
        let path: String = tx.query_row("SELECT path FROM files WHERE id=?1", [&new], |row| {
            row.get(0)
        })?;
        tx.execute(
            "INSERT OR REPLACE INTO file_metadata(file_id,snapshot_json,captured_at)
             SELECT ?1,snapshot_json,captured_at FROM file_metadata WHERE file_id=?2",
            params![old, new],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO file_tag_index(file_id,tags_json,artwork_count,field_set_version)
             SELECT ?1,tags_json,artwork_count,field_set_version FROM file_tag_index WHERE file_id=?2", params![old,new],
        )?;
        tx.execute("DELETE FROM file_content_hashes WHERE file_id=?1", [&old])?;
        tx.execute(
            "INSERT INTO file_content_hashes(file_id,content_hash)
             SELECT ?1,content_hash FROM file_content_hashes WHERE file_id=?2",
            params![old, new],
        )?;
        // Release the path's unique constraint before assigning it to the old ID.
        tx.execute(
            "UPDATE files SET path='/.tagwise-retired/' || hex(id) WHERE id=?1",
            [&new],
        )?;
        tx.execute(
            "UPDATE files SET (path,size,modified_at,scan_stamp,scan_inode) =
                 (SELECT ?3,size,modified_at,scan_stamp,scan_inode FROM files WHERE id=?2),
                 missing=0 WHERE id=?1",
            params![old, new, path],
        )?;
        tx.execute("DELETE FROM files WHERE id=?1", [&new])?;
    }
    Ok(())
}

fn hash_file(file: &mut std::fs::File, cancelled: &impl Fn() -> bool) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        if cancelled() {
            return Err(DatabaseError::ScanCancelled);
        }
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(format!("sha256:{:x}", digest.finalize()))
}

/// Check whether an indexed destination still has its deferred scan identity.
pub fn matches_scan_stamp(path: &Path, expected: &tagwise_core::ExpectedFileState) -> bool {
    let Some(stamp) = expected.scan_stamp.as_deref() else {
        return false;
    };
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    metadata.is_file()
        && metadata.len() == expected.size
        && metadata
            .modified()
            .ok()
            .and_then(|time| unix_nanos(time).ok())
            == Some(expected.modified_unix_nanos)
        && file_stamp(&metadata).is_some_and(|current| current.version == *stamp)
}

/// Resolve a deferred scan identity to a SHA-256 baseline for a proposed edit.
pub fn materialize_content_hash(
    conn: &Connection,
    library_id: &str,
    file_id: &str,
    relative: &str,
    expected: &tagwise_core::ExpectedFileState,
) -> Result<String> {
    let hashes = materialize_content_hashes(conn, library_id, &[(file_id, relative, expected)])
        .map_err(|(_, error)| error)?;
    Ok(hashes.into_iter().next().unwrap().digest)
}

/// A digest and whether this call verified it by reading the entire source.
pub struct MaterializedHash {
    pub digest: String,
    pub read_source: bool,
}

/// Read deferred baselines in disk order, then persist the cache in one short
/// transaction. Results and error positions refer to the original request order.
pub fn materialize_content_hashes(
    conn: &Connection,
    library_id: &str,
    files: &[(&str, &str, &tagwise_core::ExpectedFileState)],
) -> std::result::Result<Vec<MaterializedHash>, (usize, DatabaseError)> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let unavailable = || {
        DatabaseError::Invalid(
            "indexed file needs a verified content hash; synchronize the library".into(),
        )
    };
    let library = active_library(conn, library_id)
        .map_err(|error| (0, error))?
        .ok_or_else(|| (0, unavailable()))?;
    let check_root = || {
        if library_root_matches_index(conn, &library)? {
            Ok(())
        } else {
            Err(unavailable())
        }
    };
    check_root().map_err(|error| (0, error))?;
    let root = Path::new(&library.root);
    let mut lookup = conn
        .prepare_cached(
            "SELECT h.content_hash FROM files f
         JOIN file_tag_index t ON t.file_id=f.id
         LEFT JOIN file_content_hashes h ON h.file_id=f.id
         WHERE f.id=?1 AND f.library_id=?2 AND f.path=?3 AND f.size=?4 AND f.modified_at=?5
           AND f.missing=0 AND f.scan_error IS NULL AND f.scan_stamp=?6",
        )
        .map_err(|error| (0, error.into()))?;

    let mut requests = files.iter().enumerate().collect::<Vec<_>>();
    if requests.len() > 1 {
        #[cfg(target_os = "linux")]
        requests.sort_by_cached_key(|(_, (_, relative, _))| {
            tagwise_filesystem::validate_target(root, Path::new(relative))
                .ok()
                .and_then(|path| scan_io::first_block(&path))
        });
    }

    let mut hashes = Vec::with_capacity(files.len());
    let mut resolved = std::collections::HashMap::<_, (String, bool)>::new();
    for (index, &(id, relative, expected)) in requests {
        let mut load = || -> Result<(String, bool)> {
            let stamp = expected.scan_stamp.as_deref().ok_or_else(unavailable)?;
            let cached: Option<String> = lookup
                .query_row(
                    params![
                        id,
                        library_id,
                        relative,
                        expected.size,
                        expected.modified_unix_nanos.to_string(),
                        stamp
                    ],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(unavailable)?;
            let path = tagwise_filesystem::validate_target(root, Path::new(relative))?;
            let verify = |metadata: std::fs::Metadata| -> Result<()> {
                if !metadata.is_file()
                    || metadata.len() != expected.size
                    || unix_nanos(metadata.modified()?)? != expected.modified_unix_nanos
                    || file_stamp(&metadata).is_none_or(|current| current.version != *stamp)
                {
                    return Err(DatabaseError::Invalid(format!(
                        "indexed file changed since scanning: {}",
                        path.display()
                    )));
                }
                Ok(())
            };
            verify(std::fs::symlink_metadata(&path)?)?;
            if let Some(hash) = resolved.get(&(id, relative, stamp)) {
                return Ok(hash.clone());
            }
            if let Some(hash) = cached {
                return Ok((hash, false));
            }
            let mut audio = std::fs::File::open(&path)?;
            verify(audio.metadata()?)?;
            let hash = hash_file(&mut audio, &|| false)?;
            verify(audio.metadata()?)?;
            verify(std::fs::symlink_metadata(
                tagwise_filesystem::validate_target(root, Path::new(relative))?,
            )?)?;
            Ok((hash, true))
        };
        let (digest, read_source) = load().map_err(|error| (index, error))?;
        resolved.insert(
            (id, relative, expected.scan_stamp.as_deref().unwrap()),
            (digest.clone(), read_source),
        );
        hashes.push((
            index,
            MaterializedHash {
                digest,
                read_source,
            },
        ));
    }
    for (index, &(_, relative, expected)) in files.iter().enumerate() {
        let path = tagwise_filesystem::validate_target(root, Path::new(relative))
            .map_err(|error| (index, error.into()))?;
        if !matches_scan_stamp(&path, expected) {
            return Err((
                index,
                DatabaseError::Invalid(format!(
                    "indexed file changed since scanning: {}",
                    path.display()
                )),
            ));
        }
    }
    check_root().map_err(|error| (0, error))?;
    hashes.sort_unstable_by_key(|(index, _)| *index);
    if hashes.iter().any(|(_, hash)| hash.read_source) {
        let tx = conn
            .is_autocommit()
            .then(|| conn.unchecked_transaction())
            .transpose()
            .map_err(|error| (0, error.into()))?;
        {
            let mut save = tx
                .as_deref()
                .unwrap_or(conn)
                .prepare_cached(
                    "INSERT INTO file_content_hashes(file_id,content_hash)
                 SELECT f.id,?7 FROM files f JOIN file_tag_index t ON t.file_id=f.id
                 JOIN libraries l ON l.id=f.library_id
                 WHERE f.id=?1 AND f.library_id=?2 AND f.path=?3 AND f.scan_stamp=?4
                   AND f.modified_at=?5 AND f.size=?6 AND f.missing=0 AND f.scan_error IS NULL
                   AND l.active=1 AND l.root_path=?8
                 ON CONFLICT(file_id) DO UPDATE SET content_hash=excluded.content_hash",
                )
                .map_err(|error| (0, error.into()))?;
            for &(index, ref hash) in hashes.iter().filter(|(_, hash)| hash.read_source) {
                let (id, relative, expected) = files[index];
                let saved = save
                    .execute(params![
                        id,
                        library_id,
                        relative,
                        expected.scan_stamp.as_deref(),
                        expected.modified_unix_nanos.to_string(),
                        expected.size,
                        hash.digest,
                        library.root,
                    ])
                    .map_err(|error| (index, error.into()))?;
                if saved != 1 {
                    return Err((index, unavailable()));
                }
            }
        }
        if let Some(tx) = tx {
            tx.commit().map_err(|error| (0, error.into()))?;
        }
    }
    Ok(hashes.into_iter().map(|(_, hash)| hash).collect())
}

fn ensure_unchanged(
    file: &tagwise_filesystem::DiscoveredFile,
    after: &std::fs::Metadata,
) -> Result<()> {
    if !after.is_file()
        || after.file_type().is_symlink()
        || after.len() != file.size
        || after.modified()? != file.modified
    {
        return Err(file_changed_during_scan(file));
    }
    Ok(())
}

fn file_changed_during_scan(file: &tagwise_filesystem::DiscoveredFile) -> DatabaseError {
    DatabaseError::Invalid(format!("file changed during scan: {}", file.path.display()))
}

/// Paths still held by missing rows in the library index.
pub fn missing_file_paths(
    conn: &Connection,
    library_id: &str,
) -> Result<std::collections::HashSet<String>> {
    let mut statement = conn.prepare(
        "SELECT path FROM files WHERE library_id=?1 AND missing=1
         AND NOT EXISTS(SELECT 1 FROM retired_file_paths WHERE file_id=files.id)",
    )?;
    Ok(statement
        .query_map([library_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Load indexed snapshots for one active library, including missing files.
/// Compact snapshots contain tags. Use file summaries for artwork counts, or
/// the metadata store to read the actual artwork from the audio file.
pub fn indexed_files(
    conn: &Connection,
    library_id: &str,
) -> Result<Vec<tagwise_core::IndexedFile>> {
    Ok(read_index(conn, library_id, true, false)?
        .into_iter()
        .map(|(file, _)| file)
        .collect())
}

/// Load indexed state and tags without decoding artwork data.
pub fn indexed_files_for_tags(
    conn: &Connection,
    library_id: &str,
) -> Result<Vec<tagwise_core::IndexedFile>> {
    Ok(indexed_file_summaries(conn, library_id)?
        .into_iter()
        .map(|(file, _)| file)
        .collect())
}

/// Read indexed tags alongside the artwork count for the library overview.
pub fn indexed_file_summaries(
    conn: &Connection,
    library_id: &str,
) -> Result<Vec<(tagwise_core::IndexedFile, usize)>> {
    read_index(conn, library_id, false, false)
}

/// Read the library overview, including paths whose metadata could not be read.
pub fn overview_file_summaries(
    conn: &Connection,
    library_id: &str,
) -> Result<Vec<(tagwise_core::IndexedFile, usize)>> {
    read_index(conn, library_id, false, true)
}

fn read_index(
    conn: &Connection,
    library_id: &str,
    artwork: bool,
    include_failed: bool,
) -> Result<Vec<(tagwise_core::IndexedFile, usize)>> {
    let (metadata, artwork_count, tags_join) = if artwork {
        (
            "CASE WHEN m.snapshot_json='{}' THEN json_object('tags',json(t.tags_json),'artwork',json('[]')) ELSE m.snapshot_json END",
            "COALESCE(t.artwork_count,0)",
            "LEFT JOIN file_tag_index t ON t.file_id=f.id",
        )
    } else {
        (
            "COALESCE(t.tags_json, json_extract(m.snapshot_json, '$.tags'))",
            "COALESCE(t.artwork_count, json_array_length(m.snapshot_json, '$.artwork'))",
            "LEFT JOIN file_tag_index t ON t.file_id=f.id",
        )
    };
    // Read the guard and snapshots in one statement, so they share the same
    // SQLite snapshot even when another connection starts a batch concurrently.
    let mut stmt = conn.prepare_cached(&format!(
        "WITH state AS (
            SELECT EXISTS(SELECT 1 FROM libraries WHERE id=?1 AND active=1) AS active,
                   EXISTS(SELECT 1 FROM operation_batches WHERE library_id=?1 AND state='applying') AS applying
         )
         SELECT state.active,state.applying,f.id,f.path,f.size,f.modified_at,f.missing,
                CASE WHEN f.scan_error IS NULL THEN {metadata} END,
                CASE WHEN f.scan_error IS NULL THEN h.content_hash END,
                CASE WHEN f.scan_error IS NULL THEN {artwork_count} END,f.scan_error,
                CASE WHEN f.scan_error IS NULL AND h.content_hash IS NULL THEN f.scan_stamp END
         FROM state
         LEFT JOIN files f ON f.library_id=?1
           AND ((f.scan_error IS NULL AND EXISTS(SELECT 1 FROM file_metadata WHERE file_id=f.id))
                OR (?2 AND f.scan_error IS NOT NULL))
           AND NOT EXISTS(SELECT 1 FROM retired_file_paths WHERE file_id=f.id)
         LEFT JOIN file_metadata m ON m.file_id=f.id
         LEFT JOIN file_content_hashes h ON h.file_id=f.id
         {tags_join}
         ORDER BY f.path"
    ))?;
    let mut rows = stmt.query(params![library_id, include_failed])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        if !row.get::<_, bool>(0)? {
            return Err(DatabaseError::Invalid("library is not registered".into()));
        }
        if row.get::<_, bool>(1)? {
            return Err(DatabaseError::Invalid(
                "library index is unavailable while an operation requires completion or reconciliation".into(),
            ));
        }
        let Some(id) = row.get::<_, Option<String>>(2)? else {
            continue;
        };
        let size: i64 = row.get(4)?;
        let modified: String = row.get(5)?;
        let snapshot: Option<String> = row.get(7)?;
        result.push((
            tagwise_core::IndexedFile {
                id,
                library_id: library_id.to_owned(),
                path: row.get(3)?,
                missing: row.get(6)?,
                scan_error: row.get(10)?,
                state: tagwise_core::ExpectedFileState {
                    size: u64::try_from(size).map_err(|e| DatabaseError::Invalid(e.to_string()))?,
                    modified_unix_nanos: modified.parse().map_err(
                        |e: std::num::ParseIntError| DatabaseError::Invalid(e.to_string()),
                    )?,
                    content_hash: row.get(8)?,
                    scan_stamp: row.get::<_, Option<String>>(11)?.map(std::sync::Arc::new),
                },
                metadata: match snapshot {
                    Some(snapshot) if artwork => serde_json::from_str(&snapshot)
                        .map_err(|e| DatabaseError::Invalid(e.to_string()))?,
                    Some(snapshot) => tagwise_core::MetadataSnapshot {
                        tags: serde_json::from_str(&snapshot)
                            .map_err(|e| DatabaseError::Invalid(e.to_string()))?,
                        artwork: Vec::new(),
                    },
                    None => tagwise_core::MetadataSnapshot {
                        tags: Default::default(),
                        artwork: Vec::new(),
                    },
                },
            },
            row.get::<_, Option<usize>>(9)?.unwrap_or_default(),
        ));
    }
    Ok(result)
}

fn unix_nanos(time: std::time::SystemTime) -> Result<i64> {
    let nanos = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => i128::try_from(duration.as_nanos()),
        Err(error) => i128::try_from(error.duration().as_nanos()).map(|n| -n),
    }
    .map_err(|e| DatabaseError::Invalid(e.to_string()))?;
    i64::try_from(nanos).map_err(|e| DatabaseError::Invalid(e.to_string()))
}

/// Durable storage for operation proposals and their execution outcomes.
/// Filesystem mutation and SQLite cannot share an atomic transaction. Callers
/// must prepare a batch before changing files and persist each result only
/// after verifying its effect; interrupted pending operations need recovery.
pub mod operation_store {
    use super::{DatabaseError, Result};
    use rusqlite::{Connection, OptionalExtension, params};
    use std::collections::BTreeMap;
    use tagwise_core::{BatchStatus, ExecutionStatus, Operation, OperationBatch, ProposalSummary};

    /// An immutable event in the persistent history of an operation.
    #[derive(Debug, Clone, PartialEq)]
    pub struct HistoryEvent {
        pub id: String,
        pub operation_id: String,
        pub event: String,
        pub details: serde_json::Value,
        pub created_at: String,
    }

    pub const TAG_EDIT_PRODUCER: &str = "tagwise:edit-tags";

    pub fn tag_edit_batches(
        conn: &Connection,
        library_id: &str,
    ) -> Result<std::collections::HashSet<String>> {
        let mut statement = conn.prepare(
            "SELECT DISTINCT b.id FROM operation_batches b JOIN operations o ON o.batch_id=b.id
             WHERE b.library_id=?1 AND b.state!='prepared' AND o.producer_id IS NULL
             AND json_extract(o.operation_json, '$.producer_id')=?2",
        )?;
        Ok(statement
            .query_map(params![library_id, TAG_EDIT_PRODUCER], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn recorded_batches(
        conn: &Connection,
        library_id: &str,
    ) -> Result<Vec<(String, String, String)>> {
        let mut statement = conn.prepare(
            "SELECT id,state,created_at FROM operation_batches WHERE library_id=?1
             AND state!='prepared' ORDER BY rowid DESC",
        )?;
        Ok(statement
            .query_map([library_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn batch_outcomes(
        conn: &Connection,
        library_id: &str,
    ) -> Result<std::collections::BTreeMap<String, Vec<(String, usize)>>> {
        let mut statement = conn.prepare(
            "SELECT o.batch_id,o.execution_status,count(*)
             FROM operations o JOIN operation_batches b ON b.id=o.batch_id
             WHERE b.library_id=?1 AND b.state!='prepared'
             GROUP BY o.batch_id,o.execution_status
             ORDER BY o.execution_status",
        )?;
        let mut rows = statement.query([library_id])?;
        let mut outcomes = std::collections::BTreeMap::<_, Vec<_>>::new();
        while let Some(row) = rows.next()? {
            outcomes
                .entry(row.get(0)?)
                .or_default()
                .push((row.get(1)?, row.get(2)?));
        }
        Ok(outcomes)
    }

    pub fn rollback_sources(
        conn: &Connection,
        library_id: &str,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let mut statement = conn.prepare(
            "SELECT DISTINCT inverse.batch_id, original.batch_id
             FROM operation_undos u
             JOIN operations inverse ON inverse.id=u.inverse_id
             JOIN operations original ON original.id=u.original_id
             JOIN operation_batches b ON b.id=inverse.batch_id
             WHERE b.library_id=?1 AND b.state!='prepared'",
        )?;
        Ok(statement
            .query_map([library_id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn rollback_originals(
        conn: &Connection,
        batch_id: &str,
    ) -> Result<std::collections::BTreeMap<String, Operation>> {
        let mut statement = conn.prepare(
            "SELECT inverse.id, original.operation_json FROM operation_undos u
             JOIN operations inverse ON inverse.id=u.inverse_id
             JOIN operations original ON original.id=u.original_id
             WHERE inverse.batch_id=?1",
        )?;
        let mut rows = statement.query([batch_id])?;
        let mut originals = std::collections::BTreeMap::new();
        while let Some(row) = rows.next()? {
            let encoded: String = row.get(1)?;
            let operation = serde_json::from_str(&encoded)
                .map_err(|error| DatabaseError::Invalid(error.to_string()))?;
            originals.insert(row.get(0)?, operation);
        }
        Ok(originals)
    }

    /// Return a batch's events in insertion order, including events for
    /// operations that did not succeed. An unknown batch has no events.
    pub fn history(conn: &Connection, batch_id: &str) -> Result<Vec<HistoryEvent>> {
        let mut statement = conn.prepare(
            "SELECT h.id,h.operation_id,h.event,h.details_json,h.created_at \
             FROM operation_history h JOIN operations o ON o.id=h.operation_id \
             WHERE o.batch_id=?1 ORDER BY h.rowid",
        )?;
        let mut rows = statement.query([batch_id])?;
        let mut events = Vec::new();
        while let Some(row) = rows.next()? {
            let details: String = row.get(3)?;
            events.push(HistoryEvent {
                id: row.get(0)?,
                operation_id: row.get(1)?,
                event: row.get(2)?,
                details: serde_json::from_str(&details)
                    .map_err(|error| DatabaseError::Invalid(error.to_string()))?,
                created_at: row.get(4)?,
            });
        }
        Ok(events)
    }

    /// Find batches that cannot safely be retried without reconciliation.
    /// This query does not infer whether an interrupted filesystem effect took
    /// place and does not change any operation or batch state.
    pub fn interrupted_batches(conn: &Connection) -> Result<Vec<OperationBatch>> {
        let ids = {
            let mut statement = conn.prepare(
                "SELECT id FROM operation_batches WHERE state='applying' ORDER BY rowid",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        ids.into_iter()
            .map(|id| {
                load(conn, &id)?.ok_or_else(|| {
                    DatabaseError::Invalid("interrupted batch disappeared during inspection".into())
                })
            })
            .collect()
    }

    fn json<T: serde::Serialize>(value: &T) -> Result<String> {
        serde_json::to_string(value).map_err(|e| DatabaseError::Invalid(e.to_string()))
    }

    fn status<T: serde::Serialize>(value: &T) -> Result<String> {
        let encoded = json(value)?;
        serde_json::from_str(&encoded).map_err(|e| DatabaseError::Invalid(e.to_string()))
    }

    /// Persist the complete initial proposal atomically. All operations must be
    /// pending; subsequent calls cannot replace previously recorded outcomes.
    pub fn prepare(conn: &mut Connection, batch: &OperationBatch, created_at: &str) -> Result<()> {
        prepare_linked(conn, batch, created_at, &[])
    }

    pub fn prepare_linked(
        conn: &mut Connection,
        batch: &OperationBatch,
        created_at: &str,
        undo_links: &[(String, String)],
    ) -> Result<()> {
        prepare_with_links_and_notices(conn, batch, created_at, undo_links, &[], false, &[])
    }

    pub fn prepare_with_notices(
        conn: &mut Connection,
        batch: &OperationBatch,
        created_at: &str,
        notices: &[tagwise_core::BatchNotice],
    ) -> Result<()> {
        prepare_with_links_and_notices(conn, batch, created_at, &[], notices, false, &[])
    }

    /// Save the batch and its latest producer summaries in the same transaction.
    pub fn prepare_producer_run(
        conn: &mut Connection,
        batch: &OperationBatch,
        created_at: &str,
        notices: &[tagwise_core::BatchNotice],
        summaries: &[(&str, &ProposalSummary)],
    ) -> Result<()> {
        prepare_with_links_and_notices(conn, batch, created_at, &[], notices, false, summaries)
    }

    pub fn latest_producer_runs(
        conn: &Connection,
        library: &str,
    ) -> Result<BTreeMap<String, ProposalSummary>> {
        let tx = conn.unchecked_transaction()?;
        let mut stored = tx.prepare(
            "SELECT producer_id, summary_json FROM producer_last_runs
             WHERE library_id=?1
               AND batch_id NOT IN (SELECT batch_id FROM replaced_root_batches)",
        )?;
        let mut summaries = BTreeMap::new();
        let mut rows = stored.query([library])?;
        while let Some(row) = rows.next()? {
            let encoded: String = row.get(1)?;
            summaries.insert(
                row.get(0)?,
                serde_json::from_str(&encoded)
                    .map_err(|error| DatabaseError::Invalid(error.to_string()))?,
            );
        }

        // Legacy batches only provide evidence for producers with saved proposals.
        let mut legacy = tx.prepare(
            "WITH latest AS (
                 SELECT o.producer_id, max(b.rowid) AS batch_row
                 FROM operation_batches b JOIN operations o ON o.batch_id=b.id
                 WHERE b.library_id=?1 AND o.producer_id IS NOT NULL
                   AND b.id NOT IN (SELECT batch_id FROM replaced_root_batches)
                   AND NOT EXISTS (SELECT 1 FROM operation_undos u WHERE u.inverse_id=o.id)
                   AND NOT EXISTS (
                       SELECT 1 FROM producer_last_runs s
                       WHERE s.library_id=b.library_id AND s.producer_id=o.producer_id
                         AND s.batch_id NOT IN (SELECT batch_id FROM replaced_root_batches)
                   )
                 GROUP BY o.producer_id
             )
             SELECT o.producer_id, o.operation_json
             FROM latest l JOIN operation_batches b ON b.rowid=l.batch_row
             JOIN operations o ON o.batch_id=b.id AND o.producer_id=l.producer_id
             WHERE NOT EXISTS (SELECT 1 FROM operation_undos u WHERE u.inverse_id=o.id)",
        )?;
        let mut rows = legacy.query([library])?;
        let mut operations = BTreeMap::<String, Vec<Operation>>::new();
        while let Some(row) = rows.next()? {
            let encoded: String = row.get(1)?;
            operations.entry(row.get(0)?).or_default().push(
                serde_json::from_str(&encoded)
                    .map_err(|error| DatabaseError::Invalid(error.to_string()))?,
            );
        }
        summaries.extend(
            operations
                .into_iter()
                .map(|(id, operations)| (id, ProposalSummary::from_operations(&operations))),
        );
        Ok(summaries)
    }

    /// Prepare a manual batch with an empty baseline so the first edit is undoable.
    pub fn prepare_manual(
        conn: &mut Connection,
        batch: &OperationBatch,
        created_at: &str,
    ) -> Result<()> {
        if batch
            .operations
            .iter()
            .any(|op| op.producer_id != MANUAL_REVIEW_PRODUCER)
        {
            return Err(DatabaseError::Invalid(
                "manual batch contains a producer proposal".into(),
            ));
        }
        prepare_with_links_and_notices(conn, batch, created_at, &[], &[], true, &[])
    }

    pub fn notices(conn: &Connection, batch_id: &str) -> Result<Vec<tagwise_core::BatchNotice>> {
        let encoded: Option<String> = conn
            .query_row(
                "SELECT notices_json FROM operation_batch_notices WHERE batch_id=?1",
                [batch_id],
                |row| row.get(0),
            )
            .optional()?;
        encoded.map_or_else(
            || Ok(Vec::new()),
            |encoded| {
                serde_json::from_str(&encoded)
                    .map_err(|error| DatabaseError::Invalid(error.to_string()))
            },
        )
    }

    fn prepare_with_links_and_notices(
        conn: &mut Connection,
        batch: &OperationBatch,
        created_at: &str,
        undo_links: &[(String, String)],
        notices: &[tagwise_core::BatchNotice],
        manual_baseline: bool,
        summaries: &[(&str, &ProposalSummary)],
    ) -> Result<()> {
        batch
            .validate()
            .map_err(|e| DatabaseError::Invalid(e.into()))?;
        if batch.status != BatchStatus::Prepared
            || created_at.trim().is_empty()
            || batch.operations.iter().any(|op| {
                op.execution != ExecutionStatus::Pending
                    || op.backup_reference.is_some()
                    || op.previous_tags.is_some()
                    || op.conflict.is_some()
            })
        {
            return Err(DatabaseError::Invalid(
                "batch must contain untouched pending operations and a creation time".into(),
            ));
        }
        let tx = conn.transaction()?;
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM libraries WHERE id=?1 AND active=1)",
            [&batch.library_id],
            |r| r.get(0),
        )?;
        if !active {
            return Err(DatabaseError::Invalid("library is not registered".into()));
        }
        tx.execute(
            "INSERT INTO operation_batches(id,library_id,state,created_at) VALUES (?1,?2,?3,?4)",
            params![
                batch.id,
                batch.library_id,
                status(&batch.status)?,
                created_at
            ],
        )?;
        let linked: std::collections::HashSet<_> = undo_links
            .iter()
            .map(|(inverse, _)| inverse.as_str())
            .collect();
        let mut inverse_paths = std::collections::HashMap::<&str, &str>::new();
        for op in &batch.operations {
            if let Some(file_id) = &op.file_id {
                let current: Option<String> = tx
                    .prepare_cached(
                        "SELECT path FROM files WHERE id=?1 AND library_id=?2 AND missing=0",
                    )?
                    .query_row(params![file_id, batch.library_id], |r| r.get(0))
                    .optional()?;
                let is_inverse = linked.contains(op.id.as_str());
                let expected_path = if is_inverse {
                    inverse_paths
                        .get(file_id.as_str())
                        .copied()
                        .or(current.as_deref())
                } else {
                    current.as_deref()
                };
                if expected_path != Some(op.target.as_str()) {
                    return Err(DatabaseError::Invalid(
                        "file reference does not match the operation target and library".into(),
                    ));
                }
                // A later inverse may target the path restored by this inverse.
                if is_inverse
                    && op.review == tagwise_core::ReviewStatus::Accepted
                    && let tagwise_core::OperationKind::RenameFile { destination }
                    | tagwise_core::OperationKind::MoveFile { destination, .. } = &op.kind
                {
                    inverse_paths.insert(file_id, destination);
                }
            }
            let producer_id = (!is_review_producer(&op.producer_id)
                && op.producer_id != TAG_EDIT_PRODUCER)
                .then_some(op.producer_id.as_str());
            tx.prepare_cached("INSERT INTO operations(id,batch_id,file_id,producer_id,operation_json,review_status,execution_status) VALUES (?1,?2,?3,?4,?5,?6,?7)")?.execute(params![op.id,batch.id,op.file_id,producer_id,json(op)?,status(&op.review)?,status(&op.execution)?])?;
        }
        for (inverse, original) in undo_links {
            let inserted = tx
                .prepare_cached(
                    "INSERT INTO operation_undos(inverse_id,original_id)
                 SELECT inverse.id,original.id FROM operations inverse
                 JOIN operations original ON original.id=?2
                 JOIN operation_batches b ON b.id=original.batch_id
                 WHERE inverse.id=?1 AND inverse.batch_id=?3 AND b.library_id=?4
                   AND NOT EXISTS (SELECT 1 FROM replaced_root_batches WHERE batch_id=b.id)
                   AND original.execution_status='applied' AND b.state!='applying'
                   AND NOT EXISTS (SELECT 1 FROM operation_undos WHERE inverse_id=original.id)
                   AND NOT EXISTS (
                     SELECT 1 FROM operation_undos u JOIN operations o ON o.id=u.inverse_id
                     WHERE u.original_id=original.id
                       AND o.execution_status IN ('pending','applying','uncertain','applied')
                   )",
                )?
                .execute(params![inverse, original, batch.id, batch.library_id])?;
            if inserted != 1 {
                return Err(DatabaseError::Invalid(
                    "operation already has an undo or cannot be undone".into(),
                ));
            }
        }
        if !notices.is_empty() {
            tx.execute(
                "INSERT INTO operation_batch_notices(batch_id,notices_json) VALUES (?1,?2)",
                params![batch.id, json(&notices)?],
            )?;
        }
        if manual_baseline {
            let baseline = OperationBatch {
                id: batch.id.clone(),
                library_id: batch.library_id.clone(),
                status: BatchStatus::Prepared,
                operations: Vec::new(),
            };
            super::review_store::initialize(&tx, &baseline, "Original proposals")?;
            super::review_store::record_manual(
                &tx,
                &batch.id,
                &[],
                &batch.operations,
                "Tag summary changes",
            )?;
        } else {
            super::review_store::initialize(&tx, batch, "Original proposals")?;
        }
        for (producer_id, summary) in summaries {
            tx.prepare_cached(
                "INSERT INTO producer_last_runs(library_id,producer_id,batch_id,summary_json)
                 VALUES (?1,?2,?3,?4)
                 ON CONFLICT(library_id,producer_id) DO UPDATE SET
                    batch_id=excluded.batch_id, summary_json=excluded.summary_json",
            )?
            .execute(params![
                batch.library_id,
                producer_id,
                batch.id,
                json(summary)?
            ])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Load a complete batch in proposal order, checking that indexed status
    /// columns agree with the serialized operations.
    pub fn load(conn: &Connection, batch_id: &str) -> Result<Option<OperationBatch>> {
        let header: Option<(String, String)> = conn
            .query_row(
                "SELECT library_id,state FROM operation_batches WHERE id=?1",
                [batch_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((library_id, state)) = header else {
            return Ok(None);
        };
        let batch_status: BatchStatus = serde_json::from_value(serde_json::Value::String(state))
            .map_err(|e| DatabaseError::Invalid(e.to_string()))?;
        let mut statement = conn.prepare("SELECT operation_json,review_status,execution_status FROM operations WHERE batch_id=?1 ORDER BY rowid")?;
        let mut rows = statement.query([batch_id])?;
        let mut operations = Vec::new();
        while let Some(row) = rows.next()? {
            let value: String = row.get(0)?;
            let review: String = row.get(1)?;
            let execution: String = row.get(2)?;
            let operation: Operation =
                serde_json::from_str(&value).map_err(|e| DatabaseError::Invalid(e.to_string()))?;
            if status(&operation.review)? != review || status(&operation.execution)? != execution {
                return Err(DatabaseError::Invalid(
                    "operation status columns disagree with proposal".into(),
                ));
            }
            operations.push(operation);
        }
        let batch = OperationBatch {
            id: batch_id.to_owned(),
            library_id,
            status: batch_status,
            operations,
        };
        batch
            .validate()
            .map_err(|e| DatabaseError::Invalid(e.into()))?;
        Ok(Some(batch))
    }

    pub fn prepared_batches(conn: &Connection, library_id: &str) -> Result<Vec<String>> {
        let mut statement = conn.prepare(
            "SELECT id FROM operation_batches WHERE library_id=?1 AND state='prepared'
             AND id NOT IN (SELECT batch_id FROM replaced_root_batches) ORDER BY rowid DESC",
        )?;
        Ok(statement
            .query_map([library_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn ensure_current_root(conn: &Connection, batch_id: &str) -> Result<()> {
        let replaced: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM replaced_root_batches WHERE batch_id=?1)",
            [batch_id],
            |row| row.get(0),
        )?;
        if replaced {
            return Err(DatabaseError::Invalid(
                "batch belongs to the previous library folder; generate a new proposal".into(),
            ));
        }
        Ok(())
    }

    pub const MANUAL_REVIEW_PRODUCER: &str = "manual-review";
    pub const AI_REVIEW_PRODUCER: &str = "ai-review";

    pub fn is_review_producer(id: &str) -> bool {
        matches!(id, MANUAL_REVIEW_PRODUCER | AI_REVIEW_PRODUCER)
    }

    /// Insert or remove a manual edit at a position in a prepared batch.
    pub fn set_manual_review(
        conn: &Connection,
        batch: &OperationBatch,
        operation: &Operation,
        index: usize,
        insert: bool,
    ) -> Result<()> {
        set_manual_review_many(conn, batch, &[(index, operation.clone())], insert)
    }

    /// Insert manual edits in ascending order, or remove them in reverse order.
    /// The caller must supply a transaction.
    pub fn set_manual_review_many(
        conn: &Connection,
        batch: &OperationBatch,
        edits: &[(usize, Operation)],
        insert: bool,
    ) -> Result<()> {
        review_savepoint(conn, || {
            ensure_current_root(conn, &batch.id)?;
            if batch.status != BatchStatus::Prepared
                || load(conn, &batch.id)?.as_ref() != Some(batch)
            {
                return Err(DatabaseError::Invalid(
                    "manual edit changed; reopen review".into(),
                ));
            }
            let mut operations = batch.operations.clone();
            for position in 0..edits.len() {
                let (index, operation) = &edits[if insert {
                    position
                } else {
                    edits.len() - 1 - position
                }];
                write_manual_review(
                    conn,
                    &batch.id,
                    &batch.library_id,
                    &operations,
                    operation,
                    *index,
                    insert,
                )?;
                if insert {
                    operations.insert(*index, operation.clone());
                } else {
                    operations.remove(*index);
                }
            }
            super::review_store::record_manual(
                conn,
                &batch.id,
                &batch.operations,
                &operations,
                "Edit review proposals",
            )
        })
    }

    fn write_manual_review(
        conn: &Connection,
        batch_id: &str,
        library_id: &str,
        operations: &[Operation],
        operation: &Operation,
        index: usize,
        insert: bool,
    ) -> Result<()> {
        if (insert && index > operations.len())
            || (!insert && operations.get(index) != Some(operation))
            || operation.library_id != library_id
            || operation.producer_id != MANUAL_REVIEW_PRODUCER
            || !matches!(
                operation.kind,
                tagwise_core::OperationKind::UpdateTags { .. }
                    | tagwise_core::OperationKind::MoveFile { .. }
            )
            || operation.execution != ExecutionStatus::Pending
        {
            return Err(DatabaseError::Invalid(
                "manual edit changed; reopen review".into(),
            ));
        }
        operation
            .validate()
            .map_err(|error| DatabaseError::Invalid(error.into()))?;
        let changed = if insert {
            conn.execute(
                "INSERT INTO operations(id,batch_id,file_id,operation_json,review_status,execution_status)
                 SELECT ?1,b.id,?2,?3,?4,'pending' FROM operation_batches b
                 JOIN libraries l ON l.id=b.library_id AND l.active=1
                 JOIN files f ON f.id=?2 AND f.library_id=b.library_id
                 WHERE b.id=?5 AND b.state='prepared' AND f.path=?6",
                params![operation.id, operation.file_id, json(operation)?, status(&operation.review)?, batch_id, operation.target],
            )?
        } else {
            conn.execute(
                "DELETE FROM operations WHERE id=?1 AND batch_id=?2 AND producer_id IS NULL
                 AND json(operation_json)=json(?3)",
                params![operation.id, batch_id, json(operation)?],
            )?
        };
        if changed != 1 {
            return Err(DatabaseError::Invalid("could not save manual edit".into()));
        }
        if insert && index < operations.len() {
            move_review_operations_to_end(
                conn,
                batch_id,
                std::iter::once(operation).chain(&operations[index..]),
            )?;
        }
        Ok(())
    }

    /// Save a review decision or edit only if the stored proposal is still the one reviewed.
    pub fn save_review(
        conn: &Connection,
        batch_id: &str,
        original: &Operation,
        kind: tagwise_core::OperationKind,
        review: tagwise_core::ReviewStatus,
    ) -> Result<Operation> {
        review_savepoint(conn, || {
            let updated = save_review_row(conn, batch_id, original, kind, review)?;
            super::review_store::record_manual(
                conn,
                batch_id,
                std::slice::from_ref(original),
                std::slice::from_ref(&updated),
                "Edit review proposal",
            )?;
            Ok(updated)
        })
    }

    fn review_savepoint<T>(conn: &Connection, action: impl FnOnce() -> Result<T>) -> Result<T> {
        conn.execute_batch("SAVEPOINT record_review")?;
        match action() {
            Ok(value) => {
                conn.execute_batch("RELEASE record_review")?;
                Ok(value)
            }
            Err(error) => {
                conn.execute_batch("ROLLBACK TO record_review; RELEASE record_review")?;
                Err(error)
            }
        }
    }

    pub(crate) fn save_review_row(
        conn: &Connection,
        batch_id: &str,
        original: &Operation,
        kind: tagwise_core::OperationKind,
        review: tagwise_core::ReviewStatus,
    ) -> Result<Operation> {
        if original.execution != ExecutionStatus::Pending {
            return Err(DatabaseError::Invalid(
                "operation is no longer pending".into(),
            ));
        }
        let mut updated = original.clone();
        updated.kind = kind;
        updated.review = review;
        updated
            .validate()
            .map_err(|error| DatabaseError::Invalid(error.into()))?;
        let changed = conn.execute(
            "UPDATE operations SET operation_json=?1, review_status=?2
             WHERE id=?3 AND batch_id=?4 AND json(operation_json)=json(?5) AND execution_status='pending'
               AND EXISTS (SELECT 1 FROM operation_batches b JOIN libraries l ON l.id=b.library_id
                           WHERE b.id=?4 AND b.state='prepared' AND l.active=1)
               AND NOT EXISTS (SELECT 1 FROM replaced_root_batches WHERE batch_id=?4)
               AND (?6 OR NOT EXISTS (SELECT 1 FROM operation_undos WHERE inverse_id=?3))",
            params![json(&updated)?, status(&updated.review)?, original.id, batch_id,
                    json(original)?, original.kind == updated.kind],
        )?;
        if changed != 1 {
            return Err(DatabaseError::Invalid(
                "operation changed or cannot be edited; reopen review".into(),
            ));
        }
        Ok(updated)
    }

    /// Reorder a prepared batch after checking that its contents still match.
    pub fn reorder_review(
        conn: &mut Connection,
        batch: &OperationBatch,
        order: &[usize],
    ) -> Result<()> {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        ensure_current_root(&tx, &batch.id)?;
        if batch.status != BatchStatus::Prepared || load(&tx, &batch.id)?.as_ref() != Some(batch) {
            return Err(DatabaseError::Invalid(
                "batch changed; reopen review".into(),
            ));
        }
        let unique: std::collections::BTreeSet<_> = order.iter().copied().collect();
        if order.len() != batch.operations.len() || !unique.into_iter().eq(0..order.len()) {
            return Err(DatabaseError::Invalid("invalid review order".into()));
        }
        move_review_operations_to_end(
            &tx,
            &batch.id,
            order.iter().map(|&index| &batch.operations[index]),
        )?;
        let after: Vec<_> = order
            .iter()
            .map(|&index| batch.operations[index].clone())
            .collect();
        super::review_store::record_manual(
            &tx,
            &batch.id,
            &batch.operations,
            &after,
            "Reorder proposals",
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn move_review_operations_to_end<'a>(
        conn: &Connection,
        batch_id: &str,
        operations: impl IntoIterator<Item = &'a Operation>,
    ) -> Result<()> {
        let end: i64 =
            conn.query_row("SELECT coalesce(max(rowid),0) FROM operations", [], |row| {
                row.get(0)
            })?;
        for (offset, op) in operations.into_iter().enumerate() {
            let rowid = end.checked_add(offset as i64 + 1).ok_or_else(|| {
                DatabaseError::Invalid("review order exceeds database limits".into())
            })?;
            conn.execute(
                "UPDATE operations SET rowid=?1 WHERE id=?2 AND batch_id=?3",
                params![rowid, op.id, batch_id],
            )?;
        }
        Ok(())
    }

    /// Freeze the reviewed batch before any operation starts. Review writers
    /// and competing executors cannot change the confirmed selection afterward.
    pub fn claim_prepared(conn: &mut Connection, batch: &OperationBatch) -> Result<()> {
        claim_reviewed(conn, batch, None)
    }

    pub fn claim_reviewed(
        conn: &mut Connection,
        batch: &OperationBatch,
        reviewed: Option<super::review_store::Version>,
    ) -> Result<()> {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        ensure_current_root(&tx, &batch.id)?;
        if let Some(reviewed) = reviewed
            && super::review_store::version(&tx, &batch.id)? != reviewed
        {
            return Err(DatabaseError::Invalid(
                "review revision changed after confirmation".into(),
            ));
        }
        if batch.status != BatchStatus::Prepared
            || !batch
                .operations
                .iter()
                .any(|op| op.review == tagwise_core::ReviewStatus::Accepted)
            || batch
                .operations
                .iter()
                .any(|op| op.execution != ExecutionStatus::Pending)
            || load(&tx, &batch.id)?.as_ref() != Some(batch)
        {
            return Err(DatabaseError::Invalid(
                "batch changed after review or is no longer prepared".into(),
            ));
        }
        let changed = tx.execute(
            "UPDATE operation_batches SET state='applying' WHERE id=?1
             AND EXISTS (SELECT 1 FROM libraries WHERE id=?2 AND active=1)",
            params![batch.id, batch.library_id],
        )?;
        if changed != 1 {
            return Err(DatabaseError::Invalid("library is not registered".into()));
        }
        tx.execute(
            "UPDATE review_sessions SET applied_revision=active_revision WHERE batch_id=?1",
            [&batch.id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Persist intent before touching the filesystem. An applying operation
    /// after restart must be reconciled, not automatically retried.
    pub fn begin(conn: &mut Connection, batch_id: &str, operation: &Operation) -> Result<()> {
        begin_with_source(conn, batch_id, operation, operation)
    }

    /// Journal the effective source after an earlier operation in this batch.
    pub fn begin_with_source(
        conn: &mut Connection,
        batch_id: &str,
        original_proposal: &Operation,
        operation: &Operation,
    ) -> Result<()> {
        let mut comparable = operation.clone();
        comparable.target.clone_from(&original_proposal.target);
        comparable.expected.clone_from(&original_proposal.expected);
        if &comparable != original_proposal {
            return Err(DatabaseError::Invalid(
                "operation changed beyond its source".into(),
            ));
        }
        if operation.execution != ExecutionStatus::Pending
            || operation.review != tagwise_core::ReviewStatus::Accepted
        {
            return Err(DatabaseError::Invalid(
                "only accepted pending operations can start".into(),
            ));
        }
        let tx = conn.transaction()?;
        ensure_current_root(&tx, batch_id)?;
        let prior: Option<String> = tx.query_row("SELECT o.operation_json FROM operations o JOIN operation_batches b ON b.id=o.batch_id WHERE o.id=?1 AND o.batch_id=?2 AND o.execution_status='pending' AND o.review_status='accepted' AND b.state IN ('prepared','applying') AND EXISTS(SELECT 1 FROM libraries l WHERE l.id=b.library_id AND l.active=1)", params![operation.id,batch_id], |r| r.get(0)).optional()?;
        let original: Operation = serde_json::from_str(
            &prior.ok_or_else(|| DatabaseError::Invalid("pending operation not found".into()))?,
        )
        .map_err(|e| DatabaseError::Invalid(e.to_string()))?;
        if &original != original_proposal {
            return Err(DatabaseError::Invalid(
                "operation differs from stored proposal".into(),
            ));
        }
        let mut applying = operation.clone();
        applying.execution = ExecutionStatus::Applying;
        tx.execute("UPDATE operations SET execution_status='applying',operation_json=?1 WHERE id=?2 AND batch_id=?3 AND execution_status='pending'", params![json(&applying)?,operation.id,batch_id])?;
        tx.execute(
            "UPDATE operation_batches SET state='applying' WHERE id=?1 AND state='prepared'",
            [batch_id],
        )?;
        tx.execute(
            "INSERT INTO recoverable_attempts(operation_id) VALUES (?1)",
            [&operation.id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Persist the predicted installed state before the filesystem exchange.
    pub fn record_checkpoint(
        conn: &Connection,
        operation_id: &str,
        installed: &tagwise_core::ExpectedFileState,
    ) -> Result<()> {
        let changed = conn.execute(
            "INSERT INTO operation_checkpoints(operation_id,installed_state)
             SELECT id,?2 FROM operations WHERE id=?1 AND execution_status='applying'",
            params![operation_id, json(installed)?],
        )?;
        if changed != 1 {
            return Err(DatabaseError::Invalid(
                "applying operation not found".into(),
            ));
        }
        Ok(())
    }

    pub fn checkpoint(
        conn: &Connection,
        id: &str,
    ) -> Result<Option<tagwise_core::ExpectedFileState>> {
        let value: Option<String> = conn
            .query_row(
                "SELECT installed_state FROM operation_checkpoints WHERE operation_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|value| {
                serde_json::from_str(&value)
                    .map_err(|error| DatabaseError::Invalid(error.to_string()))
            })
            .transpose()
    }

    /// Record the retained staging path and prior tags before an exchange.
    /// While applying, that path may hold either the prepared edit or the
    /// displaced original, and must be inspected before any recovery action.
    pub fn record_stage(
        conn: &mut Connection,
        batch_id: &str,
        operation: &Operation,
        installed: &tagwise_core::ExpectedFileState,
        footer: Option<&[u8]>,
    ) -> Result<()> {
        if operation.execution != ExecutionStatus::Pending
            || operation
                .backup_reference
                .as_deref()
                .is_none_or(|p| p.trim().is_empty())
            || operation.previous_tags.is_none()
        {
            return Err(DatabaseError::Invalid("invalid staged operation".into()));
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let prior: Option<String> = tx.query_row("SELECT operation_json FROM operations WHERE id=?1 AND batch_id=?2 AND execution_status='applying'", params![operation.id,batch_id], |r| r.get(0)).optional()?;
        let mut original: Operation = serde_json::from_str(
            &prior.ok_or_else(|| DatabaseError::Invalid("applying operation not found".into()))?,
        )
        .map_err(|e| DatabaseError::Invalid(e.to_string()))?;
        original.execution = ExecutionStatus::Pending;
        original.previous_tags = operation.previous_tags.clone();
        original.backup_reference = operation.backup_reference.clone();
        if original != *operation {
            return Err(DatabaseError::Invalid(
                "staged operation changed the proposal".into(),
            ));
        }
        let mut staged = operation.clone();
        staged.execution = ExecutionStatus::Applying;
        tx.execute("UPDATE operations SET operation_json=?1 WHERE id=?2 AND batch_id=?3 AND execution_status='applying'", params![json(&staged)?,operation.id,batch_id])?;
        record_checkpoint(&tx, &operation.id, installed)?;
        tx.execute(
            "INSERT INTO metadata_undo(operation_id,id3v1_footer) VALUES (?1,?2)",
            params![operation.id, footer],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Record one terminal execution result and its diagnostic atomically.
    /// A result can only transition from applying and cannot alter the proposal.
    pub fn record_result(
        conn: &mut Connection,
        batch_id: &str,
        operation: &Operation,
        event_id: &str,
        created_at: &str,
        detail: &str,
    ) -> Result<()> {
        operation
            .validate()
            .map_err(|e| DatabaseError::Invalid(e.into()))?;
        if !matches!(
            operation.execution,
            ExecutionStatus::Applied
                | ExecutionStatus::Failed
                | ExecutionStatus::Conflict
                | ExecutionStatus::Uncertain
        ) || operation.review != tagwise_core::ReviewStatus::Accepted
            || event_id.trim().is_empty()
            || created_at.trim().is_empty()
            || (operation.execution != ExecutionStatus::Applied && detail.trim().is_empty())
        {
            return Err(DatabaseError::Invalid(
                "invalid execution result or diagnostic".into(),
            ));
        }
        let tx = conn.transaction()?;
        let prior: Option<String> = tx.query_row("SELECT operation_json FROM operations WHERE id=?1 AND batch_id=?2 AND execution_status IN ('applying','uncertain')", params![operation.id,batch_id], |r| r.get(0)).optional()?;
        let mut original: Operation = serde_json::from_str(
            &prior.ok_or_else(|| DatabaseError::Invalid("applying operation not found".into()))?,
        )
        .map_err(|e| DatabaseError::Invalid(e.to_string()))?;
        if original.execution == ExecutionStatus::Uncertain
            && operation.execution == ExecutionStatus::Uncertain
        {
            return Err(DatabaseError::Invalid(
                "operation is already uncertain".into(),
            ));
        }
        original.execution = operation.execution.clone();
        original.conflict = operation.conflict.clone();
        original.previous_tags = operation.previous_tags.clone();
        original.backup_reference = operation.backup_reference.clone();
        if original != *operation {
            return Err(DatabaseError::Invalid(
                "execution result changed the proposal".into(),
            ));
        }
        // Preserve indexed identities on moves. Invalidate edited snapshots so
        // the next synchronization must reread the actual file. These changes
        // commit atomically with the operation result and history event.
        if operation.execution == ExecutionStatus::Applied {
            use tagwise_core::OperationKind;
            match &operation.kind {
                OperationKind::RenameFile { destination }
                | OperationKind::MoveFile { destination, .. } => {
                    // Retain the old row and its history, but free its unique
                    // library path. Absolute paths are outside the scan namespace.
                    tx.execute(
                        "INSERT INTO retired_file_paths(file_id,original_path)
                         SELECT id,path FROM files WHERE library_id=?1 AND path=?2 AND missing=1",
                        params![operation.library_id, destination],
                    )?;
                    tx.execute(
                        "UPDATE files SET path='/.tagwise-retired/' || hex(id)
                         WHERE library_id=?1 AND path=?2 AND missing=1",
                        params![operation.library_id, destination],
                    )?;
                    tx.execute(
                        "UPDATE files SET path=?1 WHERE library_id=?2 AND path=?3",
                        params![destination, operation.library_id, operation.target],
                    )?;
                }
                OperationKind::RenameDirectory { destination }
                | OperationKind::MoveDirectory { destination } => {
                    tx.execute("UPDATE files SET path=?1 || substr(path,length(?2)+1) WHERE library_id=?3 AND substr(path,1,length(?2)+1)=?2 || '/'", params![destination,operation.target,operation.library_id])?;
                    relocate_backup_references(
                        &tx,
                        &operation.library_id,
                        &operation.target,
                        destination,
                    )?;
                }
                OperationKind::UpdateTags { .. }
                | OperationKind::RemoveTags { .. }
                | OperationKind::UpdateArtwork { .. }
                | OperationKind::RemoveArtwork { .. } => {
                    tx.execute("DELETE FROM file_metadata WHERE file_id IN (SELECT id FROM files WHERE library_id=?1 AND path=?2)", params![operation.library_id,operation.target])?;
                    tx.execute("DELETE FROM file_content_hashes WHERE file_id IN (SELECT id FROM files WHERE library_id=?1 AND path=?2)", params![operation.library_id,operation.target])?;
                }
            }
        }
        if operation.execution == ExecutionStatus::Applied {
            let linked: Option<(String, String)> = tx
                .query_row(
                    "SELECT o.operation_json,o.batch_id FROM operation_undos u
                 JOIN operations o ON o.id=u.original_id
                 WHERE u.inverse_id=?1 AND o.execution_status='applied'",
                    [&operation.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((encoded, original_batch)) = linked {
                let mut original: Operation = serde_json::from_str(&encoded)
                    .map_err(|error| DatabaseError::Invalid(error.to_string()))?;
                original.execution = ExecutionStatus::Reverted;
                tx.execute(
                    "UPDATE operations SET execution_status='reverted',operation_json=?1 WHERE id=?2",
                    params![json(&original)?, original.id],
                )?;
                tx.execute(
                    "UPDATE operation_batches SET state=CASE WHEN EXISTS(
                        SELECT 1 FROM operations WHERE batch_id=?1 AND execution_status='applied'
                     ) THEN 'partially_reverted' ELSE 'reverted' END WHERE id=?1",
                    [&original_batch],
                )?;
                tx.execute(
                    "INSERT INTO operation_history(id,operation_id,event,details_json,created_at)
                     VALUES (?1,?2,'reverted',?3,?4)",
                    params![
                        format!("undo:{}:{}", event_id.len(), event_id),
                        original.id,
                        serde_json::json!({"inverse_operation": operation.id}).to_string(),
                        created_at
                    ],
                )?;
            }
        }
        let execution = status(&operation.execution)?;
        tx.execute("UPDATE operations SET operation_json=?1,execution_status=?2 WHERE id=?3 AND batch_id=?4 AND execution_status IN ('applying','uncertain')", params![json(operation)?,execution,operation.id,batch_id])?;
        let details = serde_json::json!({"message": detail, "conflict": operation.conflict});
        tx.execute("INSERT INTO operation_history(id,operation_id,event,details_json,created_at) VALUES (?1,?2,?3,?4,?5)", params![event_id,operation.id,execution,details.to_string(),created_at])?;
        tx.execute(
            "UPDATE operation_batches SET state='applying' WHERE id=?1 AND state='prepared'",
            [batch_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    // Originals are kept alongside their edited files. Move their durable
    // references in the same transaction as the directory's operation result.
    fn relocate_backup_references(
        tx: &rusqlite::Transaction<'_>,
        library_id: &str,
        from: &str,
        to: &str,
    ) -> Result<()> {
        use std::path::Path;
        let root: String = tx.query_row(
            "SELECT root_path FROM libraries WHERE id=?1",
            [library_id],
            |r| r.get(0),
        )?;
        let source = Path::new(&root).join(from);
        let destination = Path::new(&root).join(to);
        let operations: Vec<(String, String)> = {
            let mut statement = tx.prepare("SELECT o.id,o.operation_json FROM operations o JOIN operation_batches b ON b.id=o.batch_id WHERE b.library_id=?1")?;
            let rows = statement.query_map([library_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (id, value) in operations {
            let mut operation: Operation =
                serde_json::from_str(&value).map_err(|e| DatabaseError::Invalid(e.to_string()))?;
            if let Some(path) = &operation.backup_reference
                && let Ok(suffix) = Path::new(path).strip_prefix(&source)
            {
                let updated = destination.join(suffix);
                operation.backup_reference = Some(
                    updated
                        .to_str()
                        .ok_or_else(|| DatabaseError::Invalid("backup path must be UTF-8".into()))?
                        .to_owned(),
                );
                tx.execute(
                    "UPDATE operations SET operation_json=?1 WHERE id=?2",
                    params![json(&operation)?, id],
                )?;
            }
        }
        let backups: Vec<(String, String)> = {
            let mut statement = tx.prepare("SELECT b.id,b.path FROM backups b JOIN operations o ON o.id=b.operation_id JOIN operation_batches batch ON batch.id=o.batch_id WHERE batch.library_id=?1")?;
            let rows = statement.query_map([library_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (id, path) in backups {
            if let Ok(suffix) = Path::new(&path).strip_prefix(&source) {
                let updated = destination.join(suffix);
                let updated = updated
                    .to_str()
                    .ok_or_else(|| DatabaseError::Invalid("backup path must be UTF-8".into()))?;
                tx.execute(
                    "UPDATE backups SET path=?1 WHERE id=?2",
                    params![updated, id],
                )?;
            }
        }
        Ok(())
    }

    /// Derive the final batch status from recorded results. A batch with any
    /// pending operation is left applying for explicit recovery or completion.
    pub fn finish(conn: &mut Connection, batch_id: &str) -> Result<BatchStatus> {
        let tx = conn.transaction()?;
        let (total, pending, applied): (i64,i64,i64) = tx.query_row("SELECT count(*),coalesce(sum(execution_status IN ('pending','applying','uncertain')),0),coalesce(sum(execution_status='applied'),0) FROM operations WHERE batch_id=?1 AND review_status='accepted'", [batch_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM operation_batches WHERE id=?1 AND state IN ('prepared','applying'))", [batch_id], |r| r.get(0))?;
        if !exists || total == 0 || pending != 0 {
            return Err(DatabaseError::Invalid(
                "batch is missing, already finished, or has pending operations".into(),
            ));
        }
        let state = if applied == total {
            BatchStatus::Applied
        } else if applied == 0 {
            BatchStatus::Failed
        } else {
            BatchStatus::PartiallyApplied
        };
        tx.execute(
            "UPDATE operation_batches SET state=?1 WHERE id=?2",
            params![status(&state)?, batch_id],
        )?;
        tx.commit()?;
        Ok(state)
    }
}
