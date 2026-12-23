use std::{
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
};

use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use rusqlite::Connection;
use tagwise_producer_manager::{ProducerManager, ProducerStep, Registry};

use crate::{
    plugins::Plugins,
    producer_config::{Config, display_value},
    undo::{Direction, Undo},
};

pub struct Producers {
    input: Option<String>,
    config: Option<Config>,
    removing: Option<String>,
    worker: Option<JoinHandle<Result<Registry>>>,
    registry: Arc<Registry>,
    ids: Vec<String>,
    cursor: usize,
    steps: Vec<ProducerStep>,
    undo: Undo<Vec<ProducerStep>>,
    picker: Option<usize>,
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
    pub fn start(manager: ProducerManager, database: PathBuf) -> Self {
        let spawn = thread::Builder::new()
            .name("tagwise-producers".into())
            .spawn(move || {
                let conn = tagwise_database::open(database)?;
                Ok(manager.refresh_with_bundled(&conn))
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
            steps: Vec::new(),
            undo: Undo::default(),
            picker: None,
            message,
        }
    }

    pub fn editing(&self) -> bool {
        self.input.is_some()
            || self.config.is_some()
            || self.removing.is_some()
            || self.picker.is_some()
    }

    pub fn typing(&self) -> bool {
        self.input.is_some() || self.config.as_ref().is_some_and(Config::typing)
    }

    pub fn can_remove(&self) -> bool {
        !self.editing() || (self.picker.is_some() && self.removing.is_none())
    }

    pub fn begin_install(&mut self) {
        self.input = Some(String::new());
        self.message = None;
    }

    pub fn begin_picker(&mut self) {
        self.message = None;
        self.picker = Some(0);
    }

    pub fn remove_step(&mut self) {
        if self.cursor < self.steps.len() {
            let before = self.steps.clone();
            self.steps.remove(self.cursor);
            self.undo.record(before, self.steps.clone());
            self.cursor = self.cursor.min(self.steps.len().saturating_sub(1));
        }
    }

    pub fn begin_arguments(&mut self) {
        let Some(step) = self.steps.get(self.cursor) else {
            return;
        };
        let Some(producer) = self.registry.producers.get(&step.producer_id) else {
            self.show_message("Producer is unavailable");
            return;
        };
        let metadata = producer.metadata();
        if metadata.arguments.is_empty() {
            return;
        }
        self.config = Some(Config::new(
            step.instance_id.clone(),
            metadata.title.clone(),
            metadata.arguments.clone(),
            step.arguments.clone(),
        ));
    }

    fn add_step(&mut self, conn: &Connection, producer_id: String) -> Result<()> {
        let arguments = self.registry.configuration(conn, &producer_id)?.arguments;
        let instance_id =
            conn.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
        let before = self.steps.clone();
        self.steps.push(ProducerStep {
            instance_id,
            producer_id,
            arguments,
        });
        self.undo.record(before, self.steps.clone());
        self.cursor = self.steps.len() - 1;
        self.picker = None;
        self.begin_arguments();
        Ok(())
    }

    pub fn configuring(&self) -> bool {
        self.config.is_some()
    }

    pub fn edit_shortcuts(&self) -> &'static str {
        if self.removing.is_some() {
            return "Enter Remove producer  ·  Esc Cancel";
        }
        if self.picker.is_some() {
            return "↑↓ j/k Move  ·  Enter Add  ·  dd/Delete Uninstall  ·  Esc Back";
        }
        self.config.as_ref().map_or(
            "Enter Install  ·  Ctrl+W Delete word  ·  Esc Cancel",
            Config::shortcuts,
        )
    }

