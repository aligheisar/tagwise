use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, Mutex},
    thread::JoinHandle,
};

use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::{
    style::Style,
    text::{Line, Span, Text},
};

use crate::{
    list::Viewport,
    settings::HistoryLayout,
    theme::Theme,
    tree::{self, Entry, Tree},
};
use tagwise_app::domain::{BatchStatus, ExecutionStatus, Operation, OperationBatch, OperationKind};
use tagwise_app::{App, BatchDetail, HistorySummary, rollback_selection};

#[derive(Default)]
struct RollbackProgress {
    completed: usize,
    total: usize,
}

enum DetailItem {
    Folder(String),
    Track,
    Operation,
}

struct DetailRow {
    item: DetailItem,
    operations: Vec<usize>,
}

impl DetailRow {
    fn outcomes(&self, batch: &OperationBatch) -> (usize, usize) {
        let mut applied = 0;
        let mut reverted = 0;
        for &index in &self.operations {
            match batch.operations[index].execution {
                ExecutionStatus::Applied => applied += 1,
                ExecutionStatus::Reverted => reverted += 1,
                _ => {}
            }
        }
        (applied, reverted)
    }
}

struct RollbackConfirmation {
    selected: Option<HashSet<String>>,
    total: usize,
}

pub struct History {
    library: String,
    batches: Vec<(String, String, String)>,
    rows: Vec<(usize, usize)>,
    layout: HistoryLayout,
    outcomes: BTreeMap<String, Vec<(String, usize)>>,
    batch_cursor: usize,
    batch_viewport: Viewport,
    attached_batches: std::collections::BTreeSet<String>,
    detail: Option<BatchDetail>,
    detail_rows: Vec<(usize, DetailRow)>,
    detail_viewport: Viewport,
    collapsed_folders: HashSet<String>,
    collapsed_tracks: HashSet<usize>,
    selected_operations: HashSet<String>,
    tag_edit_batches: std::collections::HashSet<String>,
    rollback_sources: BTreeMap<String, String>,
    cursor: usize,
    scroll: usize,
    confirmation: Option<RollbackConfirmation>,
    worker: Option<JoinHandle<Result<OperationBatch>>>,
    show_source_after_rollback: bool,
    progress: Option<Arc<Mutex<RollbackProgress>>>,
    message: Option<String>,
}

impl History {
    pub fn open(app: &App, library: String, layout: HistoryLayout) -> Self {
        let HistorySummary {
            batches,
            tag_edit_batches,
            rollback_sources,
            outcomes,
            warning,
        } = app.history(&library);
        if let Some(warning) = warning {
            crate::notifications::error(warning);
        }
        let rows = batch_rows(&batches, &rollback_sources, layout);
        Self {
            library,
            rows,
            layout,
            batches,
            outcomes,
            tag_edit_batches,
            rollback_sources,
            batch_cursor: 0,
            batch_viewport: Viewport::default(),
            attached_batches: Default::default(),
            detail: None,
            detail_rows: Vec::new(),
            detail_viewport: Viewport::default(),
            collapsed_folders: HashSet::new(),
            collapsed_tracks: HashSet::new(),
            selected_operations: HashSet::new(),
            cursor: 0,
            scroll: 0,
            confirmation: None,
            worker: None,
            show_source_after_rollback: false,
            progress: None,
            message: None,
        }
    }

    pub fn set_layout(&mut self, layout: HistoryLayout) {
        if layout == self.layout {
            return;
        }
        let selected = self.rows.get(self.batch_cursor).map(|&(index, _)| index);
        self.rows = batch_rows(&self.batches, &self.rollback_sources, layout);
        self.batch_cursor = self
            .rows
            .iter()
            .position(|&(index, _)| Some(index) == selected)
            .unwrap_or_default();
        self.layout = layout;
    }

    fn selected_batch(&self) -> Option<&(String, String, String)> {
        let &(index, _) = self.rows.get(self.batch_cursor)?;
        self.batches.get(index)
    }

    fn batch_position(&self, id: &str) -> Option<usize> {
        self.rows
            .iter()
            .position(|&(index, _)| self.batches[index].0 == id)
    }

    pub fn take_assistant_references(&mut self) -> Vec<tagwise_app::AssistantReference> {
        std::mem::take(&mut self.attached_batches)
            .into_iter()
            .map(|id| tagwise_app::AssistantReference::Batch { id })
            .collect()
    }

