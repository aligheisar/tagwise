//! Validation and conflict detection for proposed filesystem operations.
//!
//! Validation is a preflight check, not authorization to modify a path later:
//! callers must revalidate at the point of mutation and defend against races.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use tagwise_core::{Conflict, ExpectedFileState, Operation, OperationKind, ReviewStatus};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ValidationError {
    #[error("invalid operation: {0}")]
    Invalid(String),
    #[error("filesystem error: {0}")]
    Io(#[from] io::Error),
    #[error("operation conflicts with the filesystem: {}", .0.reason)]
    Conflict(Conflict),
    #[error("filesystem effect requires reconciliation: {0}")]
    Uncertain(String),
}

/// Validated paths. These are snapshots and must not be used without further
/// race-safe validation when changing the filesystem.
#[derive(Debug, PartialEq, Eq)]
pub struct ValidatedOperation {
    pub source: PathBuf,
    pub destination: Option<PathBuf>,
}

fn nanos(time: SystemTime) -> io::Result<i64> {
    let value = match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i128::try_from(d.as_nanos()),
        Err(e) => i128::try_from(e.duration().as_nanos()).map(|n| -n),
    }
    .map_err(|_| io::Error::other("timestamp out of range"))?;
    i64::try_from(value).map_err(|_| io::Error::other("timestamp out of range"))
}

#[cfg(unix)]
fn same_file_identity(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

#[cfg(not(unix))]
fn same_file_identity(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
    true
}

#[cfg(target_os = "linux")]
fn open_regular_nofollow(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    Ok(File::from(fd))
}

#[cfg(not(target_os = "linux"))]
fn open_regular_nofollow(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Capture attributes and, for regular files, optionally a SHA-256 digest.
/// Reject changes observed during capture so proposals never use a mixed state.
pub fn capture_state(path: &Path, hash: bool) -> io::Result<ExpectedFileState> {
    let before = fs::symlink_metadata(path)?;
    if before.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            tagwise_filesystem::SymlinkPathError,
        ));
    }
    if !(before.is_file() || before.is_dir()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target must be a regular file or directory",
        ));
    }
    let content_hash = if hash {
        if before.is_dir() {
            Some(directory_hash(path)?)
        } else {
            let mut file = open_regular_nofollow(path)?;
            if !same_file_identity(&before, &file.metadata()?) {
                return Err(io::Error::other("target changed before hashing"));
            }
            let mut digest = Sha256::new();
            let mut buffer = [0; 65536];
            loop {
                let n = file.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                digest.update(&buffer[..n]);
            }
            if !same_file_identity(&before, &file.metadata()?) {
                return Err(io::Error::other("target changed while hashing"));
            }
            Some(format!("sha256:{:x}", digest.finalize()))
        }
    } else {
        None
    };
    let after = fs::symlink_metadata(path)?;
    if before.file_type() != after.file_type()
        || !same_file_identity(&before, &after)
        || before.len() != after.len()
        || before.modified()? != after.modified()?
    {
        return Err(io::Error::other("target changed while capturing state"));
    }
    Ok(ExpectedFileState {
        size: after.len(),
        modified_unix_nanos: nanos(after.modified()?)?,
        content_hash,
    })
}

/// Hash the complete directory tree, including file contents and empty
/// directories. Symlinks and special files are rejected instead of followed.
fn directory_hash(path: &Path) -> io::Result<String> {
    let mut entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    let mut digest = Sha256::new();
    digest.update(b"tagwise-directory-v1\0");
    for entry in entries {
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
        let metadata = fs::symlink_metadata(entry.path())?;
        let kind = if metadata.is_file() {
            b'f'
        } else if metadata.is_dir() {
            b'd'
        } else if metadata.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                tagwise_filesystem::SymlinkPathError,
            ));
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "directory contains a special file",
            ));
        };
        digest.update([kind]);
        let state = capture_state(&entry.path(), true)?;
        digest.update(state.size.to_le_bytes());
        digest.update(state.modified_unix_nanos.to_le_bytes());
        digest.update(state.content_hash.expect("hash requested").as_bytes());
    }
    Ok(format!("sha256-tree-v1:{:x}", digest.finalize()))
}

/// Registered roots are stored canonically. Never follow a replacement
/// symlink at the registered path to a different directory.
fn registered_root(root: &Path) -> io::Result<PathBuf> {
    let metadata = fs::symlink_metadata(root)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "registered root is not a real directory",
        ));
    }
    let canonical = tagwise_filesystem::normalize_root(root)?;
    if canonical != root {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "registered root was redirected",
        ));
    }
    Ok(canonical)
}

/// Keep the batch's root inode open so replacing the directory at the same
/// canonical path cannot silently redirect later operations.
struct RootGuard {
    path: PathBuf,
    handle: File,
}

impl RootGuard {
    fn new(root: &Path) -> io::Result<Self> {
        let path = registered_root(root)?;
        #[cfg(target_os = "linux")]
        let handle = {
            use rustix::fs::{Mode, OFlags, open};
            File::from(
                open(
                    &path,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                    Mode::empty(),
                )
                .map_err(io::Error::from)?,
            )
        };
        #[cfg(not(target_os = "linux"))]
        let handle = File::open(&path)?;
        let guard = Self { path, handle };
        guard.check()?;
        Ok(guard)
    }

    fn check(&self) -> io::Result<()> {
        registered_root(&self.path)?;
        let original = self.handle.metadata()?;
        let current = fs::symlink_metadata(&self.path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if original.dev() != current.dev() || original.ino() != current.ino() {
                return Err(io::Error::other(
                    "registered library root was replaced during execution",
                ));
            }
        }
        #[cfg(not(unix))]
        let _ = (original, current);
        Ok(())
    }
}

fn reject_internal_path(path: &Path) -> Result<(), ValidationError> {
    let normalized: PathBuf = path.components().collect();
    if normalized.as_os_str() != path.as_os_str() {
        return Err(ValidationError::Invalid(
            "operation path must use normalized relative components".into(),
        ));
    }
    if path.components().any(|component| {
        component
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(b".tagwise-")
    }) {
        return Err(ValidationError::Invalid(
            "operation targets a reserved TagWise staging directory".into(),
        ));
    }
    Ok(())
}

fn classify_path_error(error: io::Error, operation: &Operation, role: &str) -> ValidationError {
    if error
        .get_ref()
        .is_some_and(|inner| inner.is::<tagwise_filesystem::SymlinkPathError>())
    {
        ValidationError::Conflict(Conflict {
            reason: format!("{role} path contains a symlink"),
            expected: operation.expected.clone(),
            actual: None,
        })
    } else {
        ValidationError::Io(error)
    }
}

fn classify_source_error(error: io::Error, operation: &Operation) -> ValidationError {
    if error.kind() == io::ErrorKind::NotFound {
        ValidationError::Conflict(Conflict {
            reason: "source no longer exists".into(),
            expected: operation.expected.clone(),
            actual: None,
        })
    } else {
        classify_path_error(error, operation, "source")
    }
}

