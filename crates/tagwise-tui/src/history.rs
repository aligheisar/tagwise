use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};

use anyhow::{Result, anyhow};
use crossterm::event::KeyCode;
use ratatui::{
    style::Style,
    text::{Line, Span, Text},
};

use crate::theme::Theme;
use rusqlite::Connection;
use tagwise_core::{BatchStatus, ExecutionStatus, Operation, OperationBatch, OperationKind};
use tagwise_database::operation_store::{self, HistoryEvent};

struct BatchDetail {
    batch: OperationBatch,
    events: Vec<HistoryEvent>,
    originals: BTreeMap<String, Operation>,
}

#[derive(Default)]
struct RollbackProgress {
    completed: usize,
    total: usize,
}

pub struct History {
    library: String,
    batches: Vec<(String, String, String)>,
    outcomes: BTreeMap<String, Vec<(String, usize)>>,
    batch_cursor: usize,
    detail: Option<BatchDetail>,
    rollback_sources: BTreeMap<String, String>,
    cursor: usize,
    scroll: usize,
    confirmation: Option<bool>,
    worker: Option<JoinHandle<Result<OperationBatch>>>,
    progress: Option<Arc<Mutex<RollbackProgress>>>,
    message: Option<String>,
}

impl History {
    pub fn open(conn: &Connection, library: String) -> Self {
        let (batches, mut message) = match operation_store::recorded_batches(conn, &library) {
            Ok(batches) => (batches, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let rollback_sources = match operation_store::rollback_sources(conn, &library) {
            Ok(sources) => sources,
            Err(error) => {
                message = Some(error.to_string());
                BTreeMap::new()
            }
        };
        let outcomes = match operation_store::batch_outcomes(conn, &library) {
            Ok(outcomes) => outcomes,
            Err(error) => {
                message = Some(error.to_string());
                BTreeMap::new()
            }
        };
        Self {
            library,
            batches,
            outcomes,
            rollback_sources,
            batch_cursor: 0,
            detail: None,
            cursor: 0,
            scroll: 0,
            confirmation: None,
            worker: None,
            progress: None,
            message,
        }
    }

    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn update(&mut self, conn: &Connection) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            let result = self.worker.take().unwrap().join();
            *self = Self::open(conn, self.library.clone());
            match result {
                Ok(Ok(batch)) => {
                    let status = format!("Rollback: {:?}", batch.status);
                    if let Some(index) = self.batches.iter().position(|(id, _, _)| id == &batch.id)
                    {
                        self.batch_cursor = index;
                        self.open_batch(conn);
                    }
                    if self.message.is_none() {
                        self.message = Some(status);
                    }
                }
                Ok(Err(error)) => self.message = Some(error.to_string()),
                Err(_) => {
                    self.message =
                        Some("Rollback stopped unexpectedly; check recorded history".into())
                }
            }
        }
    }

