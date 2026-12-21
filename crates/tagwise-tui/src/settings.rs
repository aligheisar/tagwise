use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::text::Text;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tagwise_database::SyncMode;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(default)]
pub struct Preferences {
    verify_content: bool,
    pub show_inspector: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            verify_content: false,
            show_inspector: true,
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

    pub fn scan_mode(self) -> SyncMode {
        if self.verify_content {
            SyncMode::VerifyContent
        } else {
            SyncMode::Fast
        }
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
    draft: Preferences,
    cursor: usize,
    message: Option<String>,
}

impl Settings {
    pub fn new(preferences: Preferences, message: Option<String>) -> Self {
        Self {
            draft: preferences,
            cursor: 0,
            message,
        }
    }

    pub fn key(&mut self, key: KeyCode, conn: &Connection, preferences: &mut Preferences) {
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = 0,
            KeyCode::Down | KeyCode::Char('j') => self.cursor = 1,
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => {
                if self.cursor == 0 {
                    self.draft.verify_content = !self.draft.verify_content;
                } else {
                    self.draft.show_inspector = !self.draft.show_inspector;
                }
                self.message = None;
            }
            KeyCode::Char('d') => {
                self.draft = Preferences::default();
                self.message = None;
            }
            KeyCode::Char('s') => match self.draft.save(conn) {
                Ok(()) => {
                    *preferences = self.draft;
                    self.message = Some("Preferences saved".into());
                }
                Err(error) => self.message = Some(format!("Could not save preferences: {error}")),
            },
            _ => {}
        }
    }

    pub fn view(&self) -> Text<'static> {
        let scan = if self.draft.verify_content {
            "Verify content"
        } else {
            "Fast"
        };
        let inspector = if self.draft.show_inspector {
            "On"
        } else {
            "Off"
        };
        let marker = |index| if self.cursor == index { ">" } else { " " };
        let mut lines = vec![
            format!("{} Scan mode: {scan}", marker(0)),
            format!("{} Inspector: {inspector}", marker(1)),
            String::new(),
            if self.cursor == 0 {
                "Fast trusts unchanged size and timestamps. Verify content also checks file contents."
            } else {
                "Show contextual details beside the workspace when space permits."
            }.into(),
        ];
        lines.extend(
            self.message
                .iter()
                .map(|message| message.escape_debug().to_string()),
        );
        Text::from(lines.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_take_effect_only_on_save_and_defaults_can_be_restored() {
        let conn = tagwise_database::open_in_memory().unwrap();
        let mut preferences = Preferences::load(&conn).unwrap();
        assert_eq!(preferences, Preferences::default());
        let mut screen = Settings::new(preferences, None);
        screen.key(KeyCode::Enter, &conn, &mut preferences);
        screen.key(KeyCode::Down, &conn, &mut preferences);
        screen.key(KeyCode::Enter, &conn, &mut preferences);
        assert_eq!(Preferences::load(&conn).unwrap(), Preferences::default());
        screen.key(KeyCode::Char('s'), &conn, &mut preferences);
        assert_eq!(preferences.scan_mode(), SyncMode::VerifyContent);
        assert!(!preferences.show_inspector);
        assert_eq!(Preferences::load(&conn).unwrap(), preferences);
        screen.key(KeyCode::Char('d'), &conn, &mut preferences);
        screen.key(KeyCode::Char('s'), &conn, &mut preferences);
        assert_eq!(Preferences::load(&conn).unwrap(), Preferences::default());
    }
}
