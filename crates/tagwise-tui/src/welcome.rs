use crate::components::{InputKind, TextInput};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use rusqlite::Connection;
use tagwise_database::{LibraryService, RegisteredLibrary};

pub enum Action {
    Stay,
    Producers,
    History(String),
    Scan,
    Quit,
}

pub struct Welcome {
    libraries: Vec<RegisteredLibrary>,
    selected: Option<String>,
    unavailable: HashMap<String, &'static str>,
    cursor: usize,
    input: Option<TextInput>,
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
            unavailable: HashMap::new(),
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

    fn reload(&mut self, service: &LibraryService<'_>) -> anyhow::Result<()> {
        self.libraries = service.list()?;
        self.refresh_folders();
        self.selected = service.selected()?.map(|library| library.id);
        self.cursor = self
            .libraries
            .iter()
            .position(|library| Some(&library.id) == self.selected.as_ref())
            .unwrap_or_default();
        Ok(())
    }

    pub fn refresh_folders(&mut self) {
        self.unavailable = self
            .libraries
            .iter()
            .filter_map(|library| folder_status(library).map(|status| (library.id.clone(), status)))
            .collect();
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        let found = query.find(self.cursor, self.libraries.len(), |index| {
            let library = &self.libraries[index];
            query.matches(&[&library.name, &library.root])
        });
        if let Some(index) = found {
            self.cursor = index;
        }
        found.is_some()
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
                KeyCode::Delete => {}
                KeyCode::Tab => {
                    if let Some(path) = completions(input.value()).first() {
                        *input = TextInput::new(
                            format!("{path}{}", std::path::MAIN_SEPARATOR),
                            InputKind::Text,
                        );
                    }
                }
                KeyCode::Enter => {
                    let typed = expand_home(input.value());
                    let path = if typed.is_dir() || input.value().is_empty() {
                        typed
                    } else {
                        match completions(input.value()).as_slice() {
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
                _ => {
                    input.key(key);
                }
            }
            return Action::Stay;
        }

        if let Some(position) = crate::list::navigate(self.cursor, key, self.libraries.len()) {
            self.cursor = position;
            return Action::Stay;
        }
        match key {
            KeyCode::Esc | KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char('p') => return Action::Producers,
            KeyCode::Delete => {
                if let Some(library) = self.libraries.get(self.cursor) {
                    self.removing = true;
                    self.message = format!("Remove {} from TagWise?", library.name.escape_debug());
                }
            }
            KeyCode::Tab | KeyCode::Char('a') => {
                self.input = Some(TextInput::new(String::new(), InputKind::Text));
                self.message.clear();
            }

            KeyCode::Char('H') => {
                if let Some(library) = self.libraries.get(self.cursor) {
                    return Action::History(library.id.clone());
                }
            }
            KeyCode::Enter => {
                if let Some(library) = self.libraries.get(self.cursor) {
                    if let Some(status) = folder_status(library) {
                        self.unavailable.insert(library.id.clone(), status);
                        self.message = format!("Library folder {status}. Press H for history.");
                        return Action::Stay;
                    }
                    self.unavailable.remove(&library.id);
                    match service.select(&library.id) {
                        Ok(()) => {
                            self.selected = Some(library.id.clone());
                            self.message.clear();
                            return Action::Scan;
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
            .filter(|library| !self.unavailable.contains_key(&library.id))
    }

    pub fn inspector(&self) -> Text<'static> {
        let Some(library) = self.libraries.get(self.cursor) else {
            return Text::from("Add a folder to register a library.");
        };
        let status = if let Some(status) = self.unavailable.get(&library.id) {
            status
        } else if Some(&library.id) == self.selected.as_ref() {
            "Active library"
        } else {
            "Enter to make active"
        };
        Text::from(format!(
            "{}\n{status}\nFolder: {}",
            library.name.escape_debug(),
            library.root.escape_debug()
        ))
    }

    pub fn confirming(&self) -> bool {
        self.removing
    }

    pub fn typing(&self) -> bool {
        self.input.is_some()
    }

    pub fn editing(&self) -> bool {
        self.input.is_some() || self.removing
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.removing {
            "y OK  ·  n No"
        } else if self.input.is_some() {
            "Tab Complete folder  ·  Ctrl+Backspace/Ctrl+W Delete word  ·  Enter Scan  ·  Esc Cancel"
        } else {
            "↑↓ j/k Move  ·  Enter Open  ·  H History  ·  a/Tab Add folder  ·  dd/Delete Remove  ·  p Producers  ·  , Settings  ·  q Quit"
        }
    }

    pub fn confirmation(&self, theme: &crate::theme::Theme) -> Option<Text<'static>> {
        if self.removing {
            return Some(crate::components::confirmation(
                self.message.clone(),
                None,
                theme,
            ));
        }
        None
    }

    pub fn view(&self, height: u16, theme: &crate::theme::Theme) -> Text<'static> {
        let mut lines = Vec::new();
        if let Some(input) = &self.input {
            lines.push(Line::from_iter(
                std::iter::once(Span::styled("Library folder: ", theme.accent))
                    .chain(input.spans(theme)),
            ));
            lines.extend(
                completions(input.value())
                    .into_iter()
                    .take(4)
                    .enumerate()
                    .map(|(index, path)| {
                        Line::styled(
                            format!(
                                "{} {}",
                                if index == 0 { "Tab →" } else { "     " },
                                path.escape_debug()
                            ),
                            theme.muted,
                        )
                    }),
            );
        }
        if !self.removing && !self.message.is_empty() {
            lines.push(crate::components::Status::Muted.line(self.message.clone(), theme));
        }
        if self.libraries.is_empty() {
            lines.push(crate::components::Status::Muted.line("No libraries registered", theme));
        } else {
            let count = usize::from(height).saturating_sub(lines.len()).max(1);
            for (index, library) in crate::list::visible(&self.libraries, self.cursor, count) {
                let active = if Some(&library.id) == self.selected.as_ref() {
                    " [selected]"
                } else {
                    ""
                };
                lines.push(
                    theme.list_row(
                        0,
                        index == self.cursor,
                        [
                            Span::raw(library.name.escape_debug().to_string()),
                            Span::styled(active, theme.success),
                            Span::styled(
                                self.unavailable
                                    .get(&library.id)
                                    .map_or_else(String::new, |status| format!(" [{status}]")),
                                theme.warning,
                            ),
                        ],
                    ),
                );
            }
        }
        Text::from(lines)
    }
}

fn folder_status(library: &RegisteredLibrary) -> Option<&'static str> {
    match fs::symlink_metadata(&library.root) {
        Ok(metadata) if metadata.is_dir() => None,
        Ok(_) => Some("unavailable"),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Some("deleted")
        }
        Err(_) => Some("unavailable"),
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

    #[cfg(unix)]
    #[test]
    fn refresh_tracks_a_registered_folder_disappearing_and_returning() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("Music");
        let moved = directory.path().join("Moved");
        fs::create_dir(&root).unwrap();
        let mut conn = tagwise_database::open_in_memory().unwrap();
        let library = LibraryService::new(&mut conn).open_folder(&root).unwrap();
        let mut screen = Welcome::new(&mut conn, None).unwrap();

        fs::rename(&root, &moved).unwrap();
        screen.refresh_folders();
        assert_eq!(screen.unavailable.get(&library.id), Some(&"deleted"));
        assert!(screen.active_library().is_none());
        assert_eq!(screen.libraries[0].id, library.id);

        fs::rename(&moved, &root).unwrap();
        screen.refresh_folders();
        assert_eq!(screen.active_library().unwrap().id, library.id);
    }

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
        assert_eq!(screen.input.as_ref().map(TextInput::value), Some(""));
        assert!(screen.message.contains("Could not open folder"));
        assert!(matches!(screen.key(KeyCode::Esc, &mut conn), Action::Stay));
        assert!(screen.input.is_none());
        assert!(screen.message.is_empty());
        assert!(matches!(screen.key(KeyCode::Esc, &mut conn), Action::Quit));
    }
}