    fn open_batch(&mut self, conn: &Connection) {
        let Some((id, _, _)) = self.batches.get(self.batch_cursor) else {
            return;
        };
        let result = (|| -> Result<_> {
            let batch = operation_store::load(conn, id)?
                .ok_or_else(|| anyhow!("batch no longer exists"))?;
            Ok(BatchDetail {
                batch,
                events: operation_store::history(conn, id)?,
                originals: operation_store::rollback_originals(conn, id)?,
            })
        })();
        match result {
            Ok(detail) => {
                self.detail = Some(detail);
                self.cursor = 0;
                self.scroll = 0;
            }
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    pub fn confirming(&self) -> bool {
        self.confirmation.is_some()
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        let found = if let Some(detail) = &self.detail {
            query
                .find(self.cursor, detail.batch.operations.len(), |index| {
                    let op = &detail.batch.operations[index];
                    let destination = match &op.kind {
                        OperationKind::MoveFile { destination, .. } => destination.as_str(),
                        _ => "",
                    };
                    query.matches(&[
                        &op.target,
                        destination,
                        &op.producer_id,
                        &format!("{:?}", op.execution),
                    ])
                })
                .map(|index| (&mut self.cursor, index))
        } else {
            query
                .find(self.batch_cursor, self.batches.len(), |index| {
                    let (id, status, created) = &self.batches[index];
                    query.matches(&[id, &status.replace('_', " "), created])
                })
                .map(|index| (&mut self.batch_cursor, index))
        };
        if let Some((cursor, index)) = found {
            *cursor = index;
            self.scroll = 0;
            return true;
        }
        false
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.running() {
            "Rolling back…"
        } else if self.confirming() {
            "Enter Confirm rollback  ·  Esc Cancel"
        } else if self.detail.is_some() {
            "↑↓ j/k Move  ·  u Undo operation  ·  U Undo batch  ·  PgUp/PgDn Details  ·  r Select source  ·  , Settings  ·  Esc Back"
        } else {
            "↑↓ j/k Move  ·  Enter Open batch  ·  r Select source  ·  PgUp/PgDn Details  ·  , Settings  ·  Esc Overview  ·  q Quit"
        }
    }

    /// Return true when the user leaves history for the overview.
    pub fn key(&mut self, key: KeyCode, conn: &Connection, database: &std::path::Path) -> bool {
        if self.running() {
            return false;
        }
        if let Some(single) = self.confirmation {
            match key {
                KeyCode::Esc => self.confirmation = None,
                KeyCode::Enter => {
                    self.confirmation = None;
                    self.start_rollback(database.to_owned(), single);
                }
                _ => {}
            }
            return false;
        }
        let (cursor, count) = if let Some(BatchDetail { batch, .. }) = &self.detail {
            (&mut self.cursor, batch.operations.len())
        } else {
            (&mut self.batch_cursor, self.batches.len())
        };
        if let Some(position) = crate::list::navigate(*cursor, key, count) {
            *cursor = position;
            self.scroll = 0;
            return false;
        }
        match key {
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => {
                self.scroll = (self.scroll + 1).min(self.details().len().saturating_sub(1))
            }
            KeyCode::Enter if self.detail.is_none() => {
                self.message = None;
                self.open_batch(conn);
            }
            KeyCode::Char('r') => {
                if let Some((id, _, _)) = self.batches.get(self.batch_cursor)
                    && let Some(source) = self.rollback_sources.get(id)
                    && let Some(index) = self.batches.iter().position(|(id, _, _)| id == source)
                {
                    self.batch_cursor = index;
                    self.message = None;
                    self.detail = None;
                    self.scroll = 0;
                }
            }
            KeyCode::Esc | KeyCode::Char('b') => {
                if self.detail.take().is_none() {
                    return true;
                }
                self.message = None;
                self.scroll = 0;
            }
            KeyCode::Char('u' | 'U') => {
                if let Some(BatchDetail { batch, .. }) = &self.detail {
                    let single = key == KeyCode::Char('u');
                    let eligible = batch.status != BatchStatus::Applying
                        && batch.operations.iter().enumerate().any(|(index, op)| {
                            op.execution == ExecutionStatus::Applied
                                && (!single || index == self.cursor)
                        });
                    if eligible {
                        self.confirmation = Some(single);
                        self.message = None;
                    } else {
                        self.message = Some("No eligible applied operations to undo".into());
                    }
                }
            }
            _ => {}
        }
        false
    }

    fn start_rollback(&mut self, database: PathBuf, single: bool) {
        let BatchDetail { batch, .. } =
            self.detail.as_ref().expect("confirmation requires a batch");
        let id = batch.id.clone();
        let operation = single.then(|| batch.operations[self.cursor].id.clone());
        let progress = Arc::new(Mutex::new(RollbackProgress::default()));
        let worker_progress = Arc::clone(&progress);
        let spawn = thread::Builder::new()
            .name("tagwise-rollback".into())
            .spawn(move || {
                let mut conn = tagwise_database::open(database)?;
                let (undo, timestamp): (String, String) = conn.query_row(
                    "SELECT lower(hex(randomblob(16))), strftime('%Y-%m-%dT%H:%M:%fZ','now')",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                Ok(tagwise_operations::rollback_batch_with_progress(
                    &mut conn,
                    &id,
                    operation.as_deref(),
                    &undo,
                    &timestamp,
                    |completed, total| {
                        *worker_progress.lock().unwrap() = RollbackProgress { completed, total };
                    },
                )?)
            });
        match spawn {
            Ok(worker) => {
                self.worker = Some(worker);
                self.progress = (!single).then_some(progress);
            }
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    pub fn progress_ratio(&self) -> Option<f64> {
        let progress = self
            .progress
            .as_ref()?
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        Some(progress.completed as f64 / progress.total.max(1) as f64)
    }

    pub fn view(&self, height: u16, theme: &crate::theme::Theme) -> Text<'static> {
        if let Some(progress) = &self.progress {
            let progress = progress.lock().unwrap_or_else(|error| error.into_inner());
            let line = if progress.total == 0 {
                "Preparing rollback…".into()
            } else {
                format!(
                    "{}/{} operations recorded",
                    progress.completed, progress.total
                )
            };
            return crate::components::progress(
                "Rolling back batch",
                crate::components::Status::Working,
                vec![line],
                theme,
            );
        }
        if self.running() {
            return Text::from("Rolling back recorded changes…");
        }
        if let Some(single) = self.confirmation {
            return crate::components::confirmation(
                if single {
                    "Undo the selected operation?"
                } else {
                    "Undo applied operations in this batch?"
                }
                .into(),
                None,
                theme,
            );
        }
        let mut lines = self
            .message
            .iter()
            .map(|message| Line::styled(message.escape_debug().to_string(), theme.warning))
            .collect::<Vec<_>>();
        let count = usize::from(height).saturating_sub(lines.len() + 1);
        if let Some(BatchDetail { batch, .. }) = &self.detail {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("Batch {:.8}", batch.id.escape_debug().to_string()),
                    theme.heading,
                ),
                self.rollback_label(&batch.id, theme),
                Span::styled(format!(" · {:?}", batch.status), theme.heading),
            ]));
            for (index, op) in crate::list::visible(&batch.operations, self.cursor, count) {
                lines.push(theme.list_row(
                    0,
                    index == self.cursor,
                    [
                        Span::styled(
                            format!("{:?}", op.execution),
                            execution_style(&op.execution, theme),
                        ),
                        Span::raw(format!(" · {}", op.target.escape_debug())),
                    ],
                ));
            }
        } else {
            lines.push(
                if self.batches.is_empty() {
                    "No recorded batches"
                } else {
                    "Batch / Status / Created"
                }
                .into(),
            );
            for (index, (id, state, created)) in
                crate::list::visible(&self.batches, self.batch_cursor, count)
            {
                lines.push(theme.list_row(
                    0,
                    index == self.batch_cursor,
                    [
                        Span::raw(format!("{:.8}", id.escape_debug().to_string())),
                        self.rollback_label(id, theme),
                        Span::raw(" · "),
                        Span::styled(state.replace('_', " "), batch_style(state, theme)),
                        Span::raw(format!(" · {}", created.escape_debug())),
                    ],
                ));
            }
        }
        Text::from(lines)
    }

