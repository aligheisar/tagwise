use std::cell::Cell;

use crossterm::event::KeyCode;
use ratatui::text::{Line, Text};
use tagwise_app::{TriageState, domain::IndexedFile};

use crate::{list, theme::Theme, tree};

pub struct Triage {
    pub state: TriageState,
    viewport: list::Viewport,
    scroll: Cell<u16>,
}

impl Triage {
    pub fn new(files: &[(IndexedFile, usize)]) -> Self {
        Self::with_state(TriageState::new(files))
    }

    fn with_state(state: TriageState) -> Self {
        Self {
            state,
            viewport: list::Viewport::default(),
            scroll: Cell::new(0),
        }
    }

    pub fn refresh(&self, files: &[(IndexedFile, usize)]) -> Self {
        Self::with_state(self.state.refresh(files))
    }

    pub fn back(&mut self) -> bool {
        self.scroll.set(0);
        self.state.back()
    }

    pub fn reset_details_scroll(&self) {
        self.scroll.set(0);
    }

    pub fn key(&mut self, key: KeyCode) {
        let group_index = self.state.group_index();
        let Some(group) = self.state.groups().get(group_index) else {
            return;
        };
        match key {
            KeyCode::Char('B') => {
                if self.state.begin_batch() {
                    self.scroll.set(0);
                }
            }
            KeyCode::Enter | KeyCode::Right if self.state.file_index().is_none() => {
                self.state.select_file(0);
                self.scroll.set(0);
            }
            KeyCode::Enter => {
                if self.state.begin_repair() {
                    self.scroll.set(0);
                }
            }
            KeyCode::Left => {
                self.back();
            }
            KeyCode::PageUp => self.scroll.set(self.scroll.get().saturating_sub(1)),
            KeyCode::PageDown => self.scroll.set(self.scroll.get().saturating_add(1)),
            _ => {
                let key = crate::shortcuts::horizontal_key(key);
                if let Some(file) = self.state.file_index() {
                    if let Some(next) = list::navigate(file, key, group.files.len()) {
                        self.state.select_file(next);
                        self.scroll.set(0);
                    }
                } else if let Some(next) =
                    list::navigate(group_index, key, self.state.groups().len())
                {
                    self.state.select_group(next);
                    self.scroll.set(0);
                }
            }
        }
    }

    pub fn confirmation(&self, theme: &Theme) -> Option<Text<'static>> {
        let prompt = if self.state.batch_confirming() {
            format!(
                "Repair {} files in {}?",
                self.state.batch_count(),
                self.state.groups()[self.state.group_index()].label
            )
        } else if self.state.confirming() {
            let file = self.state.selected()?;
            let repair = self.state.selected_repair()?;
            format!(
                "{} for {}?",
                repair.label(),
                tree::name(&file.path).escape_debug()
            )
        } else {
            return None;
        };
        Some(crate::components::confirmation(
            prompt,
            Some("Keep an original backup per file. MP3 remuxing requires ffmpeg."),
            theme,
        ))
    }

    pub fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        let count: usize = self
            .state
            .groups()
            .iter()
            .map(|group| group.files.len())
            .sum();
        let mut lines = vec![Line::styled(
            format!("Triage · {count} failed"),
            theme.heading,
        )];
        let space = usize::from(height).saturating_sub(lines.len());
        if let Some(file) = self.state.file_index() {
            let group = &self.state.groups()[self.state.group_index()];
            for (index, entry) in self.viewport.visible(&group.files, file, space) {
                let name = tree::name(&entry.path).escape_debug();
                lines.push(Line::styled(
                    format!("{name} · {}", entry.issue),
                    if index == file {
                        theme.heading
                    } else {
                        theme.file
                    },
                ));
            }
        } else if self.state.groups().is_empty() {
            lines.push(Line::styled("No failed files", theme.muted));
        } else {
            for (index, group) in
                self.viewport
                    .visible(self.state.groups(), self.state.group_index(), space)
            {
                lines.push(Line::styled(
                    format!("{} · {}", group.label.escape_debug(), group.files.len()),
                    if index == self.state.group_index() {
                        theme.heading
                    } else {
                        theme.file
                    },
                ));
            }
        }
        Text::from(lines)
    }

    pub fn inspector(
        &self,
        area: ratatui::layout::Rect,
        theme: &Theme,
    ) -> ratatui::widgets::Paragraph<'static> {
        let mut lines = Vec::new();
        if !self.state.batch_details().is_empty() {
            lines.push(Line::styled("Batch repair results", theme.heading));
            lines.extend(
                self.state
                    .batch_details()
                    .iter()
                    .map(|detail| Line::raw(detail.escape_debug().to_string())),
            );
        } else if self.state.batch_confirming() {
            lines.extend(
                self.state.groups()[self.state.group_index()]
                    .files
                    .iter()
                    .filter_map(|file| {
                        let repair = file.repair()?;
                        Some(Line::raw(format!(
                            "{} · {}",
                            file.path.escape_debug(),
                            repair.label()
                        )))
                    }),
            );
        } else if let Some(group) = self.state.groups().get(self.state.group_index()) {
            if let Some(file) = self
                .state
                .file_index()
                .and_then(|index| group.files.get(index))
            {
                lines.push(Line::styled(file.issue, theme.heading));
                lines.push(Line::raw(file.path.escape_debug().to_string()));
                lines.push(Line::styled(
                    file.error.escape_debug().to_string(),
                    theme.danger,
                ));
                if let Some(repair) = self.state.selected_repair() {
                    lines.push(Line::styled(repair.label(), theme.warning));
                    lines.push(Line::raw("Keep the audio and an original backup."));
                    lines.push(Line::raw("Enter Review repair"));
                } else {
                    lines.push(Line::styled("Manual inspection required", theme.muted));
                }
            } else {
                lines.push(Line::styled(
                    format!(
                        "{} · {} files",
                        group.label.escape_debug(),
                        group.files.len()
                    ),
                    theme.heading,
                ));
                lines.extend(group.files.iter().map(|file| {
                    Line::raw(format!("{} · {}", file.path.escape_debug(), file.issue))
                }));
            }
        }
        crate::components::scrollable_inspector(Text::from(lines), theme, area, &self.scroll)
    }
}
