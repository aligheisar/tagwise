use crate::components::{Autocomplete, InputKind, TextInput};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use tagwise_app::{
    App, RegisteredLibrary, folder_completions as completions, folder_status, resolve_folder_input,
};

pub enum Action {
    Stay,
    History(String),
    Scan(tagwise_app::ScanMode),
    Quit,
}

pub struct Welcome {
    libraries: Vec<RegisteredLibrary>,
    selected: Option<String>,
    pending_selection: bool,
    unavailable: HashMap<String, &'static str>,
    cursor: usize,
    input: TextInput,
    input_focused: bool,
    autocomplete: Autocomplete,
    suggestions: Vec<String>,
    message: String,
    startup: Option<String>,
    removing: bool,
}

impl Welcome {
    pub fn new(app: &mut App, folder: Option<&Path>) -> anyhow::Result<Self> {
        let startup = folder.and_then(|folder| match app.open_folder(folder) {
            Ok(library) => Some(library.id),
            Err(error) => {
                crate::notifications::error(format!(
                    "Could not open {}: {error}",
                    folder.display()
                ));
                None
            }
        });
        let mut screen = Self {
            libraries: Vec::new(),
            selected: None,
            pending_selection: false,
            unavailable: HashMap::new(),
            cursor: 0,
            input: TextInput::new(String::new(), InputKind::Text),
            input_focused: false,
            autocomplete: Autocomplete::default(),
            suggestions: Vec::new(),
            message: String::new(),
            startup,
            removing: false,
        };
        screen.reload(app)?;
        screen.input_focused = screen.libraries.is_empty();
        Ok(screen)
    }

    pub fn startup_library(&mut self) -> Option<String> {
        self.startup.take()
    }

    fn reload(&mut self, app: &mut App) -> anyhow::Result<()> {
        self.libraries = app.libraries()?;
        self.refresh_folders();
        self.selected = app.selected_library()?.map(|library| library.id);
        self.cursor = self
            .libraries
            .iter()
            .position(|library| Some(&library.id) == self.selected.as_ref())
            .unwrap_or_default();
        Ok(())
    }

    /// Refresh the picker after a workspace action and report an active-library change.
    pub fn sync_libraries(&mut self, app: &mut App) -> anyhow::Result<bool> {
        let libraries = app.libraries()?;
        let selected = app.selected_library()?.map(|library| library.id);
        let selection_changed = selected != self.selected;
        if !selection_changed && libraries == self.libraries {
            return Ok(false);
        }
        let focused = if selection_changed {
            selected.as_deref()
        } else {
            self.libraries
                .get(self.cursor)
                .map(|library| library.id.as_str())
        };
        self.cursor = libraries
            .iter()
            .position(|library| Some(library.id.as_str()) == focused)
            .unwrap_or_else(|| self.cursor.min(libraries.len().saturating_sub(1)));
        self.libraries = libraries;
        self.selected = selected;
        self.refresh_folders();
        Ok(selection_changed)
    }