/// Check a proposal against a registered library and current filesystem state.
/// Paths are relative to the library root and no symlinks are accepted.
pub fn validate(
    root: &Path,
    library_id: &str,
    operation: &Operation,
) -> Result<ValidatedOperation, ValidationError> {
    operation
        .validate()
        .map_err(|e| ValidationError::Invalid(e.into()))?;
    if operation.library_id != library_id {
        return Err(ValidationError::Invalid(
            "operation belongs to another library".into(),
        ));
    }
    if operation.review != ReviewStatus::Accepted {
        return Err(ValidationError::Invalid(
            "operation has not been accepted".into(),
        ));
    }
    if operation.execution != tagwise_core::ExecutionStatus::Pending {
        return Err(ValidationError::Invalid(
            "operation has already been executed".into(),
        ));
    }
    let root = registered_root(root)?;
    reject_internal_path(Path::new(&operation.target))?;
    let source = tagwise_filesystem::validate_target(&root, Path::new(&operation.target))
        .map_err(|error| classify_path_error(error, operation, "source"))?;
    if matches!(
        operation.kind,
        OperationKind::RenameDirectory { .. } | OperationKind::MoveDirectory { .. }
    ) && !operation
        .expected
        .content_hash
        .as_deref()
        .is_some_and(|hash| hash.starts_with("sha256-tree-v1:"))
    {
        return Err(ValidationError::Invalid(
            "directory operations require a complete tree hash".into(),
        ));
    }
    if !matches!(
        operation.kind,
        OperationKind::RenameDirectory { .. } | OperationKind::MoveDirectory { .. }
    ) && !operation
        .expected
        .content_hash
        .as_deref()
        .is_some_and(is_sha256)
    {
        return Err(ValidationError::Invalid(
            "file operations require a SHA-256 content hash".into(),
        ));
    }
    let actual = match capture_state(&source, operation.expected.content_hash.is_some()) {
        Ok(state) => state,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(ValidationError::Conflict(Conflict {
                reason: "source no longer exists".into(),
                expected: operation.expected.clone(),
                actual: None,
            }));
        }
        Err(e) => return Err(classify_path_error(e, operation, "source")),
    };
    if actual != operation.expected {
        return Err(ValidationError::Conflict(Conflict {
            reason: "source has changed".into(),
            expected: operation.expected.clone(),
            actual: Some(actual),
        }));
    }
    let metadata = fs::symlink_metadata(&source)?;
    let (destination, directory, rename) = match &operation.kind {
        OperationKind::RenameFile { destination } => (Some(destination), false, true),
        OperationKind::MoveFile { destination } => (Some(destination), false, false),
        OperationKind::RenameDirectory { destination } => (Some(destination), true, true),
        OperationKind::MoveDirectory { destination } => (Some(destination), true, false),
        _ => (None, false, false),
    };
    if directory != metadata.is_dir() {
        return Err(ValidationError::Invalid(
            "operation does not match target type".into(),
        ));
    }
    let destination = if let Some(destination) = destination {
        reject_internal_path(Path::new(destination))?;
        let destination = tagwise_filesystem::validate_target(&root, Path::new(destination))
            .map_err(|error| classify_path_error(error, operation, "destination"))?;
        if rename && source.parent() != destination.parent() {
            return Err(ValidationError::Invalid(
                "rename must remain in the same directory".into(),
            ));
        }
        if directory && destination.starts_with(&source) {
            return Err(ValidationError::Invalid(
                "cannot move a directory into itself".into(),
            ));
        }
        match fs::symlink_metadata(&destination) {
            Ok(_) => {
                return Err(ValidationError::Conflict(Conflict {
                    reason: "destination already exists".into(),
                    expected: operation.expected.clone(),
                    actual: Some(actual),
                }));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let parent = destination
            .parent()
            .ok_or_else(|| ValidationError::Invalid("destination has no parent".into()))?;
        if !parent.is_dir() {
            return Err(ValidationError::Invalid(
                "destination parent is not a directory".into(),
            ));
        }
        Some(destination)
    } else {
        None
    };
    Ok(ValidatedOperation {
        source,
        destination,
    })
}

/// Build a file proposal from the persisted index. The expected state is the
/// indexed state rather than a fresh read: an external change after scanning
/// must be detected during execution, not accepted as a new baseline.
pub fn propose_indexed_file(
    conn: &rusqlite::Connection,
    library_id: &str,
    file_id: &str,
    operation_id: &str,
    producer_id: &str,
    kind: OperationKind,
) -> Result<Operation, ExecuteError> {
    if matches!(
        kind,
        OperationKind::RenameDirectory { .. } | OperationKind::MoveDirectory { .. }
    ) {
        return Err(ExecuteError::Invalid(
            "directory operations require a directory proposal".into(),
        ));
    }
    let file = tagwise_database::indexed_files(conn, library_id)?
        .into_iter()
        .find(|file| file.id == file_id)
        .ok_or_else(|| ExecuteError::Invalid("indexed file not found in library".into()))?;
    if file.missing {
        return Err(ExecuteError::Invalid(
            "cannot propose an operation on a missing file".into(),
        ));
    }
    if !file.state.content_hash.as_deref().is_some_and(is_sha256) {
        return Err(ExecuteError::Invalid(
            "indexed file needs a verified content hash; synchronize the library".into(),
        ));
    }
    let op = Operation {
        id: operation_id.into(),
        library_id: library_id.into(),
        target: file.path,
        file_id: Some(file.id),
        producer_id: producer_id.into(),
        kind,
        expected: file.state,
        review: ReviewStatus::Pending,
        execution: tagwise_core::ExecutionStatus::Pending,
        previous_tags: None,
        backup_reference: None,
        conflict: None,
    };
    op.validate()
        .map_err(|error| ExecuteError::Invalid(error.into()))?;
    for path in operation_paths(&op) {
        if path.as_os_str().is_empty()
            || path
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(ExecuteError::Invalid(
                "proposal paths must be relative and contain no traversal".into(),
            ));
        }
        reject_internal_path(&path).map_err(|error| ExecuteError::Invalid(error.to_string()))?;
    }
    Ok(op)
}

