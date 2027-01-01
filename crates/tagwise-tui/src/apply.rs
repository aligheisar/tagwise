use std::{
    sync::{Arc, Mutex},
    thread::JoinHandle,
};

use anyhow::Result;
use ratatui::text::{Line, Text};
use tagwise_app::domain::{
    BatchStatus, ExecutionStatus, IndexedFile, OperationBatch, ReviewStatus, Tags,
};
use tagwise_app::{App, ApplyEvent, ApplyOutcome, Scan, Version};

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
    reviewed: Option<Version>,
    batch_id: String,
    direct_tag_edit: bool,
    summary: Option<String>,
    total: usize,
    progress: Arc<Mutex<Progress>>,
    worker: Option<JoinHandle<Result<ApplyOutcome>>>,
    result: Option<Result<ApplyOutcome>>,
    scroll: usize,
}

impl Apply {
    pub fn new(batch: OperationBatch, summary: Option<String>, reviewed: Option<Version>) -> Self {
        Self {
            batch_id: batch.id.clone(),
            direct_tag_edit: false,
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

    pub fn tag_edit(app: &App, file: IndexedFile, tags: Tags) -> Self {
        let progress: Arc<Mutex<Progress>> = Arc::default();
        let events = Arc::clone(&progress);
        let result = app.start_tag_edit(file, tags, move |event| {
            events.lock().unwrap().record(event);
        });
        let (worker, result) = match result {
            Ok(worker) => (Some(worker), None),
            Err(error) => {
                crate::notifications::error(format!("Could not save tags: {error}"));
                (None, Some(Err(error.into())))
            }
        };
        Self {
            batch: None,
            reviewed: None,
            batch_id: String::new(),
            direct_tag_edit: true,
            summary: None,
            total: 1,
            progress,
            worker,
            result,
            scroll: 0,
        }
    }

    pub fn finished_tag_edit(&self) -> bool {
        self.direct_tag_edit
            && matches!(&self.result, Some(Ok(result)) if result.status == BatchStatus::Applied)
    }

    pub fn confirming(&self) -> bool {
        self.batch.is_some()
    }
    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn start(&mut self, app: &App) {
        let Some(batch) = self.batch.take() else {
            return;
        };
        let progress = Arc::clone(&self.progress);
        let reviewed = self.reviewed;
        match app.start_apply(batch, reviewed, move |event| {
            progress.lock().unwrap().record(event);
        }) {
            Ok(worker) => self.worker = Some(worker),
            Err(error) => {
                crate::notifications::error(format!("Could not start apply: {error}"));
                self.result = Some(Err(error.into()));
            }
        }
    }

    pub fn update(&mut self, app: &App) -> Option<Scan> {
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
        match &result {
            Ok(outcome) if outcome.status == BatchStatus::PartiallyApplied => {
                crate::notifications::error(
                    "Some operations could not be applied. See the apply results or History for details.",
                );
            }
            Ok(outcome) if outcome.status == BatchStatus::Failed => {
                crate::notifications::error(
                    "No operations applied. See the apply results or History for details.",
                );
            }
            Err(error) => crate::notifications::error(format!("Apply failed: {error:#}")),
            _ => {}
        }
        let scan = result
            .as_ref()
            .ok()
            .and_then(|outcome| app.refresh_after_apply(outcome));
        self.result = Some(result);
        scan
    }

    pub fn status(&self) -> &'static str {
        if self.confirming() {
            "Confirm apply"
        } else if let Some(result) = &self.result {
            match result.as_ref().map(|outcome| &outcome.status) {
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
            "Applying accepted operations…  ·  Esc/b Back"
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
        scan: Option<&tagwise_app::Scan>,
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
        let status = match self.status() {
            "Apply complete" => crate::components::Status::Success,
            "Apply stopped" | "No operations applied" => crate::components::Status::Error,
            _ => crate::components::Status::Working,
        };
        let mut text = crate::components::progress(
            if self.direct_tag_edit {
                format!("Edit tags · {}", self.status())
            } else {
                format!("{} · Batch {:.8}", self.status(), self.batch_id)
            },
            status,
            lines,
            theme,
        );
        if let Some(scan) = scan {
            text.lines.extend(crate::scan::view(scan, theme).lines);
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
                scan_stamp: None,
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
