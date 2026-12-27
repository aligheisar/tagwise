use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::text::{Line, Text};

use crate::theme::{Theme, ThemeChoice};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tagwise_core::{OperationBatch, ReviewStatus};

pub fn read_limit(name: &str, default: usize, maximum: usize) -> Result<usize> {
    let Some(value) = std::env::var_os(name) else {
        return Ok(default);
    };
    value
        .to_str()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=maximum).contains(value))
        .ok_or_else(|| anyhow::anyhow!("{name} must be an integer between 1 and {maximum}"))
}

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum HistoryLayout {
    #[default]
    Flat,
    Grouped,
    Tree,
}

impl HistoryLayout {
    fn label(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::Grouped => "Grouped",
            Self::Tree => "Tree",
        }
    }

    fn cycle(self, backwards: bool) -> Self {
        match (self, backwards) {
            (Self::Flat, false) | (Self::Tree, true) => Self::Grouped,
            (Self::Grouped, false) | (Self::Flat, true) => Self::Tree,
            (Self::Tree, false) | (Self::Grouped, true) => Self::Flat,
        }
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDiffLayout {
    #[serde(alias = "inline")]
    Overlay,
    #[default]
    Stacked,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum InitialReview {
    #[default]
    Pending,
    Rejected,
    Accepted,
}

impl InitialReview {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Rejected => "Reject",
            Self::Accepted => "Accept",
        }
    }

    fn cycle(self, backwards: bool) -> Self {
        match (self, backwards) {
            (Self::Pending, false) | (Self::Accepted, true) => Self::Rejected,
            (Self::Rejected, false) | (Self::Pending, true) => Self::Accepted,
            (Self::Accepted, false) | (Self::Rejected, true) => Self::Pending,
        }
    }

    pub fn status(self) -> ReviewStatus {
        match self {
            Self::Pending => ReviewStatus::Pending,
            Self::Rejected => ReviewStatus::Rejected,
            Self::Accepted => ReviewStatus::Accepted,
        }
    }

    pub fn initialize(self, batch: &mut OperationBatch) {
        for operation in &mut batch.operations {
            operation.review = self.status();
        }
    }
}

const SETTINGS: [&str; 5] = [
    "Inspector",
    "History layout",
    "Review diff layout",
    "Theme",
    "Default batch item state",
];

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(default)]
pub struct Preferences {
    pub show_inspector: bool,
    pub history_layout: HistoryLayout,
    pub review_diff_layout: ReviewDiffLayout,
    pub initial_review: InitialReview,
    pub theme: ThemeChoice,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            show_inspector: true,
            history_layout: HistoryLayout::default(),
            review_diff_layout: ReviewDiffLayout::default(),
            initial_review: InitialReview::default(),
            theme: ThemeChoice::default(),
        }
    }
}

impl Preferences {
    pub fn load(conn: &Connection) -> Result<Self> {
        let json: Option<String> = conn
            .query_row(
                "SELECT value_json FROM settings WHERE key='tui_preferences'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default())
    }

    fn save(self, conn: &Connection) -> Result<()> {
        conn.execute(
            "INSERT INTO settings (key,value_json) VALUES ('tui_preferences',?1)
             ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json",
            [serde_json::to_string(&self)?],
        )?;
        Ok(())
    }
}

pub struct Settings {
    current: Preferences,
    cursor: usize,
    undo: crate::undo::Undo<Preferences>,
    message: Option<String>,
}

impl Settings {
    pub fn new(preferences: Preferences, message: Option<String>) -> Self {
        Self {
            current: preferences,
            cursor: 0,
            undo: crate::undo::Undo::default(),
            message,
        }
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        let Some(index) = query.find(self.cursor, SETTINGS.len(), |index| {
            query.matches(&[SETTINGS[index]])
        }) else {
            return false;
        };
        self.cursor = index;
        true
    }

