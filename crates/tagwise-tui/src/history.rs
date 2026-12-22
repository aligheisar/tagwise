use std::{
    path::PathBuf,
    thread::{self, JoinHandle},
};

use anyhow::{Result, anyhow};
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use rusqlite::Connection;
use tagwise_core::{BatchStatus, ExecutionStatus, OperationBatch, OperationKind};
use tagwise_database::operation_store::{self, HistoryEvent};

pub struct History {
    library: String,
    batches: Vec<(String, String, String)>,
    batch_cursor: usize,
    detail: Option<(OperationBatch, Vec<HistoryEvent>)>,
    cursor: usize,
    scroll: usize,
    confirmation: Option<bool>,
    worker: Option<JoinHandle<Result<OperationBatch>>>,
    message: Option<String>,
}

impl History {
    pub fn open(conn: &Connection, library: String) -> Self {
        let (batches, message) = match operation_store::recorded_batches(conn, &library) {
            Ok(batches) => (batches, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        Self {
            library,
            batches,
            batch_cursor: 0,
            detail: None,
            cursor: 0,
            scroll: 0,
            confirmation: None,
            worker: None,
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
            Ok((batch, operation_store::history(conn, id)?))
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

    pub fn shortcuts(&self) -> &'static str {
        if self.running() {
            "Rolling back…"
        } else if self.confirmation.is_some() {
            "Enter Confirm rollback  ·  Esc Cancel"
        } else if self.detail.is_some() {
            "↑↓ j/k Move  ·  u Undo operation  ·  U Undo batch  ·  PgUp/PgDn Details  ·  Esc Back"
        } else {
            "↑↓ j/k Move  ·  Enter Open batch  ·  Esc Overview  ·  q Quit"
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
        let (cursor, count) = if let Some((batch, _)) = &self.detail {
            (&mut self.cursor, batch.operations.len())
        } else {
            (&mut self.batch_cursor, self.batches.len())
        };
        if let Some(position) = crate::list::edge(key, count) {
            *cursor = position;
            self.scroll = 0;
            return false;
        }
        match key {
            KeyCode::Up | KeyCode::Char('k') => {
                *cursor = cursor.saturating_sub(1);
                self.scroll = 0;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *cursor = (*cursor + 1).min(count.saturating_sub(1));
                self.scroll = 0;
            }
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => {
                self.scroll = (self.scroll + 1).min(self.details().len().saturating_sub(1))
            }
            KeyCode::Enter if self.detail.is_none() => {
                self.message = None;
                self.open_batch(conn);
            }
            KeyCode::Esc | KeyCode::Char('b') => {
                if self.detail.take().is_none() {
                    return true;
                }
                self.message = None;
                self.scroll = 0;
            }
            KeyCode::Char('u' | 'U') => {
                if let Some((batch, _)) = &self.detail {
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
        let (batch, _) = self.detail.as_ref().expect("confirmation requires a batch");
        let id = batch.id.clone();
        let operation = single.then(|| batch.operations[self.cursor].id.clone());
        let spawn = thread::Builder::new()
            .name("tagwise-rollback".into())
            .spawn(move || {
                let mut conn = tagwise_database::open(database)?;
                let (undo, timestamp): (String, String) = conn.query_row(
                    "SELECT lower(hex(randomblob(16))), strftime('%Y-%m-%dT%H:%M:%fZ','now')",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                Ok(tagwise_operations::rollback_batch(
                    &mut conn,
                    &id,
                    operation.as_deref(),
                    &undo,
                    &timestamp,
                )?)
            });
        match spawn {
            Ok(worker) => self.worker = Some(worker),
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    pub fn view(&self, height: u16, theme: &crate::theme::Theme) -> Text<'static> {
        if self.running() {
            return Text::from("Rolling back recorded changes…");
        }
        if let Some(single) = self.confirmation {
            return Text::from(if single {
                "Undo the selected operation?"
            } else {
                "Undo applied operations in this batch?"
            });
        }
        let mut lines = self
            .message
            .iter()
            .map(|message| Line::styled(message.escape_debug().to_string(), theme.warning))
            .collect::<Vec<_>>();
        let count = usize::from(height).saturating_sub(lines.len() + 1);
        if let Some((batch, _)) = &self.detail {
            lines.push(Line::styled(
                format!(
                    "Batch {:.8} · {:?}",
                    batch.id.escape_debug().to_string(),
                    batch.status
                ),
                theme.heading,
            ));
            let start = (self.cursor + 1).saturating_sub(count);
            for (index, op) in batch.operations.iter().enumerate().skip(start).take(count) {
                lines.push(theme.list_row(
                    0,
                    index == self.cursor,
                    [Span::raw(format!(
                        "{:?} · {}",
                        op.execution,
                        op.target.escape_debug()
                    ))],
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
            let start = (self.batch_cursor + 1).saturating_sub(count);
            for (index, (id, state, created)) in
                self.batches.iter().enumerate().skip(start).take(count)
            {
                lines.push(theme.list_row(
                    0,
                    index == self.batch_cursor,
                    [Span::raw(format!(
                        "{:.8} · {} · {}",
                        id.escape_debug().to_string(),
                        state.replace('_', " "),
                        created.escape_debug()
                    ))],
                ));
            }
        }
        Text::from(lines)
    }

    fn details(&self) -> Vec<String> {
        if let Some((batch, events)) = &self.detail {
            let Some(op) = batch.operations.get(self.cursor) else {
                return Vec::new();
            };
            let mut lines = vec![
                op.target.escape_debug().to_string(),
                format!("{:?} · {:?}", op.review, op.execution),
                format!("Producer: {}", op.producer_id.escape_debug()),
            ];
            let change = match &op.kind {
                OperationKind::RenameFile { destination }
                | OperationKind::RenameDirectory { destination } => {
                    format!("Rename to {}", destination.escape_debug())
                }
                OperationKind::MoveFile { destination }
                | OperationKind::MoveDirectory { destination } => {
                    format!("Move to {}", destination.escape_debug())
                }
                OperationKind::UpdateTags { tags } => format!("Update {} tags", tags.len()),
                OperationKind::RemoveTags { fields } => format!("Remove {} tags", fields.len()),
                OperationKind::UpdateArtwork { .. } => "Update artwork".into(),
                OperationKind::RemoveArtwork {} => "Remove artwork".into(),
            };
            lines.push(change);
            if let Some(conflict) = &op.conflict {
                lines.push(conflict.reason.escape_debug().to_string());
            }
            for event in events.iter().filter(|event| event.operation_id == op.id) {
                lines.push(format!(
                    "{} · {}",
                    event.created_at.escape_debug(),
                    event.event.escape_debug()
                ));
                if let Some(detail) = event
                    .details
                    .get("message")
                    .and_then(|value| value.as_str())
                    .filter(|value| !value.is_empty())
                {
                    lines.push(detail.escape_debug().to_string());
                }
            }
            lines
        } else if let Some((id, state, _)) = self.batches.get(self.batch_cursor) {
            vec![
                id.escape_debug().to_string(),
                if state == "applying" {
                    "Interrupted or in progress".into()
                } else {
                    state.replace('_', " ")
                },
            ]
        } else {
            Vec::new()
        }
    }

    pub fn inspector(&self) -> Text<'static> {
        Text::from(
            self.details()
                .into_iter()
                .skip(self.scroll)
                .collect::<Vec<_>>()
                .join("\n"),
        )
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
        assert_eq!(history.detail.unwrap().0.id, "older");
    }
}
