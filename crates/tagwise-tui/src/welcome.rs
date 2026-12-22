use std::{
    fs,
    path::{Path, PathBuf},
};

use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use rusqlite::Connection;
use tagwise_database::{LibraryService, RegisteredLibrary};

pub enum Action {
    Stay,
    Producers,
    Overview,
    Scan,
    Import,
    Quit,
}

pub struct Welcome {
    libraries: Vec<RegisteredLibrary>,
    selected: Option<String>,
    cursor: usize,
    input: Option<String>,
    message: String,
    startup: Option<String>,
    removing: bool,
}

impl Welcome {
    pub fn new(conn: &mut Connection, folder: Option<&Path>) -> anyhow::Result<Self> {
        let mut service = LibraryService::new(conn);
        let mut message = String::new();
        let startup = folder.and_then(|folder| match service.open_folder(folder) {
            Ok(library) => Some(library.id),
            Err(error) => {
                message = format!("Could not open {}: {error}", folder.display());
                None
            }
        });
        let mut screen = Self {
            libraries: Vec::new(),
            selected: None,
            cursor: 0,
            input: None,
            message,
            startup,
            removing: false,
        };
        screen.reload(&service)?;
        Ok(screen)
    }

    pub fn startup_library(&mut self) -> Option<String> {
        self.startup.take()
    }

    pub fn imported(&mut self, conn: &mut Connection, result: anyhow::Result<String>) {
        self.message = match result.and_then(|message| {
            self.reload(&LibraryService::new(conn))?;
            Ok(message)
        }) {
            Ok(message) => message,
            Err(error) => error.to_string(),
        };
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
        if self.removing {
            match key {
                KeyCode::Esc => {
                    self.removing = false;
                    self.message.clear();
                }
                KeyCode::Enter => {
                    self.removing = false;
                    if let Some(library) = self.libraries.get(self.cursor) {
                        let result = service
                            .remove(&library.id)
                            .map_err(anyhow::Error::from)
                            .and_then(|_| self.reload(&service));
                        self.message = match result {
                            Ok(()) => "Library removed".into(),
                            Err(error) => format!("Could not remove library: {error}"),
                        };
                    }
                }
                _ => {}
            }
            return Action::Stay;
        }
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
                KeyCode::Tab => {
                    if let Some(path) = completions(input).first() {
                        *input = format!("{path}{}", std::path::MAIN_SEPARATOR);
                    }
                }
                KeyCode::Enter => {
                    let typed = expand_home(input);
                    let path = if typed.is_dir() || input.is_empty() {
                        typed
                    } else {
                        match completions(input).as_slice() {
                            [only] => PathBuf::from(only),
                            _ => typed,
                        }
                    };
                    let result = service.open_folder(&path);
                    match result
                        .map_err(anyhow::Error::from)
                        .and_then(|_| self.reload(&service))
                    {
                        Ok(()) => {
                            self.input = None;
                            self.message.clear();
                            return Action::Scan;
                        }
                        Err(error) => self.message = format!("Could not open folder: {error}"),
                    }
                }
                _ => {}
            }
            return Action::Stay;
        }

        if let Some(position) = crate::list::edge(key, self.libraries.len()) {
            self.cursor = position;
            return Action::Stay;
        }
        match key {
            KeyCode::Esc | KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char('p') => return Action::Producers,
            KeyCode::Char('m') => return Action::Import,
            KeyCode::Delete => {
                if let Some(library) = self.libraries.get(self.cursor) {
                    self.removing = true;
                    self.message = format!("Remove {} from TagWise?", library.name.escape_debug());
                }
            }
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
        self.input.is_some() || self.removing
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.removing {
            "Enter Remove library  ·  Esc Cancel"
        } else if self.input.is_some() {
            "Tab Complete folder  ·  Enter Scan  ·  Esc Cancel"
        } else {
            "↑↓ j/k Move  ·  Enter Open  ·  a/Tab Add folder  ·  Delete Remove  ·  m Import Bun cache  ·  p Producers  ·  , Settings  ·  q Quit"
        }
    }

    pub fn view(&self, height: u16, theme: &crate::theme::Theme) -> Text<'static> {
        let mut lines = vec!["TagWise · Welcome".into()];
        if let Some(input) = &self.input {
            lines.push(format!("Library folder: {}", input.escape_debug()));
            lines.extend(completions(input).into_iter().take(4).enumerate().map(
                |(index, path)| {
                    format!(
                        "{} {}",
                        if index == 0 { "Tab →" } else { "     " },
                        path.escape_debug()
                    )
                },
            ));
        }
        if !self.message.is_empty() {
            lines.push(self.message.clone());
        }
        let mut lines: Vec<Line> = lines.into_iter().map(Line::raw).collect();
        if self.libraries.is_empty() {
            lines.push(Line::raw("No libraries registered"));
        } else {
            let count = usize::from(height).saturating_sub(lines.len()).max(1);
            let start = (self.cursor + 1).saturating_sub(count);
            for (index, library) in self.libraries.iter().enumerate().skip(start).take(count) {
                let active = if Some(&library.id) == self.selected.as_ref() {
                    " [selected]"
                } else {
                    ""
                };
                lines.push(theme.list_row(
                    0,
                    index == self.cursor,
                    [
                        Span::raw(library.name.escape_debug().to_string()),
                        Span::styled(active, theme.success),
                        Span::styled(format!(" · {}", library.root.escape_debug()), theme.muted),
                    ],
                ));
            }
        }
        Text::from(lines)
    }
}

fn expand_home(input: &str) -> PathBuf {
    if let Some(rest) = input.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with(['/', std::path::MAIN_SEPARATOR]))
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]));
    }
    PathBuf::from(input)
}

fn completions(input: &str) -> Vec<String> {
    let path = expand_home(input);
    let at_directory =
        input.is_empty() || input == "~" || input.ends_with(['/', std::path::MAIN_SEPARATOR]);
    let (parent, prefix) = if at_directory {
        (path.as_path(), "")
    } else {
        (
            path.parent().unwrap_or(Path::new("")),
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(""),
        )
    };
    let directory = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let folded = prefix.to_lowercase();
    let mut matches: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            (name.to_lowercase().starts_with(&folded)
                && (prefix.starts_with('.') || !name.starts_with('.'))
                && entry.path().is_dir())
            .then(|| parent.join(name).into_os_string().into_string().ok())
            .flatten()
        })
        .collect();
    matches.sort();
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_screen_handles_navigation_and_cancels_invalid_folder() {
        let mut conn = tagwise_database::open_in_memory().unwrap();
        let mut screen = Welcome::new(&mut conn, None).unwrap();
        assert_eq!(
            screen
                .view(10, &crate::theme::Theme::default())
                .lines
                .last()
                .unwrap()
                .to_string(),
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
