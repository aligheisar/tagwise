use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};

use anyhow::Result;
use ratatui::text::{Line, Text};
use tagwise_core::{BatchStatus, ExecutionStatus, OperationBatch, ReviewStatus};
use tagwise_operations::{ApplyEvent, execute_reviewed_batch};

#[derive(Default)]
struct Progress {
    current: Option<String>,
    applied: usize,
    conflicts: usize,
    failed: usize,
    uncertain: usize,
    issues: Vec<String>,
}

impl Progress {
    fn record(&mut self, event: ApplyEvent<'_>) {
        match event {
            ApplyEvent::Started(op) => self.current = Some(op.target.clone()),
            ApplyEvent::Recorded { operation, detail } => {
                match operation.execution {
                    ExecutionStatus::Applied => self.applied += 1,
                    ExecutionStatus::Conflict => self.conflicts += 1,
                    ExecutionStatus::Failed => self.failed += 1,
                    ExecutionStatus::Uncertain => self.uncertain += 1,
                    _ => return,
                }
                self.current = None;
                if !detail.is_empty() {
                    self.issues.push(format!(
                        "{}: {}",
                        operation.target.escape_debug(),
                        detail.escape_debug()
                    ));
                }
            }
        }
    }

    fn completed(&self) -> usize {
        self.applied + self.conflicts + self.failed + self.uncertain
    }
}

pub struct Apply {
    batch: Option<OperationBatch>,
    reviewed: Option<tagwise_database::review_store::Version>,
    batch_id: String,
    library: String,
    summary: Option<String>,
    total: usize,
    progress: Arc<Mutex<Progress>>,
    worker: Option<JoinHandle<Result<BatchStatus>>>,
    result: Option<Result<BatchStatus>>,
    scroll: usize,
}

impl Apply {
    pub fn new(
        batch: OperationBatch,
        summary: Option<String>,
        reviewed: Option<tagwise_database::review_store::Version>,
    ) -> Self {
        Self {
            batch_id: batch.id.clone(),
            library: batch.library_id.clone(),
            summary,
            total: batch
                .operations
                .iter()
                .filter(|op| op.review == ReviewStatus::Accepted)
                .count(),
            batch: Some(batch),
            reviewed,
            progress: Arc::default(),
            worker: None,
            result: None,
            scroll: 0,
        }
    }

