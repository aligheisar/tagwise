use std::path::Path;

use crossterm::event::KeyCode;
use ratatui::text::Text;
use rusqlite::Connection;
use tagwise_database::{LibraryService, RegisteredLibrary};

pub enum Action {
    Stay,
    Producers,
    Overview,
    Quit,
}

pub struct Welcome {
    libraries: Vec<RegisteredLibrary>,
    selected: Option<String>,
    cursor: usize,
    input: Option<String>,
    message: String,
}

impl Welcome {
    pub fn new(conn: &mut Connection, folder: Option<&Path>) -> anyhow::Result<Self> {
        let mut service = LibraryService::new(conn);
        let mut message = String::new();
        if let Some(folder) = folder
            && let Err(error) = service.open_folder(folder)
        {
            message = format!("Could not open {}: {error}", folder.display());
        }
        let mut screen = Self {
            libraries: Vec::new(),
            selected: None,
            cursor: 0,
            input: None,
            message,
        };
        screen.reload(&service)?;
        Ok(screen)
    }

    fn reload(&mut self, service: &LibraryService<'_>) -> anyhow::Result<()> {
        self.libraries = service.list()?;
        self.selected = service.selected()?.map(|library| library.id);
        self.cursor = self
            .libraries
            .iter()
            .position(|library| Some(&library.id) == self.selected.as_ref())
            .unwrap_or_default();
        Ok(())
    }

    pub fn key(&mut self, key: KeyCode, conn: &mut Connection) -> Action {
        let mut service = LibraryService::new(conn);
        if let Some(input) = &mut self.input {
            match key {
                KeyCode::Esc => {
                    self.input = None;
                    self.message.clear();
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(character) => input.push(character),
                KeyCode::Enter => {
                    let result = service.open_folder(Path::new(input));
                    match result
                        .map_err(anyhow::Error::from)
                        .and_then(|_| self.reload(&service))
                    {
                        Ok(()) => {
                            self.input = None;
                            self.message.clear();
                            return Action::Overview;
                        }
                        Err(error) => self.message = format!("Could not open folder: {error}"),
                    }
                }
                _ => {}
            }
            return Action::Stay;
        }

        match key {
            KeyCode::Esc | KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char('p') => return Action::Producers,
            KeyCode::Tab | KeyCode::Char('a') => {
                self.input = Some(String::new());
                self.message.clear();
            }
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(self.libraries.len().saturating_sub(1));
            }
            KeyCode::Enter => {
                if let Some(library) = self.libraries.get(self.cursor) {
                    match service.select(&library.id) {
                        Ok(()) => {
                            self.selected = Some(library.id.clone());
                            self.message.clear();
                            return Action::Overview;
                        }
                        Err(error) => self.message = format!("Could not select library: {error}"),
                    }
                }
            }
            _ => {}
        }
        Action::Stay
    }

    pub fn active_library(&self) -> Option<&RegisteredLibrary> {
        self.libraries
            .iter()
            .find(|library| Some(&library.id) == self.selected.as_ref())
    }

    pub fn inspector(&self) -> Text<'static> {
        let Some(library) = self.libraries.get(self.cursor) else {
            return Text::from("Add a folder to register a library.");
        };
        let status = if Some(&library.id) == self.selected.as_ref() {
            "Active library"
        } else {
            "Enter to make active"
        };
        Text::from(format!(
            "{}\n{status}\n\nFolder\n{}",
            library.name.escape_debug(),
            library.root.escape_debug()
        ))
    }

    pub fn editing(&self) -> bool {
        self.input.is_some()
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.input.is_some() {
            "Enter Open folder  ·  Esc Cancel"
        } else {
            "↑↓ j/k Move  ·  Enter Open  ·  a/Tab Add folder  ·  p Producers  ·  , Settings  ·  q Quit"
        }
    }

    pub fn view(&self, height: u16) -> Text<'static> {
        let mut lines = vec!["TagWise · Welcome".into()];
        if let Some(input) = &self.input {
            lines.push(format!("Library folder: {input}"));
        }
        if !self.message.is_empty() {
            lines.push(self.message.clone());
        }
        if self.libraries.is_empty() {
            lines.push("No libraries registered".into());
        } else {
            let count = usize::from(height).saturating_sub(lines.len()).max(1);
            let start = (self.cursor + 1).saturating_sub(count);
            for (index, library) in self.libraries.iter().enumerate().skip(start).take(count) {
                let cursor = if index == self.cursor { ">" } else { " " };
                let active = if Some(&library.id) == self.selected.as_ref() {
                    " [selected]"
                } else {
                    ""
                };
                lines.push(format!(
                    "{cursor} {}{active} · {}",
                    library.name.escape_debug(),
                    library.root.escape_debug()
                ));
            }
        }
        Text::from(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_screen_handles_navigation_and_cancels_invalid_folder() {
        let mut conn = tagwise_database::open_in_memory().unwrap();
        let mut screen = Welcome::new(&mut conn, None).unwrap();
        assert_eq!(
            screen.view(10).lines.last().unwrap().to_string(),
            "No libraries registered"
        );
        screen.key(KeyCode::Down, &mut conn);
        screen.key(KeyCode::Enter, &mut conn);
        assert!(screen.selected.is_none());

        screen.key(KeyCode::Tab, &mut conn);
        screen.key(KeyCode::Enter, &mut conn);
        assert_eq!(screen.input.as_deref(), Some(""));
        assert!(screen.message.contains("Could not open folder"));
        assert!(matches!(screen.key(KeyCode::Esc, &mut conn), Action::Stay));
        assert!(screen.input.is_none());
        assert!(screen.message.is_empty());
        assert!(matches!(screen.key(KeyCode::Esc, &mut conn), Action::Quit));
    }
}
