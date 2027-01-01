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
fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_inode(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn same_file_identity(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    same_inode(a, b) && a.ctime() == b.ctime() && a.ctime_nsec() == b.ctime_nsec()
}

#[cfg(not(unix))]
fn same_file_identity(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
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

#[cfg(not(unix))]
fn open_regular_nofollow(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Capture attributes and, for regular files, optionally a SHA-256 digest.
/// Reject changes observed during capture so proposals never use a mixed state.
pub fn capture_state(path: &Path, hash: bool) -> io::Result<ExpectedFileState> {
    capture_state_with_tree_version(path, hash, false)
}

fn capture_expected_state(
    path: &Path,
    expected: &ExpectedFileState,
) -> io::Result<ExpectedFileState> {
    let hash = expected.content_hash.as_deref();
    capture_state_with_tree_version(
        path,
        hash.is_some(),
        hash.is_some_and(|hash| hash.starts_with("sha256-tree-v1:")),
    )
}

fn capture_state_with_tree_version(
    path: &Path,
    hash: bool,
    legacy_tree: bool,
) -> io::Result<ExpectedFileState> {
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
            Some(directory_hash(path, legacy_tree)?)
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
        scan_stamp: None,
    })
}

/// Capture tree structure and metadata without reading track contents.
/// Persisted v1 states still need their original content-inclusive hash.
fn directory_hash(path: &Path, legacy_tree: bool) -> io::Result<String> {
    let mut entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    let mut digest = Sha256::new();
    let version = if legacy_tree { "v1" } else { "v2" };
    digest.update(format!("tagwise-directory-{version}\0"));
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
        let state = capture_state_with_tree_version(
            &entry.path(),
            legacy_tree || kind == b'd',
            legacy_tree,
        )?;
        digest.update(state.size.to_le_bytes());
        digest.update(state.modified_unix_nanos.to_le_bytes());
        if let Some(hash) = state.content_hash {
            digest.update(hash.as_bytes());
        }
    }
    Ok(format!("sha256-tree-{version}:{:x}", digest.finalize()))
}

#[cfg(test)]
#[test]
fn directory_snapshot_supports_legacy_content_checks() {
    let dir = tempfile::tempdir().unwrap();
    let track = dir.path().join("track");
    fs::write(&track, b"before").unwrap();
    let modified = fs::metadata(&track).unwrap().modified().unwrap();
    let legacy = capture_state_with_tree_version(dir.path(), true, true).unwrap();
    let current = capture_state(dir.path(), true).unwrap();

    fs::write(&track, b"edited").unwrap();
    File::open(&track).unwrap().set_modified(modified).unwrap();

    assert_ne!(capture_expected_state(dir.path(), &legacy).unwrap(), legacy);
    assert_eq!(
        capture_expected_state(dir.path(), &current).unwrap(),
        current
    );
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
        #[cfg(unix)]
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
        #[cfg(not(unix))]
        let handle = File::open(&path)?;
        let guard = Self { path, handle };
        guard.check()?;
        Ok(guard)
    }

    fn check(&self) -> io::Result<()> {
        registered_root(&self.path)?;
        let original = self.handle.metadata()?;
        let current = fs::symlink_metadata(&self.path)?;
        // Parallel edits can change the directory's ctime between these reads.
        // The open handle pins the original inode, so device and inode identify it.
        if !same_inode(&original, &current) {
            return Err(io::Error::other(
                "registered library root was replaced during execution",
            ));
        }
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
    validate_with_vacancy(root, library_id, operation, None)
}

/// Check a proposal against the indexed file attributes without reading its contents.
/// Execution still verifies the full content hash.
pub fn validate_indexed_attributes(
    root: &Path,
    library_id: &str,
    operation: &Operation,
) -> Result<ValidatedOperation, ValidationError> {
    validate_operation(root, library_id, operation, None, false)
}

fn validate_with_vacancy(
    root: &Path,
    library_id: &str,
    operation: &Operation,
    vacated: Option<&ExpectedFileState>,
) -> Result<ValidatedOperation, ValidationError> {
    validate_operation(root, library_id, operation, vacated, true)
}

