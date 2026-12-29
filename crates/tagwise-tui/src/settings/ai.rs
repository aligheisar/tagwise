use std::thread::{self, JoinHandle};

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::text::{Line, Text};
use rusqlite::Connection;
use tagwise_llm::{Cancel, Config, Model, ProviderKind};

use crate::{
    components::{Autocomplete, Edit, InputKind, TextInput, field_row},
    list::Viewport,
    theme::Theme,
};

#[derive(Clone, Copy)]
enum Row {
    Enabled,
    Provider,
    Address,
    ApiKey,
    Model,
    Test,
    Context,
    Generation,
    Timeout,
    Calls,
}

const ROWS: [Row; 10] = [
    Row::Enabled,
    Row::Provider,
    Row::Address,
    Row::ApiKey,
    Row::Model,
    Row::Test,
    Row::Context,
    Row::Generation,
    Row::Timeout,
    Row::Calls,
];

impl Row {
    fn label(self, provider: ProviderKind) -> &'static str {
        match self {
            Self::Enabled => "Enable AI",
            Self::Address if provider == ProviderKind::Ollama => "Ollama address",
            Self::Address => "API base URL",
            Self::Provider => "Provider",
            Self::ApiKey => "API key",
            Self::Model => "Model",
            Self::Test => "Test connection",
            Self::Context => "Context tokens",
            Self::Generation => "Generation tokens",
            Self::Timeout => "Timeout (seconds)",
            Self::Calls => "Maximum model calls",
        }
    }

    fn value(self, config: &Config) -> String {
        match self {
            Self::Enabled => if config.enabled { "On" } else { "Off" }.into(),
            Self::Address => config.endpoint.clone(),
            Self::Provider => config.provider.label().into(),
            Self::ApiKey => if config.api_key.is_empty() {
                "Not set"
            } else {
                "••••••••"
            }
            .into(),
            Self::Model if config.model.is_empty() => "Select an installed model".into(),
            Self::Model => config.model.clone(),
            Self::Test => String::new(),
            Self::Context => config.context_tokens.to_string(),
            Self::Generation => config.generation_tokens.to_string(),
            Self::Timeout => config.timeout_seconds.to_string(),
            Self::Calls => config.max_calls.to_string(),
        }
    }
}

struct Discovery {
    cancel: Cancel,
    worker: JoinHandle<Result<(String, Vec<Model>)>>,
}

pub(super) struct AiSettings {
    config: Config,
    cursor: usize,
    viewport: Viewport,
    input: Option<TextInput>,
    models: Option<Vec<Model>>,
    picker: Option<usize>,
    model_search: Option<TextInput>,
    open_picker: bool,
    discovery: Option<Discovery>,
    message: Option<(String, bool)>,
}

impl Drop for AiSettings {
    fn drop(&mut self) {
        if let Some(discovery) = &self.discovery {
            discovery.cancel.cancel();
        }
    }
}

impl AiSettings {
    pub(super) fn open(conn: &Connection) -> Result<Self> {
        Ok(Self {
            config: tagwise_review::load_config(conn)?,
            cursor: 0,
            viewport: Viewport::default(),
            input: None,
            models: None,
            picker: None,
            model_search: None,
            open_picker: false,
            discovery: None,
            message: None,
        })
    }

    pub(super) fn typing(&self) -> bool {
        self.input.is_some() || self.model_search.is_some()
    }

