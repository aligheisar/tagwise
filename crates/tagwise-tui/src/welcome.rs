use crate::components::{Autocomplete, InputKind, TextInput};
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
    input: TextInput,
    input_focused: bool,
    autocomplete: Autocomplete,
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
            input: TextInput::new(String::new(), InputKind::Text),
            input_focused: false,
            autocomplete: Autocomplete::default(),
            message,
            startup,
            removing: false,
        };
        screen.reload(&service)?;
        screen.input_focused = screen.libraries.is_empty();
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
                            Ok(()) => {
                                self.input_focused = self.libraries.is_empty();
                                "Library removed".into()
                            }
                            Err(error) => format!("Could not remove library: {error}"),
                        };
                    }
                }
                _ => {}
            }
            return Action::Stay;
        }
        if self.input_focused {
            let input = &mut self.input;
            match key {
                KeyCode::Esc => {
                    *input = TextInput::new(String::new(), InputKind::Text);
                    self.input_focused = false;
                    self.autocomplete.reset();
                    self.message.clear();
                }
                KeyCode::BackTab => self.input_focused = false,
                KeyCode::Up | KeyCode::Down => {
                    self.autocomplete
                        .navigate(key, completions(input.value()).len(), false);
                }
                KeyCode::Tab => {
                    if let Some(path) = self.autocomplete.selected(&completions(input.value())) {
                        *input = completed_folder(path);
                        self.autocomplete.reset();
                    } else {
                        self.input_focused = false;
                    }
                }
                KeyCode::Enter => {
                    let typed = input.value();
                    let mut path = expand_home(typed);
                    if (typed.ends_with(['/', std::path::MAIN_SEPARATOR]) || !path.is_dir())
                        && let Some(suggestion) = self.autocomplete.selected(&completions(typed))
                    {
                        path = PathBuf::from(suggestion);
                    }
                    let result = service.open_folder(&path);
                    match result
                        .map_err(anyhow::Error::from)
                        .and_then(|_| self.reload(&service))
                    {
                        Ok(()) => {
                            self.input = TextInput::new(String::new(), InputKind::Text);
                            self.input_focused = false;
                            self.autocomplete.reset();
                            self.message.clear();
                            return Action::Scan;
                        }
                        Err(error) => self.message = format!("Could not open folder: {error}"),
                    }
                }
                _ => {
                    input.key(key);
                    self.autocomplete.reset();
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
                self.input_focused = true;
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

    pub fn inspector(&self, theme: &crate::theme::Theme) -> Text<'static> {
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
        Text::from(vec![
            Line::raw(library.name.escape_debug().to_string()),
            Line::styled(status.to_owned(), theme.muted),
            Line::from_iter(theme.key_value("Folder", library.root.escape_debug().to_string())),
        ])
    }

    pub fn confirming(&self) -> bool {
        self.removing
    }

    pub fn typing(&self) -> bool {
        self.input_focused
    }

    pub fn editing(&self) -> bool {
        self.input_focused || self.removing
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.removing {
            "y OK  ·  n No"
        } else if self.input_focused {
            "↑↓/Ctrl+N/P Suggestions  ·  Tab Complete  ·  Enter Scan  ·  Shift+Tab Browse  ·  Esc Cancel"
        } else {
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  Enter Open  ·  H History  ·  a/Tab Add folder  ·  dd/Delete Remove  ·  Esc/q Quit"
        }
    }

    pub fn add_view(&self, height: u16, theme: &crate::theme::Theme) -> Text<'static> {
        let mut field = vec![Span::styled("Folder path  ", theme.muted)];
        if self.input.value().is_empty() {
            if self.input_focused {
                field.extend(self.input.spans(theme));
            } else {
                field.push(Span::raw(" "));
            }
            field.push(Span::styled(
                "~/Music",
                theme.muted.add_modifier(ratatui::style::Modifier::DIM),
            ));
        } else if self.input_focused {
            field.extend(self.input.spans(theme));
        } else {
            field.push(Span::raw(self.input.value().escape_debug().to_string()));
        }
        let mut lines = vec![Line::from(field)];
        if self.input_focused {
            let paths = completions(self.input.value());
            let reserved = 1 + usize::from(!self.message.is_empty());
            let available = usize::from(height).saturating_sub(reserved);
            if !paths.is_empty() && available >= 2 {
                lines.push(Line::styled("  Folder suggestions", theme.muted));
                lines.extend(self.autocomplete.rows(
                    &paths,
                    (available - 1).min(4),
                    1,
                    theme,
                    |path| {
                        let name = Path::new(path)
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or(path);
                        Span::styled(format!("{}/", name.escape_debug()), theme.folder)
                    },
                ));
            }
        }
        if self.input_focused && !self.message.is_empty() {
            lines.push(crate::components::Status::Muted.line(self.message.clone(), theme));
        }
        Text::from(lines)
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
        if !self.removing && !self.input_focused && !self.message.is_empty() {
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
                        index == self.cursor && !self.input_focused,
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

fn completed_folder(path: &str) -> TextInput {
    TextInput::new(
        format!("{path}{}", std::path::MAIN_SEPARATOR),
        InputKind::Text,
    )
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
    if input.is_empty() {
        return Vec::new();
    }
    let path = expand_home(input);
    let at_directory = input == "~" || input.ends_with(['/', std::path::MAIN_SEPARATOR]);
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
        assert!(screen.typing());
        screen.key(KeyCode::Down, &mut conn);
        screen.key(KeyCode::Enter, &mut conn);
        assert!(screen.selected.is_none());

        assert_eq!(screen.input.value(), "");
        assert!(screen.message.contains("Could not open folder"));
        assert!(matches!(screen.key(KeyCode::Esc, &mut conn), Action::Stay));
        assert!(!screen.typing());
        assert!(
            screen.add_view(10, &crate::theme::Theme::default()).lines[0]
                .to_string()
                .contains("Folder path")
        );
        assert!(screen.message.is_empty());
        assert!(matches!(screen.key(KeyCode::Esc, &mut conn), Action::Quit));
    }
}