fn validate_operation(
    root: &Path,
    library_id: &str,
    operation: &Operation,
    vacated: Option<&ExpectedFileState>,
    verify_content: bool,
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
    let movement = move_details(&operation.kind);
    let directory = movement.is_some_and(|movement| movement.directory);
    let hash = operation.expected.content_hash.as_deref();
    if directory {
        if !hash.is_some_and(|hash| {
            hash.starts_with("sha256-tree-v1:") || hash.starts_with("sha256-tree-v2:")
        }) {
            return Err(ValidationError::Invalid(
                "directory operations require a complete tree hash".into(),
            ));
        }
    } else if !hash.is_some_and(is_sha256) {
        return Err(ValidationError::Invalid(
            "file operations require a SHA-256 content hash".into(),
        ));
    }
    let actual = match if verify_content || directory {
        capture_expected_state(&source, &operation.expected)
    } else {
        capture_state(&source, false)
    } {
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
    if actual.size != operation.expected.size
        || actual.modified_unix_nanos != operation.expected.modified_unix_nanos
        || ((verify_content || directory) && actual.content_hash != operation.expected.content_hash)
    {
        return Err(ValidationError::Conflict(Conflict {
            reason: "source has changed".into(),
            expected: operation.expected.clone(),
            actual: Some(actual),
        }));
    }
    let metadata = fs::symlink_metadata(&source)?;
    if directory != metadata.is_dir() {
        return Err(ValidationError::Invalid(
            "operation does not match target type".into(),
        ));
    }
    let destination = if let Some(MoveDetails {
        destination,
        rename,
        ..
    }) = movement
    {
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
            Ok(_)
                if vacated.is_some_and(|expected| {
                    if expected.scan_stamp.is_some() {
                        tagwise_database::matches_scan_stamp(&destination, expected)
                    } else {
                        capture_expected_state(&destination, expected)
                            .is_ok_and(|actual| &actual == expected)
                    }
                }) => {}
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
        if !parent.is_dir() && (directory || rename || parent.exists()) {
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
    let file = tagwise_database::indexed_files_for_tags(conn, library_id)?
        .into_iter()
        .find(|file| file.id == file_id)
        .ok_or_else(|| ExecuteError::Invalid("indexed file not found in library".into()))?;
    indexed_file_proposal(
        &file,
        resolve_indexed_hash(conn, &file)?,
        operation_id,
        producer_id,
        kind,
    )
}

fn resolve_indexed_hash(
    conn: &rusqlite::Connection,
    file: &tagwise_core::IndexedFile,
) -> Result<String, ExecuteError> {
    if file.missing {
        return Err(ExecuteError::Invalid(
            "cannot propose an operation on a missing file".into(),
        ));
    }
    match &file.state.content_hash {
        Some(hash) => Ok(hash.clone()),
        None => Ok(tagwise_database::materialize_content_hash(
            conn,
            &file.library_id,
            &file.id,
            &file.path,
            &file.state,
        )?),
    }
}

fn resolve_existing_hash(file: &tagwise_core::IndexedFile) -> Result<String, ExecuteError> {
    if file.missing {
        return Err(ExecuteError::Invalid(
            "cannot propose an operation on a missing file".into(),
        ));
    }
    file.state.content_hash.clone().ok_or_else(|| {
        ExecuteError::Invalid(
            "indexed file needs a verified content hash; synchronize the library".into(),
        )
    })
}

fn indexed_file_proposal(
    file: &tagwise_core::IndexedFile,
    hash: String,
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
    if matches!(
        kind,
        OperationKind::UpdateArtwork { .. } | OperationKind::RemoveArtwork {}
    ) {
        return Err(ExecuteError::Invalid(
            "artwork changes are no longer supported".into(),
        ));
    }
    if file.missing {
        return Err(ExecuteError::Invalid(
            "cannot propose an operation on a missing file".into(),
        ));
    }
    if !is_sha256(&hash) {
        return Err(ExecuteError::Invalid(
            "indexed file needs a verified content hash; synchronize the library".into(),
        ));
    }
    let op = Operation {
        id: operation_id.into(),
        library_id: file.library_id.clone(),
        target: file.path.clone(),
        file_id: Some(file.id.clone()),
        producer_id: producer_id.into(),
        kind,
        expected: ExpectedFileState {
            content_hash: Some(hash),
            scan_stamp: None,
            ..file.state.clone()
        },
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

/// Validate a producer proposal against the indexed state behind its snapshot.
/// The returned operation still requires review before execution.
pub fn validate_indexed_proposal(
    conn: &mut rusqlite::Connection,
    file: &tagwise_core::IndexedFile,
    operation_id: &str,
    producer_id: &str,
    kind: OperationKind,
) -> Result<Operation, ExecuteError> {
    validate_projected_proposal(conn, file, operation_id, producer_id, kind, None)
}

/// During ordered planning, a destination may still hold the indexed file
/// that an earlier proposal is expected to move. Execution always rechecks
/// the actual destination with no vacancy allowance.
pub fn validate_projected_proposal(
    conn: &rusqlite::Connection,
    file: &tagwise_core::IndexedFile,
    operation_id: &str,
    producer_id: &str,
    kind: OperationKind,
    vacated: Option<&ExpectedFileState>,
) -> Result<Operation, ExecuteError> {
    let hash = resolve_indexed_hash(conn, file)?;
    let mut op = indexed_file_proposal(file, hash, operation_id, producer_id, kind)?;
    let guard = registered_guard(conn, &file.library_id)?;
    op.review = ReviewStatus::Accepted;
    validate_with_vacancy(&guard.path, &file.library_id, &op, vacated)
        .map_err(|error| ExecuteError::Invalid(error.to_string()))?;
    guard
        .check()
        .map_err(|error| ExecuteError::Invalid(error.to_string()))?;
    op.review = ReviewStatus::Pending;
    Ok(op)
}

/// Select the preflight for pending proposals. Approval and execution
/// independently verify the full content hash.
#[derive(Clone, Copy)]
pub enum ProposalPreflight {
    VerifyContent,
    CheckFileAttributes,
}

type FileProposal<'a> = (
    &'a tagwise_core::IndexedFile,
    String,
    OperationKind,
    Option<&'a ExpectedFileState>,
);

/// Check a group of indexed file proposals before exposing the batch for review.
pub fn validate_file_proposals(
    conn: &rusqlite::Connection,
    library_id: &str,
    producer_id: &str,
    preflight: ProposalPreflight,
    proposals: Vec<FileProposal<'_>>,
) -> Result<Vec<Operation>, (usize, ExecuteError)> {
    use rayon::prelude::*;

    if proposals.is_empty() {
        return Ok(Vec::new());
    }
    let guard = registered_guard(conn, library_id).map_err(|error| (0, error))?;
    let deferred = proposals
        .iter()
        .enumerate()
        .filter(|(_, (file, ..))| !file.missing && file.state.content_hash.is_none())
        .map(|(index, (file, ..))| (index, *file))
        .collect::<Vec<_>>();
    let requests = deferred
        .iter()
        .map(|(_, file)| (file.id.as_str(), file.path.as_str(), &file.state))
        .collect::<Vec<_>>();
    let hashes = tagwise_database::materialize_content_hashes(conn, library_id, &requests)
        .map_err(|(index, error)| (deferred[index].0, error.into()))?;
    let mut hashes = deferred
        .into_iter()
        .map(|(index, _)| index)
        .zip(hashes)
        .peekable();
    let proposals = proposals
        .into_iter()
        .enumerate()
        .map(|(index, proposal)| {
            let hash = hashes
                .next_if(|(next, _)| *next == index)
                .map(|(_, hash)| hash);
            (proposal, hash)
        })
        .collect::<Vec<_>>();
    let validate = |((file, id, kind, vacated), hash): (
        FileProposal<'_>,
        Option<tagwise_database::MaterializedHash>,
    )| {
        let (digest, read_source) = match hash {
            Some(hash) => (hash.digest, hash.read_source),
            None => (resolve_existing_hash(file)?, false),
        };
        let mut op = indexed_file_proposal(file, digest, &id, producer_id, kind)?;
        op.review = ReviewStatus::Accepted;
        let validated = validate_operation(
            &guard.path,
            library_id,
            &op,
            vacated,
            matches!(preflight, ProposalPreflight::VerifyContent) && !read_source,
        )
        .map_err(|error| ExecuteError::Invalid(error.to_string()))?;
        if read_source && !tagwise_database::matches_scan_stamp(&validated.source, &file.state) {
            return Err(ExecuteError::Invalid(
                "indexed file changed since scanning".into(),
            ));
        }
        op.review = ReviewStatus::Pending;
        Ok(op)
    };
    let results: Vec<_> = match preflight {
        ProposalPreflight::VerifyContent => proposals.into_par_iter().map(validate).collect(),
        ProposalPreflight::CheckFileAttributes => proposals.into_iter().map(validate).collect(),
    };
    guard
        .check()
        .map_err(|error| (0, ExecuteError::Invalid(error.to_string())))?;
    results
        .into_iter()
        .enumerate()
        .map(|(index, result)| result.map_err(|error| (index, error)))
        .collect()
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
    execute_prepared_batch_with_progress(conn, batch, created_at, |_| {})
}

/// Apply notifications follow the durable intent and result records.
pub enum ApplyEvent<'a> {
    Started(&'a Operation),
    Recorded {
        operation: &'a Operation,
        detail: &'a str,
    },
}

pub fn execute_prepared_batch_with_progress(
    conn: &mut rusqlite::Connection,
    batch: &mut tagwise_core::OperationBatch,
    created_at: &str,
    progress: impl FnMut(ApplyEvent<'_>),
) -> Result<(), ExecuteError> {
    execute_prepared_batch_tuned(conn, batch, created_at, 1, 1, progress)
}

struct AppliedSource {
    original: String,
    baseline: ExpectedFileState,
    current: String,
    installed: ExpectedFileState,
    restored: Option<ExpectedFileState>,
}

/// Run independent tag edits concurrently, retaining sequential execution across
/// shared sources, moves, directory edits, and other dependencies.
pub fn execute_prepared_batch_tuned(
    conn: &mut rusqlite::Connection,
    batch: &mut tagwise_core::OperationBatch,
    created_at: &str,
    batch_size: usize,
    concurrency: usize,
    progress: impl FnMut(ApplyEvent<'_>),
) -> Result<(), ExecuteError> {
    execute_reviewed_batch(
        conn,
        batch,
        created_at,
        batch_size,
        concurrency,
        None,
        progress,
    )
}

pub fn execute_reviewed_batch(
    conn: &mut rusqlite::Connection,
    batch: &mut tagwise_core::OperationBatch,
    created_at: &str,
    batch_size: usize,
    concurrency: usize,
    reviewed: Option<tagwise_database::review_store::Version>,
    mut progress: impl FnMut(ApplyEvent<'_>),
) -> Result<(), ExecuteError> {
    use tagwise_core::{BatchStatus, ExecutionStatus};
    use tagwise_database::operation_store as store;

    if created_at.trim().is_empty() {
        return Err(ExecuteError::Invalid("execution time is empty".into()));
    }
    let root_guard = registered_guard(conn, &batch.library_id)?;
    #[cfg(target_os = "linux")]
    let _library_lock = lock_library(&root_guard)?;
    let database = conn
        .path()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let concurrency = if database.is_some() {
        concurrency.clamp(1, 256)
    } else {
        1
    };
    let stage_journal = std::sync::Mutex::new(());
    let rollback_originals = store::rollback_originals(conn, &batch.id)?;
    store::claim_reviewed(conn, batch, reviewed)?;
    batch.status = BatchStatus::Applying;
    let mut blocked_paths = Vec::<PathBuf>::new();
    let mut blocked_files = std::collections::HashSet::new();
    let mut sources = std::collections::HashMap::<String, AppliedSource>::new();
    let mut accepted: Vec<_> = batch
        .operations
        .iter_mut()
        .filter(|op| op.review == ReviewStatus::Accepted)
        .collect();

    for group in accepted.chunks_mut(batch_size.clamp(1, 4096)) {
        let mut offset = 0;
        while offset < group.len() {
            let candidates = &group[offset..];
            let mut width = 0;
            let mut paths = Vec::new();
            let mut identities = std::collections::HashSet::new();
            for op in candidates.iter().take(concurrency) {
                if !matches!(
                    op.kind,
                    OperationKind::UpdateTags { .. } | OperationKind::RemoveTags { .. }
                ) || op
                    .file_id
                    .as_ref()
                    .is_some_and(|id| sources.contains_key(id))
                {
                    break;
                }
                let candidate_paths = operation_paths(op);
                let candidate_ids = operation_file_identities(&root_guard.path, &candidate_paths);
                if paths_overlap(&candidate_paths, &paths)
                    || candidate_ids.iter().any(|id| identities.contains(id))
                {
                    break;
                }
                paths.extend(candidate_paths);
                identities.extend(candidate_ids);
                width += 1;
            }

            let width = width.max(1);
            let wave = &mut group[offset..offset + width];
            offset += width;
            let connections = if width > 1 {
                let database = database
                    .as_ref()
                    .expect("parallel execution requires a database path");
                (0..width)
                    .map(|_| tagwise_database::open(database))
                    .collect::<tagwise_database::Result<Vec<_>>>()?
            } else {
                Vec::new()
            };
            let mut originals = Vec::with_capacity(width);
            let mut blocked = Vec::with_capacity(width);
            for op in wave.iter_mut() {
                let original = (**op).clone();
                if let Some(source) = op.file_id.as_ref().and_then(|id| sources.get(id))
                    && ((op.target == source.original && op.expected == source.baseline)
                        || (op.target == source.current
                            && source.restored.as_ref() == Some(&op.expected)
                            && rollback_originals.contains_key(&op.id)))
                {
                    op.target.clone_from(&source.current);
                    op.expected.clone_from(&source.installed);
                }
                store::begin_with_source(conn, &batch.id, &original, op)?;
                progress(ApplyEvent::Started(op));
                let paths = operation_paths(op);
                let identities = operation_file_identities(&root_guard.path, &paths);
                blocked.push(
                    paths_overlap(&paths, &blocked_paths)
                        || identities.iter().any(|id| blocked_files.contains(id)),
                );
                originals.push((original, paths, identities));
            }

            let execute = |conn: &mut rusqlite::Connection, op: &mut Operation, blocked: bool| {
                if blocked {
                    Err(ValidationError::Invalid(
                        "operation depends on a failed or conflicting operation".into(),
                    ))
                } else {
                    execute_one(
                        conn,
                        &root_guard,
                        &batch.library_id,
                        &batch.id,
                        op,
                        &stage_journal,
                    )
                }
            };
            let outcomes = if let [op] = wave {
                vec![execute(conn, op, blocked[0])]
            } else {
                std::thread::scope(|scope| {
                    let jobs = wave
                        .iter_mut()
                        .zip(connections)
                        .zip(blocked)
                        .map(|((op, mut conn), blocked)| {
                            let execute = &execute;
                            std::thread::Builder::new()
                                .spawn_scoped(scope, move || execute(&mut conn, op, blocked))
                        })
                        .collect::<Vec<_>>();
                    jobs.into_iter()
                        .map(|job| match job {
                            Ok(job) => job.join().unwrap_or_else(|_| {
                                Err(ValidationError::Uncertain(
                                    "tag writer stopped unexpectedly".into(),
                                ))
                            }),
                            Err(error) => Err(ValidationError::Io(error)),
                        })
                        .collect::<Vec<_>>()
                })
            };
            let mut first_error = None;
            for ((op, (original, paths, identities)), result) in
                wave.iter_mut().zip(originals).zip(outcomes)
            {
                if let Err(error) =
                    record_outcome(conn, &batch.id, created_at, op, result, &mut progress)
                {
                    first_error.get_or_insert(error);
                    continue;
                }
                #[cfg(target_os = "linux")]
                {
                    cleanup_move_folders(conn, &root_guard, op);
                    cleanup_metadata_stage(conn, &root_guard, op);
                }
                if op.execution != ExecutionStatus::Applied {
                    blocked_files.extend(identities);
                    blocked_files.extend(operation_file_identities(&root_guard.path, &paths));
                    blocked_paths.extend(paths);
                } else if let Some(id) = &op.file_id {
                    let (current, installed) = if let Some(movement) = move_details(&op.kind) {
                        (movement.destination.to_owned(), op.expected.clone())
                    } else {
                        (
                            op.target.clone(),
                            store::checkpoint(conn, &op.id)?.ok_or_else(|| {
                                ExecuteError::Invalid(
                                    "applied metadata operation has no checkpoint".into(),
                                )
                            })?,
                        )
                    };
                    sources.insert(
                        id.clone(),
                        AppliedSource {
                            original: original.target,
                            baseline: original.expected,
                            current,
                            installed,
                            restored: rollback_originals
                                .get(&op.id)
                                .map(|original| original.expected.clone()),
                        },
                    );
                }
            }
            if let Some(error) = first_error {
                return Err(error);
            }
        }
    }
    batch.status = store::finish(conn, &batch.id)?;
    Ok(())
}

fn record_outcome(
    conn: &mut rusqlite::Connection,
    batch_id: &str,
    created_at: &str,
    op: &mut Operation,
    result: Result<(), ValidationError>,
    progress: &mut impl FnMut(ApplyEvent<'_>),
) -> Result<(), ExecuteError> {
    use tagwise_core::ExecutionStatus;
    let event_id = format!("{}:{}:{}", batch_id.len(), batch_id, op.id);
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
            if let Err(error) = tagwise_database::operation_store::record_result(
                conn, batch_id, op, &event_id, created_at, &message,
            ) {
                op.execution = ExecutionStatus::Applying;
                return Err(ExecuteError::Uncertain(format!(
                    "{message}; could not persist uncertain result: {error}"
                )));
            }
            progress(ApplyEvent::Recorded {
                operation: op,
                detail: &message,
            });
            return Err(ExecuteError::Uncertain(message));
        }
        Err(error) => {
            op.execution = ExecutionStatus::Failed;
            error.to_string()
        }
    };
    if let Err(error) = tagwise_database::operation_store::record_result(
        conn, batch_id, op, &event_id, created_at, &detail,
    ) {
        if op.execution == ExecutionStatus::Applied {
            let message =
                format!("filesystem mutation completed but result could not be recorded: {error}");
            op.execution = ExecutionStatus::Uncertain;
            if tagwise_database::operation_store::record_result(
                conn, batch_id, op, &event_id, created_at, &message,
            )
            .is_err()
            {
                op.execution = ExecutionStatus::Applying;
            } else {
                progress(ApplyEvent::Recorded {
                    operation: op,
                    detail: &message,
                });
            }
            return Err(ExecuteError::Uncertain(message));
        }
        op.execution = ExecutionStatus::Applying;
        return Err(error.into());
    }
    progress(ApplyEvent::Recorded {
        operation: op,
        detail: &detail,
    });
    Ok(())
}

fn registered_guard(
    conn: &rusqlite::Connection,
    library_id: &str,
) -> Result<RootGuard, ExecuteError> {
    let root = tagwise_database::active_library(conn, library_id)?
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
            return Err(ExecuteError::Invalid(format!(
                "library root identity changed at {}; rescan the library to use the replacement folder",
                guard.path.display()
            )));
        }
    }
    Ok(guard)
}

/// Check the exact proposal under review without refreshing its expected state.
pub fn validate_review(
    conn: &rusqlite::Connection,
    operation: &Operation,
) -> Result<(), ValidationError> {
    validate_batch_review(conn, operation, &[])
}

pub fn validate_batch_review(
    conn: &rusqlite::Connection,
    operation: &Operation,
    earlier: &[Operation],
) -> Result<(), ValidationError> {
    let guard = registered_guard(conn, &operation.library_id)
        .map_err(|error| ValidationError::Invalid(error.to_string()))?;
    let mut candidate = operation.clone();
    candidate.review = ReviewStatus::Accepted;
    let vacated = move_details(&candidate.kind).and_then(|movement| {
        earlier
            .iter()
            .find(|prior| {
                prior.library_id == candidate.library_id
                    && prior.target == movement.destination
                    && prior.file_id.is_some()
                    && move_details(&prior.kind).is_some_and(|earlier| !earlier.directory)
            })
            .map(|prior| &prior.expected)
    });
    validate_with_vacancy(&guard.path, &operation.library_id, &candidate, vacated)?;
    guard.check()?;
    Ok(())
}

fn paths_overlap(paths: &[PathBuf], blocked: &[PathBuf]) -> bool {
    paths.iter().any(|path| {
        blocked
            .iter()
            .any(|prior| path.starts_with(prior) || prior.starts_with(path))
    })
}

#[derive(Clone, Copy)]
struct MoveDetails<'a> {
    destination: &'a str,
    directory: bool,
    rename: bool,
}

fn move_details(kind: &OperationKind) -> Option<MoveDetails<'_>> {
    let (destination, directory, rename) = match kind {
        OperationKind::RenameFile { destination } => (destination, false, true),
        OperationKind::MoveFile { destination, .. } => (destination, false, false),
        OperationKind::RenameDirectory { destination } => (destination, true, true),
        OperationKind::MoveDirectory { destination } => (destination, true, false),
        _ => return None,
    };
    Some(MoveDetails {
        destination,
        directory,
        rename,
    })
}

fn operation_paths(op: &Operation) -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from(&op.target)];
    if let Some(movement) = move_details(&op.kind) {
        paths.push(PathBuf::from(movement.destination));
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
    stage_journal: &std::sync::Mutex<()>,
) -> Result<(), ValidationError> {
    root_guard.check()?;
    let root = root_guard.path.as_path();
    validate(root, library_id, op)?;
    if let Some(movement) = move_details(&op.kind) {
        validate_index_destination(conn, op, movement)?;
        move_noclobber(conn, root_guard, op, movement)
    } else {
        edit_metadata(conn, root_guard, batch_id, op, stage_journal)
    }
}

fn validate_index_destination(
    conn: &rusqlite::Connection,
    op: &Operation,
    MoveDetails {
        destination,
        directory,
        ..
    }: MoveDetails<'_>,
) -> Result<(), ValidationError> {
    // Keep file moves on the (library_id, path) index. Combining the exact
    // path lookup with a directory prefix condition makes SQLite scan the library.
    let sql = if directory {
        "SELECT EXISTS(SELECT 1 FROM files WHERE library_id=?1
         AND (path=?2 OR substr(path,1,length(?2)+1)=?2 || '/'))"
    } else {
        "SELECT EXISTS(SELECT 1 FROM files WHERE library_id=?1 AND path=?2 AND missing=0)"
    };
    let occupied: bool = conn
        .prepare_cached(sql)
        .and_then(|mut statement| {
            statement.query_row(rusqlite::params![op.library_id, destination], |row| {
                row.get(0)
            })
        })
        .map_err(|e| ValidationError::Invalid(format!("cannot check indexed destination: {e}")))?;
    if occupied {
        return Err(ValidationError::Conflict(Conflict {
            reason: "destination conflicts with an indexed file".into(),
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
fn parent_fd(
    root: &Path,
    relative: &Path,
    create: Option<(&rusqlite::Connection, &str)>,
) -> io::Result<std::os::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags, fstat, mkdirat, open, openat};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut dir = open(root, flags, Mode::empty())?;
    let mut folder = PathBuf::new();
    for part in relative.parent().unwrap_or(Path::new("")).components() {
        let std::path::Component::Normal(name) = part else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsafe path"));
        };
        folder.push(name);
        dir = match (openat(&dir, name, flags, Mode::empty()), create) {
            (Err(rustix::io::Errno::NOENT), Some((conn, library_id))) => {
                let created = match mkdirat(&dir, name, Mode::from_bits_truncate(0o777)) {
                    Ok(()) => true,
                    Err(rustix::io::Errno::EXIST) => false,
                    Err(error) => return Err(error.into()),
                };
                let child = openat(&dir, name, flags, Mode::empty())?;
                if created {
                    let stat = fstat(&child)?;
                    let path = folder
                        .to_str()
                        .ok_or_else(|| io::Error::other("invalid folder path"))?;
                    conn.execute(
                        "INSERT INTO generated_move_folders(library_id,path,device,inode) VALUES (?1,?2,?3,?4)
                         ON CONFLICT(library_id,path) DO UPDATE SET device=excluded.device,inode=excluded.inode",
                        rusqlite::params![library_id, path, stat.st_dev.to_string(), stat.st_ino.to_string()],
                    ).map_err(io::Error::other)?;
                    rustix::fs::fsync(&dir)?;
                }
                child
            }
            (result, _) => result?,
        };
    }
    Ok(dir)
}

#[cfg(target_os = "linux")]
fn cleanup_metadata_stage(conn: &rusqlite::Connection, root: &RootGuard, op: &mut Operation) {
    use rustix::fs::{AtFlags, Mode, OFlags, openat, unlinkat};
    use std::os::fd::AsRawFd;
    if op.execution != tagwise_core::ExecutionStatus::Applied {
        return;
    }
    let Some(path) = op.backup_reference.as_deref().map(Path::new) else {
        return;
    };
    let cleanup = || -> Result<bool, Box<dyn std::error::Error>> {
        let tracked: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM metadata_undo WHERE operation_id=?1)",
            [&op.id],
            |row| row.get(0),
        )?;
        if !tracked {
            return Ok(false);
        }
        let relative = path.strip_prefix(&root.path)?;
        let folder = relative
            .parent()
            .ok_or_else(|| io::Error::other("missing staging folder"))?;
        let name = folder
            .file_name()
            .filter(|name| name.as_encoded_bytes().starts_with(b".tagwise-"))
            .ok_or_else(|| io::Error::other("invalid staging folder"))?;
        if relative.file_name() != Some(std::ffi::OsStr::new("replacement")) {
            return Err(io::Error::other("invalid staging file").into());
        }
        root.check()?;
        let parent = parent_fd(&root.path, folder, None)?;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        match openat(&parent, name, flags, Mode::empty()) {
            Ok(dir) => {
                check_parent_location(&dir, &root.path.join(folder))?;
                let staged =
                    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join("replacement");
                match capture_state(&staged, true) {
                    Ok(actual) if actual == op.expected => {
                        unlinkat(&dir, "replacement", AtFlags::empty())?
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    _ => return Err(io::Error::other("staged original changed").into()),
                }
                check_parent_location(&dir, &root.path.join(folder))?;
                unlinkat(&parent, name, AtFlags::REMOVEDIR)?;
                rustix::fs::fsync(&parent)?;
            }
            Err(rustix::io::Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
        conn.execute(
            "UPDATE operations SET operation_json=json_set(operation_json,'$.backup_reference',NULL)
             WHERE id=?1 AND execution_status='applied' AND json_extract(operation_json,'$.backup_reference')=?2",
            rusqlite::params![op.id, op.backup_reference],
        )?;
        Ok(true)
    };
    match cleanup() {
        Ok(true) => op.backup_reference = None,
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(operation = %op.id, %error, "could not clean up metadata staging")
        }
    }
}

#[cfg(target_os = "linux")]
fn cleanup_move_folders(conn: &rusqlite::Connection, root: &RootGuard, op: &Operation) {
    if op.execution != tagwise_core::ExecutionStatus::Applied
        || !matches!(op.kind, OperationKind::MoveFile { .. })
    {
        return;
    }
    let cleanup = || -> Result<(), ValidationError> {
        if matches!(
            op.kind,
            OperationKind::MoveFile {
                remove_empty_source_folders: true,
                ..
            }
        ) {
            remove_empty_source_folders(root, Path::new(&op.target))?;
        } else if undo_original(conn, &op.id)?.is_some() {
            prune_generated_move_folders(conn, root, op)?;
        }
        Ok(())
    };
    if let Err(error) = cleanup() {
        tracing::warn!(operation = %op.id, %error, "could not remove empty move folders");
    }
}

#[cfg(target_os = "linux")]
fn remove_empty_source_folders(root: &RootGuard, source: &Path) -> io::Result<()> {
    use rustix::fs::{AtFlags, unlinkat};

    for folder in source
        .ancestors()
        .skip(1)
        .filter(|path| !path.as_os_str().is_empty())
    {
        let parent = match parent_fd(&root.path, folder, None) {
            Ok(parent) => parent,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        root.check()?;
        check_parent_location(
            &parent,
            &root.path.join(folder.parent().unwrap_or(Path::new(""))),
        )?;
        let name = folder
            .file_name()
            .ok_or_else(|| io::Error::other("missing source folder name"))?;
        match unlinkat(&parent, name, AtFlags::REMOVEDIR) {
            Ok(()) => rustix::fs::fsync(&parent)?,
            Err(rustix::io::Errno::NOENT) => continue,
            Err(rustix::io::Errno::NOTEMPTY | rustix::io::Errno::EXIST) => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn prune_generated_move_folders(
    conn: &rusqlite::Connection,
    root: &RootGuard,
    op: &Operation,
) -> io::Result<()> {
    use rusqlite::OptionalExtension;
    use rustix::fs::{AtFlags, FileType, statat, unlinkat};

    for folder in Path::new(&op.target)
        .ancestors()
        .skip(1)
        .filter(|path| !path.as_os_str().is_empty())
    {
        let path = folder
            .to_str()
            .ok_or_else(|| io::Error::other("invalid folder path"))?;
        let identity: Option<(String, String)> = conn
            .query_row(
                "SELECT device,inode FROM generated_move_folders WHERE library_id=?1 AND path=?2",
                rusqlite::params![op.library_id, path],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(io::Error::other)?;
        let Some(identity) = identity else { continue };
        let parent = match parent_fd(&root.path, folder, None) {
            Ok(parent) => parent,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        root.check()?;
        check_parent_location(
            &parent,
            &root.path.join(folder.parent().unwrap_or(Path::new(""))),
        )?;
        let name = folder
            .file_name()
            .ok_or_else(|| io::Error::other("missing folder name"))?;
        let stat = match statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => Some(stat),
            Err(rustix::io::Errno::NOENT) => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(stat) = stat {
            if FileType::from_raw_mode(stat.st_mode) != FileType::Directory
                || identity != (stat.st_dev.to_string(), stat.st_ino.to_string())
            {
                break;
            }
            match unlinkat(&parent, name, AtFlags::REMOVEDIR) {
                Ok(()) => {}
                Err(rustix::io::Errno::NOTEMPTY | rustix::io::Errno::EXIST) => break,
                Err(error) => return Err(error.into()),
            }
            rustix::fs::fsync(&parent)?;
        }
        conn.execute(
            "DELETE FROM generated_move_folders WHERE library_id=?1 AND path=?2",
            rusqlite::params![op.library_id, path],
        )
        .map_err(io::Error::other)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn move_noclobber(
    conn: &rusqlite::Connection,
    root_guard: &RootGuard,
    op: &Operation,
    movement: MoveDetails<'_>,
) -> Result<(), ValidationError> {
    use rustix::fs::{RenameFlags, renameat_with};
    use std::os::fd::AsRawFd;
    let destination = Path::new(movement.destination);
    let source = Path::new(&op.target);
    let root = registered_root(&root_guard.path)?;
    let source_parent = parent_fd(&root, source, None)?;
    let source_name = source
        .file_name()
        .ok_or_else(|| ValidationError::Invalid("missing source name".into()))?;
    let dest_name = destination
        .file_name()
        .ok_or_else(|| ValidationError::Invalid("missing destination name".into()))?;
    let anchored =
        PathBuf::from(format!("/proc/self/fd/{}", source_parent.as_raw_fd())).join(source_name);
    let actual = capture_expected_state(&anchored, &op.expected)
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
    let create =
        (!movement.directory && !movement.rename).then_some((conn, op.library_id.as_str()));
    let dest_parent = parent_fd(&root, destination, create)?;
    check_parent_location(&dest_parent, &dest_parent_path)?;
    let identity = move_identity(&anchored)?;
    conn.execute(
        "INSERT INTO move_checkpoints(operation_id,device,inode) VALUES (?1,?2,?3)",
        rusqlite::params![op.id, identity.0, identity.1],
    )
    .map_err(|error| ValidationError::Invalid(format!("could not journal move: {error}")))?;
    if move_identity(&anchored)? != identity
        || capture_expected_state(&anchored, &op.expected)? != op.expected
    {
        return Err(ValidationError::Conflict(Conflict {
            reason: "source changed before journaled move".into(),
            expected: op.expected.clone(),
            actual: None,
        }));
    }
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
    let verified = capture_expected_state(&moved, &op.expected).map_err(|e| {
        ValidationError::Uncertain(format!("move completed but verification failed: {e}"))
    })?;
    if verified != op.expected || move_identity(&moved).ok().as_ref() != Some(&identity) {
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
            && capture_expected_state(&anchored, &op.expected).is_ok_and(|state| state == verified)
        {
            return Err(ValidationError::Conflict(Conflict {
                reason: "source changed during move; the changed source was restored".into(),
                expected: op.expected.clone(),
                actual: Some(verified),
            }));
        }
        return Err(ValidationError::Uncertain("move completed with an unexpected source and could not be safely restored; manual inspection required".into()));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn move_noclobber(
    _conn: &rusqlite::Connection,
    _root_guard: &RootGuard,
    _op: &Operation,
    _movement: MoveDetails<'_>,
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
        scan_stamp: None,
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
    inode_flags: Option<u32>,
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
    let inode_flags = match rustix::fs::ioctl_getflags(file) {
        Ok(flags) => Some(flags.bits() & !INTERNAL_FLAGS),
        Err(rustix::io::Errno::NOTTY | rustix::io::Errno::OPNOTSUPP) => None,
        Err(error) => return Err(error.into()),
    };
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
    if original.inode_flags.unwrap_or_default() & IMMUTABLE_OR_APPEND != 0 {
        return Err(io::Error::other(
            "metadata edits of immutable or append-only files are unsupported",
        ));
    }
    use rustix::fs::{IFlags, ioctl_getflags, ioctl_setflags};
    if let (Some(source_flags), Some(staged_flags)) = (original.inode_flags, existing.inode_flags)
        && source_flags ^ staged_flags == IFlags::NODUMP.bits()
    {
        let flags = ioctl_getflags(&output).map_err(io::Error::from)?;
        ioctl_setflags(&output, flags ^ IFlags::NODUMP).map_err(io::Error::from)?;
    } else if original.inode_flags != existing.inode_flags {
        return Err(io::Error::other("source and staging inode policies differ"));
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
    let staged_attributes = read_file_attributes(&output)?;
    for (name, value) in &original.xattrs {
        if staged_attributes.xattrs.get(name) != Some(value) {
            fsetxattr(
                &output,
                std::ffi::OsStr::from_bytes(name),
                value,
                XattrFlags::empty(),
            )
            .map_err(io::Error::from)?;
        }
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
    stage_journal: &std::sync::Mutex<()>,
) -> Result<(), ValidationError> {
    use rusqlite::OptionalExtension;
    use rustix::fs::{Mode, OFlags, RenameFlags, open, renameat_with};
    use std::os::fd::AsRawFd;
    use tagwise_metadata::{LoftyMetadata, MetadataEdit, MetadataStore, TagEdit};
    let original = undo_original(conn, &op.id)?;
    let mut edit = MetadataEdit::default();
    match &op.kind {
        OperationKind::UpdateTags { tags } => {
            edit.tags = tags
                .iter()
                .map(|(field, values)| {
                    if values.is_empty() {
                        TagEdit::Remove {
                            field: field.clone(),
                        }
                    } else {
                        TagEdit::Set {
                            field: field.clone(),
                            values: values.clone(),
                        }
                    }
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
        OperationKind::UpdateArtwork { .. } | OperationKind::RemoveArtwork {} => {
            if original.is_none() {
                return Err(ValidationError::Invalid(
                    "artwork changes are no longer supported".into(),
                ));
            }
        }
        _ => return Err(ValidationError::Invalid("not a metadata operation".into())),
    }
    let previous_footer: Option<Option<Vec<u8>>> = if let Some(original) = &original {
        conn.query_row(
            "SELECT id3v1_footer FROM metadata_undo WHERE operation_id=?1",
            [&original.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| ValidationError::Invalid(error.to_string()))?
    } else {
        None
    };
    let relative = Path::new(&op.target);
    let root = registered_root(&root_guard.path)?;
    let parent = parent_fd(&root, relative, None)?;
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
    let footer = read_id3v1_footer(&source, relative)?;
    // Keep the staging file until the result has been recorded durably.
    let temporary = tempfile::Builder::new()
        .prefix(".tagwise-")
        .tempdir_in(&parent_path)?;
    let staged = temporary.path().join("replacement");
    if let Some(original) = &original
        && matches!(
            original.kind,
            OperationKind::UpdateTags { .. } | OperationKind::RemoveTags { .. }
        )
        && previous_footer.is_none()
        && let Some(retained) = &original.backup_reference
    {
        use std::io::{Seek, SeekFrom};
        // The primary tag snapshot cannot reproduce distinct legacy tag values.
        let mut prior = open_regular_nofollow(Path::new(retained))?;
        if capture_open_file(&prior)? != original.expected {
            return Err(ValidationError::Invalid(
                "retained original does not match the pre-apply checkpoint".into(),
            ));
        }
        prior.seek(SeekFrom::Start(0))?;
        let mut output = File::create_new(&staged)?;
        io::copy(&mut prior, &mut output)?;
        output.sync_all()?;
        if capture_state(&staged, true)?.content_hash != original.expected.content_hash {
            return Err(ValidationError::Invalid(
                "retained original changed during undo staging".into(),
            ));
        }
    } else if let Some(original) = original.as_ref().filter(|original| {
        matches!(
            original.kind,
            OperationKind::UpdateArtwork { .. } | OperationKind::RemoveArtwork {}
        )
    }) {
        stage_artwork_restore(conn, original, &staged)?;
    } else {
        if let Some(original) = &original {
            let fields: Vec<&String> = match &original.kind {
                OperationKind::UpdateTags { tags } => tags.keys().collect(),
                OperationKind::RemoveTags { fields } => fields.iter().collect(),
                _ => Vec::new(),
            };
            if !fields.is_empty() {
                let previous = original.previous_tags.as_ref().ok_or_else(|| {
                    ValidationError::Invalid("prior tag values are missing".into())
                })?;
                edit.tags = fields
                    .into_iter()
                    .map(|field| {
                        match tagwise_metadata::canonical_field(field)
                            .ok()
                            .and_then(|name| previous.get(name))
                        {
                            Some(values) => TagEdit::Set {
                                field: field.clone(),
                                values: values.clone(),
                            },
                            None => TagEdit::Remove {
                                field: field.clone(),
                            },
                        }
                    })
                    .collect();
            }
        }
        LoftyMetadata
            .write_copy_restoring_footer(
                &source,
                &staged,
                &edit,
                previous_footer
                    .as_ref()
                    .and_then(|footer| footer.as_deref()),
            )
            .map_err(|e| ValidationError::Invalid(e.to_string()))?;
    }
    let attributes = preserve_file_attributes(&source, &staged).map_err(|error| {
        ValidationError::Invalid(format!("cannot preserve filesystem attributes: {error}"))
    })?;
    if let Some(original) = &original {
        let nanos = original.expected.modified_unix_nanos;
        let delta = std::time::Duration::from_nanos(nanos.unsigned_abs());
        let modified = if nanos < 0 {
            UNIX_EPOCH.checked_sub(delta)
        } else {
            UNIX_EPOCH.checked_add(delta)
        }
        .ok_or_else(|| {
            ValidationError::Invalid("prior modification time is out of range".into())
        })?;
        let file = open_regular_nofollow(&staged)?;
        file.set_modified(modified)?;
        file.sync_all()?;
    }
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
    let edited_fields: std::collections::HashSet<_> = edit
        .tags
        .iter()
        .filter_map(|edit| {
            let field = match edit {
                TagEdit::Set { field, .. } | TagEdit::Remove { field } => field,
            };
            tagwise_metadata::canonical_field(field).ok()
        })
        .collect();
    op.previous_tags = Some(
        before
            .tags
            .into_iter()
            .filter(|(field, _)| edited_fields.contains(field.as_str()))
            .collect(),
    );
    let exchange = (|| {
        {
            // SQLite permits one writer. Queue these short transactions here so
            // parallel workers do not spend time backing off on the write lock.
            let _journal = stage_journal
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            tagwise_database::operation_store::record_stage(
                conn,
                batch_id,
                op,
                &written,
                footer.as_ref().map(|bytes| bytes.as_slice()),
            )
            .map_err(|error| {
                ValidationError::Invalid(format!("could not record metadata staging: {error}"))
            })?;
        }
        use std::os::unix::fs::MetadataExt;
        let file =
            open_regular_nofollow(&source).map_err(|error| classify_source_error(error, op))?;
        let state = capture_open_file(&file).map_err(|error| classify_source_error(error, op))?;
        let source_attributes =
            read_file_attributes(&file).map_err(|error| classify_source_error(error, op))?;
        if state != op.expected
            || source_attributes != attributes
            || file.metadata()?.nlink() != 1
            || !path_names_file(&source, &file)?
            || root_guard.check().is_err()
            || check_parent_location(&parent, &expected_parent).is_err()
        {
            return Err(ValidationError::Conflict(Conflict {
                reason: "source changed before metadata exchange".into(),
                expected: op.expected.clone(),
                actual: Some(state),
            }));
        }
        renameat_with(
            &parent,
            name,
            &temp_fd,
            "replacement",
            RenameFlags::EXCHANGE,
        )
        .map_err(|error| classify_source_error(error.into(), op))?;
        Ok(file)
    })();
    let source_file = match exchange {
        Ok(file) => file,
        Err(error) => {
            op.backup_reference = None;
            op.previous_tags = None;
            return Err(error);
        }
    };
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
    _stage_journal: &std::sync::Mutex<()>,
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

/// Resolve a proven metadata exchange or cancel operations that never started.
/// Ambiguous effects remain blocked for inspection. Recovery never edits tracks.
#[cfg(target_os = "linux")]
pub fn reconcile_batch(
    conn: &mut rusqlite::Connection,
    batch_id: &str,
    timestamp: &str,
) -> Result<tagwise_core::OperationBatch, ExecuteError> {
    use tagwise_core::{BatchStatus, ExecutionStatus};
    use tagwise_database::operation_store as store;

    let initial = store::load(conn, batch_id)?
        .ok_or_else(|| ExecuteError::Invalid("unknown batch".into()))?;
    if initial.status != BatchStatus::Applying {
        return Ok(initial);
    }
    let guard = registered_guard(conn, &initial.library_id)?;
    let _library_lock = lock_library(&guard)?;
    let mut batch = store::load(conn, batch_id)?
        .ok_or_else(|| ExecuteError::Invalid("unknown batch".into()))?;
    if batch.status != BatchStatus::Applying {
        return Ok(batch);
    }
    for op in &mut batch.operations {
        if op.review != ReviewStatus::Accepted {
            continue;
        }
        let (status, detail) = match op.execution {
            ExecutionStatus::Pending => {
                store::begin(conn, batch_id, op)?;
                (ExecutionStatus::Failed, "cancelled after interruption")
            }
            ExecutionStatus::Applying | ExecutionStatus::Uncertain => {
                let not_started: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM recoverable_attempts WHERE operation_id=?1)
                     AND NOT EXISTS(SELECT 1 FROM operation_checkpoints WHERE operation_id=?1)
                     AND NOT EXISTS(SELECT 1 FROM move_checkpoints WHERE operation_id=?1)",
                        [&op.id],
                        |row| row.get(0),
                    )
                    .map_err(tagwise_database::DatabaseError::from)?;
                if not_started {
                    (
                        ExecutionStatus::Failed,
                        "interrupted before the filesystem mutation checkpoint",
                    )
                } else if let Some(result) = reconcile_move(conn, &guard, op)? {
                    result
                } else {
                    let staged = store::checkpoint(conn, &op.id)?;
                    let verified = (|| {
                        guard.check().ok()?;
                        let target =
                            tagwise_filesystem::validate_target(&guard.path, Path::new(&op.target))
                                .ok()?;
                        let retained = Path::new(op.backup_reference.as_deref()?);
                        let relative = retained.strip_prefix(&guard.path).ok()?;
                        let retained =
                            tagwise_filesystem::validate_target(&guard.path, relative).ok()?;
                        let staged = staged.as_ref()?;
                        let current = capture_state(&target, true).ok()?;
                        let displaced = capture_state(&retained, true).ok()?;
                        if current == *staged && displaced == op.expected && current != displaced {
                            File::open(target.parent()?).ok()?.sync_all().ok()?;
                            File::open(retained.parent()?).ok()?.sync_all().ok()?;
                            guard.check().ok()?;
                            Some((
                                ExecutionStatus::Applied,
                                "verified interrupted metadata exchange",
                            ))
                        } else if current == op.expected
                            && displaced == *staged
                            && current != displaced
                        {
                            Some((
                                ExecutionStatus::Failed,
                                "interrupted metadata exchange never took effect",
                            ))
                        } else {
                            None
                        }
                    })();
                    verified.ok_or_else(|| {
                        ExecuteError::Uncertain(format!(
                            "operation {} requires manual inspection",
                            op.id
                        ))
                    })?
                }
            }
            _ => continue,
        };
        op.execution = status;
        let event_id = format!("reconcile:{}:{}", op.id.len(), op.id);
        store::record_result(conn, batch_id, op, &event_id, timestamp, detail)?;
    }
    for op in &mut batch.operations {
        cleanup_move_folders(conn, &guard, op);
        cleanup_metadata_stage(conn, &guard, op);
    }
    batch.status = store::finish(conn, batch_id)?;
    Ok(batch)
}

#[cfg(target_os = "linux")]
struct LibraryLock<'a>(&'a File);

#[cfg(target_os = "linux")]
impl Drop for LibraryLock<'_> {
    fn drop(&mut self) {
        use rustix::fs::{FlockOperation, flock};
        // A forked child can retain the open file description until exec.
        // Explicit unlock releases it even while that descriptor exists.
        while flock(self.0, FlockOperation::Unlock) == Err(rustix::io::Errno::INTR) {}
    }
}

#[cfg(target_os = "linux")]
fn lock_library(guard: &RootGuard) -> Result<LibraryLock<'_>, ExecuteError> {
    use rustix::fs::{FlockOperation, flock};
    flock(&guard.handle, FlockOperation::NonBlockingLockExclusive)
        .map_err(|error| ExecuteError::Invalid(format!("could not lock library: {error}")))?;
    Ok(LibraryLock(&guard.handle))
}

/// Undo a selected applied operation, or an entire batch when no operation
/// is selected. An undo attempt has its own caller-supplied batch identifier.
pub fn rollback_batch(
    conn: &mut rusqlite::Connection,
    batch_id: &str,
    operation_id: Option<&str>,
    undo_batch_id: &str,
    timestamp: &str,
) -> Result<tagwise_core::OperationBatch, ExecuteError> {
    rollback_batch_with_progress(
        conn,
        batch_id,
        operation_id,
        undo_batch_id,
        timestamp,
        |_, _| {},
    )
}

/// Return the selected applied operations in execution order.
pub fn rollback_selection<'a>(
    batch: &'a tagwise_core::OperationBatch,
    selected: Option<&std::collections::HashSet<String>>,
) -> Vec<&'a Operation> {
    batch
        .operations
        .iter()
        .filter(|op| {
            op.execution == tagwise_core::ExecutionStatus::Applied
                && selected.is_none_or(|ids| ids.contains(&op.id))
        })
        .collect()
}

/// Report completed and total undo operations after preparation and after each durable outcome.
pub fn rollback_batch_with_progress(
    conn: &mut rusqlite::Connection,
    batch_id: &str,
    operation_id: Option<&str>,
    undo_batch_id: &str,
    timestamp: &str,
    progress: impl FnMut(usize, usize),
) -> Result<tagwise_core::OperationBatch, ExecuteError> {
    rollback_with_progress(
        conn,
        batch_id,
        undo_batch_id,
        timestamp,
        progress,
        |batch| {
            batch
                .operations
                .iter()
                .filter(|op| {
                    op.execution == tagwise_core::ExecutionStatus::Applied
                        && operation_id.is_none_or(|id| id == op.id)
                })
                .collect()
        },
    )
}

pub fn rollback_selected_with_progress(
    conn: &mut rusqlite::Connection,
    batch_id: &str,
    selected: Option<&std::collections::HashSet<String>>,
    undo_batch_id: &str,
    timestamp: &str,
    progress: impl FnMut(usize, usize),
) -> Result<tagwise_core::OperationBatch, ExecuteError> {
    rollback_with_progress(
        conn,
        batch_id,
        undo_batch_id,
        timestamp,
        progress,
        |batch| rollback_selection(batch, selected),
    )
}

fn rollback_with_progress(
    conn: &mut rusqlite::Connection,
    batch_id: &str,
    undo_batch_id: &str,
    timestamp: &str,
    mut progress: impl FnMut(usize, usize),
    select: impl FnOnce(&tagwise_core::OperationBatch) -> Vec<&Operation>,
) -> Result<tagwise_core::OperationBatch, ExecuteError> {
    use tagwise_core::{BatchStatus, ExecutionStatus, OperationBatch};
    use tagwise_database::operation_store as store;

    store::ensure_current_root(conn, batch_id)?;
    let original = store::load(conn, batch_id)?
        .ok_or_else(|| ExecuteError::Invalid("unknown batch".into()))?;
    if original.status == BatchStatus::Applying {
        return Err(ExecuteError::Invalid(
            "batch requires reconciliation".into(),
        ));
    }
    let mut undo = OperationBatch {
        id: undo_batch_id.into(),
        library_id: original.library_id.clone(),
        status: BatchStatus::Prepared,
        operations: Vec::new(),
    };
    let mut links = Vec::new();
    for op in select(&original).into_iter().rev().cloned() {
        let (target, kind, expected) = if let Some(movement) = move_details(&op.kind) {
            let kind = if movement.directory {
                OperationKind::MoveDirectory {
                    destination: op.target,
                }
            } else {
                OperationKind::MoveFile {
                    destination: op.target,
                    remove_empty_source_folders: false,
                }
            };
            (movement.destination.to_owned(), kind, op.expected)
        } else {
            let expected = store::checkpoint(conn, &op.id)?.ok_or_else(|| {
                ExecuteError::Invalid(format!(
                    "operation {} lacks a verified installed state",
                    op.id
                ))
            })?;
            (op.target, op.kind, expected)
        };
        let id = format!("undo:{}:{}:{}", undo_batch_id.len(), undo_batch_id, op.id);
        links.push((id.clone(), op.id.clone()));
        undo.operations.push(Operation {
            id,
            target,
            kind,
            execution: ExecutionStatus::Pending,
            previous_tags: None,
            backup_reference: None,
            conflict: None,
            expected,
            ..op
        });
    }
    if undo.operations.is_empty() {
        return Err(ExecuteError::Invalid(
            "no selected applied operations to undo".into(),
        ));
    }
    store::prepare_linked(conn, &undo, timestamp, &links)?;
    let total = undo
        .operations
        .iter()
        .filter(|op| op.review == ReviewStatus::Accepted)
        .count();
    let mut completed = 0;
    progress(completed, total);
    execute_prepared_batch_with_progress(conn, &mut undo, timestamp, |event| {
        if matches!(event, ApplyEvent::Recorded { .. }) {
            completed += 1;
            progress(completed, total);
        }
    })?;
    Ok(undo)
}

#[cfg(target_os = "linux")]
fn undo_original(
    conn: &rusqlite::Connection,
    inverse_id: &str,
) -> Result<Option<Operation>, ValidationError> {
    use rusqlite::OptionalExtension;
    let encoded: Option<String> = conn
        .query_row(
            "SELECT o.operation_json FROM operation_undos u JOIN operations o ON o.id=u.original_id
         WHERE u.inverse_id=?1",
            [inverse_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| ValidationError::Invalid(error.to_string()))?;
    encoded
        .map(|value| {
            serde_json::from_str(&value)
                .map_err(|error| ValidationError::Invalid(error.to_string()))
        })
        .transpose()
}

#[cfg(target_os = "linux")]
fn read_id3v1_footer(source: &Path, relative: &Path) -> io::Result<Option<[u8; 128]>> {
    use std::io::{Seek, SeekFrom};
    if !relative
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
    {
        return Ok(None);
    }
    let mut file = open_regular_nofollow(source)?;
    if file.metadata()?.len() < 128 {
        return Ok(None);
    }
    file.seek(SeekFrom::End(-128))?;
    let mut footer = [0; 128];
    file.read_exact(&mut footer)?;
    Ok(footer.starts_with(b"TAG").then_some(footer))
}

#[cfg(target_os = "linux")]
fn copy_backup(source: &Path, destination: &Path) -> io::Result<ExpectedFileState> {
    let mut source = open_regular_nofollow(source)?;
    let mut copy = File::options()
        .create_new(true)
        .write(true)
        .open(destination)?;
    io::copy(&mut source, &mut copy)?;
    copy.sync_all()?;
    capture_state(destination, true)
}

#[cfg(target_os = "linux")]
fn stage_artwork_restore(
    conn: &rusqlite::Connection,
    original: &Operation,
    staged: &Path,
) -> Result<(), ValidationError> {
    let (path, checksum): (String, String) = conn.query_row(
        "SELECT path,checksum FROM backups WHERE operation_id=?1 AND retained=1 AND checksum IS NOT NULL",
        [&original.id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(|error| ValidationError::Invalid(format!("could not load artwork backup: {error}")))?;
    let state = copy_backup(Path::new(&path), staged)?;
    if state.content_hash.as_deref() != Some(&checksum)
        || state.content_hash != original.expected.content_hash
        || state.size != original.expected.size
    {
        return Err(ValidationError::Invalid(
            "artwork backup integrity check failed".into(),
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn move_identity(path: &Path) -> io::Result<(String, String)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(path)?;
    Ok((metadata.dev().to_string(), metadata.ino().to_string()))
}

#[cfg(target_os = "linux")]
fn reconcile_move(
    conn: &rusqlite::Connection,
    guard: &RootGuard,
    op: &Operation,
) -> Result<Option<(tagwise_core::ExecutionStatus, &'static str)>, ExecuteError> {
    use rusqlite::OptionalExtension;
    use tagwise_core::ExecutionStatus;
    let Some(movement) = move_details(&op.kind) else {
        return Ok(None);
    };
    let destination = Path::new(movement.destination);
    let identity: Option<(String, String)> = conn
        .query_row(
            "SELECT device,inode FROM move_checkpoints WHERE operation_id=?1",
            [&op.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(tagwise_database::DatabaseError::from)?;
    let inspect = || -> io::Result<Option<(ExecutionStatus, &'static str)>> {
        guard.check()?;
        let source = tagwise_filesystem::validate_target(&guard.path, Path::new(&op.target))?;
        let destination = tagwise_filesystem::validate_target(&guard.path, destination)?;
        let matches = |path: &Path| {
            identity
                .as_ref()
                .is_some_and(|identity| move_identity(path).ok().as_ref() == Some(identity))
                && capture_expected_state(path, &op.expected)
                    .is_ok_and(|state| state == op.expected)
        };
        let absent = |path: &Path| {
            fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        };
        if absent(&source) && matches(&destination) {
            for path in [&source, &destination] {
                File::open(
                    path.parent()
                        .ok_or_else(|| io::Error::other("missing parent"))?,
                )?
                .sync_all()?;
            }
            guard.check()?;
            if absent(&source) && matches(&destination) {
                return Ok(Some((
                    ExecutionStatus::Applied,
                    "verified interrupted move",
                )));
            }
        }
        if matches(&source) && absent(&destination) {
            return Ok(Some((
                ExecutionStatus::Failed,
                "interrupted move never took effect",
            )));
        }
        Ok(None)
    };
    inspect().ok().flatten().map(Some).ok_or_else(|| {
        ExecuteError::Uncertain(format!("move {} requires manual inspection", op.id))
    })
}

#[cfg(all(test, target_os = "linux"))]
mod library_lock_tests {
    use super::*;

    #[test]
    fn library_lock_is_released_even_if_a_duplicate_descriptor_remains_open() {
        let directory = tempfile::tempdir().unwrap();
        let root = RootGuard::new(directory.path()).unwrap();
        let inherited_descriptor = root.handle.try_clone().unwrap();
        {
            let _lock = lock_library(&root).unwrap();
            let concurrent = RootGuard::new(directory.path()).unwrap();
            assert!(lock_library(&concurrent).is_err());
        }
        drop(root);
        let next = RootGuard::new(directory.path()).unwrap();
        assert!(lock_library(&next).is_ok());
        drop(inherited_descriptor);
    }
}
