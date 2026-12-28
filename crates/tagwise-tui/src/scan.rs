use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use ratatui::text::Text;
use tagwise_database::SyncEvent;

use crate::overview::Overview;

#[derive(Default)]
struct Progress {
    discovered: Option<usize>,
    reading: Option<PathBuf>,
    summary: Option<(usize, usize, usize)>,
    preview: Option<Overview>,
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
            } => {
                self.summary = Some((indexed, unchanged, missing));
            }
            SyncEvent::Error(_) => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Scan,
    Refresh,
    AfterApply,
    Open,
    Load,
}

pub struct Scan {
    pub library: String,
    progress: Arc<Mutex<Progress>>,
    worker: Option<JoinHandle<tagwise_database::Result<Option<Overview>>>>,
    mode: Mode,
    overview: Option<Overview>,
    error: Option<String>,
    cancel: Arc<AtomicBool>,
    cancelled: bool,
}

impl Scan {
    pub fn start(database: PathBuf, library: String, mode: Mode) -> Self {
        let progress = Arc::new(Mutex::new(Progress::default()));
        let shared = Arc::clone(&progress);
        let cancel = Arc::new(AtomicBool::new(false));
        let requested = Arc::clone(&cancel);
        let worker_library = library.clone();
        let spawn = thread::Builder::new()
            .name("tagwise-scan".into())
            .spawn(move || {
                let library = worker_library;
                crate::logging::timed("scan", || {
                    let mut conn = tagwise_database::open(database)?;
                    let cancelled = || requested.load(Ordering::Relaxed);
                    let mut has_preview = false;
                    if mode == Mode::Open
                        && let Some(library) = tagwise_database::active_library(&conn, &library)?
                        && tagwise_database::library_root_matches_index(&conn, &library)?
                    {
                        let overview = Overview::load(&conn, &library);
                        if overview.has_indexed_files() {
                            shared.lock().unwrap().preview = Some(overview);
                            has_preview = true;
                        }
                    }
                    if mode != Mode::Load {
                        let concurrency =
                            crate::settings::read_limit("TAGWISE_FILESYSTEM_CONCURRENCY", 8, 256)
                                .map_err(|error| {
                                tagwise_database::DatabaseError::Invalid(error.to_string())
                            })?;
                        tracing::info!(%library, concurrency, "scan started");
                        let event = |event| shared.lock().unwrap().record(event);
                        let metadata = &tagwise_metadata::LoftyMetadata;
                        if matches!(mode, Mode::Open | Mode::AfterApply) {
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
                    if mode == Mode::Scan {
                        return Ok(None);
                    }
                    if cancelled() && !matches!(mode, Mode::Refresh | Mode::AfterApply) {
                        return Err(tagwise_database::DatabaseError::ScanCancelled);
                    }
                    let library =
                        tagwise_database::active_library(&conn, &library)?.ok_or_else(|| {
                            tagwise_database::DatabaseError::Invalid(
                                "library is not registered".into(),
                            )
                        })?;
                    let overview = Overview::load(&conn, &library);
                    if cancelled() && !matches!(mode, Mode::Refresh | Mode::AfterApply) {
                        return Err(tagwise_database::DatabaseError::ScanCancelled);
                    }
                    Ok(Some(overview))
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

    pub fn take_preview(&self) -> Option<Overview> {
        self.progress.lock().unwrap().preview.take()
    }

    pub fn opening(&self) -> bool {
        self.mode == Mode::Open
    }

    pub fn take_overview(&mut self) -> Option<Overview> {
        self.overview.take()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn succeeded(&self) -> bool {
        !self.running() && !self.cancelled && self.error.is_none()
    }

    pub fn view(&self, theme: &crate::theme::Theme) -> Text<'static> {
        use crate::components::{Status, progress};
        if self.cancelled {
            return progress("Scan cancelled", Status::Muted, [], theme);
        }
        if let Some(error) = &self.error {
            return progress(
                "Scan failed",
                Status::Error,
                [error.escape_debug().to_string()],
                theme,
            );
        }
        if self.running() && self.cancel.load(Ordering::Relaxed) {
            return progress("Cancelling scan…", Status::Working, [], theme);
        }
        let state = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !self.running()
            && let Some((indexed, unchanged, missing)) = state.summary
        {
            return progress(
                "Scan complete",
                Status::Success,
                [format!(
                    "{indexed} indexed · {unchanged} unchanged · {missing} missing"
                )],
                theme,
            );
        }
        if self.succeeded() && self.mode == Mode::AfterApply {
            return progress(
                "Scan complete",
                Status::Success,
                ["Library index is current".into()],
                theme,
            );
        }
        let Some(count) = state.discovered else {
            let title = match self.mode {
                Mode::Load => "Loading indexed files…",
                Mode::Open | Mode::AfterApply => "Checking library index…",
                Mode::Scan | Mode::Refresh => "Discovering audio files…",
            };
            return progress(title, Status::Working, [], theme);
        };
        if state.summary.is_some() {
            return progress("Loading indexed files…", Status::Working, [], theme);
        }
        let activity = state.reading.as_ref().map_or_else(
            || "Checking the library index…".into(),
            |path| format!("Reading {}", path.to_string_lossy().escape_debug()),
        );
        progress(
            format!("{count} audio files found"),
            Status::Working,
            [activity],
            theme,
        )
    }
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
        });
        assert_eq!(progress.summary, Some((2, 1, 1)));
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
        let mut scan = Scan::start(db, "music".into(), Mode::Open);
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
        let theme = crate::theme::Theme::default();
        assert!(cached.view(10, &theme).to_string().contains("1 indexed"));

        lock.rollback().unwrap();
        let refreshed = scan
            .worker
            .take()
            .unwrap()
            .join()
            .unwrap()
            .unwrap()
            .expect("opening a stale library must load the refreshed index");
        assert!(refreshed.view(10, &theme).to_string().contains("2 indexed"));
    }
}
