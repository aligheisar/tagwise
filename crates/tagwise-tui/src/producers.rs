use std::{
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
};

use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::text::Text;
use rusqlite::Connection;
use tagwise_producer_manager::{ProducerManager, ProducerConfig, Registry};

use crate::{plugins::Plugins, producer_config::Config};

pub struct Producers {
    input: Option<String>,
    config: Option<Config>,
    worker: Option<JoinHandle<Result<Registry>>>,
    registry: Arc<Registry>,
    ids: Vec<String>,
    cursor: usize,
    message: Option<String>,
}

fn destination(cursor: usize, len: usize, key: KeyCode) -> usize {
    match key {
        KeyCode::Up | KeyCode::Char('k' | 'K') => cursor.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j' | 'J') => (cursor + 1).min(len.saturating_sub(1)),
        _ => cursor,
    }
}

impl Producers {
    pub fn start(manager: ProducerManager, database: PathBuf) -> Self {
        let spawn = thread::Builder::new()
            .name("tagwise-producers".into())
            .spawn(move || {
                let conn = tagwise_database::open(database)?;
                Ok(manager.refresh(&conn))
            });
        let (worker, message) = match spawn {
            Ok(worker) => (Some(worker), None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self {
            input: None,
            config: None,
            worker,
            registry: Arc::new(Registry::default()),
            ids: Vec::new(),
            cursor: 0,
            message,
        }
    }

    pub fn editing(&self) -> bool {
        self.input.is_some() || self.config.is_some()
    }

    pub fn begin_install(&mut self) {
        self.input = Some(String::new());
        self.message = None;
    }

    pub fn begin_arguments(&mut self, conn: &Connection) {
        let Some(id) = self.ids.get(self.cursor) else {
            return;
        };
        match self.registry.configuration(conn, id) {
            Ok(config) => {
                let metadata = self.registry.producers[id].metadata();
                self.config = Some(Config::new(
                    id.clone(),
                    metadata.title.clone(),
                    metadata.arguments.clone(),
                    config.arguments,
                ));
            }
            Err(error) => self.message = Some(error.to_string()),
        }
    }

    pub fn configuring(&self) -> bool {
        self.config.is_some()
    }

    pub fn edit_shortcuts(&self) -> &'static str {
        self.config
            .as_ref()
            .map_or("Enter Install  ·  Esc Cancel", Config::shortcuts)
    }

    pub fn edit(&mut self, key: KeyCode, plugins: &mut Plugins) {
        if let Some(config) = &mut self.config {
            if config.editing() {
                config.key(key);
            } else {
                match key {
                    KeyCode::Esc => self.config = None,
                    KeyCode::Char('s') => {
                        let result = self
                            .registry
                            .configuration(&plugins.conn, &config.id)
                            .and_then(|current| {
                                self.registry.configure(
                                    &mut plugins.conn,
                                    &config.id,
                                    ProducerConfig {
                                        enabled: current.enabled,
                                        arguments: config.values.clone(),
                                    },
                                )
                            });
                        match result {
                            Ok(()) => {
                                self.config = None;
                                self.message = Some("Saved arguments".into());
                            }
                            Err(error) => config.error = Some(error.to_string()),
                        }
                    }
                    _ => config.key(key),
                }
            }
            return;
        }
        let Some(value) = &mut self.input else { return };
        match key {
            KeyCode::Esc => {
                self.input = None;
                self.message = None;
            }
            KeyCode::Backspace => {
                value.pop();
            }
            KeyCode::Char(character) => value.push(character),
            KeyCode::Enter => match plugins.manager.install(Path::new(value.trim())) {
                Ok(()) => *self = Self::start(plugins.manager.clone(), plugins.database.clone()),
                Err(error) => self.message = Some(error.to_string()),
            },
            _ => {}
        }
    }

    pub fn proposal_source(&self) -> Option<(Arc<Registry>, String)> {
        self.ids
            .get(self.cursor)
            .map(|id| (Arc::clone(&self.registry), id.clone()))
    }

    pub fn show_message(&mut self, message: &str) {
        self.message = Some(message.into());
    }

    pub fn loading(&self) -> bool {
        self.worker.is_some()
    }

    pub fn update(&mut self, conn: &Connection) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            match self.worker.take().unwrap().join() {
                Ok(Ok(registry)) => {
                    match registry.ordered_ids(conn) {
                        Ok(ids) => self.ids = ids,
                        Err(error) => self.message = Some(error.to_string()),
                    }
                    self.registry = Arc::new(registry);
                }
                Ok(Err(error)) => self.message = Some(error.to_string()),
                Err(_) => self.message = Some("Producer discovery stopped unexpectedly".into()),
            }
        }
    }

    pub fn key(&mut self, key: KeyCode, conn: &mut Connection) {
        let next = destination(self.cursor, self.ids.len(), key);
        let result = match key {
            KeyCode::Char('J' | 'K') if next != self.cursor => {
                self.ids.swap(self.cursor, next);
                let result = self.registry.save_order(conn, &self.ids);
                if result.is_ok() {
                    self.cursor = next;
                } else {
                    self.ids.swap(self.cursor, next);
                }
                result
            }
            KeyCode::Char(' ') => {
                let Some(id) = self.ids.get(self.cursor) else {
                    return;
                };
                self.registry
                    .configuration(conn, id)
                    .and_then(|config| self.registry.set_enabled(conn, id, !config.enabled))
            }
            _ => {
                self.cursor = next;
                return;
            }
        };
        self.message = result.err().map(|error| error.to_string());
    }

    pub fn view(&self, conn: &Connection, height: u16) -> Text<'static> {
        if self.loading() {
            return Text::from("Discovering producers…");
        }
        let mut lines = vec!["Run order  /  Producer  /  Status".into()];
        if let Some(message) = &self.message {
            lines.push(message.escape_debug().to_string());
        }
        if let Some(config) = &self.config {
            return config.view(height);
        }
        if let Some(value) = &self.input {
            lines.extend([
                "Cargo project directory".into(),
                value.escape_debug().to_string(),
            ]);
            return Text::from(lines.join("\n"));
        }
        if let Some(diagnostic) = self.registry.diagnostics.first() {
            lines.push(format!("{} unavailable", self.registry.diagnostics.len()));
            lines.extend(diagnostic.message.lines().take(4).map(str::to_owned));
        }
        if self.ids.is_empty() {
            lines.push("No producers available".into());
        }
        let count = usize::from(height).saturating_sub(lines.len());
        let start = (self.cursor + 1).saturating_sub(count);
        for (index, id) in self.ids.iter().enumerate().skip(start).take(count) {
            let producer = &self.registry.producers[id];
            let marker = if index == self.cursor { ">" } else { " " };
            let state = match self.registry.configuration(conn, id) {
                Ok(config) if config.enabled => "Enabled",
                Ok(_) => "Disabled",
                Err(_) => "Configuration error",
            };
            lines.push(format!(
                "{marker} {:>2}. {} · {state}",
                index + 1,
                producer.metadata().title.escape_debug()
            ));
        }
        Text::from(lines.join("\n"))
    }

    pub fn inspector(&self) -> Text<'static> {
        if let Some(config) = &self.config {
            return config.inspector();
        }
        let Some(id) = self.ids.get(self.cursor) else {
            return Text::default();
        };
        let details = self.registry.producers[id].metadata();
        Text::from(format!(
            "{}\n{} · v{}\n\n{}",
            details.title.escape_debug(),
            id.escape_debug(),
            details.version.escape_debug(),
            details.description.escape_debug()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_and_reordering_stop_at_list_boundaries() {
        assert_eq!(destination(0, 0, KeyCode::Down), 0);
        assert_eq!(destination(0, 2, KeyCode::Char('K')), 0);
        assert_eq!(destination(0, 2, KeyCode::Char('J')), 1);
        assert_eq!(destination(1, 2, KeyCode::Char('J')), 1);
        assert_eq!(destination(1, 2, KeyCode::Char('k')), 0);
    }
}
