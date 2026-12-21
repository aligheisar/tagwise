use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    thread::{self, JoinHandle},
};

use anyhow::{Result, anyhow};
use crossterm::event::KeyCode;
use ratatui::text::Text;
use rusqlite::Connection;
use tagwise_core::{
    ExpectedFileState, Operation, OperationBatch, OperationKind, ReviewStatus, Tags,
};
use tagwise_database::{indexed_files, operation_store};
use tagwise_producer_manager::Registry;

pub struct Review {
    library: String,
    generation: Option<JoinHandle<Result<(String, Vec<String>)>>>,
    batches: Vec<String>,
    batch: Option<OperationBatch>,
    tags: HashMap<String, (ExpectedFileState, Tags)>,
    cursor: usize,
    details_scroll: usize,
    input: Option<String>,
    message: Option<String>,
}

impl Review {
    fn new(library: String) -> Self {
        Self {
            library,
            generation: None,
            batches: Vec::new(),
            batch: None,
            tags: HashMap::new(),
            cursor: 0,
            details_scroll: 0,
            input: None,
            message: None,
        }
    }

    pub fn open(conn: &Connection, library: String) -> Self {
        let mut screen = Self::new(library);
        screen.load(conn, None);
        screen
    }

    pub fn generate(
        database: PathBuf,
        library: String,
        registry: Arc<Registry>,
        id: String,
    ) -> Self {
        let mut screen = Self::new(library.clone());
        let spawn = thread::Builder::new()
            .name("tagwise-proposals".into())
            .spawn(move || {
                let mut conn = tagwise_database::open(database)?;
                let (batch_id, timestamp): (String, String) = conn.query_row(
                    "SELECT lower(hex(randomblob(16))), strftime('%Y-%m-%dT%H:%M:%fZ','now')",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let run = registry.run(&mut conn, &id, &library, &batch_id)?;
                operation_store::prepare(&mut conn, &run.batch, &timestamp)?;
                let diagnostics = run
                    .diagnostics
                    .iter()
                    .map(|diagnostic| format!("{diagnostic:?}"))
                    .chain((!run.stderr.is_empty()).then_some(run.stderr))
                    .collect();
                Ok((batch_id, diagnostics))
            });
        match spawn {
            Ok(worker) => screen.generation = Some(worker),
            Err(error) => screen.message = Some(error.to_string()),
        }
        screen
    }

    pub fn running(&self) -> bool {
        self.generation.is_some()
    }
    pub fn editing(&self) -> bool {
        self.input.is_some()
    }

    pub fn update(&mut self, conn: &Connection) {
        if self
            .generation
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            match self.generation.take().unwrap().join() {
                Ok(Ok((id, diagnostics))) => {
                    self.load(conn, Some(&id));
                    if self.message.is_none() && !diagnostics.is_empty() {
                        self.message = Some(diagnostics.join(" · "));
                    }
                }
                Ok(Err(error)) => self.message = Some(error.to_string()),
                Err(_) => self.message = Some("Producer stopped unexpectedly".into()),
            }
        }
    }

    fn load(&mut self, conn: &Connection, id: Option<&str>) {
        let result = (|| -> Result<()> {
            self.batches = operation_store::prepared_batches(conn, &self.library)?;
            if let Some(id) = id.or_else(|| self.batches.first().map(String::as_str)) {
                let batch = operation_store::load(conn, id)?
                    .ok_or_else(|| anyhow!("batch no longer exists"))?;
                if batch.status != tagwise_core::BatchStatus::Prepared
                    || batch.library_id != self.library
                {
                    return Err(anyhow!("batch is no longer available for review"));
                }
                self.batch = Some(batch);
                self.tags = indexed_files(conn, &self.library)?
                    .into_iter()
                    .map(|file| (file.id, (file.state, file.metadata.tags)))
                    .collect();
            }
            Ok(())
        })();
        self.cursor = 0;
        self.details_scroll = 0;
        self.message = result.err().map(|error| error.to_string());
    }

    pub fn batch_to_apply(&mut self) -> Option<OperationBatch> {
        let batch = self.batch.as_ref().filter(|batch| {
            batch
                .operations
                .iter()
                .any(|op| op.review == ReviewStatus::Accepted)
        });
        if batch.is_none() {
            self.message = Some("Accept at least one operation before applying".into());
        }
        batch.cloned()
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.running() {
            "Generating proposals…"
        } else if self.editing() {
            "Enter Save edit  ·  Delete Clear  ·  Esc Cancel edit"
        } else {
            "↑↓ j/k Move  ·  Space Accept/reset  ·  r Reject  ·  e Edit  ·  a Apply  ·  [/] Batch  ·  PgUp/PgDn Details  ·  Esc Back  ·  q Quit"
        }
    }

