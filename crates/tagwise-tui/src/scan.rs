use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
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
}

impl Scan {
    pub fn start(database: PathBuf, library: String, mode: SyncMode) -> Self {
        let progress = Arc::new(Mutex::new(Progress::default()));
        let shared = Arc::clone(&progress);
        let spawn = thread::Builder::new()
            .name("tagwise-scan".into())
            .spawn(move || {
                let mut conn = tagwise_database::open(database)?;
                tagwise_database::synchronize_with_mode(
                    &mut conn,
                    &library,
                    &tagwise_metadata::LoftyMetadata,
                    mode,
                    &mut |event| {
                        shared.lock().unwrap().record(event);
                    },
                )
            });
        let (worker, error) = match spawn {
            Ok(worker) => (Some(worker), None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self {
            progress,
            worker,
            error,
        }
    }

    pub fn update(&mut self) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            self.error = match self.worker.take().unwrap().join() {
                Ok(result) => result.err().map(|error| error.to_string()),
                Err(_) => Some("Scan worker stopped unexpectedly".into()),
            };
        }
    }

    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn status(&self) -> &'static str {
        if self.running() {
            "Scanning"
        } else if self.error.is_some() {
            "Scan failed"
        } else {
            "Scan complete"
        }
    }

    pub fn view(&self) -> Text<'static> {
        if let Some(error) = &self.error {
            return Text::from(format!("Scan failed\n\n{error}"));
        }
        let progress = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !self.running()
            && let Some((indexed, unchanged, missing)) = progress.summary
        {
            return Text::from(format!(
                "Scan complete\n\n{indexed} indexed\n{unchanged} unchanged\n{missing} missing"
            ));
        }
        let Some(count) = progress.discovered else {
            return Text::from("Discovering audio files…");
        };
        let activity = progress.reading.as_ref().map_or_else(
            || "Checking the library index…".into(),
            |path| format!("Reading {}", path.to_string_lossy().escape_debug()),
        );
        Text::from(format!("{count} audio files found\n\n{activity}"))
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
