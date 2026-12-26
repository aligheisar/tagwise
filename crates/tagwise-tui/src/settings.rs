use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::text::Text;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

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

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(default)]
pub struct Preferences {
    pub show_inspector: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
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
    undo: crate::undo::Undo<Preferences>,
    message: Option<String>,
}

impl Settings {
    pub fn new(preferences: Preferences, message: Option<String>) -> Self {
        Self {
            current: preferences,
            undo: crate::undo::Undo::default(),
            message,
        }
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        query
            .find(0, 1, |_| query.matches(&["Inspector"]))
            .is_some()
    }

    pub fn key(&mut self, key: KeyCode, conn: &Connection, preferences: &mut Preferences) {
        let direction = crate::undo::Direction::from_key(key);
        let mut next = self.current;
        match key {
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => {
                next.show_inspector = !next.show_inspector;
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

    pub fn view(&self) -> Text<'static> {
        let inspector = if self.current.show_inspector {
            "On"
        } else {
            "Off"
        };
        let mut lines = vec![
            format!("> Inspector: {inspector}"),
            String::new(),
            "Show contextual details beside the workspace when space permits.".into(),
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
