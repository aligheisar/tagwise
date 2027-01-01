use std::{cell::RefCell, collections::HashSet};

use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use tagwise_app::domain::{IndexedFile, OperationKind};
use tagwise_app::{App, LibraryIndex};

use crate::{
    components::SearchQuery,
    metadata_editor::MetadataEditor,
    theme::Theme,
    tree::{self, Entry, Tree},
    undo::{Direction, Undo},
};

#[derive(Clone, PartialEq, Eq)]
enum Row {
    Folder(String),
    File(usize),
}

struct FilteredRows {
    query: SearchQuery,
    rows: Vec<(usize, Row)>,
}

pub struct Overview {
    root: String,
    files: Vec<(IndexedFile, usize)>,
    missing: usize,
    failed: usize,
    triage: Option<crate::triage::Triage>,
    editor: Option<MetadataEditor>,
    tag_undo: Undo<OperationKind>,
    draft: Option<OperationKind>,
    tree: Tree<usize>,
    rows: Vec<(usize, Row)>,
    filtered: RefCell<Option<FilteredRows>>,
    collapsed: HashSet<String>,
    attached_tracks: HashSet<String>,
    cursor: usize,
    details_scroll: std::cell::Cell<u16>,
    viewport: crate::list::Viewport,
    error: Option<String>,
}

impl Overview {
    pub fn from_index(index: LibraryIndex) -> Self {
        let LibraryIndex {
            library,
            files,
            error,
        } = index;
        if let Some(error) = &error {
            crate::notifications::error(format!("Could not load library index: {error}"));
        }
        let missing = files.iter().filter(|(file, _)| file.missing).count();
        let failed = files
            .iter()
            .filter(|(file, _)| !file.missing && file.scan_error.is_some())
            .count();
        let mut tree = Tree::default();
        for (index, (file, _)) in files.iter().enumerate() {
            tree.push(&file.path, index);
        }
        let mut overview = Self {
            root: library.root.clone(),
            files,
            missing,
            failed,
            triage: None,
            editor: None,
            tag_undo: Undo::default(),
            draft: None,
            tree,
            rows: Vec::new(),
            filtered: RefCell::new(None),
            collapsed: HashSet::new(),
            attached_tracks: HashSet::new(),
            cursor: 0,
            details_scroll: std::cell::Cell::new(0),
            viewport: crate::list::Viewport::default(),
            error,
        };
        overview.rebuild();
        overview
    }

    pub fn retain_selection(&mut self, previous: &Self) {
        if let Some(triage) = &previous.triage {
            self.triage = Some(triage.refresh(&self.files));
        }
        self.collapsed.clone_from(&previous.collapsed);
        self.attached_tracks = self
            .files
            .iter()
            .filter(|(file, _)| previous.attached_tracks.contains(&file.id))
            .map(|(file, _)| file.id.clone())
            .collect();
        self.rebuild();
        if let Some((_, selected)) = previous.rows.get(previous.cursor) {
            let position = self.rows.iter().position(|(_, row)| match (row, selected) {
                (Row::Folder(path), Row::Folder(selected)) => path == selected,
                (Row::File(index), Row::File(selected)) => {
                    self.files[*index].0.id == previous.files[*selected].0.id
                }
                _ => false,
            });
            self.cursor =
                position.unwrap_or_else(|| previous.cursor.min(self.rows.len().saturating_sub(1)));
        }
    }

    fn rebuild(&mut self) {
        self.rows = self.build_rows(&self.collapsed);
    }

    fn build_rows(&self, collapsed: &HashSet<String>) -> Vec<(usize, Row)> {
        let mut rows = Vec::new();
        self.tree.visit(collapsed, |depth, entry| {
            let row = match entry {
                Entry::Folder(path) => Row::Folder(path.into()),
                Entry::File(index) => Row::File(*index),
            };
            rows.push((depth, row));
        });
        rows
    }

