use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
};

use anyhow::{Result, anyhow};
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use rusqlite::Connection;
use tagwise_core::{
    ExpectedFileState, Operation, OperationBatch, OperationKind, ReviewStatus, Tags,
};
use tagwise_database::{indexed_files_for_tags, operation_store};
use tagwise_producer_manager::Registry;

use crate::{
    theme::Theme,
    tree::{self, Entry, Tree},
};

#[derive(PartialEq, Eq)]
enum Row {
    Folder(String),
    File(String),
    Operation(usize),
}

type GeneratedBatch = (String, Vec<String>);

pub struct Review {
    library: String,
    generation: Option<JoinHandle<Result<GeneratedBatch>>>,
    batches: Vec<String>,
    batch: Option<OperationBatch>,
    tags: HashMap<String, (ExpectedFileState, Tags)>,
    rows: Vec<(usize, Row)>,
    collapsed_folders: HashSet<String>,
    collapsed_files: HashSet<String>,
    cursor: usize,
    details_scroll: usize,
    input: Option<crate::components::TextInput>,
    metadata_editor: Option<crate::metadata_editor::MetadataEditor>,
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
            rows: Vec::new(),
            collapsed_folders: HashSet::new(),
            collapsed_files: HashSet::new(),
            cursor: 0,
            details_scroll: 0,
            input: None,
            metadata_editor: None,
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
        ids: Vec<String>,
    ) -> Self {
        let mut screen = Self::new(library.clone());
        let spawn = thread::Builder::new()
            .name("tagwise-proposals".into())
            .spawn(move || {
                crate::logging::timed("generate operations", || {
                    let mut conn = tagwise_database::open(database)?;
                    let (batch_id, timestamp): (String, String) = conn.query_row(
                        "SELECT lower(hex(randomblob(16))), strftime('%Y-%m-%dT%H:%M:%fZ','now')",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                    let run =
                        crate::logging::timed("run producers and preflight proposals", || {
                            registry.run_for_review(&mut conn, &ids, &library, &batch_id)
                        })?;
                    crate::logging::timed("save operation batch", || {
                        operation_store::prepare(&mut conn, &run.batch, &timestamp)
                    })?;
                    let diagnostics = run
                        .diagnostics
                        .iter()
                        .map(|diagnostic| format!("{diagnostic:?}"))
                        .chain((!run.stderr.is_empty()).then_some(run.stderr))
                        .collect();
                    Ok((batch_id, diagnostics))
                })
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
        self.input.is_some() || self.metadata_editor.is_some()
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
        let result = crate::logging::timed("load review batch", || -> Result<()> {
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
                self.tags = indexed_files_for_tags(conn, &self.library)?
                    .into_iter()
                    .map(|file| (file.id, (file.state, file.metadata.tags)))
                    .collect();
            }
            Ok(())
        });
        self.rebuild_rows();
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
        } else if let Some(editor) = &self.metadata_editor {
            editor.shortcuts()
        } else if self.editing() {
            "Enter Save edit  ·  Delete Clear  ·  Esc Cancel edit"
        } else {
            "j/k Move  ·  h/l Collapse/expand  ·  Space Accept/reset  ·  a/r Accept/reject  ·  A/R Accept/reject all  ·  e Edit  ·  p Apply  ·  [/] Switch batch  ·  PgUp/PgDn Details  ·  Esc Back"
        }
    }

    pub fn key(&mut self, key: KeyCode, conn: &mut Connection) {
        if let Some(editor) = &mut self.metadata_editor {
            if key == KeyCode::Esc && !editor.typing() {
                self.metadata_editor = None;
                self.message = None;
                return;
            }
            match editor.key(key).and_then(|kind| {
                kind.map(|kind| self.save(conn, kind, ReviewStatus::Pending))
                    .transpose()
            }) {
                Ok(Some(())) => {
                    self.metadata_editor = None;
                    self.message = None;
                }
                Ok(None) => self.message = None,
                Err(error) => self.message = Some(error.to_string()),
            }
            return;
        }
        if let Some(input) = &mut self.input {
            match input.key(key) {
                crate::components::Edit::Cancel => {
                    self.input = None;
                    self.message = None;
                }
                crate::components::Edit::Confirm(text) => {
                    let text = text.to_owned();
                    let result = self
                        .selected()
                        .ok_or_else(|| anyhow!("no operation selected"))
                        .and_then(|op| edited_kind(&op.kind, &text))
                        .and_then(|kind| self.save(conn, kind, ReviewStatus::Pending));
                    match result {
                        Ok(()) => {
                            self.input = None;
                            self.message = None;
                        }
                        Err(error) => self.message = Some(error.to_string()),
                    }
                }
                crate::components::Edit::Pending => {}
            }
            return;
        }
        let key = tree::navigation_key(key);
        if let Some(position) = crate::list::edge(key, self.rows.len()) {
            self.cursor = position;
            self.details_scroll = 0;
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
                self.collapsed_folders.clear();
                self.collapsed_files.clear();
                self.load(conn, Some(&id));
            }
            return;
        }
        match key {
            KeyCode::Left | KeyCode::Right | KeyCode::Enter => self.tree_key(key),
            KeyCode::Up | KeyCode::Char('k') => {
                self.cursor = self.cursor.saturating_sub(1);
                self.details_scroll = 0;
                self.message = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(self.rows.len().saturating_sub(1));
                self.details_scroll = 0;
                self.message = None;
            }
            KeyCode::PageUp => self.details_scroll = self.details_scroll.saturating_sub(1),
            KeyCode::PageDown => {
                self.details_scroll =
                    (self.details_scroll + 1).min(self.detail_lines().len().saturating_sub(1))
            }
            KeyCode::Char('e') => {
                if let Some(op) = self.selected() {
                    if let Some(editor) = crate::metadata_editor::MetadataEditor::new(&op.kind) {
                        self.metadata_editor = Some(editor);
                        self.message = None;
                        return;
                    }
                    match destination(&op.kind).map(str::to_owned) {
                        Some(input) => {
                            self.input = Some(crate::components::TextInput::new(
                                input,
                                crate::components::InputKind::Text,
                            ))
                        }
                        None => {
                            self.message =
                                Some("Artwork proposals can be accepted or rejected".into())
                        }
                    }
                }
            }
            KeyCode::Char(' ' | 'a' | 'r' | 'A' | 'R') => {
                let indices = self.scope(matches!(key, KeyCode::Char('A' | 'R')));
                let Some(batch) = &self.batch else { return };
                let status = match key {
                    KeyCode::Char('r' | 'R') => ReviewStatus::Rejected,
                    KeyCode::Char(' ')
                        if indices.iter().all(|index| {
                            batch.operations[*index].review == ReviewStatus::Accepted
                        }) =>
                    {
                        ReviewStatus::Pending
                    }
                    _ => ReviewStatus::Accepted,
                };
                let result = self.save_scope(
                    conn,
                    &indices,
                    status,
                    matches!(key, KeyCode::Char('A' | 'R')),
                );
                if result.is_ok() && !indices.is_empty() {
                    self.advance_after_review(key);
                }
                self.message = result.err().map(|error| error.to_string());
            }
            _ => {}
        }
    }

    fn advance_after_review(&mut self, key: KeyCode) {
        if !matches!(key, KeyCode::Char('a' | 'r')) {
            return;
        }
        match self.rows.get(self.cursor) {
            Some((_, Row::File(_))) => {
                if let Some(next) = self
                    .rows
                    .iter()
                    .enumerate()
                    .skip(self.cursor + 1)
                    .find_map(|(index, (_, row))| matches!(row, Row::File(_)).then_some(index))
                {
                    self.cursor = next;
                }
                self.details_scroll = 0;
            }
            Some((_, Row::Operation(_))) => {
                self.cursor = (self.cursor + 1).min(self.rows.len().saturating_sub(1));
                self.details_scroll = 0;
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
        let index = self
            .selected_index()
            .ok_or_else(|| anyhow!("no operation selected"))?;
        let batch = self
            .batch
            .as_mut()
            .ok_or_else(|| anyhow!("no prepared batch"))?;
        let (earlier, remaining) = batch.operations.split_at_mut(index);
        let op = &mut remaining[0];
        if kind != op.kind || status == ReviewStatus::Accepted {
            let mut candidate = op.clone();
            candidate.kind = kind.clone();
            validate_review(conn, &candidate, earlier)?;
        }
        *op = operation_store::save_review(conn, &batch.id, op, kind, status)?;
        Ok(())
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        let Some(batch) = &self.batch else { return };
        if batch.operations.is_empty() {
            return;
        }
        self.rows.push((0, Row::Folder(String::new())));
        if self.collapsed_folders.contains("") {
            return;
        }
        let mut tree = Tree::<usize>::default();
        let mut groups = Vec::<(&str, Vec<usize>)>::new();
        let mut file_indices = HashMap::new();
        for (index, op) in batch.operations.iter().enumerate() {
            let file_index = *file_indices.entry(op.target.as_str()).or_insert_with(|| {
                let index = groups.len();
                groups.push((&op.target, Vec::new()));
                tree.push(&op.target, index);
                index
            });
            groups[file_index].1.push(index);
        }
        tree.visit(&self.collapsed_folders, |depth, entry| match entry {
            Entry::Folder(path) => self.rows.push((depth + 1, Row::Folder(path.into()))),
            Entry::File(index) => {
                let (path, operations) = &groups[*index];
                self.rows.push((depth + 1, Row::File((*path).into())));
                if !self.collapsed_files.contains(*path) {
                    self.rows.extend(
                        operations
                            .iter()
                            .map(|&index| (depth + 2, Row::Operation(index))),
                    );
                }
            }
        });
    }

    fn tree_key(&mut self, key: KeyCode) {
        let Some((_, row)) = self.rows.get(self.cursor) else {
            return;
        };
        let branch = match row {
            Row::Folder(path) => Some((path, &mut self.collapsed_folders)),
            Row::File(path) => Some((path, &mut self.collapsed_files)),
            Row::Operation(_) => None,
        };
        if let Some((path, collapsed)) = branch
            && tree::update_branch(key, path, collapsed)
        {
            self.rebuild_rows();
            self.details_scroll = 0;
        } else if key == KeyCode::Left
            && let Some(parent) = tree::parent(&self.rows, self.cursor)
        {
            self.cursor = parent;
            self.details_scroll = 0;
        }
    }

    fn selected_index(&self) -> Option<usize> {
        match &self.rows.get(self.cursor)?.1 {
            Row::Operation(index) => Some(*index),
            _ => None,
        }
    }

    fn selected(&self) -> Option<&Operation> {
        self.batch.as_ref()?.operations.get(self.selected_index()?)
    }

    fn scope(&self, all: bool) -> Vec<usize> {
        let Some(batch) = &self.batch else {
            return Vec::new();
        };
        batch
            .operations
            .iter()
            .enumerate()
            .filter_map(|(index, op)| {
                if all {
                    return Some(index);
                }
                let matches = match self.rows.get(self.cursor).map(|(_, row)| row) {
                    Some(Row::Folder(directory)) => Path::new(&op.target).starts_with(directory),
                    Some(Row::File(target)) => &op.target == target,
                    Some(Row::Operation(selected)) => index == *selected,
                    None => false,
                };
                matches.then_some(index)
            })
            .collect()
    }

    fn save_scope(
        &mut self,
        conn: &mut Connection,
        indices: &[usize],
        status: ReviewStatus,
        bulk: bool,
    ) -> Result<()> {
        let Some(batch) = &mut self.batch else {
            return Ok(());
        };
        let tx = conn.transaction()?;
        let mut updated = Vec::new();
        for &index in indices {
            let op = &batch.operations[index];
            if op.review == status {
                continue;
            }
            if status == ReviewStatus::Accepted && !bulk {
                validate_review(&tx, op, &batch.operations[..index])?;
            }
            updated.push((
                index,
                operation_store::save_review(&tx, &batch.id, op, op.kind.clone(), status.clone())?,
            ));
        }
        tx.commit()?;
        for (index, op) in updated {
            batch.operations[index] = op;
        }
        Ok(())
    }

    pub fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        if self.editing() {
            let mut lines = Vec::new();
            let title = match tree::parent(&self.rows, self.cursor).map(|index| &self.rows[index].1)
            {
                Some(Row::File(path)) => format!("Editing {}", path.escape_debug()),
                _ => "Edit proposal".into(),
            };
            lines.push(Line::styled(title, theme.heading));
            if let Some(message) = &self.message {
                lines.push(
                    crate::components::Status::Working
                        .line(message.escape_debug().to_string(), theme),
                );
            }
            lines.truncate(usize::from(height).saturating_sub(1));
            if let Some(editor) = &self.metadata_editor {
                let remaining = usize::from(height).saturating_sub(lines.len());
                lines.extend(editor.lines(0, remaining, theme));
            } else if let Some(input) = &self.input {
                lines.push(theme.list_row(
                    0,
                    true,
                    [
                        Span::styled("Destination  ", theme.folder),
                        input.span(theme),
                    ],
                ));
            }
            return Text::from(lines);
        }
        if self.running() {
            return Text::from(Line::styled("Generating operations…", theme.warning));
        }
        let mut lines = Vec::new();
        if let Some(message) = &self.message {
            lines.push(Line::styled(
                message.escape_debug().to_string(),
                theme.warning,
            ));
        }
        let Some(batch) = &self.batch else {
            lines.push(Line::styled(
                "No prepared batch · generate proposals from Producers",
                theme.muted,
            ));
            return Text::from(lines);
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
        let position = self
            .batches
            .iter()
            .position(|id| id == &batch.id)
            .unwrap_or_default()
            + 1;
        lines.push(Line::styled(
            format!(
                "Batch {position}/{} · {:.8} · {} operations",
                self.batches.len(),
                batch.id,
                batch.operations.len()
            ),
            theme.heading,
        ));
        lines.push(Line::from(vec![
            Span::styled(format!("{accepted} accepted"), theme.success),
            Span::styled(" · ", theme.muted),
            Span::styled(format!("{rejected} rejected"), theme.danger),
        ]));
        if batch.operations.is_empty() {
            lines.push(crate::components::Status::Muted.line("No proposed changes", theme));
        }
        let count = usize::from(height).saturating_sub(lines.len());
        for (index, (depth, row)) in crate::list::visible(&self.rows, self.cursor, count) {
            let content = match row {
                Row::Folder(path) => {
                    let label = if path.is_empty() {
                        "Library root"
                    } else {
                        tree::name(path)
                    };
                    vec![tree::folder_label(
                        label,
                        self.collapsed_folders.contains(path),
                        "",
                        theme,
                    )]
                }
                Row::File(path) => vec![
                    Span::styled(
                        format!("{} ", tree::branch(self.collapsed_files.contains(path))),
                        theme.muted,
                    ),
                    Span::styled(tree::name(path).escape_debug().to_string(), theme.file),
                ],
                Row::Operation(index) => {
                    let op = &batch.operations[*index];
                    let (status, style) = match op.review {
                        ReviewStatus::Accepted => ("Accepted", theme.success),
                        ReviewStatus::Rejected => ("Rejected", theme.danger),
                        ReviewStatus::Pending => ("Pending", theme.warning),
                    };
                    vec![
                        Span::styled(format!("  {status}"), style),
                        Span::styled(
                            format!(" · {} · {}", label(&op.kind), op.producer_id.escape_debug()),
                            theme.muted,
                        ),
                    ]
                }
            };
            lines.push(theme.list_row(*depth, index == self.cursor, content));
        }
        Text::from(lines)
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
            let scope = self.scope(false);
            return if scope.is_empty() {
                Vec::new()
            } else {
                vec![
                    format!("{} operations", scope.len()),
                    "Space Accept/reset · r Reject".into(),
                ]
            };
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

fn validate_review(conn: &Connection, candidate: &Operation, earlier: &[Operation]) -> Result<()> {
    tagwise_operations::validate_batch_review(conn, candidate, earlier).map_err(|error| match error
    {
        tagwise_operations::ValidationError::Conflict(conflict) => {
            anyhow!("Conflict: {}", conflict.reason)
        }
        error => anyhow!(error),
    })
}

fn tag_diff(before: Option<&Tags>, field: &str, values: &[String]) -> String {
    let old = match before {
        Some(tags) => tags
            .get(field)
            .map_or_else(|| "(unset)".into(), |values| display_tag_values(values)),
        None => "(unavailable)".into(),
    };
    let after = if values.is_empty() {
        "(remove)".into()
    } else {
        display_tag_values(values)
    };
    format!("{}: {old} → {after}", field.escape_debug())
}

fn display_tag_values(values: &[String]) -> String {
    match values {
        [value] => format!("{value:?}"),
        _ => format!("{values:?}"),
    }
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

fn edited_kind(kind: &OperationKind, value: &str) -> Result<OperationKind> {
    let mut edited = kind.clone();
    match &mut edited {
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
    fn tag_diff_distinguishes_one_value_from_multiple_values() {
        let before = Tags::from([("artist".into(), vec!["ali, reza".into()])]);

        assert_eq!(
            tag_diff(Some(&before), "artist", &["ali".into(), "reza".into()]),
            r#"artist: "ali, reza" → ["ali", "reza"]"#
        );
    }

    #[test]
    fn review_scope_covers_nested_folders_files_and_all_operations() {
        let operations = ["album/song.mp3", "album/disc/song.mp3", "albums/other.mp3"]
            .into_iter()
            .enumerate()
            .map(|(index, target)| Operation {
                id: index.to_string(),
                library_id: "music".into(),
                target: target.into(),
                file_id: None,
                producer_id: "producer".into(),
                kind: OperationKind::RenameFile {
                    destination: format!("{target}.new"),
                },
                expected: ExpectedFileState {
                    size: 0,
                    modified_unix_nanos: 0,
                    content_hash: None,
                },
                review: ReviewStatus::Pending,
                execution: tagwise_core::ExecutionStatus::Pending,
                previous_tags: None,
                backup_reference: None,
                conflict: None,
            })
            .collect();
        let mut review = Review::new("music".into());
        review.batch = Some(OperationBatch {
            id: "batch".into(),
            library_id: "music".into(),
            status: tagwise_core::BatchStatus::Prepared,
            operations,
        });
        review.rebuild_rows();
        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| matches!(row, Row::Folder(path) if path == "album"))
            .unwrap();
        assert_eq!(review.scope(false), vec![0, 1]);
        assert_eq!(review.scope(true), vec![0, 1, 2]);
        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| matches!(row, Row::Operation(1)))
            .unwrap();
        assert_eq!(review.scope(false), vec![1]);
        assert_eq!(review.scope(true), vec![0, 1, 2]);
    }

    #[test]
    fn review_cursor_advances_only_for_lowercase_file_and_operation_actions() {
        let mut review = Review::new("music".into());
        review.rows = vec![
            (0, Row::Folder(String::new())),
            (1, Row::File("first".into())),
            (2, Row::Operation(0)),
            (2, Row::Operation(1)),
            (1, Row::Folder("nested".into())),
            (2, Row::File("nested/second".into())),
            (3, Row::Operation(2)),
        ];
        for key in ['a', 'r'] {
            review.cursor = 1;
            review.advance_after_review(KeyCode::Char(key));
            assert_eq!(review.cursor, 5);
            review.cursor = 2;
            review.advance_after_review(KeyCode::Char(key));
            assert_eq!(review.cursor, 3);
            review.cursor = 0;
            review.advance_after_review(KeyCode::Char(key));
            assert_eq!(review.cursor, 0);
            review.cursor = 5;
            review.advance_after_review(KeyCode::Char(key));
            assert_eq!(review.cursor, 5);
        }
        for key in ['A', 'R', ' '] {
            review.cursor = 1;
            review.advance_after_review(KeyCode::Char(key));
            assert_eq!(review.cursor, 1);
        }
    }

    #[test]
    fn editing_preserves_destination_operation_kind() {
        let rename = OperationKind::RenameFile {
            destination: "old.mp3".into(),
        };
        assert_eq!(
            edited_kind(&rename, "new.mp3").unwrap(),
            OperationKind::RenameFile {
                destination: "new.mp3".into()
            }
        );
    }
}