    fn rollback_label(&self, id: &str, theme: &Theme) -> Span<'static> {
        self.rollback_sources.get(id).map_or_else(
            || Span::raw(""),
            |source| {
                Span::styled(
                    format!("  ↶ Rollback of {:.8}", source.escape_debug().to_string()),
                    theme.rollback,
                )
            },
        )
    }

    fn rollback_references(&self, id: &str) -> impl Iterator<Item = String> + '_ {
        let id = id.to_owned();
        self.batches
            .iter()
            .filter(move |(rollback, _, _)| self.rollback_sources.get(rollback) == Some(&id))
            .map(|(rollback, state, _)| {
                format!(
                    "↶ Rollback · {} · {}",
                    state.replace('_', " "),
                    rollback.escape_debug()
                )
            })
    }

    fn details(&self) -> Vec<String> {
        if let Some(BatchDetail {
            batch,
            events,
            originals,
        }) = &self.detail
        {
            let Some(op) = batch.operations.get(self.cursor) else {
                return Vec::new();
            };
            let mut lines = vec![op.target.escape_debug().to_string()];
            lines.extend(operation_diff(op, originals.get(&op.id)));
            let reason = op
                .conflict
                .as_ref()
                .map(|conflict| conflict.reason.as_str());
            if let Some(reason) = reason {
                lines.push(format!("Conflict: {}", reason.escape_debug()));
            }
            for event in events.iter().filter(|event| event.operation_id == op.id) {
                if let Some(message) = event
                    .details
                    .get("message")
                    .and_then(|value| value.as_str())
                    .filter(|message| !message.is_empty() && Some(*message) != reason)
                {
                    lines.push(message.escape_debug().to_string());
                }
            }
            if let Some(source) = self.rollback_sources.get(&batch.id) {
                lines.push(format!("↶ Source batch {}", source.escape_debug()));
            }
            lines.extend(self.rollback_references(&batch.id));
            lines
        } else if let Some((id, state, created)) = self.batches.get(self.batch_cursor) {
            let mut lines = vec![
                format!("Created {}", created.escape_debug()),
                if state == "applying" {
                    "Interrupted or in progress".into()
                } else {
                    state.replace('_', " ")
                },
            ];
            if let Some(source) = self.rollback_sources.get(id) {
                lines.push(format!("↶ Source batch · {}", source.escape_debug()));
            }
            if let Some(outcomes) = self.outcomes.get(id) {
                let total: usize = outcomes.iter().map(|(_, count)| count).sum();
                lines.push(format!("Operations · {total}"));
                lines.extend(
                    outcomes
                        .iter()
                        .map(|(state, count)| format!("  {count} {}", state.replace('_', " "))),
                );
            }
            lines.extend(self.rollback_references(id));
            lines
        } else {
            Vec::new()
        }
    }

    pub fn inspector(&self, theme: &Theme) -> Text<'static> {
        Text::from(
            self.details()
                .into_iter()
                .skip(self.scroll)
                .map(|line| {
                    let style = if line.starts_with("- ") {
                        theme.danger
                    } else if line.starts_with("+ ") {
                        theme.folder
                    } else if line.starts_with("↶ ") {
                        theme.rollback
                    } else {
                        theme.text
                    };
                    Line::styled(line, style)
                })
                .collect::<Vec<_>>(),
        )
    }
}