    pub fn find(&mut self, query: &SearchQuery) -> bool {
        let rows = self.build_rows(&HashSet::new());
        let current = self.rows.get(self.cursor);
        let cursor = current.and_then(|row| rows.iter().position(|candidate| candidate == row));
        let Some(index) = query.find(cursor.unwrap_or(usize::MAX), rows.len(), |index| {
            self.matches(query, &rows[index].1)
        }) else {
            return false;
        };
        for ancestor in tree::ancestors(&rows, index) {
            if let Row::Folder(path) = ancestor {
                self.collapsed.remove(path);
            }
        }
        self.rebuild();
        let cursor = self
            .rows
            .iter()
            .position(|row| row == &rows[index])
            .unwrap_or(self.cursor);
        self.cursor = cursor;
        self.details_scroll.set(0);
        true
    }

    pub fn open_triage(&mut self) -> bool {
        if self.failed == 0 || self.error.is_some() || self.triage.is_some() {
            return false;
        }
        self.triage = Some(crate::triage::Triage::new(&self.files));
        true
    }

    pub fn has_failures(&self) -> bool {
        self.failed != 0 && self.error.is_none()
    }

    pub fn start_triage_batch(
        &mut self,
        app: &tagwise_app::App,
        library: &tagwise_app::RegisteredLibrary,
    ) -> Option<std::io::Result<tagwise_app::TriageBatchWorker>> {
        self.triage.as_mut()?.state.start_batch(app, library)
    }

    pub fn report_triage_batch(
        &mut self,
        result: anyhow::Result<tagwise_app::TriageBatchReport>,
    ) -> bool {
        self.triage.as_mut().is_some_and(|triage| {
            triage.reset_details_scroll();
            triage.state.report_batch(result)
        })
    }

    pub fn confirm_triage_repair(
        &mut self,
        app: &tagwise_app::App,
        library: &tagwise_app::RegisteredLibrary,
    ) -> Option<bool> {
        let triage = self.triage.as_mut()?;
        let repaired = triage.state.confirm_repair(app, library)?;
        triage.reset_details_scroll();
        Some(match repaired {
            Ok(()) => true,
            Err(error) => {
                crate::notifications::error(format!("Repair failed: {error:#}"));
                false
            }
        })
    }

    pub fn triage_confirming(&self) -> bool {
        self.triage
            .as_ref()
            .is_some_and(|triage| triage.state.confirming())
    }

