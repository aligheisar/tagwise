use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use std::path::Path;

use rusqlite::Connection;
use tagwise_core::IndexedFile;
use tagwise_database::{
    LibraryService, RegisteredLibrary, Result, SyncEvent, overview_file_summaries,
};

use crate::App;

pub struct LibraryIndex {
    pub library: RegisteredLibrary,
    pub files: Vec<(IndexedFile, usize)>,
    pub error: Option<String>,
}

impl LibraryIndex {
    fn load(conn: &Connection, library: RegisteredLibrary) -> Self {
        let (files, error) = match overview_file_summaries(conn, &library.id) {
            Ok(files) => (files, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        Self {
            library,
            files,
            error,
        }
    }
}

pub struct ScanProgress {
    pub discovered: Option<usize>,
    pub reading: Option<PathBuf>,
    pub summary: Option<(usize, usize, usize, usize)>,
}

impl App {
    pub fn libraries(&mut self) -> Result<Vec<RegisteredLibrary>> {
        LibraryService::new(&mut self.conn).list()
    }

    pub fn selected_library(&mut self) -> Result<Option<RegisteredLibrary>> {
        LibraryService::new(&mut self.conn).selected()
    }

    pub fn open_folder(&mut self, path: &Path) -> Result<RegisteredLibrary> {
        LibraryService::new(&mut self.conn).open_folder(path)
    }

    pub fn select_library(&mut self, id: &str) -> Result<()> {
        LibraryService::new(&mut self.conn).select(id)
    }

    pub fn remove_library(&mut self, id: &str) -> Result<bool> {
        LibraryService::new(&mut self.conn).remove(id)
    }

    pub fn library_index(&self, library: RegisteredLibrary) -> LibraryIndex {
        LibraryIndex::load(&self.conn, library)
    }

    pub fn scan(&self, library: String, mode: ScanMode) -> Scan {
        Scan::start(self.worker_database(), library, mode)
    }
}

#[derive(Default)]
struct Progress {
    discovered: Option<usize>,
    reading: Option<PathBuf>,
    summary: Option<(usize, usize, usize, usize)>,
    preview: Option<LibraryIndex>,
}

impl Progress {
    fn record(&mut self, event: SyncEvent) {
        match event {
            SyncEvent::Discovered(count) => self.discovered = Some(count),
            SyncEvent::Reading(path) => self.reading = Some(path),
            SyncEvent::Finished {
                indexed,
                unchanged,
                missing,
                failed,
            } => {
                self.summary = Some((indexed, unchanged, missing, failed));
            }
            SyncEvent::Error(_) => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScanMode {
    Scan,
    Refresh,
    AfterApply,
    Open,
    Load,
}

pub struct Scan {
    pub library: String,
    progress: Arc<Mutex<Progress>>,
    worker: Option<JoinHandle<tagwise_database::Result<Option<LibraryIndex>>>>,
    mode: ScanMode,
    overview: Option<LibraryIndex>,
    error: Option<String>,
    cancel: Arc<AtomicBool>,
    cancelled: bool,
}

impl Scan {
    fn start(database: std::io::Result<PathBuf>, library: String, mode: ScanMode) -> Self {
        let progress = Arc::new(Mutex::new(Progress::default()));
        let shared = Arc::clone(&progress);
        let cancel = Arc::new(AtomicBool::new(false));
        let requested = Arc::clone(&cancel);
        let worker_library = library.clone();
        let spawn = database.and_then(|database| {
            thread::Builder::new()
                .name("tagwise-scan".into())
                .spawn(move || {
                    let library = worker_library;
                    crate::logging::timed("scan", || {
                        let mut conn = tagwise_database::open(database)?;
                        let cancelled = || requested.load(Ordering::Relaxed);
                        let mut has_preview = false;
                        if mode == ScanMode::Open
                            && let Some(library) =
                                tagwise_database::active_library(&conn, &library)?
                            && tagwise_database::library_root_matches_index(&conn, &library)?
                        {
                            let overview = LibraryIndex::load(&conn, library);
                            if !overview.files.is_empty() {
                                shared.lock().unwrap().preview = Some(overview);
                                has_preview = true;
                            }
                        }
                        if mode != ScanMode::Load {
                            let concurrency = crate::settings::read_limit(
                                "TAGWISE_FILESYSTEM_CONCURRENCY",
                                8,
                                256,
                            )
                            .map_err(|error| {
                                tagwise_database::DatabaseError::Invalid(error.to_string())
                            })?;
                            tracing::info!(%library, concurrency, "scan started");
                            let event = |event| shared.lock().unwrap().record(event);
                            let metadata = &tagwise_metadata::LoftyMetadata;
                            if matches!(mode, ScanMode::Open | ScanMode::AfterApply) {
                                let changed = tagwise_database::synchronize_if_stale(
                                    &mut conn,
                                    &library,
                                    metadata,
                                    concurrency,
                                    cancelled,
                                    event,
                                )?;
                                if has_preview && !changed {
                                    return Ok(None);
                                }
                            } else {
                                tagwise_database::synchronize_cancellable(
                                    &mut conn,
                                    &library,
                                    metadata,
                                    concurrency,
                                    cancelled,
                                    event,
                                )?;
                            }
                        }
                        if mode == ScanMode::Scan {
                            return Ok(None);
                        }
                        if cancelled() && !matches!(mode, ScanMode::Refresh | ScanMode::AfterApply)
                        {
                            return Err(tagwise_database::DatabaseError::ScanCancelled);
                        }
                        let library = tagwise_database::active_library(&conn, &library)?
                            .ok_or_else(|| {
                                tagwise_database::DatabaseError::Invalid(
                                    "library is not registered".into(),
                                )
                            })?;
                        let overview = LibraryIndex::load(&conn, library);
                        if cancelled() && !matches!(mode, ScanMode::Refresh | ScanMode::AfterApply)
                        {
                            return Err(tagwise_database::DatabaseError::ScanCancelled);
                        }
                        Ok(Some(overview))
                    })
                })
        });
        let (worker, error) = match spawn {
            Ok(worker) => (Some(worker), None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self {
            library,
            progress,
            worker,
            mode,
            overview: None,
            error,
            cancel,
            cancelled: false,
        }
    }

    pub fn update(&mut self) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            self.error = match self.worker.take().unwrap().join() {
                Ok(Err(tagwise_database::DatabaseError::ScanCancelled)) => {
                    self.cancelled = true;
                    None
                }
                Ok(Ok(overview)) => {
                    self.overview = overview;
                    None
                }
                Ok(Err(error)) => Some(error.to_string()),
                Err(_) => Some("Scan worker stopped unexpectedly".into()),
            };
        }
    }

    pub fn take_preview(&self) -> Option<LibraryIndex> {
        self.progress.lock().unwrap().preview.take()
    }

    pub fn opening(&self) -> bool {
        self.mode == ScanMode::Open
    }

    pub fn take_index(&mut self) -> Option<LibraryIndex> {
        self.overview.take()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancel_and_wait(mut self) {
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn succeeded(&self) -> bool {
        !self.running() && !self.cancelled && self.error.is_none()
    }

    pub fn progress(&self) -> ScanProgress {
        let state = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        ScanProgress {
            discovered: state.discovered,
            reading: state.reading.clone(),
            summary: state.summary,
        }
    }

    pub fn mode(&self) -> ScanMode {
        self.mode
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn cancelled(&self) -> bool {
        self.cancelled
    }
    pub fn cancellation_requested(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

pub fn folder_status(library: &RegisteredLibrary) -> Option<&'static str> {
    match std::fs::symlink_metadata(&library.root) {
        Ok(metadata) if metadata.is_dir() => None,
        Ok(_) => Some("unavailable"),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Some("deleted")
        }
        Err(_) => Some("unavailable"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FolderState {
    Existing,
    Missing,
    Unavailable,
}

pub fn folder_state(root: Option<&Path>, relative: &Path) -> FolderState {
    match root.map(|root| root.join(relative).symlink_metadata()) {
        Some(Ok(metadata)) if metadata.is_dir() => FolderState::Existing,
        Some(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => FolderState::Missing,
        _ => FolderState::Unavailable,
    }
}

/// Expand a typed library path, using the highlighted suggestion for a
/// partial path or a path ending with a directory separator.
pub fn resolve_folder_input(input: &str, suggestion: impl FnOnce() -> Option<PathBuf>) -> PathBuf {
    let path = expand_home(input);
    if input.ends_with(['/', std::path::MAIN_SEPARATOR]) || !path.is_dir() {
        suggestion().unwrap_or(path)
    } else {
        path
    }
}

fn expand_home(input: &str) -> PathBuf {
    if let Some(rest) = input.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with(['/', std::path::MAIN_SEPARATOR]))
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]));
    }
    PathBuf::from(input)
}

pub fn folder_completions(input: &str) -> Vec<String> {
    if input.is_empty() {
        return Vec::new();
    }
    let path = expand_home(input);
    let at_directory = input == "~" || input.ends_with(['/', std::path::MAIN_SEPARATOR]);
    let (parent, prefix) = if at_directory {
        (path.as_path(), "")
    } else {
        (
            path.parent().unwrap_or(Path::new("")),
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(""),
        )
    };
    let directory = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let folded = prefix.to_lowercase();
    let mut matches: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            (name.to_lowercase().starts_with(&folded)
                && (prefix.starts_with('.') || !name.starts_with('.'))
                && entry.path().is_dir())
            .then(|| parent.join(name).into_os_string().into_string().ok())
            .flatten()
        })
        .collect();
    matches.sort();
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_keeps_latest_path_and_committed_totals() {
        let mut progress = Progress::default();
        progress.record(SyncEvent::Discovered(3));
        progress.record(SyncEvent::Reading("first.mp3".into()));
        progress.record(SyncEvent::Reading("second.mp3".into()));
        assert_eq!(progress.discovered, Some(3));
        assert_eq!(progress.reading, Some("second.mp3".into()));
        assert!(progress.summary.is_none());
        progress.record(SyncEvent::Finished {
            indexed: 2,
            unchanged: 1,
            missing: 1,
            failed: 1,
        });
        assert_eq!(progress.summary, Some((2, 1, 1, 1)));
    }

    #[cfg(unix)]
    #[test]
    fn opening_shows_cached_index_before_refresh_can_write() {
        use std::{
            fs,
            time::{Duration, Instant},
        };
        use tagwise_database::{LibraryService, open, synchronize};
        use tagwise_metadata::LoftyMetadata;

        let dir = tempfile::tempdir().unwrap();
        let music = dir.path().join("music");
        fs::create_dir(&music).unwrap();
        let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
        fs::write(music.join("cached.mp3"), audio).unwrap();
        let db = dir.path().join("tagwise.sqlite3");
        let mut conn = open(&db).unwrap();
        LibraryService::new(&mut conn)
            .register("music", "Music", &music, "now")
            .unwrap();
        synchronize(&mut conn, "music", &LoftyMetadata, |_| {}).unwrap();
        fs::write(music.join("new.mp3"), audio).unwrap();

        // Readers can open the cached index in WAL mode while another writer
        // prevents the background synchronization from starting.
        let lock = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let mut scan = Scan::start(Ok(db), "music".into(), ScanMode::Open);
        let deadline = Instant::now() + Duration::from_secs(3);
        let cached = loop {
            scan.update();
            if let Some(cached) = scan.take_preview() {
                break cached;
            }
            assert!(
                scan.running() && Instant::now() < deadline,
                "cached index was not loaded"
            );
            thread::sleep(Duration::from_millis(5));
        };
        assert!(scan.running());
        assert_eq!(cached.files.len(), 1);

        lock.rollback().unwrap();
        let refreshed = scan
            .worker
            .take()
            .unwrap()
            .join()
            .unwrap()
            .unwrap()
            .expect("opening a stale library must load the refreshed index");
        assert_eq!(refreshed.files.len(), 2);
    }
}