    pub fn key(&mut self, key: KeyCode, conn: &mut Connection) {
        if let Some(input) = &mut self.input {
            match key {
                KeyCode::Esc => {
                    self.input = None;
                    self.message = None;
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Delete => input.clear(),
                KeyCode::Char(character) => input.push(character),
                KeyCode::Enter => {
                    let result = self
                        .selected()
                        .ok_or_else(|| anyhow!("no operation selected"))
                        .and_then(|op| edited_kind(&op.kind, self.input.as_deref().unwrap()))
                        .and_then(|kind| self.save(conn, kind, ReviewStatus::Pending));
                    match result {
                        Ok(()) => {
                            self.input = None;
                            self.message = None;
                        }
                        Err(error) => self.message = Some(error.to_string()),
                    }
                }
                _ => {}
            }
            return;
        }
        if matches!(key, KeyCode::Char('[' | ']')) {
            if let Some(index) = self
                .batch
                .as_ref()
                .and_then(|batch| self.batches.iter().position(|id| id == &batch.id))
            {
                let next = if key == KeyCode::Char('[') {
                    index.saturating_sub(1)
                } else {
                    (index + 1).min(self.batches.len() - 1)
                };
                let id = self.batches[next].clone();
                self.batch = None;
                self.load(conn, Some(&id));
            }
            return;
        }
        let Some(op) = self.selected() else { return };
        match key {
            KeyCode::Up | KeyCode::Char('k') => {
                self.cursor = self.cursor.saturating_sub(1);
                self.details_scroll = 0;
                self.message = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor =
                    (self.cursor + 1).min(self.batch.as_ref().unwrap().operations.len() - 1);
                self.details_scroll = 0;
                self.message = None;
            }
            KeyCode::PageUp => self.details_scroll = self.details_scroll.saturating_sub(1),
            KeyCode::PageDown => {
                self.details_scroll =
                    (self.details_scroll + 1).min(self.detail_lines().len().saturating_sub(1))
            }
            KeyCode::Char('e') => match edit_value(&op.kind) {
                Some(input) => self.input = Some(input),
                None => self.message = Some("Artwork proposals can be accepted or rejected".into()),
            },
            KeyCode::Char(' ' | 'r') => {
                let status = if key == KeyCode::Char('r') {
                    ReviewStatus::Rejected
                } else if op.review == ReviewStatus::Accepted {
                    ReviewStatus::Pending
                } else {
                    ReviewStatus::Accepted
                };
                self.message = self
                    .save(conn, op.kind.clone(), status)
                    .err()
                    .map(|error| error.to_string());
            }
            _ => {}
        }
    }

    fn save(
        &mut self,
        conn: &mut Connection,
        kind: OperationKind,
        status: ReviewStatus,
    ) -> Result<()> {
        let batch = self
            .batch
            .as_mut()
            .ok_or_else(|| anyhow!("no prepared batch"))?;
        let op = &mut batch.operations[self.cursor];
        if kind != op.kind || status == ReviewStatus::Accepted {
            let mut candidate = op.clone();
            candidate.kind = kind.clone();
            tagwise_operations::validate_review(conn, &candidate).map_err(|error| match error {
                tagwise_operations::ValidationError::Conflict(conflict) => {
                    anyhow!("Conflict: {}", conflict.reason)
                }
                error => anyhow!(error),
            })?;
        }
        *op = operation_store::save_review(conn, &batch.id, op, kind, status)?;
        Ok(())
    }

    fn selected(&self) -> Option<&Operation> {
        self.batch.as_ref()?.operations.get(self.cursor)
    }

    pub fn view(&self, height: u16) -> Text<'static> {
        if self.running() {
            return Text::from("Generating operations…");
        }
        let mut lines = Vec::new();
        if let Some(message) = &self.message {
            lines.push(message.escape_debug().to_string());
        }
        let Some(batch) = &self.batch else {
            lines.push("No prepared batch · generate proposals from Producers".into());
            return Text::from(lines.join("\n"));
        };
        let accepted = batch
            .operations
            .iter()
            .filter(|op| op.review == ReviewStatus::Accepted)
            .count();
        let rejected = batch
            .operations
            .iter()
            .filter(|op| op.review == ReviewStatus::Rejected)
            .count();
        lines.push(format!(
            "Batch {:.8} · {} operations",
            batch.id,
            batch.operations.len()
        ));
        lines.push(format!("{accepted} accepted · {rejected} rejected"));
        if let Some(input) = &self.input {
            lines.push(
                self.selected()
                    .and_then(|op| destination(&op.kind))
                    .map_or("Edit metadata JSON", |_| "Edit relative destination")
                    .into(),
            );
            lines.push(format!("> {}▏", input.escape_debug()));
            return Text::from(lines.join("\n"));
        }
        if batch.operations.is_empty() {
            lines.push("No proposed changes".into());
        }
        let count = usize::from(height).saturating_sub(lines.len());
        let start = (self.cursor + 1).saturating_sub(count);
        for (index, op) in batch.operations.iter().enumerate().skip(start).take(count) {
            let marker = if index == self.cursor { ">" } else { " " };
            let status = match op.review {
                ReviewStatus::Accepted => "Accepted",
                ReviewStatus::Rejected => "Rejected",
                ReviewStatus::Pending => "Pending",
            };
            lines.push(format!(
                "{marker} {status} · {} · {}",
                label(&op.kind),
                op.target.escape_debug()
            ));
        }
        Text::from(lines.join("\n"))
    }