fn execution_style(status: &ExecutionStatus, theme: &Theme) -> Style {
    match status {
        ExecutionStatus::Applied => theme.success,
        ExecutionStatus::Failed | ExecutionStatus::Conflict => theme.danger,
        ExecutionStatus::Applying | ExecutionStatus::Uncertain => theme.warning,
        ExecutionStatus::Reverted => theme.rollback,
        ExecutionStatus::Pending => theme.muted,
    }
}

fn batch_style(status: &str, theme: &Theme) -> Style {
    match status {
        "applied" => theme.success,
        "failed" => theme.danger,
        "applying" | "partially_applied" | "partially_reverted" => theme.warning,
        "reverted" => theme.rollback,
        _ => theme.muted,
    }
}

fn operation_diff(op: &Operation, original: Option<&Operation>) -> Vec<String> {
    let (label, destination) = match &op.kind {
        OperationKind::RenameFile { destination } => ("Rename file", Some(destination)),
        OperationKind::MoveFile { destination, .. } => ("Move file", Some(destination)),
        OperationKind::RenameDirectory { destination } => ("Rename directory", Some(destination)),
        OperationKind::MoveDirectory { destination } => ("Move directory", Some(destination)),
        OperationKind::UpdateTags { .. } => ("Update tags", None),
        OperationKind::RemoveTags { .. } => ("Remove tags", None),
        OperationKind::UpdateArtwork { .. } => ("Update artwork", None),
        OperationKind::RemoveArtwork {} => ("Remove artwork", None),
    };
    let mut lines = vec![if original.is_some() {
        format!("↶ Undo {}", label.to_lowercase())
    } else {
        label.into()
    }];
    if !matches!(
        op.execution,
        ExecutionStatus::Applied | ExecutionStatus::Reverted
    ) {
        lines.push("Planned change".into());
    }
    if let Some(destination) = destination {
        lines.push(format!("- {}", op.target.escape_debug()));
        lines.push(format!("+ {}", destination.escape_debug()));
        return lines;
    }

    let fields = match &op.kind {
        OperationKind::UpdateTags { tags } => tags
            .iter()
            .map(|(field, values)| (field, values.as_slice()))
            .collect(),
        OperationKind::RemoveTags { fields } => fields
            .iter()
            .map(|field| (field, &[][..]))
            .collect::<Vec<_>>(),
        _ => {
            lines.push("- Artwork details unavailable in recorded history".into());
            lines.push(match (&op.kind, original) {
                (_, Some(_)) => "+ Restore artwork from the original file backup".into(),
                (OperationKind::UpdateArtwork { artwork }, None) => format!(
                    "+ {} · {} bytes · description {:?}",
                    artwork.mime_type.escape_debug(),
                    artwork.data.len(),
                    artwork.description
                ),
                _ => "+ (no artwork)".into(),
            });
            return lines;
        }
    };
    for (field, proposed) in fields {
        let name = tagwise_metadata::canonical_field(field).unwrap_or(field);
        let before = op.previous_tags.as_ref();
        let after = match original {
            Some(original) => tag_values(original.previous_tags.as_ref(), name),
            None => format_tag_values(proposed),
        };
        lines.push(format!("  {}", name.escape_debug()));
        lines.push(format!("- {}", tag_values(before, name)));
        lines.push(format!("+ {after}"));
    }
    lines
}

fn tag_values(tags: Option<&tagwise_core::Tags>, field: &str) -> String {
    tags.map_or_else(
        || "(unavailable)".into(),
        |tags| format_tag_values(tags.get(field).map(Vec::as_slice).unwrap_or_default()),
    )
}

fn format_tag_values(values: &[String]) -> String {
    match values {
        [] => "(absent)".into(),
        [value] => format!("{value:?}"),
        _ => format!("{values:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_only_lists_recorded_batches_for_the_active_library() {
        let conn = tagwise_database::open_in_memory().unwrap();
        conn.execute_batch(
            "INSERT INTO libraries(id,name,root_path,created_at) VALUES
                ('music','Music','/music','now'), ('other','Other','/other','now');
             INSERT INTO operation_batches(id,library_id,state,created_at) VALUES
                ('older','music','applied','now'), ('pending','music','prepared','now'),
                ('elsewhere','other','applied','now'), ('newer','music','failed','now');",
        )
        .unwrap();
        let mut history = History::open(&conn, "music".into());
        assert_eq!(
            history
                .batches
                .iter()
                .map(|(id, _, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["newer", "older"]
        );
        history.key(KeyCode::Down, &conn, std::path::Path::new(""));
        history.key(KeyCode::Enter, &conn, std::path::Path::new(""));
        assert_eq!(history.detail.unwrap().batch.id, "older");
    }
}