    pub fn edit(&mut self, key: KeyCode, plugins: &mut Plugins) {
        if let Some(id) = &self.removing {
            match key {
                KeyCode::Esc => self.removing = None,
                KeyCode::Enter => match self.registry.uninstall(id) {
                    Ok(()) => self.refresh(plugins),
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
                let config = self.config.take().unwrap();
                let before = self.steps.clone();
                if let Some(step) = self
                    .steps
                    .iter_mut()
                    .find(|step| step.instance_id == config.instance_id)
                {
                    step.arguments = config.values;
                    self.undo.record(before, self.steps.clone());
                }
            } else {
                config.key(key);
            }
            return;
        }
        if let Some(cursor) = self.picker {
            match key {
                KeyCode::Esc => {
                    self.picker = None;
                    self.message = None;
                }
                KeyCode::Enter => {
                    if let Some(id) = self.ids.get(cursor).cloned()
                        && let Err(error) = self.add_step(&plugins.conn, id)
                    {
                        self.show_message(&error.to_string());
                    }
                }
                KeyCode::Delete => {
                    if let Some(id) = self.ids.get(cursor) {
                        if self.registry.removable(id) {
                            self.removing = Some(id.clone());
                        } else {
                            self.show_message("Built-in producers cannot be removed");
                        }
                    }
                }
                _ => self.picker = Some(destination(cursor, self.ids.len(), key)),
            }
            return;
        }
        let Some(value) = &mut self.input else { return };
        match key {
            KeyCode::Esc => {
                self.input = None;
                self.message = None;
            }
            KeyCode::Backspace | KeyCode::Char(_) => crate::components::edit_text(value, key),
            KeyCode::Enter => match plugins.manager.install(Path::new(value.trim())) {
                Ok(()) => self.refresh(plugins),
                Err(error) => self.message = Some(error.to_string()),
            },
            _ => {}
        }
    }

    pub fn proposal_source(&self, selected: bool) -> Result<(Arc<Registry>, Vec<ProducerStep>)> {
        let steps = if selected {
            self.steps.get(self.cursor).cloned().into_iter().collect()
        } else {
            self.steps.clone()
        };
        if steps.is_empty() {
            anyhow::bail!("Add a producer before generating proposals");
        }
        Ok((Arc::clone(&self.registry), steps))
    }

    pub fn show_message(&mut self, message: &str) {
        self.message = Some(message.into());
    }

    pub fn refresh(&mut self, plugins: &Plugins) {
        let mut refreshed = Self::start(plugins.manager.clone(), plugins.database.clone());
        refreshed.steps = std::mem::take(&mut self.steps);
        refreshed.cursor = self.cursor;
        refreshed.undo = std::mem::take(&mut self.undo);
        *self = refreshed;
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

    pub fn key(&mut self, key: KeyCode) {
        if let Some(direction) = Direction::from_key(key) {
            if let Some((_, steps)) = self.undo.change(direction) {
                let focused = self.steps.get(self.cursor);
                self.cursor = focused
                    .and_then(|step| {
                        steps
                            .iter()
                            .position(|candidate| candidate.instance_id == step.instance_id)
                    })
                    .unwrap_or_else(|| self.cursor.min(steps.len().saturating_sub(1)));
                self.steps = steps.clone();
                self.undo.complete(direction);
                self.message = None;
            }
            return;
        }

        let next = destination(self.cursor, self.steps.len(), key);
        if matches!(key, KeyCode::Char('J' | 'K')) && next != self.cursor {
            let before = self.steps.clone();
            self.steps.swap(self.cursor, next);
            self.undo.record(before, self.steps.clone());
        }
        self.cursor = next;
    }

    pub fn view(&self, height: u16, theme: &crate::theme::Theme) -> Text<'static> {
        if self.loading() {
            return Text::from("Discovering producers…");
        }
        if let Some(config) = &self.config {
            return config.view(height, theme);
        }
        let mut lines = Vec::new();
        if let Some(message) = &self.message {
            lines.push(message.escape_debug().to_string());
        }
        if let Some(id) = &self.removing {
            return crate::components::confirmation(
                format!("Remove {}?", id.escape_debug()),
                None,
                theme,
            );
        }
        if let Some(value) = &self.input {
            let mut lines: Vec<Line> = lines.into_iter().map(Line::raw).collect();
            lines.push(crate::components::input_line(
                "Cargo project directory",
                "",
                theme,
            ));
            lines.push(crate::components::input_line("", value, theme));
            return Text::from(lines);
        }
        if let Some(diagnostic) = self.registry.diagnostics.first() {
            lines.push(format!("{} unavailable", self.registry.diagnostics.len()));
            lines.extend(diagnostic.message.lines().take(4).map(str::to_owned));
        }
        let mut lines: Vec<Line> = lines.into_iter().map(Line::raw).collect();
        let count = usize::from(height).saturating_sub(lines.len());
        if let Some(cursor) = self.picker {
            if self.ids.is_empty() {
                lines.push(crate::components::Status::Muted.line("No producers available", theme));
            }
            for (index, id) in crate::list::visible(&self.ids, cursor, count) {
                lines.push(
                    theme.list_row(
                        0,
                        index == cursor,
                        [Span::raw(
                            self.registry.producers[id]
                                .metadata()
                                .title
                                .escape_debug()
                                .to_string(),
                        )],
                    ),
                );
            }
        } else {
            if self.steps.is_empty() {
                lines.push(
                    crate::components::Status::Muted.line("Press a to add a producer", theme),
                );
            }
            for (index, step) in crate::list::visible(&self.steps, self.cursor, count) {
                let title = self
                    .registry
                    .producers
                    .get(&step.producer_id)
                    .map(|producer| producer.metadata().title.as_str())
                    .unwrap_or(&step.producer_id);
                lines.push(theme.list_row(
                    0,
                    index == self.cursor,
                    [Span::raw(format!(
                        "{:>2}. {}",
                        index + 1,
                        title.escape_debug()
                    ))],
                ));
            }
        }
        Text::from(lines)
    }

    pub fn inspector(&self) -> Text<'static> {
        if let Some(config) = &self.config {
            return config.inspector();
        }
        let step = self
            .picker
            .is_none()
            .then(|| self.steps.get(self.cursor))
            .flatten();
        let id = match self.picker {
            Some(cursor) => self.ids.get(cursor),
            None => step.map(|step| &step.producer_id),
        };
        let Some(id) = id else {
            return Text::default();
        };
        let producer = self.registry.producers.get(id);
        let mut details = match producer {
            Some(producer) => {
                let metadata = producer.metadata();
                format!(
                    "{}\n{} · v{}\n\n{}",
                    metadata.title.escape_debug(),
                    id.escape_debug(),
                    metadata.version.escape_debug(),
                    metadata.description.escape_debug()
                )
            }
            None => format!("{} · Unavailable", id.escape_debug()),
        };
        if let Some(step) = step {
            let arguments: Vec<_> = match producer {
                Some(producer) => producer
                    .metadata()
                    .arguments
                    .iter()
                    .map(|field| {
                        let override_value = step.arguments.get(&field.name);
                        let value = override_value.or(field.value.as_ref());
                        let suffix = if override_value.is_none() && value.is_some() {
                            " [default]"
                        } else {
                            ""
                        };
                        argument_line(&field.name, value, suffix)
                    })
                    .collect(),
                None => step
                    .arguments
                    .iter()
                    .map(|(name, value)| argument_line(name, Some(value), ""))
                    .collect(),
            };
            if !arguments.is_empty() {
                details.push_str("\n\nArguments\n");
                details.push_str(&arguments.join("\n"));
            }
            details.push_str(&format!("\n\nStep ID {}", step.instance_id));
        }
        Text::from(details)
    }
}

fn argument_line(name: &str, value: Option<&tagwise_core::ArgumentValue>, suffix: &str) -> String {
    let value = value.map_or_else(|| "(unset)".into(), display_value);
    format!("{}: {}{suffix}", name.escape_debug(), value.escape_debug())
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
