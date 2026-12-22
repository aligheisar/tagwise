use std::collections::HashSet;

use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use rusqlite::Connection;
use tagwise_core::IndexedFile;
use tagwise_database::{RegisteredLibrary, indexed_files};

use crate::{
    theme::Theme,
    tree::{self, Entry, Tree},
};

enum Row {
    Folder(String),
    File(usize),
}

pub struct Overview {
    root: String,
    files: Vec<IndexedFile>,
    missing: usize,
    tree: Tree<usize>,
    rows: Vec<(usize, Row)>,
    collapsed: HashSet<String>,
    cursor: usize,
    error: Option<String>,
}

impl Overview {
    pub fn load(conn: &Connection, library: &RegisteredLibrary) -> Self {
        let (files, error) = match indexed_files(conn, &library.id) {
            Ok(files) => (files, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let missing = files.iter().filter(|file| file.missing).count();
        let mut tree = Tree::default();
        for (index, file) in files.iter().enumerate() {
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
            error,
        };
        overview.rebuild();
        overview
    }

    fn rebuild(&mut self) {
        self.rows.clear();
        self.tree.visit(&self.collapsed, |depth, entry| {
            let row = match entry {
                Entry::Folder(path) => Row::Folder(path.into()),
                Entry::File(index) => Row::File(*index),
            };
            self.rows.push((depth, row));
        });
    }

    pub fn key(&mut self, key: KeyCode) {
        let key = tree::navigation_key(key);
        if matches!(key, KeyCode::Left | KeyCode::Right | KeyCode::Enter)
            && let Some((depth, row)) = self.rows.get(self.cursor)
        {
            if let Row::Folder(path) = row {
                let collapsed = self.collapsed.contains(path);
                if key != KeyCode::Right && !collapsed {
                    self.collapsed.insert(path.clone());
                    self.rebuild();
                    return;
                }
                if key != KeyCode::Left && collapsed {
                    self.collapsed.remove(path);
                    self.rebuild();
                    return;
                }
            }
            if key == KeyCode::Left
                && let Some(parent) = self.rows[..self.cursor]
                    .iter()
                    .rposition(|(parent, _)| parent < depth)
            {
                self.cursor = parent;
            }
            return;
        }
        let last = self.rows.len().saturating_sub(1);
        self.cursor = match key {
            KeyCode::Up | KeyCode::Char('k') => self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => (self.cursor + 1).min(last),
            _ => crate::list::edge(key, self.rows.len()).unwrap_or(self.cursor),
        };
    }

    pub fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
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
        if self.files.is_empty() {
            lines.push(Line::styled("No indexed files yet", theme.muted));
        }
        let count = usize::from(height).saturating_sub(lines.len());
        let start = (self.cursor + 1).saturating_sub(count);
        for (index, (depth, row)) in self.rows.iter().enumerate().skip(start).take(count) {
            let content = match row {
                Row::Folder(path) => vec![Span::styled(
                    format!(
                        "{} {}/",
                        tree::branch(self.collapsed.contains(path)),
                        tree::name(path).escape_debug()
                    ),
                    theme.folder,
                )],
                Row::File(index) => {
                    let file = &self.files[*index];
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
            lines.push(theme.list_row(*depth, index == self.cursor, content));
        }
        Text::from(lines)
    }

    pub fn inspector(&self) -> Text<'static> {
        let file = match self.rows.get(self.cursor) {
            Some((_, Row::File(index))) => &self.files[*index],
            Some((_, Row::Folder(path))) => return Text::from(format!("{}/", path.escape_debug())),
            None => {
                return Text::from("File details appear here when the library has indexed files.");
            }
        };
        let mut lines = vec![
            file.path.escape_debug().to_string(),
            format!(
                "{} bytes  ·  {} artwork",
                file.state.size,
                file.metadata.artwork.len()
            ),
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
