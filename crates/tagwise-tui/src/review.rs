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

#[derive(Clone, PartialEq, Eq)]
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
    title_inputs: HashMap<usize, usize>,
    show_all_changes: bool,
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
            title_inputs: HashMap::new(),
            show_all_changes: false,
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
            "j/k Move  ·  h/l Collapse/expand  ·  Space Accept/reset  ·  a/r Accept/reject  ·  A/R Accept/reject all  ·  e Edit  ·  p Apply  ·  [/] Switch batch  ·  v All proposals/effects  ·  PgUp/PgDn Details  ·  Esc Back"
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
            KeyCode::Char('v') => {
                self.show_all_changes = !self.show_all_changes;
                self.refresh_rows();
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
                    self.refresh_rows();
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
        self.refresh_rows();
        Ok(())
    }

    fn refresh_rows(&mut self) {
        let focused = self.rows.get(self.cursor).map(|(_, row)| row.clone());
        let target = self.selected().map(|op| Row::File(op.target.clone()));
        self.rebuild_rows();
        self.cursor = focused
            .iter()
            .chain(target.iter())
            .find_map(|focused| self.rows.iter().position(|(_, row)| row == focused))
            .unwrap_or_else(|| self.cursor.min(self.rows.len().saturating_sub(1)));
        self.details_scroll = 0;
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        self.title_inputs.clear();
        let Some(batch) = &self.batch else { return };
        self.title_inputs = renamer_title_inputs(&batch.operations);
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
        let mut rows = Vec::new();
        tree.visit(&self.collapsed_folders, |depth, entry| match entry {
            Entry::Folder(path) => rows.push((depth + 1, Row::Folder(path.into()))),
            Entry::File(index) => {
                let (path, operations) = &groups[*index];
                rows.push((depth + 1, Row::File((*path).into())));
                if !self.collapsed_files.contains(*path) {
                    let effects = self.effect_indices(batch, operations);
                    rows.extend(
                        operations
                            .iter()
                            .filter(|index| self.show_all_changes || effects.contains(index))
                            .map(|&index| (depth + 2, Row::Operation(index))),
                    );
                }
            }
        });
        self.rows.extend(rows);
    }

    fn baseline(&self, op: &Operation) -> Option<&Tags> {
        self.tags
            .get(op.file_id.as_ref()?)
            .filter(|(state, _)| state == &op.expected)
            .map(|(_, tags)| tags)
    }

    fn effect_indices(&self, batch: &OperationBatch, indices: &[usize]) -> HashSet<usize> {
        let mut effects = HashSet::new();
        // Keep both the accepted outcome and proposals that could still affect it visible.
        let mut accepted_values = HashMap::new();
        for accepted_only in [true, false] {
            let mut last_writer = HashMap::new();
            for &index in indices {
                let op = &batch.operations[index];
                if op.review == ReviewStatus::Rejected
                    || (accepted_only && op.review != ReviewStatus::Accepted)
                {
                    continue;
                }
                match &op.kind {
                    OperationKind::UpdateTags { tags } => {
                        for (field, values) in tags {
                            last_writer.insert(field, (index, values.as_slice()));
                        }
                    }
                    OperationKind::RemoveTags { fields } => {
                        for field in fields {
                            last_writer.insert(field, (index, &[]));
                        }
                    }
                    _ => {
                        effects.insert(index);
                        if let Some(&input) = self.title_inputs.get(&index)
                            && batch.operations[input].review != ReviewStatus::Rejected
                        {
                            effects.insert(input);
                        }
                    }
                }
            }
            for (field, (index, values)) in last_writer {
                let baseline = self.baseline(&batch.operations[index]);
                let changes_baseline = baseline
                    .is_none_or(|tags| tags.get(field).map_or(&[][..], Vec::as_slice) != values);
                if accepted_only {
                    accepted_values.insert(field, values);
                }
                let changes_accepted = accepted_values
                    .get(field)
                    .is_some_and(|&accepted| accepted != values);
                if changes_baseline || changes_accepted {
                    effects.insert(index);
                }
            }
        }
        effects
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
                    let mut spans = vec![
                        Span::styled(format!("  {status}"), style),
                        Span::styled(
                            format!(" · {} · {}", label(&op.kind), op.producer_id.escape_debug()),
                            theme.muted,
                        ),
                    ];
                    if let Some(title_index) = self.title_inputs.get(index) {
                        let title = &batch.operations[*title_index];
                        spans.push(Span::styled(
                            format!(" · title ({}) → rename", apply_label(title)),
                            if title.review == ReviewStatus::Accepted {
                                theme.muted
                            } else {
                                theme.warning
                            },
                        ));
                    }
                    spans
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

    fn file_details(&self, path: &str, batch: &OperationBatch) -> Vec<String> {
        let indices = self.scope(false);
        let mut lines = vec![path.escape_debug().to_string()];
        let baseline = indices
            .first()
            .and_then(|&index| self.baseline(&batch.operations[index]));
        let mut final_tags = Tags::new();
        let mut final_path = path;
        let mut artwork = None;
        for &index in &indices {
            let op = &batch.operations[index];
            if op.review == ReviewStatus::Accepted {
                apply_tag_changes(&mut final_tags, &op.kind);
                if let Some(path) = destination(&op.kind) {
                    final_path = path;
                }
                if matches!(
                    op.kind,
                    OperationKind::UpdateArtwork { .. } | OperationKind::RemoveArtwork {}
                ) {
                    artwork = Some(label(&op.kind));
                }
            }
        }
        lines.push("Accepted effects".into());
        if final_path != path {
            lines.push(format!("Filename → {}", final_path.escape_debug()));
        }
        for (field, values) in &final_tags {
            if baseline.is_none_or(|tags| tags.get(field).map_or(&[][..], Vec::as_slice) != values)
            {
                lines.push(tag_diff(baseline, field, values));
            }
        }
        if artwork.is_some() {
            lines.push("Artwork change queued".into());
        }
        if lines.len() == 2 {
            lines.push("No net change".into());
        }
        lines.push("Proposed producer steps".into());
        let mut projected = baseline.cloned().unwrap_or_default();
        for index in indices {
            let op = &batch.operations[index];
            lines.push(format!(
                "{} · {}",
                op.producer_id.escape_debug(),
                apply_label(op)
            ));
            if let Some(&input) = self.title_inputs.get(&index) {
                lines.push(title_read(&batch.operations[input]));
            }
            if let Some(path) = destination(&op.kind) {
                lines.push(format!("To: {}", path.escape_debug()));
            }
            let mut changes = Tags::new();
            apply_tag_changes(&mut changes, &op.kind);
            for (field, values) in changes {
                lines.push(tag_diff(baseline.map(|_| &projected), &field, &values));
            }
            apply_tag_changes(&mut projected, &op.kind);
        }
        lines
    }

    fn detail_lines(&self) -> Vec<String> {
        if let (Some((_, Row::File(path))), Some(batch)) = (self.rows.get(self.cursor), &self.batch)
        {
            return self.file_details(path, batch);
        }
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
        if let (Some(batch), Some(index)) = (&self.batch, self.selected_index()) {
            if let Some(title_index) = self.title_inputs.get(&index) {
                let title = &batch.operations[*title_index];
                lines.push(title_read(title));
                lines.push(format!(
                    "Proposed title ({}, {}) → Rename ({})",
                    title.producer_id.escape_debug(),
                    apply_label(title),
                    apply_label(op),
                ));
                lines.push("An accepted rename uses the reviewed destination even if the title edit is skipped.".into());
            }
            let mut renames: Vec<_> = self
                .title_inputs
                .iter()
                .filter_map(|(&rename, &title)| (title == index).then_some(rename))
                .collect();
            renames.sort_unstable();
            for rename in renames {
                lines.push(format!(
                    "Title ({}) → Rename ({})",
                    apply_label(op),
                    apply_label(&batch.operations[rename])
                ));
            }
        }
        let mut projected = self.baseline(op).cloned();
        if let (Some(tags), Some(batch), Some(index), Some(file_id)) = (
            &mut projected,
            &self.batch,
            self.selected_index(),
            &op.file_id,
        ) {
            for earlier in &batch.operations[..index] {
                if earlier.file_id.as_ref() == Some(file_id) {
                    apply_tag_changes(tags, &earlier.kind);
                }
            }
        }
        let before = projected.as_ref();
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

fn apply_tag_changes(tags: &mut Tags, kind: &OperationKind) {
    match kind {
        OperationKind::UpdateTags { tags: updates } => tags.extend(updates.clone()),
        OperationKind::RemoveTags { fields } => {
            tags.extend(fields.iter().map(|field| (field.clone(), Vec::new())));
        }
        _ => {}
    }
}

fn title_read(input: &Operation) -> String {
    let OperationKind::UpdateTags { tags } = &input.kind else {
        return String::new();
    };
    let title = tags
        .get("title")
        .and_then(|values| values.first())
        .map_or("", String::as_str);
    format!(
        "Title input: {} · from {}",
        title.escape_debug(),
        input.producer_id.escape_debug()
    )
}

fn apply_label(operation: &Operation) -> &'static str {
    match operation.review {
        ReviewStatus::Accepted => "queued",
        ReviewStatus::Rejected => "skipped · rejected",
        ReviewStatus::Pending => "skipped · pending",
    }
}

fn renamer_title_inputs(operations: &[Operation]) -> HashMap<usize, usize> {
    let mut latest_title = HashMap::new();
    let mut inputs = HashMap::new();
    for (index, operation) in operations.iter().enumerate() {
        let Some(file_id) = operation.file_id.as_deref() else {
            continue;
        };
        match &operation.kind {
            OperationKind::UpdateTags { tags }
                if tags.get("title").is_some_and(|values| !values.is_empty()) =>
            {
                latest_title.insert(file_id, index);
            }
            OperationKind::UpdateTags { tags } if tags.contains_key("title") => {
                latest_title.remove(file_id);
            }
            OperationKind::RemoveTags { fields } if fields.iter().any(|field| field == "title") => {
                latest_title.remove(file_id);
            }
            OperationKind::RenameFile { .. } | OperationKind::MoveFile { .. }
                if operation.producer_id == "renamer" =>
            {
                if let Some(&title) = latest_title.get(file_id) {
                    inputs.insert(index, title);
                }
            }
            _ => {}
        }
    }
    inputs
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
    fn temporary_title_is_visible_only_when_it_contributes_to_an_effect() {
        let expected = ExpectedFileState {
            size: 0,
            modified_unix_nanos: 0,
            content_hash: None,
        };
        let operation = |producer: &str, kind| Operation {
            id: producer.into(),
            library_id: "music".into(),
            target: "Track.mp3".into(),
            file_id: Some("track".into()),
            producer_id: producer.into(),
            kind,
            expected: expected.clone(),
            review: ReviewStatus::Accepted,
            execution: tagwise_core::ExecutionStatus::Pending,
            previous_tags: None,
            backup_reference: None,
            conflict: None,
        };
        let title = |value: &str| OperationKind::UpdateTags {
            tags: [("title".into(), vec![value.into()])].into(),
        };
        let mut batch = OperationBatch {
            id: "batch".into(),
            library_id: "music".into(),
            status: tagwise_core::BatchStatus::Prepared,
            operations: vec![
                operation("add-remix", title("Track (Remix)")),
                operation("remove-remix", title("Track")),
            ],
        };
        let mut review = Review::new("music".into());
        review.tags.insert(
            "track".into(),
            (
                expected.clone(),
                [("title".into(), vec!["Track".into()])].into(),
            ),
        );
        batch.operations[0].review = ReviewStatus::Pending;
        batch.operations[1].review = ReviewStatus::Pending;
        assert!(review.effect_indices(&batch, &[0, 1]).is_empty());

        batch.operations[0].review = ReviewStatus::Accepted;
        assert_eq!(
            review.effect_indices(&batch, &[0, 1]),
            HashSet::from([0, 1])
        );

        batch.operations[1].review = ReviewStatus::Accepted;
        assert!(review.effect_indices(&batch, &[0, 1]).is_empty());

        batch.operations.insert(
            1,
            operation(
                "renamer",
                OperationKind::RenameFile {
                    destination: "Track (Remix).mp3".into(),
                },
            ),
        );
        review.batch = Some(batch);
        review.rebuild_rows();
        assert_eq!(
            review
                .rows
                .iter()
                .filter_map(|(_, row)| match row {
                    Row::Operation(index) => Some(*index),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            vec![0, 1],
        );
        review.cursor = 1;
        let details = review.detail_lines().join("\n");
        assert!(details.contains("Filename → Track (Remix).mp3"));
        assert!(details.contains("Title input: Track (Remix) · from add-remix"));
        let temporary_tags = Tags::from([("title".into(), vec!["Track (Remix)".into()])]);
        let restoration = tag_diff(Some(&temporary_tags), "title", &["Track".into()]);
        assert!(details.lines().any(|line| line == restoration));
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