    pub fn key(&mut self, key: KeyCode, conn: &Connection, preferences: &mut Preferences) {
        if let Some(cursor) = crate::list::navigate(self.cursor, key, SETTINGS.len()) {
            self.cursor = cursor;
            return;
        }

        let direction = crate::undo::Direction::from_key(key);
        let mut next = self.current;
        match key {
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => {
                match self.cursor {
                    0 => next.show_inspector = !next.show_inspector,
                    1 => next.history_layout = next.history_layout.cycle(key == KeyCode::Left),
                    2 => {
                        next.review_diff_layout = match next.review_diff_layout {
                            ReviewDiffLayout::Overlay => ReviewDiffLayout::Stacked,
                            ReviewDiffLayout::Stacked => ReviewDiffLayout::Overlay,
                        };
                    }
                    3 => next.theme = next.theme.cycle(key == KeyCode::Left),
                    _ => next.initial_review = next.initial_review.cycle(key == KeyCode::Left),
                }
            }
            KeyCode::Char('d') => next = Preferences::default(),
            KeyCode::Char('u' | 'R') => {
                let direction = direction.expect("undo or redo key");
                let Some((_, target)) = self.undo.change(direction) else {
                    return;
                };
                next = *target;
            }
            _ => return,
        }
        match next.save(conn) {
            Ok(()) => {
                if let Some(direction) = direction {
                    self.undo.complete(direction);
                } else {
                    self.undo.record(self.current, next);
                }
                self.current = next;
                *preferences = next;
                self.message = None;
            }
            Err(error) => self.message = Some(format!("Could not update preferences: {error}")),
        }
    }