/// Capture a full directory-tree baseline when constructing a directory
/// proposal. Later changes are detected when the accepted proposal is applied.
pub fn propose_directory(
    conn: &mut rusqlite::Connection,
    library_id: &str,
    target: &str,
    operation_id: &str,
    producer_id: &str,
    kind: OperationKind,
) -> Result<Operation, ExecuteError> {
    if !matches!(
        kind,
        OperationKind::RenameDirectory { .. } | OperationKind::MoveDirectory { .. }
    ) {
        return Err(ExecuteError::Invalid(
            "expected a directory move or rename".into(),
        ));
    }
    let guard = registered_guard(conn, library_id)?;
    reject_internal_path(Path::new(target))
        .map_err(|error| ExecuteError::Invalid(error.to_string()))?;
    let source = tagwise_filesystem::validate_target(&guard.path, Path::new(target))
        .map_err(|error| ExecuteError::Invalid(error.to_string()))?;
    if !fs::symlink_metadata(&source)
        .map_err(|error| ExecuteError::Invalid(error.to_string()))?
        .is_dir()
    {
        return Err(ExecuteError::Invalid(
            "directory proposal target is not a directory".into(),
        ));
    }
    let expected =
        capture_state(&source, true).map_err(|error| ExecuteError::Invalid(error.to_string()))?;
    guard
        .check()
        .map_err(|error| ExecuteError::Invalid(error.to_string()))?;
    let op = Operation {
        id: operation_id.into(),
        library_id: library_id.into(),
        target: target.into(),
        file_id: None,
        producer_id: producer_id.into(),
        kind,
        expected,
        review: ReviewStatus::Pending,
        execution: tagwise_core::ExecutionStatus::Pending,
        previous_tags: None,
        backup_reference: None,
        conflict: None,
    };
    let mut check = op.clone();
    check.review = ReviewStatus::Accepted;
    validate(&guard.path, library_id, &check)
        .map_err(|error| ExecuteError::Invalid(error.to_string()))?;
    guard
        .check()
        .map_err(|error| ExecuteError::Invalid(error.to_string()))?;
    Ok(op)
}

