use crossterm::event::KeyCode;
use ratatui::text::Text;
use rusqlite::Connection;
use tagwise_core::IndexedFile;
use tagwise_database::{RegisteredLibrary, indexed_files};

pub struct Overview {
    root: String,
    files: Vec<IndexedFile>,
    missing: usize,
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
        Self {
            root: library.root.clone(),
            files,
            missing,
            cursor: 0,
            error,
        }
    }

    pub fn key(&mut self, key: KeyCode) {
        let last = self.files.len().saturating_sub(1);
        self.cursor = match key {
            KeyCode::Up | KeyCode::Char('k') => self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => (self.cursor + 1).min(last),
            KeyCode::Home => 0,
            KeyCode::End => last,
            _ => self.cursor,
        };
    }

    pub fn view(&self, height: u16) -> Text<'static> {
        if let Some(error) = &self.error {
            return Text::from(format!("Could not load library index\n{error}"));
        }
        let mut lines = vec![
            format!("Folder: {}", self.root.escape_debug()),
            format!(
                "{} indexed  ·  {} missing",
                self.files.len() - self.missing,
                self.missing
            ),
        ];
        if self.files.is_empty() {
            lines.push("No indexed files yet".into());
        }
        let count = usize::from(height).saturating_sub(lines.len());
        let start = (self.cursor + 1).saturating_sub(count);
        for (index, file) in self.files.iter().enumerate().skip(start).take(count) {
            let marker = if index == self.cursor { ">" } else { " " };
            let status = if file.missing { " [missing]" } else { "" };
            lines.push(format!("{marker} {status} {}", file.path.escape_debug()));
        }
        Text::from(lines.join("\n"))
    }

    pub fn inspector(&self) -> Text<'static> {
        let Some(file) = self.files.get(self.cursor) else {
            return Text::from("File details appear here when the library has indexed files.");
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
            overview.view(8).lines.last().unwrap().to_string(),
            "No indexed files yet"
        );

        tagwise_database::LibraryService::new(&mut conn)
            .remove(&library.id)
            .unwrap();
        let overview = Overview::load(&conn, &library);
        assert!(overview.error.is_some());
        assert_eq!(
            overview.view(8).lines[0].to_string(),
            "Could not load library index"
        );
    }

    use std::path::Path;
}