    pub fn view(&self, theme: &Theme) -> Text<'static> {
        let inspector = if self.current.show_inspector {
            "On"
        } else {
            "Off"
        };
        let mut lines = vec![
            theme.list_row(0, self.cursor == 0, theme.key_value(SETTINGS[0], inspector)),
            theme.list_row(
                0,
                self.cursor == 1,
                theme.key_value(SETTINGS[1], self.current.history_layout.label()),
            ),
            theme.list_row(
                0,
                self.cursor == 2,
                theme.key_value(
                    SETTINGS[2],
                    match self.current.review_diff_layout {
                        ReviewDiffLayout::Overlay => "Overlay",
                        ReviewDiffLayout::Stacked => "Stacked",
                    },
                ),
            ),
            theme.list_row(
                0,
                self.cursor == 3,
                theme.key_value(SETTINGS[3], self.current.theme.label()),
            ),
            theme.list_row(
                0,
                self.cursor == 4,
                theme.key_value(SETTINGS[4], self.current.initial_review.label()),
            ),
            Line::default(),
            Line::styled(
                match self.cursor {
                    0 => "Show contextual details beside the workspace when space permits.",
                    1 => "Grouped places rollbacks below their source. Tree also indents them.",
                    2 => "Stack before and after values or highlight edits in place.",
                    3 => "Use ←/→ to switch themes. Changes take effect immediately.",
                    _ => "Choose the starting review state of new batch items.",
                },
                theme.muted,
            ),
        ];
        lines.extend(
            self.message
                .iter()
                .map(|message| Line::styled(message.escape_debug().to_string(), theme.warning)),
        );
        Text::from(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_layout_defaults_to_flat_for_existing_preferences_and_persists_changes() {
        let conn = tagwise_database::open_in_memory().unwrap();
        conn.execute(
            "INSERT INTO settings (key,value_json) VALUES ('tui_preferences',?1)",
            [r#"{"show_inspector":false}"#],
        )
        .unwrap();
        let mut preferences = Preferences::load(&conn).unwrap();
        assert_eq!(preferences.history_layout, HistoryLayout::Flat);
        assert_eq!(preferences.initial_review, InitialReview::Pending);
        let mut screen = Settings::new(preferences, None);
        screen.key(KeyCode::Down, &conn, &mut preferences);
        screen.key(KeyCode::Right, &conn, &mut preferences);
        assert_eq!(preferences.history_layout, HistoryLayout::Grouped);
        screen.key(KeyCode::Right, &conn, &mut preferences);
        assert_eq!(preferences.history_layout, HistoryLayout::Tree);
        assert!(!preferences.show_inspector);
        assert_eq!(Preferences::load(&conn).unwrap(), preferences);
    }

    #[test]
    fn review_diff_layout_is_persisted_and_can_be_undone() {
        let conn = tagwise_database::open_in_memory().unwrap();
        let mut preferences = Preferences::load(&conn).unwrap();
        assert_eq!(preferences.review_diff_layout, ReviewDiffLayout::Stacked);
        let mut screen = Settings::new(preferences, None);
        screen.key(KeyCode::Down, &conn, &mut preferences);
        screen.key(KeyCode::Down, &conn, &mut preferences);
        screen.key(KeyCode::Enter, &conn, &mut preferences);
        assert_eq!(preferences.review_diff_layout, ReviewDiffLayout::Overlay);
        assert_eq!(Preferences::load(&conn).unwrap(), preferences);

        screen.key(KeyCode::Char('u'), &conn, &mut preferences);
        assert_eq!(preferences.review_diff_layout, ReviewDiffLayout::Stacked);
        assert_eq!(Preferences::load(&conn).unwrap(), preferences);
    }

    #[test]
    fn default_batch_item_state_cycles_and_persists() {
        let conn = tagwise_database::open_in_memory().unwrap();
        let mut preferences = Preferences::load(&conn).unwrap();
        let mut screen = Settings::new(preferences, None);
        screen.key(KeyCode::End, &conn, &mut preferences);

        for (key, expected) in [
            (KeyCode::Right, InitialReview::Rejected),
            (KeyCode::Right, InitialReview::Accepted),
            (KeyCode::Right, InitialReview::Pending),
            (KeyCode::Left, InitialReview::Accepted),
        ] {
            screen.key(key, &conn, &mut preferences);
            assert_eq!(preferences.initial_review, expected);
            assert_eq!(Preferences::load(&conn).unwrap(), preferences);
        }
    }

    #[test]
    fn theme_cycles_in_both_directions_and_persists() {
        let conn = tagwise_database::open_in_memory().unwrap();
        let mut preferences: Preferences =
            serde_json::from_str(r#"{"show_inspector":false}"#).unwrap();
        assert_eq!(preferences.theme, ThemeChoice::Classic);
        let mut screen = Settings::new(preferences, None);
        screen.key(KeyCode::End, &conn, &mut preferences);
        screen.key(KeyCode::Up, &conn, &mut preferences);

        for (key, expected) in [
            (KeyCode::Right, ThemeChoice::Midnight),
            (KeyCode::Right, ThemeChoice::Forest),
            (KeyCode::Right, ThemeChoice::Paper),
            (KeyCode::Right, ThemeChoice::Classic),
            (KeyCode::Left, ThemeChoice::Paper),
            (KeyCode::Char('u'), ThemeChoice::Classic),
        ] {
            screen.key(key, &conn, &mut preferences);
            assert_eq!(preferences.theme, expected);
            assert!(!preferences.show_inspector);
            assert_eq!(Preferences::load(&conn).unwrap(), preferences);
        }
    }

    #[test]
    fn changes_take_effect_immediately_and_defaults_can_be_restored() {
        let conn = tagwise_database::open_in_memory().unwrap();
        let mut preferences = Preferences::load(&conn).unwrap();
        assert_eq!(preferences, Preferences::default());
        let mut screen = Settings::new(preferences, None);
        screen.key(KeyCode::Enter, &conn, &mut preferences);

        assert!(!preferences.show_inspector);
        assert_eq!(Preferences::load(&conn).unwrap(), preferences);
        let modified = preferences;
        screen.key(KeyCode::Char('d'), &conn, &mut preferences);
        assert_eq!(Preferences::load(&conn).unwrap(), Preferences::default());
        screen.key(KeyCode::Char('u'), &conn, &mut preferences);
        assert_eq!(preferences, modified);
        assert_eq!(Preferences::load(&conn).unwrap(), modified);
        screen.key(KeyCode::Char('R'), &conn, &mut preferences);
        assert_eq!(preferences, Preferences::default());
    }
}
