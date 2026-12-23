use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use ratatui::text::Text;
use tagwise_database::{SyncEvent, SyncMode};

#[derive(Default)]
struct Progress {
    discovered: Option<usize>,
    reading: Option<PathBuf>,
    summary: Option<(usize, usize, usize)>,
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

pub struct Scan {
    progress: Arc<Mutex<Progress>>,
    worker: Option<JoinHandle<tagwise_database::Result<()>>>,
    error: Option<String>,
    cancel: Arc<AtomicBool>,
    cancelled: bool,
}

impl Scan {
    pub fn start(database: PathBuf, library: String, mode: SyncMode) -> Self {
        let progress = Arc::new(Mutex::new(Progress::default()));
        let shared = Arc::clone(&progress);
        let cancel = Arc::new(AtomicBool::new(false));
        let requested = Arc::clone(&cancel);
        let spawn = thread::Builder::new()
            .name("tagwise-scan".into())
            .spawn(move || {
                crate::logging::timed("scan", || {
                    let mut conn = tagwise_database::open(database)?;
                    let concurrency =
                        crate::settings::read_limit("TAGWISE_FILESYSTEM_CONCURRENCY", 8, 256)
                            .map_err(|error| {
                                tagwise_database::DatabaseError::Invalid(error.to_string())
                            })?;
                    tracing::info!(%library, concurrency, "scan started");
                    let result = tagwise_database::synchronize_cancellable(
                        &mut conn,
                        &library,
                        &tagwise_metadata::LoftyMetadata,
                        mode,
                        concurrency,
                        || requested.load(Ordering::Relaxed),
                        &mut |event| {
                            shared.lock().unwrap().record(event);
                        },
                    );
                    tracing::info!(%library, ?result, "scan finished");
                    result
                })
            });
        let (worker, error) = match spawn {
            Ok(worker) => (Some(worker), None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self {
            progress,
            worker,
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
                Ok(result) => result.err().map(|error| error.to_string()),
                Err(_) => Some("Scan worker stopped unexpectedly".into()),
            };
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn status(&self) -> &'static str {
        if self.running() {
            if self.cancel.load(Ordering::Relaxed) {
                "Cancelling scan"
            } else {
                "Scanning"
            }
        } else if self.cancelled {
            "Scan cancelled"
        } else if self.error.is_some() {
            "Scan failed"
        } else {
            "Scan complete"
        }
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
                [String::new(), error.to_string()],
                theme,
            );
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
                [
                    String::new(),
                    format!("{indexed} indexed"),
                    format!("{unchanged} unchanged"),
                    format!("{missing} missing"),
                ],
                theme,
            );
        }
        let Some(count) = state.discovered else {
            return progress("Discovering audio files…", Status::Working, [], theme);
        };
        let activity = state.reading.as_ref().map_or_else(
            || "Checking the library index…".into(),
            |path| format!("Reading {}", path.to_string_lossy().escape_debug()),
        );
        progress(
            format!("{count} audio files found"),
            Status::Working,
            [String::new(), activity],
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
}