    pub fn triage_confirmation(&self, theme: &Theme) -> Option<Text<'static>> {
        self.triage.as_ref()?.confirmation(theme)
    }

    pub fn triage_progress_ratio(&self) -> Option<f64> {
        self.triage.as_ref()?.state.progress_ratio()
    }

    pub fn triage_message(&self) -> Option<&str> {
        self.triage.as_ref()?.state.message()
    }

    pub fn triage_open(&self) -> bool {
        self.triage.is_some()
    }

    pub fn close_triage(&mut self) -> bool {
        let Some(triage) = &mut self.triage else {
            return false;
        };
        if !triage.back() {
            self.triage = None;
        }
        true
    }

    pub fn take_assistant_references(&mut self) -> Vec<tagwise_app::AssistantReference> {
        let selected = std::mem::take(&mut self.attached_tracks);
        self.files
            .iter()
            .filter(|(file, _)| selected.contains(&file.id))
            .map(|(file, _)| tagwise_app::AssistantReference::Track {
                id: file.id.clone(),
            })
            .collect()
    }

    fn selected_track(&self) -> Option<&IndexedFile> {
        let (_, Row::File(index)) = self.rows.get(self.cursor)? else {
            return None;
        };
        Some(&self.files[*index].0)
    }

    pub fn can_edit_tags(&self) -> bool {
        self.error.is_none()
            && self.triage.is_none()
            && self
                .selected_track()
                .is_some_and(|file| !file.missing && file.scan_error.is_none())
    }

    pub fn open_tag_editor(&mut self) {
        if self.can_edit_tags() {
            self.tag_undo = Undo::default();
            let file = self.selected_track().unwrap();
            let editor = MetadataEditor::for_track(&file.metadata.tags, &file.path);
            self.draft = Some(editor.operation());
            self.editor = Some(editor);
        }
    }

    pub fn editing_tags(&self) -> bool {
        self.editor.is_some()
    }

    pub fn tag_editor_typing(&self) -> bool {
        self.editor.as_ref().is_some_and(|editor| editor.typing())
    }

    pub fn tag_editor_shortcuts(&self) -> Option<&'static str> {
        self.editor.as_ref().map(|editor| {
            if editor.typing() {
                editor.shortcuts()
            } else {
                "s Save tags  ·  Esc Cancel  ·  ↑↓ j/k Move  ·  Enter Edit value  ·  f Edit field  ·  n Add field  ·  + Add value  ·  dd/Delete Remove row  ·  u/R Undo/redo"
            }
        })
    }

    pub fn edit_tags(&mut self, key: KeyCode, app: &App) -> Option<crate::apply::Apply> {
        let editor = self.editor.as_mut()?;
        if !editor.typing()
            && let Some(direction) = Direction::from_key(key)
        {
            if let Some((_, restore)) = self.tag_undo.change(direction) {
                self.editor = editor.refreshed(restore);
                self.draft = Some(restore.clone());
                self.tag_undo.complete(direction);
            }
            return None;
        }
        if editor.typing() || !matches!(key, KeyCode::Esc | KeyCode::Char('s')) {
            match editor.key(key) {
                Ok(Some(after)) => {
                    let before = self.draft.replace(after.clone()).unwrap();
                    self.tag_undo.record(before, after);
                }
                Ok(None) => {}
                Err(error) => crate::notifications::error(error),
            }
            return None;
        }
        self.editor = None;
        let draft = self.draft.take().unwrap();
        if key == KeyCode::Esc {
            return None;
        }
        let OperationKind::UpdateTags { mut tags } = draft else {
            unreachable!("track editor only edits tags");
        };
        let file = self.selected_track().unwrap();
        for field in file.metadata.tags.keys() {
            tags.entry(field.clone()).or_default();
        }
        tags.retain(|field, values| match file.metadata.tags.get(field) {
            Some(original) => original != values,
            None => !values.is_empty(),
        });
        if tags.is_empty() {
            return None;
        }
        Some(crate::apply::Apply::tag_edit(app, file.clone(), tags))
    }

    pub fn key(&mut self, key: KeyCode) {
        if let Some(triage) = &mut self.triage {
            triage.key(key);
            return;
        }
        match key {
            KeyCode::Char(' ') => {
                let selected = match self.rows.get(self.cursor) {
                    Some((_, Row::File(index))) => tree::toggle_tracks(
                        &mut self.attached_tracks,
                        std::iter::once(&self.files[*index].0.id),
                    ),
                    Some((_, Row::Folder(path))) => tree::toggle_tracks(
                        &mut self.attached_tracks,
                        self.tree
                            .files_in(path)
                            .map(|&index| &self.files[index].0.id),
                    ),
                    None => false,
                };
                if selected
                    && let Some(next) =
                        crate::list::navigate(self.cursor, KeyCode::Down, self.rows.len())
                {
                    self.select(next);
                }
                return;
            }
            KeyCode::PageUp => {
                self.details_scroll
                    .set(self.details_scroll.get().saturating_sub(1));
                return;
            }
            KeyCode::PageDown => {
                self.details_scroll
                    .set(self.details_scroll.get().saturating_add(1));
                return;
            }
            _ => {}
        }
        if let KeyCode::Char(key @ ('-' | '+')) = key {
            let collapse = key == '-';
            if let Some(depth) = tree::branch_level(&self.rows, collapse, |row| match row {
                Row::Folder(path) => Some(self.collapsed.contains(path)),
                Row::File(_) => None,
            }) {
                if collapse {
                    self.cursor = tree::level_cursor(&self.rows, self.cursor, depth);
                }
                let focused = self.rows[self.cursor].1.clone();
                for (level, row) in &self.rows {
                    if *level == depth
                        && let Row::Folder(path) = row
                    {
                        tree::update_branch(KeyCode::Char(key), path, &mut self.collapsed);
                    }
                }
                self.rebuild();
                self.cursor = self
                    .rows
                    .iter()
                    .position(|(_, row)| *row == focused)
                    .unwrap_or(0);
                self.details_scroll.set(0);
            }
            return;
        }
        let key = crate::shortcuts::horizontal_key(key);
        if matches!(key, KeyCode::Left | KeyCode::Right)
            && let Some((_, row)) = self.rows.get(self.cursor)
        {
            if let Row::Folder(path) = row
                && tree::update_branch(key, path, &mut self.collapsed)
            {
                self.rebuild();
            } else if key == KeyCode::Left
                && let Some(parent) = tree::parent(&self.rows, self.cursor)
            {
                self.select(parent);
            }
            return;
        }
        if let Some(cursor) = crate::list::navigate(self.cursor, key, self.rows.len()) {
            self.select(cursor);
        }
    }

    fn select(&mut self, cursor: usize) {
        if self.cursor != cursor {
            self.cursor = cursor;
            self.details_scroll.set(0);
        }
    }

    fn matches(&self, query: &SearchQuery, row: &Row) -> bool {
        match row {
            Row::Folder(path) => query.matches(&[path]),
            Row::File(index) => {
                let file = &self.files[*index].0;
                let status = if file.missing {
                    "missing"
                } else if file.scan_error.is_some() {
                    "failed"
                } else {
                    ""
                };
                query.matches(&[&file.path, status])
            }
        }
    }

    pub fn draw_input(
        &self,
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        theme: &Theme,
    ) -> bool {
        use ratatui::widgets::Paragraph;
        let Some(editor) = self.editor.as_ref().filter(|editor| editor.typing()) else {
            return false;
        };
        let (fields, row) =
            editor.lines_with_input(usize::from(area.height.saturating_sub(1)), theme);
        let Some(row) = row else {
            return false;
        };
        let lines: Vec<_> = std::iter::once(self.editor_heading(theme))
            .chain(fields)
            .collect();
        frame.render_widget(Paragraph::new(lines).style(theme.text), area);
        editor.draw_input(
            frame,
            ratatui::layout::Rect {
                y: area.y + 1 + row as u16,
                height: 1,
                ..area
            },
            theme,
        );
        true
    }

    pub fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        if let Some(triage) = &self.triage {
            return triage.view(height, theme);
        }
        if let Some(editor) = &self.editor {
            let mut lines = vec![self.editor_heading(theme)];
            lines.extend(editor.lines(0, usize::from(height).saturating_sub(lines.len()), theme));
            return Text::from(lines);
        }
        self.render(height, theme, &self.rows, self.cursor, None)
    }

    fn editor_heading(&self, theme: &Theme) -> Line<'static> {
        Line::styled(
            self.selected_track()
                .unwrap()
                .path
                .escape_debug()
                .to_string(),
            theme.heading,
        )
    }

    pub fn filter(&self, height: u16, theme: &Theme, query: &SearchQuery) -> Text<'static> {
        let mut filtered = self.filtered.borrow_mut();
        if filtered
            .as_ref()
            .is_none_or(|cached| cached.query != *query)
        {
            let rows = tree::filter(self.build_rows(&HashSet::new()), |row| {
                self.matches(query, row)
            });
            *filtered = Some(FilteredRows {
                query: query.clone(),
                rows,
            });
        }
        let rows = &filtered.as_ref().expect("filter cache populated").rows;
        self.render(height, theme, rows, 0, Some(query))
    }

    fn render(
        &self,
        height: u16,
        theme: &Theme,
        rows: &[(usize, Row)],
        cursor: usize,
        query: Option<&SearchQuery>,
    ) -> Text<'static> {
        let filtering = query.is_some();
        if self.error.is_some() {
            return Text::default();
        }
        let mut lines = vec![
            Line::styled(
                format!("Folder: {}", self.root.escape_debug()),
                theme.heading,
            ),
            Line::from(vec![
                Span::styled(
                    format!("{} indexed", self.files.len() - self.missing - self.failed),
                    theme.success,
                ),
                Span::styled("  ·  ", theme.muted),
                Span::styled(
                    format!("{} missing", self.missing),
                    if self.missing == 0 {
                        theme.muted
                    } else {
                        theme.warning
                    },
                ),
                Span::styled("  ·  ", theme.muted),
                Span::styled(
                    format!("{} failed", self.failed),
                    if self.failed == 0 {
                        theme.muted
                    } else {
                        theme.danger
                    },
                ),
            ]),
        ];
        if filtering && rows.is_empty() {
            lines.push(Line::styled("No matches", theme.warning));
        } else if self.files.is_empty() {
            lines.push(crate::components::Status::Muted.line("No indexed files yet", theme));
        }
        let count = usize::from(height).saturating_sub(lines.len());
        let visible = if filtering {
            crate::list::Viewport::default().visible(rows, cursor, count)
        } else {
            self.viewport.visible(rows, cursor, count)
        };
        for (index, (depth, row)) in visible {
            let content = match row {
                Row::Folder(path) => tree::folder_label(
                    tree::name(path),
                    !filtering && self.collapsed.contains(path),
                    "/",
                    theme,
                ),
                Row::File(index) => {
                    let (file, _) = &self.files[*index];
                    let mut spans = vec![Span::styled(
                        format!("  {}", tree::name(&file.path).escape_debug()),
                        theme.file,
                    )];
                    if file.missing {
                        spans.push(Span::styled(" [missing]", theme.warning));
                    } else if file.scan_error.is_some() {
                        spans.push(Span::styled(" [failed]", theme.danger));
                    }
                    spans
                }
            };
            let marked = !self.attached_tracks.is_empty()
                && match row {
                    Row::File(file) => self.attached_tracks.contains(&self.files[*file].0.id),
                    Row::Folder(path) => self
                        .tree
                        .files_in(path)
                        .all(|&file| self.attached_tracks.contains(&self.files[file].0.id)),
                };
            let line = theme.tree_row(
                *depth,
                !filtering && index == cursor,
                query.is_some_and(|query| self.matches(query, row)),
                content,
            );
            lines.push(theme.mark_row(line, marked, !filtering && index == cursor));
        }
        Text::from(lines)
    }

    pub fn inspector(
        &self,
        area: ratatui::layout::Rect,
        theme: &Theme,
    ) -> ratatui::widgets::Paragraph<'static> {
        if let Some(triage) = &self.triage {
            return triage.inspector(area, theme);
        }
        crate::components::scrollable_inspector(
            self.details(theme),
            theme,
            area,
            &self.details_scroll,
        )
    }

    fn details(&self, theme: &Theme) -> Text<'static> {
        let (file, artwork_count) = match self.rows.get(self.cursor) {
            Some((_, Row::File(index))) => &self.files[*index],
            Some((_, Row::Folder(path))) => return Text::raw(format!("{}/", path.escape_debug())),
            None => {
                return Text::raw("File details appear here when the library has indexed files.");
            }
        };
        let mut lines = vec![
            Line::raw(file.path.escape_debug().to_string()),
            Line::styled(
                format!("{} bytes  ·  {} artwork", file.state.size, artwork_count),
                theme.muted,
            ),
        ];
        if let Some(error) = &file.scan_error {
            lines.push(Line::styled(
                format!("Scan error: {}", error.escape_debug()),
                theme.danger,
            ));
        }
        lines.extend(crate::components::inspector_tags(
            &file.metadata.tags,
            theme,
        ));
        Text::from(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_index_handles_navigation_and_failed_reads() {
        let mut conn = tagwise_database::open_in_memory().unwrap();
        let library = tagwise_database::LibraryService::new(&mut conn)
            .register("music", "Music", Path::new("."), "2026-01-01")
            .unwrap();
        let mut app = crate::test_app(conn);
        let mut overview = Overview::from_index(app.library_index(library.clone()));
        overview.key(KeyCode::Down);
        overview.key(KeyCode::End);
        assert_eq!(overview.cursor, 0);
        assert_eq!(
            overview
                .view(8, &Theme::default())
                .lines
                .last()
                .unwrap()
                .to_string(),
            "No indexed files yet"
        );

        app.remove_library(&library.id).unwrap();
        let overview = Overview::from_index(app.library_index(library.clone()));
        assert!(overview.error.is_some());
        assert!(overview.view(8, &Theme::default()).lines.is_empty());
    }

    #[test]
    fn tag_rows_stay_sorted_after_adding_and_restoring_fields() {
        let mut conn = tagwise_database::open_in_memory().unwrap();
        let library = tagwise_database::LibraryService::new(&mut conn)
            .register("music", "Music", Path::new("."), "2026-01-01")
            .unwrap();
        let app = crate::test_app(conn);
        let mut overview = Overview::from_index(app.library_index(library));
        let tags = [
            ("artist".into(), vec!["Artist".into()]),
            ("title".into(), vec!["Title".into()]),
            ("tracknumber".into(), vec!["1".into()]),
        ]
        .into_iter()
        .collect();
        let editor = MetadataEditor::for_track(&tags, "track.mp3");
        overview.draft = Some(editor.operation());
        overview.editor = Some(editor);

        for key in [
            KeyCode::Char('n'),
            KeyCode::Char('a'),
            KeyCode::Char('l'),
            KeyCode::Char('b'),
            KeyCode::Enter,
            KeyCode::Delete,
        ] {
            overview.edit_tags(key, &app);
        }
        let rows = |overview: &Overview| {
            overview
                .editor
                .as_ref()
                .unwrap()
                .lines(0, 8, &Theme::default())
                .into_iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
        };
        assert!(rows(&overview)[0].contains("artist"));
        overview.edit_tags(KeyCode::Char('u'), &app);
        assert!(rows(&overview)[0].contains("album"));
        assert!(rows(&overview)[1].contains("artist"));
        overview.edit_tags(KeyCode::Char('R'), &app);
        assert!(rows(&overview)[0].contains("artist"));
    }

    #[test]
    fn page_keys_scroll_inspector_and_selection_resets_it() {
        let mut conn = tagwise_database::open_in_memory().unwrap();
        let library = tagwise_database::LibraryService::new(&mut conn)
            .register("music", "Music", Path::new("."), "2026-01-01")
            .unwrap();
        let app = crate::test_app(conn);
        let mut overview = Overview::from_index(app.library_index(library.clone()));
        let file = IndexedFile {
            id: "track".into(),
            library_id: library.id,
            path: "track.mp3".into(),
            missing: false,
            scan_error: None,
            state: tagwise_core::ExpectedFileState {
                size: 12,
                modified_unix_nanos: 0,
                content_hash: None,
                scan_stamp: None,
            },
            metadata: tagwise_core::MetadataSnapshot {
                tags: [("artist".into(), vec!["Example".into()])].into(),
                artwork: Vec::new(),
            },
        };
        overview.tree.push(&file.path, 0);
        overview.tree.push("track2.mp3", 1);
        let mut second_file = file.clone();
        second_file.path = "track2.mp3".into();
        second_file.id = "second".into();
        overview.files.push((file, 0));
        overview.files.push((second_file, 0));
        overview.rebuild();

        overview.key(KeyCode::PageDown);
        assert_eq!(overview.cursor, 0);
        assert_eq!(overview.details_scroll.get(), 1);
        overview.key(KeyCode::PageUp);
        assert_eq!(overview.details_scroll.get(), 0);
        overview.key(KeyCode::PageDown);
        overview.key(KeyCode::Down);
        assert_eq!(overview.cursor, 1);
        assert_eq!(overview.details_scroll.get(), 0);
        overview.key(KeyCode::PageUp);
        assert_eq!(overview.details_scroll.get(), 0);

        // Selecting a collapsed folder captures all indexed descendants and moves one row down.
        overview.files[0].0.path = "Album/Disc/track.mp3".into();
        overview.tree = Tree::default();
        for (index, (file, _)) in overview.files.iter().enumerate() {
            overview.tree.push(&file.path, index);
        }
        overview.collapsed.insert("Album".into());
        overview.rebuild();
        overview.key(KeyCode::Home);
        overview.key(KeyCode::Char(' '));
        assert_eq!(overview.cursor, 1);
        assert_eq!(
            overview.take_assistant_references(),
            [tagwise_app::AssistantReference::Track { id: "track".into() }]
        );
        assert!(overview.take_assistant_references().is_empty());
    }

    use std::path::Path;
}