    pub fn library(&self) -> &str {
        &self.library
    }

    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    pub fn update(&mut self, app: &App) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            let result = self.worker.take().unwrap().join();
            let mut refreshed = Self::open(app, self.library.clone(), self.layout);
            std::mem::swap(&mut refreshed.attached_batches, &mut self.attached_batches);
            let source_position = self
                .detail
                .as_ref()
                .and_then(|detail| refreshed.batch_position(&detail.batch.id));
            let mut return_to_source = self.show_source_after_rollback;
            let (rollback_position, status) = match result {
                Ok(Ok(batch)) => {
                    let reverted = batch
                        .operations
                        .iter()
                        .filter(|op| op.execution == ExecutionStatus::Applied)
                        .count();
                    let status = if return_to_source && reverted == 0 {
                        if let Some(conflict) =
                            batch.operations.iter().find_map(|op| op.conflict.as_ref())
                        {
                            format!("No operations reverted · {}", conflict.reason)
                        } else {
                            format!("No operations reverted · {:?}", batch.status)
                        }
                    } else if return_to_source && reverted < batch.operations.len() {
                        format!(
                            "Reverted {reverted} of {} operations",
                            batch.operations.len()
                        )
                    } else if return_to_source && reverted == 1 {
                        "Reverted 1 operation".into()
                    } else if return_to_source {
                        format!("Reverted {reverted} operations")
                    } else {
                        format!("Rollback: {:?}", batch.status)
                    };
                    if reverted < batch.operations.len() {
                        crate::notifications::error(&status);
                        (refreshed.batch_position(&batch.id), String::new())
                    } else {
                        (refreshed.batch_position(&batch.id), status)
                    }
                }
                Ok(Err(error)) => {
                    return_to_source = true;
                    crate::notifications::error(format!("Undo failed: {error:#}"));
                    (None, String::new())
                }
                Err(_) => {
                    return_to_source = true;
                    crate::notifications::error(
                        "Undo stopped unexpectedly. Check recorded history.",
                    );
                    (None, String::new())
                }
            };
            if let Some(index) = if return_to_source {
                source_position.or(rollback_position)
            } else {
                rollback_position.or(source_position)
            } {
                refreshed.batch_cursor = index;
                refreshed.open_batch(app);
            }
            if return_to_source
                && source_position.is_some()
                && let Some(detail) = &refreshed.detail
            {
                refreshed.collapsed_folders = std::mem::take(&mut self.collapsed_folders);
                refreshed.collapsed_tracks = std::mem::take(&mut self.collapsed_tracks);
                refreshed.detail_rows = detail_rows(
                    &detail.batch,
                    &refreshed.collapsed_folders,
                    &refreshed.collapsed_tracks,
                );
                refreshed.cursor = self
                    .cursor
                    .min(refreshed.detail_rows.len().saturating_sub(1));
            }
            if !status.is_empty() {
                refreshed.message.get_or_insert(status);
            }
            *self = refreshed;
        }
    }

    fn open_batch(&mut self, app: &App) {
        let Some((id, _, _)) = self.selected_batch() else {
            return;
        };
        let result = app.history_detail(id);
        match result {
            Ok(detail) => {
                self.collapsed_folders.clear();
                self.collapsed_tracks.clear();
                self.detail_rows = detail_rows(
                    &detail.batch,
                    &self.collapsed_folders,
                    &self.collapsed_tracks,
                );
                self.selected_operations.clear();
                self.cursor = 0;
                self.detail_viewport = Viewport::default();
                self.detail = Some(detail);
                self.scroll = 0;
            }
            Err(error) => crate::notifications::error(error),
        }
    }

    pub fn confirming(&self) -> bool {
        self.confirmation.is_some()
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        let found = if let Some(detail) = &self.detail {
            query
                .find(self.cursor, self.detail_rows.len(), |index| {
                    let (_, row) = &self.detail_rows[index];
                    let op = &detail.batch.operations[row.operations[0]];
                    match &row.item {
                        DetailItem::Folder(path) => query.matches(&[path]),
                        DetailItem::Track => query.matches(&[&op.target]),
                        DetailItem::Operation => {
                            query.matches(&[
                                &op.target,
                                &op.producer_id,
                                &format!("{:?}", op.execution),
                            ]) || operation_diff(op, detail.originals.get(&op.id))
                                .iter()
                                .any(|line| query.matches(&[line]))
                        }
                    }
                })
                .map(|index| (&mut self.cursor, index))
        } else {
            query
                .find(self.batch_cursor, self.rows.len(), |index| {
                    let (id, status, created) = &self.batches[self.rows[index].0];
                    query.matches(&[id, &status.replace('_', " "), created, self.batch_label(id)])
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

    pub fn archived_review(&mut self, app: &App) -> Option<crate::review::Review> {
        let id = self
            .detail
            .as_ref()
            .map(|detail| detail.batch.id.as_str())
            .or_else(|| self.selected_batch().map(|batch| batch.0.as_str()))?;
        match crate::review::Review::open_archived(app, self.library.clone(), id) {
            Ok(review) => Some(review),
            Err(error) => {
                crate::notifications::error(error);
                None
            }
        }
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.running() {
            "Rolling back…  ·  Esc/b Back"
        } else if self.confirming() {
            "y OK  ·  n No"
        } else if self.detail.is_some() {
            "Space Select track/producer  ·  u Undo selection/row  ·  U Undo batch  ·  ←→ Collapse/expand  ·  ↑↓ j/k Move  ·  PgUp/PgDn Details  ·  F2 Revisions  ·  Esc/b Back"
        } else {
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  Enter Open batch  ·  Space Select batch  ·  F3 Attach  ·  r Select source  ·  PgUp/PgDn Details  ·  Esc/b Overview  ·  q Quit"
        }
    }

    /// Return true when the user leaves history for the overview.
    pub fn key(&mut self, key: KeyCode, app: &App) -> bool {
        if self.running() {
            return false;
        }
        if self.confirming() {
            match key {
                KeyCode::Esc => self.confirmation = None,
                KeyCode::Enter => {
                    let confirmation = self.confirmation.take().unwrap();
                    self.start_rollback(app, confirmation);
                }
                _ => {}
            }
            return false;
        }
        let (cursor, count) = if self.detail.is_some() {
            (&mut self.cursor, self.detail_rows.len())
        } else {
            (&mut self.batch_cursor, self.rows.len())
        };
        if let Some(position) = crate::list::navigate(*cursor, key, count) {
            *cursor = position;
            self.scroll = 0;
            return false;
        }
        match key {
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') if self.detail.is_some() => {
                self.navigate_tree(crate::shortcuts::horizontal_key(key));
            }
            KeyCode::Char(' ') if self.detail.is_some() => {
                let ids = self.focused_operations();
                if ids.iter().all(|id| self.selected_operations.contains(id)) {
                    self.selected_operations.retain(|id| !ids.contains(id));
                } else {
                    self.selected_operations.extend(ids);
                }
            }
            KeyCode::Char(' ') => {
                if let Some((id, _, _)) = self.selected_batch() {
                    let id = id.clone();
                    if !self.attached_batches.remove(&id) {
                        self.attached_batches.insert(id);
                        if self.detail.is_none()
                            && let Some(next) = crate::list::navigate(
                                self.batch_cursor,
                                KeyCode::Down,
                                self.rows.len(),
                            )
                            && next != self.batch_cursor
                        {
                            self.batch_cursor = next;
                            self.scroll = 0;
                        }
                    }
                }
            }
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => {
                self.scroll = (self.scroll + 1).min(self.details().len().saturating_sub(1))
            }
            KeyCode::Enter if self.detail.is_none() => {
                self.message = None;
                self.open_batch(app);
            }
            KeyCode::Char('r') => {
                if let Some((id, _, _)) = self.selected_batch()
                    && let Some(source) = self.rollback_sources.get(id)
                    && let Some(index) = self.batch_position(source)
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
                    let selected = (key == KeyCode::Char('u')).then(|| {
                        if self.selected_operations.is_empty() {
                            self.focused_operations()
                        } else {
                            self.selected_operations.clone()
                        }
                    });
                    let plan = rollback_selection(batch, selected.as_ref());
                    if !plan.is_empty() && batch.status != BatchStatus::Applying {
                        self.confirmation = Some(RollbackConfirmation {
                            total: plan.len(),
                            selected,
                        });
                        self.message = None;
                    } else {
                        crate::notifications::error("No eligible applied operations to undo");
                    }
                }
            }
            _ => {}
        }
        false
    }

    fn navigate_tree(&mut self, key: KeyCode) {
        let Some(detail) = &self.detail else {
            return;
        };
        let Some((_, row)) = self.detail_rows.get(self.cursor) else {
            return;
        };
        let changed = match &row.item {
            DetailItem::Folder(path) => tree::update_branch(key, path, &mut self.collapsed_folders),
            DetailItem::Track if key == KeyCode::Left => {
                self.collapsed_tracks.insert(row.operations[0])
            }
            DetailItem::Track => self.collapsed_tracks.remove(&row.operations[0]),
            DetailItem::Operation => false,
        };
        if changed {
            self.detail_rows = detail_rows(
                &detail.batch,
                &self.collapsed_folders,
                &self.collapsed_tracks,
            );
        } else if key == KeyCode::Left
            && let Some(parent) = tree::parent(&self.detail_rows, self.cursor)
        {
            self.cursor = parent;
        }
        self.scroll = 0;
    }

    fn focused_operations(&self) -> HashSet<String> {
        let Some(detail) = &self.detail else {
            return HashSet::new();
        };
        self.detail_rows
            .get(self.cursor)
            .into_iter()
            .flat_map(|(_, row)| &row.operations)
            .map(|&index| &detail.batch.operations[index])
            .filter(|op| op.execution == ExecutionStatus::Applied)
            .map(|op| op.id.clone())
            .collect()
    }

    fn start_rollback(&mut self, app: &App, confirmation: RollbackConfirmation) {
        let BatchDetail { batch, .. } =
            self.detail.as_ref().expect("confirmation requires a batch");
        let id = batch.id.clone();
        let progress = Arc::new(Mutex::new(RollbackProgress::default()));
        let worker_progress = Arc::clone(&progress);
        let show_source = confirmation.selected.is_some();
        let spawn =
            app.start_selected_rollback(id, confirmation.selected, move |completed, total| {
                *worker_progress.lock().unwrap() = RollbackProgress { completed, total };
            });
        match spawn {
            Ok(worker) => {
                self.worker = Some(worker);
                self.show_source_after_rollback = show_source;
                self.progress = (confirmation.total > 1).then_some(progress);
            }
            Err(error) => crate::notifications::error(error),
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

    pub fn confirmation(&self, theme: &crate::theme::Theme) -> Option<Text<'static>> {
        let confirmation = self.confirmation.as_ref()?;
        let prompt = if confirmation.selected.is_none() {
            "Undo applied operations in this batch?".into()
        } else if confirmation.total == 1 {
            "Undo the selected operation?".into()
        } else {
            format!("Undo {} selected operations?", confirmation.total)
        };
        Some(crate::components::confirmation(prompt, None, theme))
    }

    pub fn view(&self, height: u16, theme: &crate::theme::Theme) -> Text<'static> {
        let mut lines = self
            .message
            .iter()
            .map(|message| Line::styled(message.escape_debug().to_string(), theme.warning))
            .collect::<Vec<_>>();
        if let Some(progress) = &self.progress {
            let progress = progress.lock().unwrap_or_else(|error| error.into_inner());
            let status = if progress.total == 0 {
                "Preparing rollback…".into()
            } else {
                format!(
                    "Rollback · {}/{} operations recorded",
                    progress.completed, progress.total
                )
            };
            lines.insert(0, crate::components::Status::Working.line(status, theme));
        }
        let count = usize::from(height).saturating_sub(lines.len() + 1);
        if let Some(BatchDetail { batch, .. }) = &self.detail {
            let header = Line::from(vec![
                Span::styled(
                    format!("Batch {:.8}", batch.id.escape_debug().to_string()),
                    theme.heading,
                ),
                self.rollback_label(&batch.id, theme),
                Span::styled(format!(" · {:?}", batch.status), theme.heading),
            ]);
            lines.push(theme.mark_row(header, self.attached_batches.contains(&batch.id), false));
            for (index, (depth, row)) in
                self.detail_viewport
                    .visible(&self.detail_rows, self.cursor, count)
            {
                let (applied, reverted) = row.outcomes(batch);
                let mut selected = 0;
                for &operation in &row.operations {
                    let op = &batch.operations[operation];
                    selected += usize::from(self.selected_operations.contains(&op.id));
                }
                let first = &batch.operations[row.operations[0]];
                let partial = if selected > 0 && selected < applied {
                    "◐ "
                } else {
                    ""
                };
                let mut summary = format!(" · {applied}/{} applied", row.operations.len());
                if reverted > 0 {
                    summary.push_str(&format!(" · {reverted} reverted"));
                }
                let content = match &row.item {
                    DetailItem::Folder(path) => tree::folder_label(
                        &format!("{partial}{}", tree::name(path)),
                        self.collapsed_folders.contains(path),
                        &summary,
                        theme,
                    ),
                    DetailItem::Track => vec![
                        tree::branch_label(
                            self.collapsed_tracks.contains(&row.operations[0]),
                            theme,
                        ),
                        Span::styled(
                            format!("{partial}{}", tree::name(&first.target).escape_debug()),
                            theme.file,
                        ),
                        Span::styled(summary, theme.muted),
                    ],
                    DetailItem::Operation => {
                        let mut spans = vec![
                            Span::styled(
                                format!("{:?}", first.execution),
                                execution_style(&first.execution, theme),
                            ),
                            Span::styled(
                                format!(
                                    " · {} · {}",
                                    crate::review::label(&first.kind),
                                    first.producer_id.escape_debug()
                                ),
                                theme.muted,
                            ),
                        ];
                        if let Some(destination) = operation_destination(&first.kind) {
                            spans.push(Span::raw(format!(" · {}", destination.escape_debug())));
                        }
                        spans
                    }
                };
                let focused = index == self.cursor;
                let line = theme.list_row(*depth, focused, content);
                lines.push(theme.mark_row(line, selected > 0 && selected == applied, focused));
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
            for (index, &(batch, depth)) in
                self.batch_viewport
                    .visible(&self.rows, self.batch_cursor, count)
            {
                let (id, state, created) = &self.batches[batch];
                let row = theme.list_row(
                    depth,
                    index == self.batch_cursor,
                    [
                        Span::raw(format!("{:.8}", id.escape_debug().to_string())),
                        self.rollback_label(id, theme),
                        Span::raw(if self.batch_label(id).is_empty() {
                            ""
                        } else {
                            " · "
                        }),
                        Span::raw(self.batch_label(id)),
                        Span::raw(" · "),
                        Span::styled(state.replace('_', " "), batch_style(state, theme)),
                        Span::raw(format!(" · {}", created.escape_debug())),
                    ],
                );
                lines.push(theme.mark_row(
                    row,
                    self.attached_batches.contains(id),
                    index == self.batch_cursor,
                ));
            }
        }
        Text::from(lines)
    }

    fn batch_label(&self, id: &str) -> &'static str {
        if self.tag_edit_batches.contains(id) && !self.rollback_sources.contains_key(id) {
            "Edit tags"
        } else {
            ""
        }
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
            let Some((_, row)) = self.detail_rows.get(self.cursor) else {
                return Vec::new();
            };
            let first = &batch.operations[row.operations[0]];
            let mut lines = match &row.item {
                DetailItem::Folder(path) => vec![path.escape_debug().to_string()],
                DetailItem::Track => vec![first.target.escape_debug().to_string()],
                DetailItem::Operation => {
                    vec![format!("Producer · {}", first.producer_id.escape_debug())]
                }
            };
            if !matches!(row.item, DetailItem::Operation) {
                let (applied, reverted) = row.outcomes(batch);
                lines.push(format!(
                    "{applied}/{} operations applied",
                    row.operations.len()
                ));
                if reverted > 0 {
                    lines.push(format!("{reverted} reverted"));
                }
            } else {
                for &index in &row.operations {
                    let op = &batch.operations[index];
                    lines.push(format!("Status · {:?}", op.execution));
                    lines.push(op.target.escape_debug().to_string());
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
                }
            }
            if let Some(source) = self.rollback_sources.get(&batch.id) {
                lines.push(format!("↶ Source batch {}", source.escape_debug()));
            }
            lines.extend(self.rollback_references(&batch.id));
            lines
        } else if let Some((id, state, created)) = self.selected_batch() {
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

fn detail_rows(
    batch: &OperationBatch,
    collapsed_folders: &HashSet<String>,
    collapsed_tracks: &HashSet<usize>,
) -> Vec<(usize, DetailRow)> {
    let mut tree = Tree::default();
    let mut track_indices = BTreeMap::new();
    let mut tracks: Vec<Vec<usize>> = Vec::new();
    for (index, op) in batch.operations.iter().enumerate() {
        let key = (
            op.file_id.as_deref(),
            op.file_id.is_none().then_some(op.target.as_str()),
        );
        let track = *track_indices.entry(key).or_insert_with(|| {
            let track = tracks.len();
            tracks.push(Vec::new());
            tree.push(&op.target, track);
            track
        });
        tracks[track].push(index);
    }
    let mut rows = Vec::new();
    tree.visit(collapsed_folders, |depth, entry| match entry {
        Entry::Folder(path) => rows.push((
            depth,
            DetailRow {
                item: DetailItem::Folder(path.to_owned()),
                operations: tree
                    .files_in(path)
                    .flat_map(|&track| tracks[track].iter().copied())
                    .collect(),
            },
        )),
        Entry::File(&track) => {
            let operations = &tracks[track];
            rows.push((
                depth,
                DetailRow {
                    item: DetailItem::Track,
                    operations: operations.clone(),
                },
            ));
            if !collapsed_tracks.contains(&operations[0]) {
                rows.extend(operations.iter().map(|&index| {
                    (
                        depth + 1,
                        DetailRow {
                            item: DetailItem::Operation,
                            operations: vec![index],
                        },
                    )
                }));
            }
        }
    });
    rows
}

fn operation_destination(kind: &OperationKind) -> Option<&str> {
    match kind {
        OperationKind::RenameFile { destination }
        | OperationKind::MoveFile { destination, .. }
        | OperationKind::RenameDirectory { destination }
        | OperationKind::MoveDirectory { destination } => Some(destination),
        _ => None,
    }
}

fn batch_rows(
    batches: &[(String, String, String)],
    sources: &BTreeMap<String, String>,
    layout: HistoryLayout,
) -> Vec<(usize, usize)> {
    if layout == HistoryLayout::Flat {
        return (0..batches.len()).map(|index| (index, 0)).collect();
    }

    let indices: BTreeMap<_, _> = batches
        .iter()
        .enumerate()
        .map(|(index, (id, _, _))| (id, index))
        .collect();
    let mut children = vec![Vec::new(); batches.len()];
    let mut roots = Vec::new();
    for (index, (id, _, _)) in batches.iter().enumerate() {
        if let Some(&parent) = sources.get(id).and_then(|source| indices.get(source)) {
            children[parent].push(index);
        } else {
            roots.push(index);
        }
    }

    let indent = usize::from(layout == HistoryLayout::Tree);
    let mut rows = Vec::with_capacity(batches.len());
    let mut visited = vec![false; batches.len()];
    let mut pending = Vec::new();
    // Keep batches reachable even if recorded links contain a cycle.
    for root in roots.into_iter().chain(0..batches.len()) {
        pending.push((root, 0));
        while let Some((index, depth)) = pending.pop() {
            if !std::mem::replace(&mut visited[index], true) {
                rows.push((index, depth));
                pending.extend(
                    children[index]
                        .iter()
                        .rev()
                        .map(|&child| (child, depth + indent)),
                );
            }
        }
    }
    rows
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
        let name = tagwise_app::canonical_field(field).unwrap_or(field);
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

fn tag_values(tags: Option<&tagwise_app::domain::Tags>, field: &str) -> String {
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
    fn history_layout_groups_rollback_chains_and_keeps_orphans_visible() {
        let batches = ["redo", "undo2", "orphan", "newer", "undo1", "source"]
            .map(|id| (id.into(), "applied".into(), "now".into()));
        let sources = BTreeMap::from([
            ("redo".into(), "undo2".into()),
            ("undo2".into(), "source".into()),
            ("undo1".into(), "source".into()),
            ("orphan".into(), "missing".into()),
        ]);

        assert_eq!(
            batch_rows(&batches, &sources, HistoryLayout::Flat),
            [(0, 0), (1, 0), (2, 0), (3, 0), (4, 0), (5, 0)]
        );
        assert_eq!(
            batch_rows(&batches, &sources, HistoryLayout::Grouped),
            [(2, 0), (3, 0), (5, 0), (1, 0), (0, 0), (4, 0)]
        );
        assert_eq!(
            batch_rows(&batches, &sources, HistoryLayout::Tree),
            [(2, 0), (3, 0), (5, 0), (1, 1), (0, 2), (4, 1)]
        );
    }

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
        let app = crate::test_app(conn);
        let mut history = History::open(&app, "music".into(), HistoryLayout::Flat);
        assert_eq!(
            history
                .batches
                .iter()
                .map(|(id, _, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["newer", "older"]
        );
        history.key(KeyCode::Down, &app);
        history.key(KeyCode::Enter, &app);
        assert_eq!(history.detail.unwrap().batch.id, "older");
    }
}