    pub fn refresh_folders(&mut self) {
        self.unavailable = self
            .libraries
            .iter()
            .filter_map(|library| folder_status(library).map(|status| (library.id.clone(), status)))
            .collect();
        if self.input_focused {
            self.suggestions = completions(self.input.value());
        }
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

    pub fn key(&mut self, key: KeyCode, app: &mut App) -> Action {
        if self.removing {
            match key {
                KeyCode::Esc => {
                    self.removing = false;
                    self.message.clear();
                }
                KeyCode::Enter => {
                    self.removing = false;
                    if let Some(library) = self.libraries.get(self.cursor) {
                        let result = app
                            .remove_library(&library.id)
                            .map_err(anyhow::Error::from)
                            .and_then(|_| self.reload(app));
                        self.message = match result {
                            Ok(()) => {
                                self.input_focused = self.libraries.is_empty();
                                "Library removed".into()
                            }
                            Err(error) => {
                                crate::notifications::error(format!(
                                    "Could not remove library: {error}"
                                ));
                                String::new()
                            }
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
                    self.suggestions.clear();
                    self.message.clear();
                }
                KeyCode::BackTab => self.input_focused = false,
                KeyCode::Up | KeyCode::Down => {
                    self.autocomplete
                        .navigate(key, self.suggestions.len(), false);
                }
                KeyCode::Tab => {
                    if let Some(path) = self.autocomplete.selected(&self.suggestions) {
                        *input = completed_folder(path);
                        self.suggestions = completions(input.value());
                        self.autocomplete.reset();
                    } else {
                        self.input_focused = false;
                    }
                }
                KeyCode::Enter => {
                    let typed = input.value();
                    let path = resolve_folder_input(typed, || {
                        self.autocomplete
                            .selected(&self.suggestions)
                            .map(PathBuf::from)
                    });
                    let result = app.open_folder(&path);
                    match result
                        .map_err(anyhow::Error::from)
                        .and_then(|_| self.reload(app))
                    {
                        Ok(()) => {
                            self.input = TextInput::new(String::new(), InputKind::Text);
                            self.input_focused = false;
                            self.autocomplete.reset();
                            self.suggestions.clear();
                            self.message.clear();
                            return Action::Scan(tagwise_app::ScanMode::Scan);
                        }
                        Err(error) => {
                            crate::notifications::error(format!("Could not open folder: {error}"))
                        }
                    }
                }
                _ => {
                    input.key(key);
                    self.suggestions = completions(input.value());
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
            KeyCode::Delete => {
                if let Some(library) = self.libraries.get(self.cursor) {
                    self.removing = true;
                    self.message = format!("Remove {} from TagWise?", library.name.escape_debug());
                }
            }
            KeyCode::Tab | KeyCode::Char('a') => {
                self.input_focused = true;
                self.suggestions = completions(self.input.value());
                self.message.clear();
            }

            KeyCode::Char('H') => {
                if let Some(library) = self.libraries.get(self.cursor) {
                    return Action::History(library.id.clone());
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => return self.select_highlighted(app, key, false),
            _ => {}
        }
        Action::Stay
    }

    pub fn select_highlighted(&mut self, app: &mut App, key: KeyCode, scanning: bool) -> Action {
        let Some(library) = self.libraries.get(self.cursor) else {
            return Action::Stay;
        };
        if let Some(status) = folder_status(library) {
            self.unavailable.insert(library.id.clone(), status);
            crate::notifications::error(format!("Library folder {status}. Press H for history."));
            return Action::Stay;
        }
        self.unavailable.remove(&library.id);
        if scanning {
            // The scan holds SQLite's write lock. Browse the selected library now
            // and save the selection once that transaction is finished.
            self.pending_selection |= self.selected.as_ref() != Some(&library.id);
        } else if let Err(error) = app.select_library(&library.id) {
            crate::notifications::error(format!("Could not select library: {error}"));
            return Action::Stay;
        }
        self.selected = Some(library.id.clone());
        self.message.clear();
        Action::Scan(if key == KeyCode::Enter {
            tagwise_app::ScanMode::Open
        } else {
            tagwise_app::ScanMode::Scan
        })
    }

    pub fn selection_pending(&self) -> bool {
        self.pending_selection
    }

    pub fn save_pending_selection(&mut self, app: &mut App) {
        if std::mem::take(&mut self.pending_selection)
            && let Some(id) = &self.selected
            && let Err(error) = app.select_library(id)
        {
            crate::notifications::error(format!("Could not save library selection: {error}"));
        }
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
            "Space or Enter to make active"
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
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  Space Select and rescan  ·  Enter Rescan and open  ·  H History  ·  a/Tab Add folder  ·  dd/Delete Remove  ·  Esc/q Quit"
        }
    }

    pub fn folder_input(&self, theme: &crate::theme::Theme) -> ratcn::InputWidget<'static> {
        self.input
            .widget(Span::styled("Folder path  ", theme.muted), theme)
            .focused(self.input_focused)
            .placeholder("~/Music")
    }

    pub fn add_view(&self, height: u16, theme: &crate::theme::Theme) -> Text<'static> {
        let label = "Folder path  ";
        let mut field = vec![Span::styled(label, theme.muted)];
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
            field.push(Span::raw(crate::components::display_text(
                self.input.value(),
            )));
        }
        let mut lines = vec![Line::from(field)];
        if self.input_focused {
            let paths = &self.suggestions;
            let reserved = 1 + usize::from(!self.message.is_empty());
            let available = usize::from(height).saturating_sub(reserved);
            lines.extend(
                self.autocomplete
                    .rows(paths, available.min(4), 0, theme, |path| {
                        let name = Path::new(path)
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or(path);
                        Span::styled(
                            format!("{}/", crate::components::display_text(name)),
                            theme.folder,
                        )
                    })
                    .into_iter()
                    .map(|mut row| {
                        row.spans
                            .insert(0, Span::styled(" ".repeat(label.len()), theme.background));
                        row
                    }),
            );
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
            lines.extend(crate::components::selectable_rows(
                crate::list::visible(&self.libraries, self.cursor, count),
                (!self.input_focused).then_some(self.cursor),
                0,
                theme,
                |library| {
                    let active = if Some(&library.id) == self.selected.as_ref() {
                        " [selected]"
                    } else {
                        ""
                    };
                    [
                        Span::raw(library.name.escape_debug().to_string()),
                        Span::styled(active, theme.success),
                        Span::styled(
                            self.unavailable
                                .get(&library.id)
                                .map_or_else(String::new, |status| format!(" [{status}]")),
                            theme.warning,
                        ),
                    ]
                },
            ));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    #[test]
    fn syncing_libraries_removes_inactive_entries_without_switching_libraries() {
        let mut app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let active = app.open_folder(first.path()).unwrap();
        let removed = app.open_folder(second.path()).unwrap();
        app.select_library(&active.id).unwrap();
        let mut welcome = Welcome::new(&mut app, None).unwrap();
        assert_eq!(welcome.libraries.len(), 2);

        assert!(app.remove_library(&removed.id).unwrap());
        assert!(!welcome.sync_libraries(&mut app).unwrap());
        assert_eq!(welcome.libraries.len(), 1);
        assert_eq!(welcome.active_library().unwrap().id, active.id);
    }

    #[test]
    fn refresh_tracks_a_registered_folder_disappearing_and_returning() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("Music");
        let moved = directory.path().join("Moved");
        fs::create_dir(&root).unwrap();
        let mut app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        let library = app.open_folder(&root).unwrap();
        let mut screen = Welcome::new(&mut app, None).unwrap();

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
        let mut app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        let mut screen = Welcome::new(&mut app, None).unwrap();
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
        screen.key(KeyCode::Down, &mut app);
        screen.key(KeyCode::Enter, &mut app);
        assert!(screen.selected.is_none());

        assert_eq!(screen.input.value(), "");
        assert!(screen.message.is_empty());
        assert!(matches!(screen.key(KeyCode::Esc, &mut app), Action::Stay));
        assert!(!screen.typing());
        assert!(
            screen.add_view(10, &crate::theme::Theme::default()).lines[0]
                .to_string()
                .contains("Folder path")
        );
        assert!(screen.message.is_empty());
        assert!(matches!(screen.key(KeyCode::Esc, &mut app), Action::Quit));
    }
}