    pub(super) fn shortcuts(&self) -> &'static str {
        if self.model_search.is_some() {
            "↑↓/Ctrl+N/P Select match  ·  Enter Choose model  ·  Esc Clear search"
        } else if self.input.is_some() {
            "Enter Save  ·  Esc Cancel"
        } else if self.picker.is_some() {
            "↑↓/Ctrl+N/P Move  ·  / Search  ·  Enter Select  ·  r Refresh models  ·  Esc Back"
        } else {
            "↑↓ j/k Move  ·  Enter Change  ·  m Edit model ID  ·  t Test connection  ·  Esc Back"
        }
    }

    fn show_picker(&mut self) {
        if let Some(models) = &self.models
            && !models.is_empty()
        {
            self.picker = Some(
                models
                    .iter()
                    .position(|model| model.name == self.config.model)
                    .unwrap_or(0),
            );
        }
    }

    fn matching_models(&self) -> Vec<&Model> {
        let query = self
            .model_search
            .as_ref()
            .map(|search| search.value().trim().to_lowercase());
        self.models
            .iter()
            .flatten()
            .filter(|model| {
                query
                    .as_ref()
                    .is_none_or(|query| model.name.to_lowercase().contains(query))
            })
            .collect()
    }

    pub(super) fn update(&mut self) {
        if !self
            .discovery
            .as_ref()
            .is_some_and(|job| job.worker.is_finished())
        {
            return;
        }
        let open_picker = std::mem::take(&mut self.open_picker);
        match self.discovery.take().unwrap().worker.join() {
            Ok(Ok((version, mut models))) => {
                models.sort_by(|a, b| a.name.cmp(&b.name));
                models.dedup_by(|a, b| a.name == b.name);
                self.message = Some((
                    format!("{version} · {} available models", models.len()),
                    false,
                ));
                self.models = Some(models);
                if open_picker {
                    self.show_picker();
                }
            }
            Ok(Err(error)) => self.error(error),
            Err(_) => self.error("Connection check stopped"),
        }
    }

    fn discover(&mut self, open_picker: bool) -> Result<()> {
        self.open_picker |= open_picker;
        if self.discovery.is_some() {
            return Ok(());
        }
        let provider = self.config.build_provider()?;
        let kind = self.config.provider;
        let cancel = Cancel::default();
        let control = self.config.control(cancel.clone());
        let worker = thread::Builder::new()
            .name("tagwise-ai-check".into())
            .spawn(move || {
                let label = if kind == ProviderKind::Ollama {
                    format!("Ollama {}", provider.test(&control)?)
                } else {
                    kind.label().into()
                };
                Ok((label, provider.models(&control)?))
            })?;
        self.discovery = Some(Discovery { cancel, worker });
        self.message = Some(("Checking connection…".into(), false));
        Ok(())
    }

    fn save(&mut self, conn: &Connection, next: Config) -> Result<bool> {
        tagwise_review::save_config(conn, &next)?;
        if self.config.endpoint != next.endpoint
            || self.config.provider != next.provider
            || self.config.api_key != next.api_key
        {
            if let Some(discovery) = self.discovery.take() {
                discovery.cancel.cancel();
            }
            self.models = None;
            self.open_picker = false;
        }
        self.config = next;
        self.message = None;
        Ok(true)
    }

    fn error(&mut self, error: impl std::fmt::Display) {
        self.message = Some((error.to_string(), true));
    }

    pub(super) fn close_requested(&self, key: KeyCode) -> bool {
        key == KeyCode::Esc && self.input.is_none() && self.picker.is_none()
    }

    pub(super) fn navigation_key(&self, key: KeyEvent) -> KeyCode {
        Autocomplete::navigation_key(key, self.picker.is_some())
    }

    pub(super) fn key(&mut self, key: KeyCode, conn: &Connection) -> bool {
        match self.handle_key(key, conn) {
            Ok(saved) => saved,
            Err(error) => {
                self.error(error);
                false
            }
        }
    }

    fn rows(&self) -> impl Iterator<Item = Row> + use<> {
        let show_api_key = self.config.provider == ProviderKind::OpenAi;
        ROWS.into_iter()
            .filter(move |row| show_api_key || !matches!(row, Row::ApiKey))
    }

    fn handle_key(&mut self, key: KeyCode, conn: &Connection) -> Result<bool> {
        let rows: Vec<_> = self.rows().collect();
        let row = rows[self.cursor];
        if let Some(input) = &mut self.input {
            match input.key(key) {
                Edit::Cancel => {
                    self.input = None;
                    self.message = None;
                }
                Edit::Pending => {}
                Edit::Confirm(value) => {
                    let mut next = self.config.clone();
                    match row {
                        Row::Address => {
                            if next.endpoint != value.trim() {
                                next.endpoint = value.trim().into();
                                next.api_key.clear();
                            }
                        }
                        Row::ApiKey => next.api_key = value.trim().into(),
                        Row::Model => next.model = value.trim().into(),
                        Row::Context => next.context_tokens = value.parse()?,
                        Row::Generation => next.generation_tokens = value.parse()?,
                        Row::Timeout => next.timeout_seconds = value.parse()?,
                        Row::Calls => next.max_calls = value.parse()?,
                        _ => unreachable!("only text and numeric settings open an editor"),
                    }
                    self.save(conn, next)?;
                    self.input = None;
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if let Some(cursor) = self.picker {
            match key {
                KeyCode::Esc => {
                    if self.model_search.take().is_some() {
                        self.show_picker();
                    } else {
                        self.picker = None;
                    }
                }
                KeyCode::Char('/') if self.model_search.is_none() => {
                    self.model_search = Some(TextInput::new(String::new(), InputKind::Text));
                }
                KeyCode::Char('r') if self.model_search.is_none() => {
                    self.picker = None;
                    self.discover(true)?;
                }
                KeyCode::Enter => {
                    if let Some(model) = self.matching_models().get(cursor) {
                        let mut next = self.config.clone();
                        next.model.clone_from(&model.name);
                        self.save(conn, next)?;
                        self.picker = None;
                        self.model_search = None;
                        return Ok(true);
                    }
                }
                KeyCode::Up | KeyCode::Down => {
                    self.picker = crate::list::navigate(cursor, key, self.matching_models().len());
                }
                _ => {
                    if let Some(search) = &mut self.model_search {
                        let before = search.value().to_owned();
                        search.key(key);
                        if search.value() != before {
                            self.picker = Some(0);
                        }
                    } else {
                        let count = self.models.as_ref().map_or(0, Vec::len);
                        if let Some(next) = crate::list::navigate(cursor, key, count) {
                            self.picker = Some(next);
                        }
                    }
                }
            }
            return Ok(false);
        }
        if let Some(cursor) = crate::list::navigate(self.cursor, key, rows.len()) {
            self.cursor = cursor;
        } else if key == KeyCode::Char('m') {
            self.cursor = rows
                .iter()
                .position(|row| matches!(row, Row::Model))
                .expect("model settings row");
            self.input = Some(TextInput::new(self.config.model.clone(), InputKind::Text));
        } else if key == KeyCode::Char('t') {
            self.discover(false)?;
        } else if matches!(
            key,
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right
        ) {
            match row {
                Row::Provider => {
                    let mut next = self.config.clone();
                    next.set_provider(match next.provider {
                        ProviderKind::Ollama => ProviderKind::OpenAi,
                        ProviderKind::OpenAi => ProviderKind::Ollama,
                    });
                    return self.save(conn, next);
                }
                Row::ApiKey => {
                    self.input = Some(TextInput::new(String::new(), InputKind::Text));
                    self.message = Some((
                        "Enter a new key, or save an empty field to clear it".into(),
                        false,
                    ));
                }
                Row::Enabled => {
                    let mut next = self.config.clone();
                    next.enabled = match key {
                        KeyCode::Left => false,
                        KeyCode::Right => true,
                        _ => !next.enabled,
                    };
                    return self.save(conn, next);
                }
                Row::Model
                    if self
                        .models
                        .as_ref()
                        .is_some_and(|models| !models.is_empty()) =>
                {
                    self.show_picker()
                }
                Row::Model => self.discover(true)?,
                Row::Test => self.discover(false)?,
                _ => {
                    self.input = Some(TextInput::new(
                        row.value(&self.config),
                        if matches!(row, Row::Address) {
                            InputKind::Text
                        } else {
                            InputKind::Integer
                        },
                    ))
                }
            }
        }
        Ok(false)
    }

    pub(super) fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        let available = usize::from(height.saturating_sub(3)).max(1);
        let mut lines = vec![Line::styled(
            if self.picker.is_some() {
                "AI / Models"
            } else {
                "AI"
            },
            theme.accent,
        )];
        if let Some(cursor) = self.picker {
            if let Some(search) = &self.model_search {
                lines.push(field_row(
                    "Search",
                    Some(""),
                    Some((false, search)),
                    0,
                    false,
                    theme,
                ));
            }
            let models = self.matching_models();
            if models.is_empty() {
                lines.push(Line::styled("No matching models", theme.muted));
            }
            let available = available
                .saturating_sub(usize::from(self.model_search.is_some()))
                .max(1);
            lines.extend(self.viewport.visible(&models, cursor, available).map(
                |(index, model)| {
                    let name = model.name.escape_debug().to_string();
                    let label = if model.name == self.config.model {
                        format!("{name} (selected)")
                    } else {
                        name
                    };
                    let content = match model.size {
                        Some(size) => Line::from(Vec::from(
                            theme.key_value(label, format!("{:.1} GB", size as f64 / 1e9)),
                        )),
                        None => Line::from(label),
                    };
                    theme.list_row(0, index == cursor, content)
                },
            ));
        } else {
            let rows: Vec<_> = self.rows().collect();
            lines.extend(self.viewport.visible(&rows, self.cursor, available).map(
                |(index, row)| {
                    let selected = index == self.cursor;
                    let mut value = row.value(&self.config);
                    let mut input = self.input.as_ref().filter(|_| selected);
                    if matches!(row, Row::ApiKey)
                        && let Some(draft) = input.take()
                    {
                        value = format!("{}▏", "•".repeat(draft.value().chars().count().min(24)));
                    }
                    field_row(
                        row.label(self.config.provider),
                        (!value.is_empty()).then_some(value.as_str()),
                        input.map(|input| (false, input)),
                        0,
                        selected,
                        theme,
                    )
                },
            ));
        }
        if let Some((message, error)) = &self.message {
            lines.push(Line::styled(
                message.escape_debug().to_string(),
                if *error { theme.warning } else { theme.muted },
            ));
        }
        Text::from(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_search_filters_case_insensitively_and_selects_the_visible_match() {
        let conn = tagwise_database::open_in_memory().unwrap();
        let mut settings = AiSettings::open(&conn).unwrap();
        settings.models = Some(
            ["alpha", "Beta:7b", "Beta:9b"]
                .into_iter()
                .map(|name| Model {
                    name: name.into(),
                    size: None,
                })
                .collect(),
        );
        settings.show_picker();
        settings.key(KeyCode::Char('/'), &conn);
        for character in "bETA".chars() {
            settings.key(KeyCode::Char(character), &conn);
        }
        let rendered = settings.view(20, &Theme::default()).to_string();
        assert!(!rendered.contains("alpha"));
        assert!(rendered.contains("Beta:9b"));
        use crossterm::event::KeyModifiers;
        for (letter, cursor) in [('n', 1), ('p', 0), ('n', 1)] {
            let code = settings
                .navigation_key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL));
            settings.key(code, &conn);
            assert_eq!(settings.picker, Some(cursor));
        }
        assert!(settings.key(KeyCode::Enter, &conn));
        assert_eq!(tagwise_review::load_config(&conn).unwrap().model, "Beta:9b");
    }

    #[test]
    fn api_key_is_masked_and_cleared_when_changing_endpoints() {
        let conn = tagwise_database::open_in_memory().unwrap();
        let mut settings = AiSettings::open(&conn).unwrap();
        settings.key(KeyCode::Down, &conn);
        assert!(settings.key(KeyCode::Enter, &conn));
        settings.key(KeyCode::Down, &conn);
        settings.key(KeyCode::Down, &conn);
        settings.key(KeyCode::Enter, &conn);
        for character in "fixture-key".chars() {
            settings.key(KeyCode::Char(character), &conn);
        }
        let theme = Theme::default();
        assert!(
            !settings
                .view(20, &theme)
                .to_string()
                .contains("fixture-key")
        );
        assert!(settings.key(KeyCode::Enter, &conn));
        assert_eq!(
            tagwise_review::load_config(&conn).unwrap().api_key,
            "fixture-key"
        );
        assert!(
            !settings
                .view(20, &theme)
                .to_string()
                .contains("fixture-key")
        );

        settings.key(KeyCode::Home, &conn);
        settings.key(KeyCode::Down, &conn);
        settings.key(KeyCode::Down, &conn);
        settings.key(KeyCode::Enter, &conn);
        settings.key(KeyCode::Delete, &conn);
        for character in "https://example.test/gateway/v1".chars() {
            settings.key(KeyCode::Char(character), &conn);
        }
        assert!(settings.key(KeyCode::Enter, &conn));
        let config = tagwise_review::load_config(&conn).unwrap();
        assert_eq!(config.endpoint, "https://example.test/gateway/v1");
        assert!(config.api_key.is_empty());
    }
}
