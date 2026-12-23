use std::{
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
};

use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use rusqlite::Connection;
use tagwise_producer_manager::{ProducerManager, Registry};

use crate::{plugins::Plugins, producer_config::Config};

pub struct Producers {
    input: Option<String>,
    config: Option<Config>,
    removing: Option<String>,
    worker: Option<JoinHandle<Result<Registry>>>,
    registry: Arc<Registry>,
    ids: Vec<String>,
    cursor: usize,
    focused_id: Option<String>,
    message: Option<String>,
}

fn destination(cursor: usize, len: usize, key: KeyCode) -> usize {
    match key {
        KeyCode::Up | KeyCode::Char('k' | 'K') => cursor.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j' | 'J') => (cursor + 1).min(len.saturating_sub(1)),
        _ => crate::list::edge(key, len).unwrap_or(cursor),
    }
}

impl Producers {
    pub fn start(manager: ProducerManager, database: PathBuf, legacy: PathBuf) -> Self {
        let spawn = thread::Builder::new()
            .name("tagwise-producers".into())
            .spawn(move || {
                let conn = tagwise_database::open(database)?;
                Ok(manager.refresh_with_bundled(&conn, Some(&legacy)))
            });
        let (worker, message) = match spawn {
            Ok(worker) => (Some(worker), None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self {
            input: None,
            config: None,
            removing: None,
            worker,
            registry: Arc::new(Registry::default()),
            ids: Vec::new(),
            cursor: 0,
            focused_id: None,
            message,
        }
    }

    pub fn editing(&self) -> bool {
        self.input.is_some() || self.config.is_some() || self.removing.is_some()
    }

    pub fn begin_install(&mut self) {
        self.input = Some(String::new());
        self.message = None;
    }

    pub fn begin_remove(&mut self) {
        if let Some(id) = self.ids.get(self.cursor) {
            if self.registry.removable(id) {
                self.removing = Some(id.clone());
            } else {
                self.show_message("Built-in producers cannot be removed");
            }
        }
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
        if self.removing.is_some() {
            return "Enter Remove producer  ·  Esc Cancel";
        }
        self.config
            .as_ref()
            .map_or("Enter Install  ·  Esc Cancel", Config::shortcuts)
    }

    pub fn edit(&mut self, key: KeyCode, plugins: &mut Plugins) {
        if let Some(id) = &self.removing {
            match key {
                KeyCode::Esc => self.removing = None,
                KeyCode::Enter => match self.registry.uninstall(id) {
                    Ok(()) => {
                        *self = Self::start(
                            plugins.manager.clone(),
                            plugins.database.clone(),
                            plugins.legacy.clone(),
                        )
                    }
                    Err(error) => {
                        self.removing = None;
                        self.message = Some(error.to_string());
                    }
                },
                _ => {}
            }
            return;
        }
        if let Some(config) = &mut self.config {
            if key == KeyCode::Esc && !config.editing() {
                self.config = None;
                return;
            }
            let previous = config.values.clone();
            config.key(key);
            if let Some(name) = previous
                .keys()
                .chain(config.values.keys())
                .find(|&name| previous.get(name) != config.values.get(name))
            {
                if let Err(error) = self.registry.set_argument(
                    &plugins.conn,
                    &config.id,
                    name,
                    config.values.get(name),
                ) {
                    config.values = previous;
                    config.error = Some(format!("Could not save argument: {error}"));
                } else {
                    config.error = None;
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
                Ok(()) => {
                    *self = Self::start(
                        plugins.manager.clone(),
                        plugins.database.clone(),
                        plugins.legacy.clone(),
                    )
                }
                Err(error) => self.message = Some(error.to_string()),
            },
            _ => {}
        }
    }

    pub fn proposal_source(
        &self,
        conn: &Connection,
        selected: bool,
    ) -> Result<(Arc<Registry>, Vec<String>)> {
        let ids = if selected {
            self.ids.get(self.cursor).cloned().into_iter().collect()
        } else {
            self.registry.enabled_ids(conn)?
        };
        if ids.is_empty() {
            anyhow::bail!("Enable a producer before generating proposals");
        }
        Ok((Arc::clone(&self.registry), ids))
    }

    pub fn show_message(&mut self, message: &str) {
        self.message = Some(message.into());
    }

    pub fn refresh(&mut self, plugins: &Plugins) {
        let focused_id = self.ids.get(self.cursor).cloned();
        *self = Self::start(
            plugins.manager.clone(),
            plugins.database.clone(),
            plugins.legacy.clone(),
        );
        self.focused_id = focused_id;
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
                        Ok(ids) => {
                            self.cursor = self
                                .focused_id
                                .take()
                                .and_then(|id| ids.iter().position(|candidate| candidate == &id))
                                .unwrap_or_default();
                            self.ids = ids;
                        }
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

    pub fn view(
        &self,
        conn: &Connection,
        height: u16,
        theme: &crate::theme::Theme,
    ) -> Text<'static> {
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
        if let Some(id) = &self.removing {
            return Text::from(format!("Remove {}?", id.escape_debug()));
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
        let mut lines: Vec<Line> = lines.into_iter().map(Line::raw).collect();
        let count = usize::from(height).saturating_sub(lines.len());
        let start = (self.cursor + 1).saturating_sub(count);
        for (index, id) in self.ids.iter().enumerate().skip(start).take(count) {
            let producer = &self.registry.producers[id];

            let state = match self.registry.configuration(conn, id) {
                Ok(config) if config.enabled => ("Enabled", theme.success),
                Ok(_) => ("Disabled", theme.muted),
                Err(_) => ("Configuration error", theme.danger),
            };
            lines.push(theme.list_row(
                0,
                index == self.cursor,
                [
                    Span::raw(format!(
                        "{:>2}. {} · ",
                        index + 1,
                        producer.metadata().title.escape_debug()
                    )),
                    Span::styled(state.0, state.1),
                ],
            ));
        }
        Text::from(lines)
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