    pub fn confirming(&self) -> bool {
        self.batch.is_some()
    }
    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn start(&mut self, database: PathBuf) {
        let Some(mut batch) = self.batch.take() else {
            return;
        };
        let progress = Arc::clone(&self.progress);
        let reviewed = self.reviewed;
        match thread::Builder::new()
            .name("tagwise-apply".into())
            .spawn(move || {
                crate::logging::timed("apply operations", || {
                    let mut conn = tagwise_database::open(database)?;
                    let timestamp: String =
                        conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |row| {
                            row.get(0)
                        })?;
                    let batch_size =
                        crate::settings::read_limit("TAGWISE_TAG_WRITE_BATCH_SIZE", 128, 4096)?;
                    let concurrency =
                        crate::settings::read_limit("TAGWISE_TAG_WRITE_CONCURRENCY", 8, 256)?;
                    tracing::info!(batch = %batch.id, batch_size, concurrency, "apply started");
                    execute_reviewed_batch(
                        &mut conn,
                        &mut batch,
                        &timestamp,
                        batch_size,
                        concurrency,
                        reviewed,
                        |event| {
                            progress.lock().unwrap().record(event);
                        },
                    )?;
                    tracing::info!(batch = %batch.id, status = ?batch.status, "apply finished");
                    Ok(batch.status)
                })
            }) {
            Ok(worker) => self.worker = Some(worker),
            Err(error) => self.result = Some(Err(error.into())),
        }
    }

    pub fn update(&mut self) -> Option<&str> {
        if !self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            return None;
        }
        let result = self.worker.take().unwrap().join().unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "Apply worker stopped unexpectedly; check the batch before retrying"
            ))
        });
        let changed = matches!(
            result,
            Ok(BatchStatus::Applied | BatchStatus::PartiallyApplied)
        );
        self.result = Some(result);
        changed.then_some(self.library.as_str())
    }

    pub fn status(&self) -> &'static str {
        if self.confirming() {
            "Confirm apply"
        } else if let Some(result) = &self.result {
            match result {
                Ok(BatchStatus::Applied) => "Apply complete",
                Ok(BatchStatus::PartiallyApplied) => "Partially applied",
                Ok(BatchStatus::Failed) => "No operations applied",
                Ok(_) | Err(_) => "Apply stopped",
            }
        } else {
            "Applying"
        }
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.confirming() {
            "y OK  ·  n No"
        } else if self.running() {
            "Applying accepted operations…"
        } else {
            "↑↓ j/k Scroll issues  ·  Home/gg and End/G First/last issue  ·  Enter/Esc Overview  ·  q Quit"
        }
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        let progress = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let found = query.find(self.scroll, progress.issues.len(), |index| {
            query.matches(&[&progress.issues[index]])
        });
        if let Some(index) = found {
            self.scroll = index;
        }
        found.is_some()
    }

    pub fn jump(&mut self, key: crossterm::event::KeyCode) {
        let count = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .issues
            .len();
        if let Some(position) = crate::list::edge(key, count) {
            self.scroll = position;
        }
    }

    pub fn scroll(&mut self, down: bool) {
        let count = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .issues
            .len();
        self.scroll = if down {
            (self.scroll + 1).min(count.saturating_sub(1))
        } else {
            self.scroll.saturating_sub(1)
        };
    }

    pub fn ratio(&self) -> f64 {
        let completed = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .completed();
        completed.min(self.total) as f64 / self.total.max(1) as f64
    }

    pub fn confirmation(&self, theme: &crate::theme::Theme) -> Option<Text<'static>> {
        if self.confirming() {
            return Some(crate::components::confirmation(
                format!("Apply {} accepted operations?", self.total),
                Some(
                    self.summary
                        .as_deref()
                        .unwrap_or("This changes files in the active library."),
                ),
                theme,
            ));
        }
        None
    }

    pub fn view(
        &self,
        scan: Option<&crate::scan::Scan>,
        theme: &crate::theme::Theme,
    ) -> Text<'static> {
        let progress = self
            .progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let completed = progress.completed();
        let mut lines = vec![
            format!("{completed}/{} operations recorded", self.total),
            format!(
                "Applied: {}  ·  Conflicts: {}  ·  Failed: {}",
                progress.applied, progress.conflicts, progress.failed
            ),
        ];
        if progress.uncertain > 0 {
            lines.push(format!(
                "Uncertain: {} · reconciliation required",
                progress.uncertain
            ));
        }
        if let Some(Err(error)) = &self.result {
            lines.push(format!("Error: {}", error.to_string().escape_debug()));
        } else if self.running()
            && let Some(path) = &progress.current
        {
            lines.push(format!("Current: {}", path.escape_debug()));
        }
        let status = match self.status() {
            "Apply complete" => crate::components::Status::Success,
            "Apply stopped" | "No operations applied" => crate::components::Status::Error,
            _ => crate::components::Status::Working,
        };
        let mut text = crate::components::progress(
            format!("{} · Batch {:.8}", self.status(), self.batch_id),
            status,
            lines,
            theme,
        );
        if let Some(scan) = scan {
            text.lines.extend(scan.view(theme).lines);
        }
        text.lines.extend(
            progress
                .issues
                .iter()
                .skip(self.scroll)
                .map(|issue| Line::styled(issue.clone(), theme.text)),
        );
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tagwise_core::{ExpectedFileState, Operation, OperationKind};

    #[test]
    fn progress_counts_only_durably_recorded_outcomes() {
        let mut progress = Progress::default();
        let mut op = Operation {
            id: "op".into(),
            library_id: "music".into(),
            file_id: None,
            target: "track.mp3".into(),
            producer_id: "producer".into(),
            kind: OperationKind::RenameFile {
                destination: "new.mp3".into(),
            },
            expected: ExpectedFileState {
                size: 10,
                modified_unix_nanos: 0,
                content_hash: None,
            },
            review: ReviewStatus::Accepted,
            execution: ExecutionStatus::Pending,
            previous_tags: None,
            backup_reference: None,
            conflict: None,
        };
        progress.record(ApplyEvent::Started(&op));
        assert_eq!(progress.current.as_deref(), Some("track.mp3"));
        assert_eq!(progress.completed(), 0);
        op.execution = ExecutionStatus::Conflict;
        progress.record(ApplyEvent::Recorded {
            operation: &op,
            detail: "destination already exists",
        });
        assert_eq!(progress.completed(), 1);
        assert_eq!(progress.conflicts, 1);
        assert!(progress.current.is_none());
        assert_eq!(progress.issues, ["track.mp3: destination already exists"]);
    }
}