fn is_sha256(hash: &str) -> bool {
    hash.starts_with("sha256:")
        && hash.len() == 71
        && hash[7..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// The executor stops if a result cannot be persisted, because a filesystem
/// effect might already have occurred and must not be blindly repeated.
#[derive(Debug, Error)]
pub enum ExecuteError {
    #[error("database error: {0}")]
    Database(#[from] tagwise_database::DatabaseError),
    #[error("invalid batch: {0}")]
    Invalid(String),
    #[error("execution stopped: {0}")]
    Uncertain(String),
}

/// Prepare and execute a reviewed batch, recording each outcome before moving
/// to the next operation. Same-filesystem moves and metadata edits are
/// supported on Linux; unsupported platforms return explicit failures.
pub fn execute_batch(
    conn: &mut rusqlite::Connection,
    batch: &mut tagwise_core::OperationBatch,
    created_at: &str,
) -> Result<(), ExecuteError> {
    if !batch
        .operations
        .iter()
        .any(|op| op.review == ReviewStatus::Accepted)
    {
        return Err(ExecuteError::Invalid(
            "batch has no accepted operations".into(),
        ));
    }
    tagwise_database::operation_store::prepare(conn, batch, created_at)?;
    execute_prepared_batch(conn, batch, created_at)
}

/// Start a persisted, untouched prepared batch. Applying or partially executed
/// batches require reconciliation and are never resumed automatically.
pub fn execute_prepared_batch(
    conn: &mut rusqlite::Connection,
    batch: &mut tagwise_core::OperationBatch,
    created_at: &str,
) -> Result<(), ExecuteError> {
    use tagwise_core::{BatchStatus, ExecutionStatus};
    if created_at.trim().is_empty()
        || batch.status != BatchStatus::Prepared
        || !batch
            .operations
            .iter()
            .any(|op| op.review == ReviewStatus::Accepted)
        || tagwise_database::operation_store::load(conn, &batch.id)?.as_ref() != Some(batch)
    {
        return Err(ExecuteError::Invalid(
            "batch must match a persisted, untouched prepared batch".into(),
        ));
    }
    let root_guard = registered_guard(conn, &batch.library_id)?;
    let mut blocked_paths: Vec<PathBuf> = Vec::new();
    let mut blocked_files: Vec<(u64, u64)> = Vec::new();
    for op in &mut batch.operations {
        if op.review != ReviewStatus::Accepted {
            continue;
        }
        tagwise_database::operation_store::begin(conn, &batch.id, op)?;
        batch.status = BatchStatus::Applying;
        let paths = operation_paths(op);
        let identities = operation_file_identities(&root_guard.path, &paths);
        let blocked = identities
            .iter()
            .any(|identity| blocked_files.contains(identity))
            || paths.iter().any(|path| {
                blocked_paths
                    .iter()
                    .any(|prior| path.starts_with(prior) || prior.starts_with(path))
            });
        let result = if blocked {
            Err(ValidationError::Invalid(
                "operation depends on a failed or conflicting operation".into(),
            ))
        } else {
            execute_one(conn, &root_guard, &batch.library_id, &batch.id, op)
        };
        let detail = match result {
            Ok(()) => {
                op.execution = ExecutionStatus::Applied;
                String::new()
            }
            Err(ValidationError::Conflict(conflict)) => {
                let reason = conflict.reason.clone();
                op.execution = ExecutionStatus::Conflict;
                op.conflict = Some(conflict);
                reason
            }
            Err(ValidationError::Uncertain(message)) => {
                op.execution = ExecutionStatus::Uncertain;
                let event_id = format!("{}:{}:{}", batch.id.len(), batch.id, op.id);
                if let Err(error) = tagwise_database::operation_store::record_result(
                    conn, &batch.id, op, &event_id, created_at, &message,
                ) {
                    op.execution = ExecutionStatus::Applying;
                    return Err(ExecuteError::Uncertain(format!(
                        "{message}; could not persist uncertain result: {error}"
                    )));
                }
                return Err(ExecuteError::Uncertain(message));
            }
            Err(error) => {
                op.execution = ExecutionStatus::Failed;
                error.to_string()
            }
        };
        if op.execution != ExecutionStatus::Applied {
            blocked_files.extend(identities);
            blocked_files.extend(operation_file_identities(&root_guard.path, &paths));
            blocked_paths.extend(paths);
        }
        let event_id = format!("{}:{}:{}", batch.id.len(), batch.id, op.id);
        if let Err(error) = tagwise_database::operation_store::record_result(
            conn, &batch.id, op, &event_id, created_at, &detail,
        ) {
            if op.execution == ExecutionStatus::Applied {
                let message = format!(
                    "filesystem mutation completed but result could not be recorded: {error}"
                );
                op.execution = ExecutionStatus::Uncertain;
                if tagwise_database::operation_store::record_result(
                    conn, &batch.id, op, &event_id, created_at, &message,
                )
                .is_err()
                {
                    op.execution = ExecutionStatus::Applying;
                }
                return Err(ExecuteError::Uncertain(message));
            }
            op.execution = ExecutionStatus::Applying;
            return Err(error.into());
        }
    }
    batch.status = tagwise_database::operation_store::finish(conn, &batch.id)?;
    Ok(())
}

fn registered_guard(
    conn: &mut rusqlite::Connection,
    library_id: &str,
) -> Result<RootGuard, ExecuteError> {
    let root = tagwise_database::LibraryService::new(conn)
        .get(library_id)?
        .ok_or_else(|| ExecuteError::Invalid("library is not registered".into()))?
        .root;
    let guard = RootGuard::new(Path::new(&root)).map_err(|error| {
        ExecuteError::Invalid(format!("cannot pin registered library root: {error}"))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let identity = tagwise_database::registered_root_identity(conn, library_id)?
            .ok_or_else(|| ExecuteError::Invalid("library root identity is unavailable; re-register the library before applying operations".into()))?;
        let metadata = guard
            .handle
            .metadata()
            .map_err(|error| ExecuteError::Invalid(error.to_string()))?;
        if identity != (metadata.dev(), metadata.ino()) {
            return Err(ExecuteError::Invalid(
                "registered library root identity changed".into(),
            ));
        }
    }
    Ok(guard)
}

fn operation_paths(op: &Operation) -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from(&op.target)];
    match &op.kind {
        OperationKind::RenameFile { destination }
        | OperationKind::MoveFile { destination }
        | OperationKind::RenameDirectory { destination }
        | OperationKind::MoveDirectory { destination } => paths.push(PathBuf::from(destination)),
        _ => {}
    }
    paths
}

#[cfg(unix)]
fn operation_file_identities(root: &Path, paths: &[PathBuf]) -> Vec<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    paths
        .iter()
        .filter_map(|path| {
            reject_internal_path(path).ok()?;
            let path = tagwise_filesystem::validate_target(root, path).ok()?;
            let metadata = fs::symlink_metadata(path).ok()?;
            if metadata.is_file() && !metadata.file_type().is_symlink() {
                Some((metadata.dev(), metadata.ino()))
            } else {
                None
            }
        })
        .collect()
}

#[cfg(not(unix))]
fn operation_file_identities(_root: &Path, _paths: &[PathBuf]) -> Vec<(u64, u64)> {
    Vec::new()
}

fn execute_one(
    conn: &mut rusqlite::Connection,
    root_guard: &RootGuard,
    library_id: &str,
    batch_id: &str,
    op: &mut Operation,
) -> Result<(), ValidationError> {
    root_guard.check()?;
    let root = root_guard.path.as_path();
    let paths = validate(root, library_id, op)?;
    match &op.kind {
        OperationKind::RenameFile { .. }
        | OperationKind::MoveFile { .. }
        | OperationKind::RenameDirectory { .. }
        | OperationKind::MoveDirectory { .. } => {
            validate_index_destination(conn, op)?;
            move_noclobber(root_guard, op, &paths)
        }
        _ => edit_metadata(conn, root_guard, batch_id, op),
    }
}

fn validate_index_destination(
    conn: &rusqlite::Connection,
    op: &Operation,
) -> Result<(), ValidationError> {
    let (destination, directory) = match &op.kind {
        OperationKind::RenameFile { destination } | OperationKind::MoveFile { destination } => {
            (destination, false)
        }
        OperationKind::RenameDirectory { destination }
        | OperationKind::MoveDirectory { destination } => (destination, true),
        _ => return Ok(()),
    };
    let occupied: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM files WHERE library_id=?1 AND (path=?2 OR (?3 AND substr(path,1,length(?2)+1)=?2 || '/')))",
        rusqlite::params![op.library_id, destination, directory], |row| row.get(0),
    ).map_err(|e| ValidationError::Invalid(format!("cannot check indexed destination: {e}")))?;
    if occupied {
        return Err(ValidationError::Conflict(Conflict {
            reason:
                "destination conflicts with an indexed file, including retained missing entries"
                    .into(),
            expected: op.expected.clone(),
            actual: None,
        }));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn check_parent_location(fd: &impl std::os::fd::AsFd, expected: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let actual = fs::read_link(format!("/proc/self/fd/{}", fd.as_fd().as_raw_fd()))?;
    if actual != expected {
        return Err(io::Error::other(format!(
            "parent directory moved: expected {}, actual {}",
            expected.display(),
            actual.display()
        )));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn sync_after_mutation(
    first: &impl std::os::fd::AsFd,
    second: &impl std::os::fd::AsFd,
) -> Result<(), ValidationError> {
    rustix::fs::fsync(first)
        .and_then(|_| rustix::fs::fsync(second))
        .map_err(|e| {
            ValidationError::Uncertain(format!(
                "filesystem mutation occurred but directory sync failed: {e}"
            ))
        })
}

#[cfg(target_os = "linux")]
fn move_noclobber(
    root_guard: &RootGuard,
    op: &Operation,
    paths: &ValidatedOperation,
) -> Result<(), ValidationError> {
    use rustix::fs::{Mode, OFlags, RenameFlags, open, openat, renameat_with};
    use std::os::fd::AsRawFd;
    fn parent_fd(root: &Path, relative: &Path) -> io::Result<std::os::fd::OwnedFd> {
        let mut dir = open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?;
        for part in relative.parent().unwrap_or(Path::new("")).components() {
            let std::path::Component::Normal(name) = part else {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsafe path"));
            };
            dir = openat(
                &dir,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            )?;
        }
        Ok(dir)
    }
    let destination = match &op.kind {
        OperationKind::RenameFile { destination }
        | OperationKind::MoveFile { destination }
        | OperationKind::RenameDirectory { destination }
        | OperationKind::MoveDirectory { destination } => Path::new(destination),
        _ => return Err(ValidationError::Invalid("not a move".into())),
    };
    let source = Path::new(&op.target);
    let root = registered_root(&root_guard.path)?;
    let source_parent = parent_fd(&root, source)?;
    let dest_parent = parent_fd(&root, destination)?;
    let source_name = source
        .file_name()
        .ok_or_else(|| ValidationError::Invalid("missing source name".into()))?;
    let dest_name = destination
        .file_name()
        .ok_or_else(|| ValidationError::Invalid("missing destination name".into()))?;
    let anchored =
        PathBuf::from(format!("/proc/self/fd/{}", source_parent.as_raw_fd())).join(source_name);
    let actual = capture_state(&anchored, op.expected.content_hash.is_some())
        .map_err(|error| classify_source_error(error, op))?;
    if actual != op.expected {
        return Err(ValidationError::Conflict(Conflict {
            reason: "source changed immediately before move".into(),
            expected: op.expected.clone(),
            actual: Some(actual),
        }));
    }
    let source_parent_path = root.join(source.parent().unwrap_or(Path::new("")));
    let dest_parent_path = root.join(destination.parent().unwrap_or(Path::new("")));
    root_guard.check()?;
    check_parent_location(&source_parent, &source_parent_path)?;
    check_parent_location(&dest_parent, &dest_parent_path)?;
    match renameat_with(
        &source_parent,
        source_name,
        &dest_parent,
        dest_name,
        RenameFlags::NOREPLACE,
    ) {
        Ok(()) => {}
        Err(rustix::io::Errno::EXIST) => {
            return Err(ValidationError::Conflict(Conflict {
                reason: "destination already exists".into(),
                expected: op.expected.clone(),
                actual: Some(actual),
            }));
        }
        Err(rustix::io::Errno::XDEV) => {
            return Err(ValidationError::Invalid(
                "cross-filesystem moves are not supported".into(),
            ));
        }
        Err(e) => return Err(classify_source_error(io::Error::from(e), op)),
    }
    sync_after_mutation(&source_parent, &dest_parent)?;
    root_guard
        .check()
        .map_err(|e| ValidationError::Uncertain(format!("move completed but {e}")))?;
    check_parent_location(&source_parent, &source_parent_path)
        .and_then(|_| check_parent_location(&dest_parent, &dest_parent_path))
        .map_err(|e| ValidationError::Uncertain(format!("move completed but {e}")))?;
    let moved = PathBuf::from(format!("/proc/self/fd/{}", dest_parent.as_raw_fd())).join(dest_name);
    let verified = capture_state(&moved, op.expected.content_hash.is_some()).map_err(|e| {
        ValidationError::Uncertain(format!("move completed but verification failed: {e}"))
    })?;
    if verified != op.expected {
        // Never overwrite a newly created source while attempting recovery.
        if renameat_with(
            &dest_parent,
            dest_name,
            &source_parent,
            source_name,
            RenameFlags::NOREPLACE,
        )
        .is_ok()
            && sync_after_mutation(&source_parent, &dest_parent).is_ok()
            && capture_state(&anchored, op.expected.content_hash.is_some())
                .is_ok_and(|state| state == verified)
        {
            return Err(ValidationError::Conflict(Conflict {
                reason: "source changed during move; the changed source was restored".into(),
                expected: op.expected.clone(),
                actual: Some(verified),
            }));
        }
        return Err(ValidationError::Uncertain("move completed with an unexpected source and could not be safely restored; manual inspection required".into()));
    }
    if paths.destination.is_none() {
        return Err(ValidationError::Uncertain(
            "move destination is missing from validation; manual inspection required".into(),
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn move_noclobber(
    _root_guard: &RootGuard,
    _op: &Operation,
    _paths: &ValidatedOperation,
) -> Result<(), ValidationError> {
    Err(ValidationError::Invalid(
        "safe no-overwrite moves are unsupported on this platform".into(),
    ))
}

#[cfg(target_os = "linux")]
fn capture_open_file(file: &File) -> io::Result<ExpectedFileState> {
    use std::os::unix::fs::FileExt;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(io::Error::other("open source is not a regular file"));
    }
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    let mut offset = 0u64;
    loop {
        let n = file.read_at(&mut buffer, offset)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
        offset = offset
            .checked_add(n as u64)
            .ok_or_else(|| io::Error::other("file is too large"))?;
    }
    let after = file.metadata()?;
    if !same_file_identity(&before, &after)
        || before.len() != after.len()
        || before.modified()? != after.modified()?
    {
        return Err(io::Error::other("open file changed while hashing"));
    }
    Ok(ExpectedFileState {
        size: after.len(),
        modified_unix_nanos: nanos(after.modified()?)?,
        content_hash: Some(format!("sha256:{:x}", digest.finalize())),
    })
}

#[cfg(target_os = "linux")]
fn path_names_file(path: &Path, file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let path_metadata = fs::symlink_metadata(path)?;
    let file_metadata = file.metadata()?;
    Ok(path_metadata.is_file()
        && !path_metadata.file_type().is_symlink()
        && path_metadata.dev() == file_metadata.dev()
        && path_metadata.ino() == file_metadata.ino())
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileAttributes {
    uid: u32,
    gid: u32,
    mode: u32,
    inode_flags: u32,
    xattrs: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
}

#[cfg(target_os = "linux")]
fn read_file_attributes(file: &File) -> io::Result<FileAttributes> {
    use rustix::fs::{fgetxattr, fgetxattr_query, flistxattr, flistxattr_query};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    const MAX_XATTR_BYTES: usize = 1 << 20;
    let metadata = file.metadata()?;
    // These kernel-maintained bits describe physical allocation, rather than
    // a user policy that can be transferred to a newly written inode.
    const INTERNAL_FLAGS: u32 =
        0x0000_0300 | 0x0004_0000 | 0x0008_0000 | 0x0020_0000 | 0x0040_0000 | 0x1000_0000;
    let inode_flags = rustix::fs::ioctl_getflags(file)
        .map_err(io::Error::from)?
        .bits()
        & !INTERNAL_FLAGS;
    let list_len = flistxattr_query(file).map_err(io::Error::from)?;
    if list_len > MAX_XATTR_BYTES {
        return Err(io::Error::other("extended attribute list too large"));
    }
    let mut list = vec![0; list_len];
    if list_len != 0 {
        let actual = flistxattr(file, &mut list[..]).map_err(io::Error::from)?;
        list.truncate(actual);
    }
    let mut xattrs = std::collections::BTreeMap::new();
    for name in list
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let name_os = std::ffi::OsStr::from_bytes(name);
        let size = fgetxattr_query(file, name_os).map_err(io::Error::from)?;
        if size > MAX_XATTR_BYTES {
            return Err(io::Error::other("extended attribute value too large"));
        }
        let mut value = vec![0; size];
        if size != 0 {
            let actual = fgetxattr(file, name_os, &mut value[..]).map_err(io::Error::from)?;
            value.truncate(actual);
        }
        xattrs.insert(name.to_vec(), value);
    }
    Ok(FileAttributes {
        uid: metadata.uid(),
        gid: metadata.gid(),
        mode: metadata.mode() & 0o7777,
        inode_flags,
        xattrs,
    })
}

#[cfg(target_os = "linux")]
fn preserve_file_attributes(source: &Path, staged: &Path) -> io::Result<FileAttributes> {
    use rustix::fs::{Gid, Mode, Uid, XattrFlags, fchmod, fchown, fremovexattr, fsetxattr};
    use std::os::unix::ffi::OsStrExt;
    let input = open_regular_nofollow(source)?;
    let output = open_regular_nofollow(staged)?;
    let original = read_file_attributes(&input)?;
    let existing = read_file_attributes(&output)?;
    const IMMUTABLE_OR_APPEND: u32 = 0x10 | 0x20;
    const SUPPORTED_TRANSFER_FLAGS: u32 = 0x08 | 0x40 | 0x80; // sync, nodump, noatime
    if original.inode_flags & IMMUTABLE_OR_APPEND != 0 {
        return Err(io::Error::other(
            "metadata edits of immutable or append-only files are unsupported",
        ));
    }
    let differing_flags = original.inode_flags ^ existing.inode_flags;
    if differing_flags & !SUPPORTED_TRANSFER_FLAGS != 0 {
        return Err(io::Error::other(
            "filesystem inode flags cannot be preserved safely",
        ));
    }
    if original.uid == u32::MAX || original.gid == u32::MAX {
        return Err(io::Error::other(
            "filesystem ownership is not representable",
        ));
    }
    if original.uid != existing.uid || original.gid != existing.gid {
        fchown(
            &output,
            Some(Uid::from_raw(original.uid)),
            Some(Gid::from_raw(original.gid)),
        )
        .map_err(io::Error::from)?;
    }
    for name in existing.xattrs.keys() {
        if !original.xattrs.contains_key(name) {
            fremovexattr(&output, std::ffi::OsStr::from_bytes(name)).map_err(io::Error::from)?;
        }
    }
    fchmod(&output, Mode::from_raw_mode(original.mode)).map_err(io::Error::from)?;
    for (name, value) in &original.xattrs {
        if read_file_attributes(&output)?.xattrs.get(name) != Some(value) {
            fsetxattr(
                &output,
                std::ffi::OsStr::from_bytes(name),
                value,
                XattrFlags::empty(),
            )
            .map_err(io::Error::from)?;
        }
    }
    if differing_flags != 0 {
        let flags = rustix::fs::ioctl_getflags(&output)
            .map_err(io::Error::from)?
            .bits();
        let updated =
            (flags & !SUPPORTED_TRANSFER_FLAGS) | (original.inode_flags & SUPPORTED_TRANSFER_FLAGS);
        rustix::fs::ioctl_setflags(&output, rustix::fs::IFlags::from_bits_retain(updated))
            .map_err(io::Error::from)?;
    }
    if read_file_attributes(&input)? != original || read_file_attributes(&output)? != original {
        return Err(io::Error::other(
            "filesystem attributes changed or could not be preserved",
        ));
    }
    output.sync_all()?;
    Ok(original)
}

#[cfg(target_os = "linux")]
fn has_multiple_hard_links(path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "metadata target is not a regular file",
        ));
    }
    Ok(metadata.nlink() > 1)
}

#[cfg(target_os = "linux")]
fn edit_metadata(
    conn: &mut rusqlite::Connection,
    root_guard: &RootGuard,
    batch_id: &str,
    op: &mut Operation,
) -> Result<(), ValidationError> {
    use rustix::fs::{Mode, OFlags, RenameFlags, open, openat, renameat_with};
    use std::os::fd::AsRawFd;
    use tagwise_metadata::{ArtworkEdit, LoftyMetadata, MetadataEdit, MetadataStore, TagEdit};
    let mut edit = MetadataEdit::default();
    match &op.kind {
        OperationKind::UpdateTags { tags } => {
            edit.tags = tags
                .iter()
                .map(|(field, values)| TagEdit::Set {
                    field: field.clone(),
                    values: values.clone(),
                })
                .collect()
        }
        OperationKind::RemoveTags { fields } => {
            edit.tags = fields
                .iter()
                .map(|field| TagEdit::Remove {
                    field: field.clone(),
                })
                .collect()
        }
        OperationKind::UpdateArtwork { artwork } => {
            edit.artwork = ArtworkEdit::Replace(artwork.clone())
        }
        OperationKind::RemoveArtwork {} => edit.artwork = ArtworkEdit::Remove,
        _ => return Err(ValidationError::Invalid("not a metadata operation".into())),
    }
    let relative = Path::new(&op.target);
    let root = registered_root(&root_guard.path)?;
    let mut parent = open(
        &root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    for component in relative.parent().unwrap_or(Path::new("")).components() {
        let std::path::Component::Normal(name) = component else {
            return Err(ValidationError::Invalid("unsafe path".into()));
        };
        parent = openat(
            &parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
    }
    let name = relative
        .file_name()
        .ok_or_else(|| ValidationError::Invalid("missing file name".into()))?;
    let parent_path = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
    let source = parent_path.join(name);
    let current = capture_state(&source, op.expected.content_hash.is_some())
        .map_err(|error| classify_source_error(error, op))?;
    if current != op.expected {
        return Err(ValidationError::Conflict(Conflict {
            reason: "source changed before metadata edit".into(),
            expected: op.expected.clone(),
            actual: Some(current),
        }));
    }
    if has_multiple_hard_links(&source).map_err(|error| classify_source_error(error, op))? {
        return Err(ValidationError::Conflict(Conflict {
            reason: "metadata edit would split a hard-linked file".into(),
            expected: op.expected.clone(),
            actual: Some(current),
        }));
    }
    let before = LoftyMetadata
        .read(&source)
        .map_err(|e| ValidationError::Invalid(e.to_string()))?;
    // The private directory is retained after exchange: the original is never
    // deleted, including when a concurrent replacement is detected.
    let temporary = tempfile::Builder::new()
        .prefix(".tagwise-")
        .tempdir_in(&parent_path)?;
    let staged = temporary.path().join("replacement");
    LoftyMetadata
        .write_copy(&source, &staged, &edit)
        .map_err(|e| ValidationError::Invalid(e.to_string()))?;
    let attributes = preserve_file_attributes(&source, &staged).map_err(|error| {
        ValidationError::Invalid(format!("cannot preserve filesystem attributes: {error}"))
    })?;
    let written = capture_state(&staged, true)?;
    let current = capture_state(&source, op.expected.content_hash.is_some())
        .map_err(|error| classify_source_error(error, op))?;
    if current != op.expected {
        return Err(ValidationError::Conflict(Conflict {
            reason: "source changed while preparing metadata edit".into(),
            expected: op.expected.clone(),
            actual: Some(current),
        }));
    }
    let temp_fd = open(
        temporary.path(),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let expected_parent = root.join(relative.parent().unwrap_or(Path::new("")));
    check_parent_location(&parent, &expected_parent)?;
    // The metadata adapter syncs file contents; persist both the staged file's
    // directory entry and its containing directory before journaling the path.
    rustix::fs::fsync(&temp_fd)
        .and_then(|_| rustix::fs::fsync(&parent))
        .map_err(io::Error::from)?;
    // Journal the staging location before exchange. Until exchange succeeds,
    // dropping the temporary directory removes only the unused staged copy.
    let retained_name = temporary
        .path()
        .file_name()
        .ok_or_else(|| ValidationError::Invalid("missing backup name".into()))?;
    let backup_path = expected_parent.join(retained_name).join("replacement");
    op.backup_reference = Some(backup_path.to_string_lossy().into_owned());
    op.previous_tags = Some(before.tags);
    if let Err(error) = tagwise_database::operation_store::record_stage(conn, batch_id, op) {
        op.backup_reference = None;
        op.previous_tags = None;
        return Err(ValidationError::Invalid(format!(
            "could not record metadata staging: {error}"
        )));
    }
    if let Err(error) = root_guard
        .check()
        .and_then(|_| check_parent_location(&parent, &expected_parent))
    {
        op.backup_reference = None;
        op.previous_tags = None;
        return Err(error.into());
    }
    let current = match capture_state(&source, true) {
        Ok(state) => state,
        Err(error) => {
            op.backup_reference = None;
            op.previous_tags = None;
            return Err(classify_source_error(error, op));
        }
    };
    if current != op.expected {
        op.backup_reference = None;
        op.previous_tags = None;
        return Err(ValidationError::Conflict(Conflict {
            reason: "source changed before metadata exchange".into(),
            expected: op.expected.clone(),
            actual: Some(current),
        }));
    }
    let linked = match has_multiple_hard_links(&source) {
        Ok(linked) => linked,
        Err(error) => {
            op.backup_reference = None;
            op.previous_tags = None;
            return Err(classify_source_error(error, op));
        }
    };
    let source_attrs =
        match open_regular_nofollow(&source).and_then(|file| read_file_attributes(&file)) {
            Ok(attributes) => attributes,
            Err(error) => {
                op.backup_reference = None;
                op.previous_tags = None;
                return Err(classify_source_error(error, op));
            }
        };
    if source_attrs != attributes {
        op.backup_reference = None;
        op.previous_tags = None;
        return Err(ValidationError::Conflict(Conflict {
            reason: "source filesystem attributes changed before metadata exchange".into(),
            expected: op.expected.clone(),
            actual: Some(current),
        }));
    }
    if linked {
        op.backup_reference = None;
        op.previous_tags = None;
        return Err(ValidationError::Conflict(Conflict {
            reason: "source became hard-linked before metadata exchange".into(),
            expected: op.expected.clone(),
            actual: Some(current),
        }));
    }
    let source_file = match open_regular_nofollow(&source) {
        Ok(file) => file,
        Err(error) => {
            op.backup_reference = None;
            op.previous_tags = None;
            return Err(classify_source_error(error, op));
        }
    };
    let source_state = capture_open_file(&source_file);
    let source_attributes = read_file_attributes(&source_file);
    let safe_to_exchange = source_state
        .as_ref()
        .is_ok_and(|state| *state == op.expected)
        && source_attributes
            .as_ref()
            .is_ok_and(|actual| *actual == attributes)
        && path_names_file(&source, &source_file).unwrap_or(false)
        && root_guard.check().is_ok()
        && check_parent_location(&parent, &expected_parent).is_ok();
    if !safe_to_exchange {
        op.backup_reference = None;
        op.previous_tags = None;
        return Err(ValidationError::Conflict(Conflict {
            reason: "source changed before metadata exchange".into(),
            expected: op.expected.clone(),
            actual: source_state.ok(),
        }));
    }
    if let Err(error) = renameat_with(
        &parent,
        name,
        &temp_fd,
        "replacement",
        RenameFlags::EXCHANGE,
    ) {
        op.backup_reference = None;
        op.previous_tags = None;
        return Err(classify_source_error(io::Error::from(error), op));
    }
    // The exchanged directory now contains the original, so it must never be
    // automatically removed, even on a later error or panic.
    let retained = temporary.keep();
    let displaced = retained.join("replacement");
    sync_after_mutation(&parent, &temp_fd)?;
    root_guard
        .check()
        .map_err(|e| ValidationError::Uncertain(format!("metadata exchange completed but {e}")))?;
    check_parent_location(&parent, &expected_parent).map_err(|e| {
        ValidationError::Uncertain(format!(
            "metadata exchange completed but {e}; retained file may have moved with its parent"
        ))
    })?;
    let result = verify_exchange(
        &parent,
        name,
        &temp_fd,
        &source,
        &displaced,
        &op.expected,
        &written,
        &attributes,
        &backup_path,
        Some(&source_file),
        false,
    );
    match result {
        Ok(()) => Ok(()),
        Err(ValidationError::Conflict(conflict)) => {
            // The retained file is now the unused edit, not an original backup.
            op.backup_reference = None;
            op.previous_tags = None;
            Err(ValidationError::Conflict(conflict))
        }
        Err(error) => Err(error),
    }
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn verify_exchange(
    parent: &impl std::os::fd::AsFd,
    name: &std::ffi::OsStr,
    temp_fd: &impl std::os::fd::AsFd,
    source: &Path,
    displaced: &Path,
    expected: &ExpectedFileState,
    written: &ExpectedFileState,
    attributes: &FileAttributes,
    retained_path: &Path,
    leased: Option<&File>,
    force_restore: bool,
) -> Result<(), ValidationError> {
    use rustix::fs::{RenameFlags, renameat_with};
    let old = match leased {
        Some(file) if path_names_file(displaced, file).unwrap_or(false) => capture_open_file(file),
        Some(_) => Err(io::Error::other("displaced file identity changed")),
        None => capture_state(displaced, expected.content_hash.is_some()),
    };
    let linked = has_multiple_hard_links(displaced);
    let old_attrs = match leased {
        Some(file) => read_file_attributes(file),
        None => open_regular_nofollow(displaced).and_then(|file| read_file_attributes(&file)),
    };
    let installed = capture_state(source, true);
    let installed_attrs =
        open_regular_nofollow(source).and_then(|file| read_file_attributes(&file));
    if !force_restore
        && old.as_ref().is_ok_and(|state| state == expected)
        && old_attrs.as_ref().is_ok_and(|actual| actual == attributes)
        && linked.as_ref().is_ok_and(|linked| !linked)
        && installed.as_ref().is_ok_and(|state| state == written)
        && installed_attrs
            .as_ref()
            .is_ok_and(|actual| actual == attributes)
    {
        return Ok(());
    }
    // The displaced file changed before the exchange. If the installed file
    // is still our staged edit, exchange the two back and verify the restored
    // source. Both files are retained even if a concurrent writer races us.
    if let (Ok(actual), Ok(installed)) = (&old, &installed)
        && (force_restore
            || actual != expected
            || linked.as_ref().is_ok_and(|linked| *linked)
            || old_attrs.as_ref().is_ok_and(|actual| actual != attributes))
        && installed == written
        && installed_attrs
            .as_ref()
            .is_ok_and(|actual| actual == attributes)
        && renameat_with(parent, name, temp_fd, "replacement", RenameFlags::EXCHANGE).is_ok()
        && sync_after_mutation(parent, temp_fd).is_ok()
        && match leased {
            Some(file) => {
                path_names_file(source, file).unwrap_or(false)
                    && capture_open_file(file).is_ok_and(|state| state == *actual)
            }
            None => capture_state(source, expected.content_hash.is_some())
                .is_ok_and(|state| state == *actual),
        }
        && capture_state(displaced, true).is_ok_and(|state| state == *written)
        && match leased {
            Some(file) => read_file_attributes(file).ok().as_ref() == old_attrs.as_ref().ok(),
            None => {
                open_regular_nofollow(source)
                    .and_then(|file| read_file_attributes(&file))
                    .ok()
                    .as_ref()
                    == old_attrs.as_ref().ok()
            }
        }
        && open_regular_nofollow(displaced)
            .and_then(|file| read_file_attributes(&file))
            .is_ok_and(|actual| actual == *attributes)
    {
        return Err(ValidationError::Conflict(Conflict {
            reason: "source changed or became hard-linked during metadata installation; the source was restored"
                .into(),
            expected: expected.clone(),
            actual: Some(actual.clone()),
        }));
    }
    Err(ValidationError::Uncertain(format!(
        "metadata exchange could not be verified or restored; retained file at {} requires manual inspection",
        retained_path.display()
    )))
}

#[cfg(not(target_os = "linux"))]
fn edit_metadata(
    _conn: &mut rusqlite::Connection,
    _root_guard: &RootGuard,
    _batch_id: &str,
    _op: &mut Operation,
) -> Result<(), ValidationError> {
    Err(ValidationError::Invalid(
        "metadata installation is unsupported on this platform".into(),
    ))
}

#[cfg(all(test, target_os = "linux"))]
mod exchange_tests {
    use super::*;
    use rustix::fs::{Mode, OFlags, RenameFlags, open, renameat_with};

    #[test]
    fn changed_source_displaced_by_exchange_is_restored() {
        let dir = tempfile::tempdir().unwrap();
        let parent_path = dir.path().join("parent");
        let temp_path = parent_path.join("temp");
        fs::create_dir_all(&temp_path).unwrap();
        let source = parent_path.join("song");
        let staged = temp_path.join("replacement");
        fs::write(&source, b"original").unwrap();
        let expected = capture_state(&source, true).unwrap();
        fs::write(&staged, b"edited").unwrap();
        let written = capture_state(&staged, true).unwrap();
        let attributes = read_file_attributes(&File::open(&source).unwrap()).unwrap();
        // Change source after its expected state was captured and before exchange.
        fs::write(&source, b"external change").unwrap();
        let parent = open(
            &parent_path,
            OFlags::RDONLY | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        let temp = open(
            &temp_path,
            OFlags::RDONLY | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        renameat_with(&parent, "song", &temp, "replacement", RenameFlags::EXCHANGE).unwrap();
        let result = verify_exchange(
            &parent,
            std::ffi::OsStr::new("song"),
            &temp,
            &source,
            &staged,
            &expected,
            &written,
            &attributes,
            &staged,
            None,
            false,
        );
        assert!(matches!(result, Err(ValidationError::Conflict(_))));
        assert_eq!(fs::read(&source).unwrap(), b"external change");
        assert_eq!(fs::read(&staged).unwrap(), b"edited");
    }
    #[test]
    fn detects_a_relocated_open_parent_directory() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("old");
        let moved = root.path().join("moved");
        fs::create_dir(&old).unwrap();
        let fd = open(&old, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()).unwrap();
        assert!(check_parent_location(&fd, &old).is_ok());
        fs::rename(&old, &moved).unwrap();
        assert!(check_parent_location(&fd, &old).is_err());
        assert!(check_parent_location(&fd, &moved).is_ok());
    }
    #[test]
    fn detects_replaced_inode_and_refuses_symlink_open() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("file");
        let replacement = tmp.path().join("replacement");
        fs::write(&path, b"same").unwrap();
        let old = fs::symlink_metadata(&path).unwrap();
        fs::write(&replacement, b"same").unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert!(!same_file_identity(
            &old,
            &fs::symlink_metadata(&path).unwrap()
        ));
        fs::remove_file(&path).unwrap();
        symlink("/etc/passwd", &path).unwrap();
        assert!(open_regular_nofollow(&path).is_err());
    }
    #[test]
    fn directory_sync_failure_is_uncertain_after_a_mutation() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = open(
            tmp.path(),
            OFlags::RDONLY | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        let invalid = open("/dev/null", OFlags::RDONLY, Mode::empty()).unwrap();
        assert!(matches!(
            sync_after_mutation(&dir, &invalid),
            Err(ValidationError::Uncertain(_))
        ));
    }
    #[test]
    fn detects_library_root_replaced_by_a_real_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("library");
        fs::create_dir(&root).unwrap();
        let guard = RootGuard::new(&root).unwrap();
        fs::write(root.join("ordinary-change"), b"content").unwrap();
        assert!(guard.check().is_ok());
        fs::rename(&root, tmp.path().join("old-library")).unwrap();
        fs::create_dir(&root).unwrap();
        assert!(guard.check().is_err());
    }
    #[test]
    fn hard_link_added_before_exchange_restores_source() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let parent_path = dir.path().join("parent");
        let temp_path = parent_path.join("temp");
        fs::create_dir_all(&temp_path).unwrap();
        let source = parent_path.join("song");
        let alias = parent_path.join("alias");
        let staged = temp_path.join("replacement");
        fs::write(&source, b"original").unwrap();
        let expected = capture_state(&source, true).unwrap();
        fs::write(&staged, b"edited").unwrap();
        let written = capture_state(&staged, true).unwrap();
        let attributes = read_file_attributes(&File::open(&source).unwrap()).unwrap();
        fs::hard_link(&source, &alias).unwrap();
        let parent = open(
            &parent_path,
            OFlags::RDONLY | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        let temp = open(
            &temp_path,
            OFlags::RDONLY | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        renameat_with(&parent, "song", &temp, "replacement", RenameFlags::EXCHANGE).unwrap();
        let result = verify_exchange(
            &parent,
            std::ffi::OsStr::new("song"),
            &temp,
            &source,
            &staged,
            &expected,
            &written,
            &attributes,
            &staged,
            None,
            false,
        );
        assert!(matches!(result, Err(ValidationError::Conflict(_))));
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(
            fs::metadata(&source).unwrap().ino(),
            fs::metadata(&alias).unwrap().ino()
        );
        assert_eq!(fs::read(&staged).unwrap(), b"edited");
    }
    #[test]
    fn changed_filesystem_attributes_during_exchange_restore_original() {
        use rustix::fs::{XattrFlags, setxattr};
        let dir = tempfile::tempdir().unwrap();
        let parent_path = dir.path().join("parent");
        let temp_path = parent_path.join("temp");
        fs::create_dir_all(&temp_path).unwrap();
        let source = parent_path.join("song");
        let staged = temp_path.join("replacement");
        fs::write(&source, b"original").unwrap();
        fs::write(&staged, b"edited").unwrap();
        let expected = capture_state(&source, true).unwrap();
        let written = capture_state(&staged, true).unwrap();
        let attributes = read_file_attributes(&File::open(&source).unwrap()).unwrap();
        setxattr(
            &source,
            "user.external-change",
            b"kept",
            XattrFlags::empty(),
        )
        .unwrap();
        let parent = open(
            &parent_path,
            OFlags::RDONLY | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        let temp = open(
            &temp_path,
            OFlags::RDONLY | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        renameat_with(&parent, "song", &temp, "replacement", RenameFlags::EXCHANGE).unwrap();
        let result = verify_exchange(
            &parent,
            std::ffi::OsStr::new("song"),
            &temp,
            &source,
            &staged,
            &expected,
            &written,
            &attributes,
            &staged,
            None,
            false,
        );
        assert!(matches!(result, Err(ValidationError::Conflict(_))));
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(
            read_file_attributes(&File::open(&source).unwrap())
                .unwrap()
                .xattrs
                .get(b"user.external-change".as_slice()),
            Some(&b"kept".to_vec())
        );
    }
    #[test]
    fn failed_attribute_copy_leaves_source_untouched() {
        use rustix::fs::{XattrFlags, setxattr};
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        fs::write(&source, b"original").unwrap();
        setxattr(&source, "user.example", b"value", XattrFlags::empty()).unwrap();
        let before = read_file_attributes(&File::open(&source).unwrap()).unwrap();
        assert!(preserve_file_attributes(&source, Path::new("/proc/self/status")).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert_eq!(
            read_file_attributes(&File::open(&source).unwrap()).unwrap(),
            before
        );
    }
}
