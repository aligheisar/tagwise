use std::collections::HashSet;

use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use rusqlite::Connection;
use tagwise_core::IndexedFile;
use tagwise_database::{RegisteredLibrary, indexed_file_summaries};

use crate::{
    theme::Theme,
    tree::{self, Entry, Tree},
};

#[derive(PartialEq, Eq)]
enum Row {
    Folder(String),
    File(usize),
}

pub struct Overview {
    root: String,
    files: Vec<(IndexedFile, usize)>,
    missing: usize,
    tree: Tree<usize>,
    rows: Vec<(usize, Row)>,
    collapsed: HashSet<String>,
    cursor: usize,
    viewport: crate::list::Viewport,
    error: Option<String>,
}

impl Overview {
    pub fn load(conn: &Connection, library: &RegisteredLibrary) -> Self {
        let (files, error) = match indexed_file_summaries(conn, &library.id) {
            Ok(files) => (files, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let missing = files.iter().filter(|(file, _)| file.missing).count();
        let mut tree = Tree::default();
        for (index, (file, _)) in files.iter().enumerate() {
            tree.push(&file.path, index);
        }
        let mut overview = Self {
            root: library.root.clone(),
            files,
            missing,
            tree,
            rows: Vec::new(),
            collapsed: HashSet::new(),
            cursor: 0,
            viewport: crate::list::Viewport::default(),
            error,
        };
        overview.rebuild();
        overview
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

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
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
        self.cursor = self
            .rows
            .iter()
            .position(|row| row == &rows[index])
            .unwrap_or(self.cursor);
        true
    }

    pub fn key(&mut self, key: KeyCode) {
        let key = tree::navigation_key(key);
        if matches!(key, KeyCode::Left | KeyCode::Right | KeyCode::Enter)
            && let Some((_, row)) = self.rows.get(self.cursor)
        {
            if let Row::Folder(path) = row
                && tree::update_branch(key, path, &mut self.collapsed)
            {
                self.rebuild();
            } else if key == KeyCode::Left
                && let Some(parent) = tree::parent(&self.rows, self.cursor)
            {
                self.cursor = parent;
            }
            return;
        }
        if let Some(cursor) = crate::list::navigate(self.cursor, key, self.rows.len()) {
            self.cursor = cursor;
        }
    }

    fn matches(&self, query: &crate::components::SearchQuery, row: &Row) -> bool {
        let path = match row {
            Row::Folder(path) => path,
            Row::File(index) => &self.files[*index].0.path,
        };
        query.matches(&[path])
    }

    pub fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        self.render(height, theme, &self.rows, self.cursor, None)
    }

    pub fn filter(
        &self,
        height: u16,
        theme: &Theme,
        query: &crate::components::SearchQuery,
    ) -> Text<'static> {
        let rows = tree::filter(self.build_rows(&HashSet::new()), |row| {
            self.matches(query, row)
        });
        self.render(height, theme, &rows, 0, Some(query))
    }

    fn render(
        &self,
        height: u16,
        theme: &Theme,
        rows: &[(usize, Row)],
        cursor: usize,
        query: Option<&crate::components::SearchQuery>,
    ) -> Text<'static> {
        let filtering = query.is_some();
        if let Some(error) = &self.error {
            return Text::from(vec![
                Line::styled("Could not load library index", theme.danger),
                Line::styled(error.escape_debug().to_string(), theme.danger),
            ]);
        }
        let mut lines = vec![
            Line::styled(
                format!("Folder: {}", self.root.escape_debug()),
                theme.heading,
            ),
            Line::from(vec![
                Span::styled(
                    format!("{} indexed", self.files.len() - self.missing),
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
                Row::Folder(path) => vec![tree::folder_label(
                    tree::name(path),
                    !filtering && self.collapsed.contains(path),
                    "/",
                    theme,
                )],
                Row::File(index) => {
                    let (file, _) = &self.files[*index];
                    let mut spans = vec![Span::styled(
                        format!("  {}", tree::name(&file.path).escape_debug()),
                        theme.file,
                    )];
                    if file.missing {
                        spans.push(Span::styled(" [missing]", theme.warning));
                    }
                    spans
                }
            };
            let mut line = theme.list_row(*depth, !filtering && index == cursor, content);
            if query.is_some_and(|query| self.matches(query, row)) {
                line.style = line.style.patch(theme.search_match);
            }
            lines.push(line);
        }
        Text::from(lines)
    }

    pub fn inspector(&self) -> Text<'static> {
        let (file, artwork_count) = match self.rows.get(self.cursor) {
            Some((_, Row::File(index))) => &self.files[*index],
            Some((_, Row::Folder(path))) => return Text::from(format!("{}/", path.escape_debug())),
            None => {
                return Text::from("File details appear here when the library has indexed files.");
            }
        };
        let mut lines = vec![
            file.path.escape_debug().to_string(),
            format!("{} bytes  ·  {} artwork", file.state.size, artwork_count),
        ];
        for (key, values) in &file.metadata.tags {
            lines.push(format!(
                "{}: {}",
                key.escape_debug(),
                values.join(", ").escape_debug()
            ));
        }
        Text::from(lines.join("\n"))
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
        let mut overview = Overview::load(&conn, &library);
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

        tagwise_database::LibraryService::new(&mut conn)
            .remove(&library.id)
            .unwrap();
        let overview = Overview::load(&conn, &library);
        assert!(overview.error.is_some());
        assert_eq!(
            overview.view(8, &Theme::default()).lines[0].to_string(),
            "Could not load library index"
        );
    }

    use std::path::Path;
}
