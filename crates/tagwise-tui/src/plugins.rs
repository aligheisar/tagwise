use std::{
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Result, anyhow};
use crossterm::event::KeyCode;
use ratatui::text::Text;
use rusqlite::Connection;
use tagwise_plugin_manager::{PluginManager, ProducerConfig, Registry};

pub struct Plugins {
    manager: PluginManager,
    pub(crate) conn: Connection,
    registry: Registry,
    selection: usize,
    input: Option<(Edit, String)>,
    message: String,
    diagnostic_offset: usize,
}

#[derive(Clone, Copy)]
enum Edit {
    Install,
    Arguments,
}

impl Plugins {
    pub fn open() -> Result<Self> {
        let home = env::var_os("HOME")
            .or_else(|| env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let location = |override_key, xdg_key, fallback: &str| -> Result<PathBuf> {
            if let Some(path) = env::var_os(override_key) {
                return Ok(path.into());
            }
            env::var_os(xdg_key)
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(fallback)))
                .map(|path| path.join("tagwise"))
                .ok_or_else(|| anyhow!("set {override_key} to a TagWise directory"))
        };
        let config = location("TAGWISE_CONFIG_DIR", "XDG_CONFIG_HOME", ".config")?;
        let data = location("TAGWISE_DATA_DIR", "XDG_DATA_HOME", ".local/share")?;
        fs::create_dir_all(&data)?;
        let executable = env::current_exe()?;
        let bin = executable.parent().expect("executable has a parent");
        let mut built_in = vec![bin.join("plugins"), bin.join("../share/tagwise/plugins")];
        if let Some(paths) = env::var_os("TAGWISE_BUILTIN_PLUGIN_DIRS") {
            built_in.extend(env::split_paths(&paths));
        }
        let source_plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        if !built_in.iter().any(|path| path.is_dir()) && source_plugins.is_dir() {
            built_in.push(source_plugins);
        }
        let manager = PluginManager {
            installed: env::var_os("TAGWISE_PLUGIN_DIR")
                .map_or_else(|| config.join("plugins"), PathBuf::from),
            built_in,
            builds: data.join("plugin-builds"),
            cargo: "cargo".into(),
        };
        Ok(Self {
            manager,
            conn: tagwise_database::open(data.join("tagwise.sqlite3"))?,
            registry: Registry::default(),
            selection: 0,
            input: None,
            message: String::new(),
            diagnostic_offset: 0,
        })
    }

    pub fn prepare(&mut self, id: &str, library: &str, batch: &str) -> Result<()> {
        self.refresh();
        for diagnostic in &self.registry.diagnostics {
            eprintln!("{}: {}", diagnostic.path.display(), diagnostic.message);
        }
        let run = self.registry.run(&mut self.conn, id, library, batch)?;
        let timestamp: String =
            self.conn
                .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
                    row.get(0)
                })?;
        tagwise_database::operation_store::prepare(&mut self.conn, &run.batch, &timestamp)?;
        if !run.stderr.is_empty() {
            eprintln!("{}", run.stderr);
        }
        for diagnostic in run.diagnostics {
            eprintln!("{diagnostic:?}");
        }
        println!(
            "Prepared batch {batch} with {} proposed operations",
            run.batch.operations.len()
        );
        Ok(())
    }

    pub fn preview(&mut self, library: &str, ids: &[String]) -> Result<()> {
        self.refresh();
        for diagnostic in &self.registry.diagnostics {
            eprintln!("{}: {}", diagnostic.path.display(), diagnostic.message);
        }
        let projection = self
            .registry
            .preview_ordered(&mut self.conn, ids, library)?;
        println!("{}", serde_json::to_string_pretty(&projection)?);
        Ok(())
    }

    pub fn refresh(&mut self) {
        self.registry = self.manager.refresh(&self.conn);
        self.selection = self.selection.min(self.row_count().saturating_sub(1));
    }

    fn row_count(&self) -> usize {
        self.registry.producers.len() + self.registry.diagnostics.len()
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.editing() {
            "Enter Save  ·  Esc Cancel"
        } else {
            "↑↓ j/k Move  ·  i Install  ·  Space Toggle  ·  a Arguments  ·  r Refresh  ·  Esc Libraries  ·  q Quit"
        }
    }

    pub fn inspector(&self) -> Text<'static> {
        if let Some((id, producer)) = self.registry.producers.iter().nth(self.selection) {
            let config = match self.registry.configuration(&self.conn, id) {
                Ok(config) => format!(
                    "{}\n\nArguments\n{}",
                    if config.enabled {
                        "Enabled"
                    } else {
                        "Disabled"
                    },
                    serde_json::to_string_pretty(&config.arguments).unwrap_or_default()
                ),
                Err(error) => error.to_string(),
            };
            return Text::from(format!("{}\n{id}\n\n{config}", producer.metadata().title));
        }
        let Some(diagnostic) = self
            .selection
            .checked_sub(self.registry.producers.len())
            .and_then(|index| self.registry.diagnostics.get(index))
        else {
            return Text::from("Install a plugin to see its configuration.");
        };
        let output = diagnostic
            .message
            .lines()
            .skip(self.diagnostic_offset)
            .take(9)
            .collect::<Vec<_>>()
            .join("\n");
        Text::from(format!(
            "{}\n\nPgUp/PgDn Compiler output\n{output}",
            diagnostic.path.display()
        ))
    }

    pub fn view(&self, inline_details: bool) -> Text<'static> {
        let mut lines = vec![
            "TagWise · Plugins".into(),
            self.manager.installed.display().to_string(),
        ];
        if self.row_count() == 0 {
            lines.push("No plugins found".into());
        }
        let start = self.selection.saturating_sub(3);
        for (index, (id, producer)) in self
            .registry
            .producers
            .iter()
            .enumerate()
            .skip(start)
            .take(7)
        {
            let state = match self.registry.configuration(&self.conn, id) {
                Ok(config) if config.enabled => "enabled",
                Ok(_) => "disabled",
                Err(_) => "configuration error",
            };
            lines.push(format!(
                "{} {} ({id}, {state})",
                self.marker(index),
                producer.metadata().title
            ));
        }
        for (index, diagnostic) in self.registry.diagnostics.iter().enumerate() {
            let index = index + self.registry.producers.len();
            if (start..start + 7).contains(&index) {
                lines.push(format!(
                    "{} Error · {}",
                    self.marker(index),
                    diagnostic.path.display()
                ));
            }
        }
        if !self.message.is_empty() {
            lines.push(self.message.clone());
        }
        if let Some((edit, value)) = &self.input {
            let label = match edit {
                Edit::Install => "Cargo project directory",
                Edit::Arguments => "Arguments JSON",
            };
            lines.push(format!("{label} · Enter to save, Esc to cancel"));
            lines.push(value.clone());
        }
        let mut text = Text::from(lines.join("\n"));
        if inline_details && !self.editing() {
            text.lines.push("".into());
            text.lines.extend(self.inspector().lines);
        }
        text
    }

    fn marker(&self, index: usize) -> &'static str {
        if index == self.selection { ">" } else { " " }
    }

    pub fn editing(&self) -> bool {
        self.input.is_some()
    }

    pub fn key(&mut self, key: KeyCode) -> bool {
        if let Some((edit, value)) = &mut self.input {
            match key {
                KeyCode::Esc => self.input = None,
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char(character) => value.push(character),
                KeyCode::Enter => {
                    let edit = *edit;
                    let value = std::mem::take(value);
                    if let Err(error) = self.save(edit, &value) {
                        self.message = error.to_string();
                        self.input = Some((edit, value));
                    } else {
                        self.input = None;
                        self.message = "Saved".into();
                    }
                }
                _ => {}
            }
            return false;
        }
        match key {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Up | KeyCode::Char('k') => {
                self.selection = self.selection.saturating_sub(1);
                self.message.clear();
                self.diagnostic_offset = 0;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selection = (self.selection + 1).min(self.row_count().saturating_sub(1));
                self.message.clear();
                self.diagnostic_offset = 0;
            }
            KeyCode::PageUp => self.diagnostic_offset = self.diagnostic_offset.saturating_sub(9),
            KeyCode::PageDown => {
                if let Some(diagnostic) = self
                    .selection
                    .checked_sub(self.registry.producers.len())
                    .and_then(|index| self.registry.diagnostics.get(index))
                {
                    self.diagnostic_offset = (self.diagnostic_offset + 9)
                        .min(diagnostic.message.lines().count().saturating_sub(1));
                }
            }
            KeyCode::Char('r') => {
                self.message.clear();
                self.diagnostic_offset = 0;
                self.refresh();
            }
            KeyCode::Char('i') => self.input = Some((Edit::Install, String::new())),
            KeyCode::Char('a' | ' ') => {
                if let Err(error) = self.edit_selected(key) {
                    self.message = error.to_string();
                }
            }
            _ => {}
        }
        false
    }

    fn edit_selected(&mut self, key: KeyCode) -> Result<()> {
        let Some((id, producer)) = self.registry.producers.iter().nth(self.selection) else {
            return Ok(());
        };
        let config = self.registry.configuration(&self.conn, id)?;
        if key == KeyCode::Char(' ') {
            self.registry.set_enabled(&self.conn, id, !config.enabled)?;
        } else {
            self.message = producer
                .metadata()
                .arguments
                .iter()
                .map(|argument| {
                    format!(
                        "{} · {:?} · {}",
                        argument.name, argument.kind, argument.description
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let mut arguments = config.arguments;
            for definition in &producer.metadata().arguments {
                if let Some(default) = &definition.value {
                    arguments
                        .entry(definition.name.clone())
                        .or_insert_with(|| default.clone());
                }
            }
            self.input = Some((Edit::Arguments, serde_json::to_string(&arguments)?));
        }
        Ok(())
    }

    fn save(&mut self, edit: Edit, value: &str) -> Result<()> {
        match edit {
            Edit::Install => {
                self.manager.install(Path::new(value.trim()))?;
                self.refresh();
            }
            Edit::Arguments => {
                let id = self
                    .registry
                    .producers
                    .keys()
                    .nth(self.selection)
                    .expect("selected producer");
                let enabled = self.registry.configuration(&self.conn, id)?.enabled;
                let arguments = serde_json::from_str(value)?;
                self.registry.configure(
                    &mut self.conn,
                    id,
                    ProducerConfig { enabled, arguments },
                )?;
            }
        }
        Ok(())
    }
}
