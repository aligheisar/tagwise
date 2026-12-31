//! Read-only library discovery and path validation.
//!
//! Directory entries that are symbolic links are never followed. A scan can be
//! incomplete: callers must not infer missing files when `errors` is nonempty.
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug)]
pub struct DiscoveredFile {
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
    pub metadata: fs::Metadata,
}

#[derive(Debug)]
pub struct ScanError {
    pub path: PathBuf,
    pub error: io::Error,
}

#[derive(Debug, Default)]
pub struct ScanResult {
    pub files: Vec<DiscoveredFile>,
    pub errors: Vec<ScanError>,
}

/// Canonicalize an existing directory for registration.
pub fn normalize_root(path: &Path) -> io::Result<PathBuf> {
    let root = fs::canonicalize(path)?;
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "library root is not a directory",
        ));
    }
    Ok(root)
}

/// Marker for a path rejected because an existing component is a symlink.
#[derive(Debug)]
pub struct SymlinkPathError;

impl std::fmt::Display for SymlinkPathError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("symlink in target path")
    }
}
impl std::error::Error for SymlinkPathError {}

/// Validate a relative path, rejecting symlinks in existing components.
/// Callers performing writes must additionally guard against filesystem races.
pub fn validate_target(root: &Path, relative: &Path) -> io::Result<PathBuf> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target must be a nonempty relative path without traversal",
        ));
    }
    let root = normalize_root(root)?;
    let mut path = root;
    for component in relative.components() {
        path.push(component.as_os_str());
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    SymlinkPathError,
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(path)
}

/// Discover audio candidates; errors are returned alongside successful entries.
pub fn scan(root: &Path) -> io::Result<ScanResult> {
    Ok(scan_cancellable(root, || false)?.expect("scan without cancellation"))
}

pub fn scan_cancellable(
    root: &Path,
    cancelled: impl Fn() -> bool,
) -> io::Result<Option<ScanResult>> {
    let root = normalize_root(root)?;
    let mut result = ScanResult::default();
    let mut pending = vec![root];
    while let Some(dir) = pending.pop() {
        if cancelled() {
            return Ok(None);
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                result.errors.push(ScanError { path: dir, error });
                continue;
            }
        };
        for entry in entries {
            if cancelled() {
                return Ok(None);
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    result.errors.push(ScanError {
                        path: dir.clone(),
                        error,
                    });
                    continue;
                }
            };
            let path = entry.path();
            let metadata = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(error) => {
                    result.errors.push(ScanError { path, error });
                    continue;
                }
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                pending.push(path);
                continue;
            }
            if metadata.is_file()
                && path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    ["mp3", "flac", "m4a", "mp4"]
                        .iter()
                        .any(|ext| e.eq_ignore_ascii_case(ext))
                })
            {
                match metadata.modified() {
                    Ok(modified) => result.files.push(DiscoveredFile {
                        path,
                        size: metadata.len(),
                        modified,
                        metadata,
                    }),
                    Err(error) => result.errors.push(ScanError { path, error }),
                }
            }
        }
    }
    result.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Some(result))
}