    pub fn inspector(&self) -> Text<'static> {
        Text::from(
            self.detail_lines()
                .into_iter()
                .skip(self.details_scroll)
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    fn detail_lines(&self) -> Vec<String> {
        let Some(op) = self.selected() else {
            return Vec::new();
        };
        let mut lines = vec![
            op.target.escape_debug().to_string(),
            format!("Producer: {}", op.producer_id.escape_debug()),
        ];
        let before = op
            .file_id
            .as_ref()
            .and_then(|id| self.tags.get(id))
            .filter(|(state, _)| state == &op.expected)
            .map(|(_, tags)| tags);
        if let Some(path) = destination(&op.kind) {
            lines.push(format!("To: {}", path.escape_debug()));
        }
        match &op.kind {
            OperationKind::UpdateTags { tags } => lines.extend(
                tags.iter()
                    .map(|(field, values)| tag_diff(before, field, values)),
            ),
            OperationKind::RemoveTags { fields } => {
                lines.extend(fields.iter().map(|field| tag_diff(before, field, &[])))
            }
            OperationKind::UpdateArtwork { artwork } => lines.push(format!(
                "New artwork: {} ({} bytes)",
                artwork.mime_type.escape_debug(),
                artwork.data.len()
            )),
            OperationKind::RemoveArtwork {} => lines.push("Remove existing artwork".into()),
            _ => {}
        }
        lines
    }
}

fn tag_diff(before: Option<&Tags>, field: &str, values: &[String]) -> String {
    let old = match before {
        Some(tags) => tags
            .get(field)
            .map_or_else(|| "(unset)".into(), |values| values.join(", ")),
        None => "(unavailable)".into(),
    };
    let after = if values.is_empty() {
        "(remove)".into()
    } else {
        values.join(", ")
    };
    format!(
        "{}: {} → {}",
        field.escape_debug(),
        old.escape_debug(),
        after.escape_debug()
    )
}

fn label(kind: &OperationKind) -> &'static str {
    match kind {
        OperationKind::UpdateTags { .. } | OperationKind::RemoveTags { .. } => "Tags",
        OperationKind::RenameFile { .. } | OperationKind::RenameDirectory { .. } => "Rename",
        OperationKind::MoveFile { .. } | OperationKind::MoveDirectory { .. } => "Move",
        OperationKind::UpdateArtwork { .. } | OperationKind::RemoveArtwork { .. } => "Artwork",
    }
}

fn destination(kind: &OperationKind) -> Option<&str> {
    match kind {
        OperationKind::RenameFile { destination }
        | OperationKind::MoveFile { destination }
        | OperationKind::RenameDirectory { destination }
        | OperationKind::MoveDirectory { destination } => Some(destination),
        _ => None,
    }
}

fn edit_value(kind: &OperationKind) -> Option<String> {
    match kind {
        OperationKind::UpdateTags { tags } => serde_json::to_string(tags).ok(),
        OperationKind::RemoveTags { fields } => serde_json::to_string(fields).ok(),
        _ => destination(kind).map(str::to_owned),
    }
}

fn edited_kind(kind: &OperationKind, value: &str) -> Result<OperationKind> {
    let mut edited = kind.clone();
    match &mut edited {
        OperationKind::UpdateTags { tags } => *tags = serde_json::from_str(value)?,
        OperationKind::RemoveTags { fields } => *fields = serde_json::from_str(value)?,
        OperationKind::RenameFile { destination }
        | OperationKind::MoveFile { destination }
        | OperationKind::RenameDirectory { destination }
        | OperationKind::MoveDirectory { destination } => *destination = value.to_owned(),
        _ => return Err(anyhow!("artwork cannot be edited here")),
    }
    Ok(edited)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_preserves_operation_kind_and_rejects_malformed_tag_input() {
        let rename = OperationKind::RenameFile {
            destination: "old.mp3".into(),
        };
        assert_eq!(
            edited_kind(&rename, "new.mp3").unwrap(),
            OperationKind::RenameFile {
                destination: "new.mp3".into()
            }
        );
        let tags = OperationKind::UpdateTags { tags: Tags::new() };
        assert!(edited_kind(&tags, r#"{"title":"not a list"}"#).is_err());
        assert_eq!(
            edited_kind(&tags, r#"{"title":["New"]}"#).unwrap(),
            OperationKind::UpdateTags {
                tags: Tags::from([("title".into(), vec!["New".into()])])
            }
        );
    }
}
