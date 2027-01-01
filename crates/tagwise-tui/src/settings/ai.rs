use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Span, Text},
    widgets::{Paragraph, Wrap},
};
use tagwise_app::{AiConfig as Config, App, Model, ModelDiscovery, ProviderKind, set_ai_endpoint};

use crate::{
    components::{Autocomplete, Edit, InputKind, TextInput, field_row, selectable_rows},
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

pub(super) struct AiSettings {
    config: Config,
    cursor: usize,
    viewport: Viewport,
    input: Option<TextInput>,
    models: Option<Vec<Model>>,
    picker: Option<usize>,
    model_search: Option<TextInput>,
    open_picker: bool,
    discovery: Option<ModelDiscovery>,
    message: Option<String>,
}

impl Drop for AiSettings {
    fn drop(&mut self) {
        if let Some(discovery) = &self.discovery {
            discovery.cancel.cancel();
        }
    }
}

impl AiSettings {
    pub(super) fn open(app: &App) -> Result<Self> {
        Ok(Self {
            config: app.ai_config()?,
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
            "↑↓/Ctrl+N/P or h/l Move  ·  / Search  ·  Enter Select  ·  r Refresh models  ·  Esc Back"
        } else {
            "↑↓ j/k Move  ·  Enter Change  ·  ←/→ h/l Cycle  ·  m Edit model ID  ·  t Test connection  ·  Esc Back"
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
                self.message = Some(format!("{version} · {} available models", models.len()));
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
        self.discovery = Some(ModelDiscovery::start(&self.config)?);
        self.message = Some("Checking connection…".into());
        Ok(())
    }

    fn save(&mut self, app: &App, next: Config) -> Result<bool> {
        app.save_ai_config(&next)?;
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
        self.message = None;
        crate::notifications::error(error);
    }

    pub(super) fn close_requested(&self, key: KeyCode) -> bool {
        key == KeyCode::Esc && self.input.is_none() && self.picker.is_none()
    }

    pub(super) fn navigation_key(&self, key: KeyEvent) -> KeyCode {
        Autocomplete::navigation_key(key, self.picker.is_some())
    }

    pub(super) fn key(&mut self, key: KeyCode, app: &App) -> bool {
        match self.handle_key(key, app) {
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

    fn handle_key(&mut self, key: KeyCode, app: &App) -> Result<bool> {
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
                        Row::Address => set_ai_endpoint(&mut next, value.trim()),
                        Row::ApiKey => next.api_key = value.trim().into(),
                        Row::Model => next.model = value.trim().into(),
                        Row::Context => next.context_tokens = value.parse()?,
                        Row::Generation => next.generation_tokens = value.parse()?,
                        Row::Timeout => next.timeout_seconds = value.parse()?,
                        Row::Calls => next.max_calls = value.parse()?,
                        _ => unreachable!("only text and numeric settings open an editor"),
                    }
                    self.save(app, next)?;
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
                        self.save(app, next)?;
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
                        if let Some(next) = crate::list::navigate_choices(cursor, key, count) {
                            self.picker = Some(next);
                        }
                    }
                }
            }
            return Ok(false);
        }
        let key = crate::shortcuts::horizontal_key(key);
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
                    return self.save(app, next);
                }
                Row::ApiKey => {
                    self.input = Some(TextInput::new(String::new(), InputKind::Text));
                    self.message =
                        Some("Enter a new key, or save an empty field to clear it".into());
                }
                Row::Enabled => {
                    let mut next = self.config.clone();
                    next.enabled = match key {
                        KeyCode::Left => false,
                        KeyCode::Right => true,
                        _ => !next.enabled,
                    };
                    return self.save(app, next);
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

    pub(super) fn draw_controls(&self, frame: &mut Frame, area: Rect, theme: &Theme) -> bool {
        if self.picker.is_some() {
            return self.draw_model_picker(frame, area, theme);
        }
        let [title, body, notice] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(u16::from(self.message.is_some())),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new("AI").style(theme.accent), title);
        let rows: Vec<_> = self.rows().collect();
        for (y, (index, row)) in (body.y..body.bottom()).zip(self.viewport.visible(
            &rows,
            self.cursor,
            usize::from(body.height),
        )) {
            let focused = index == self.cursor;
            let surface = Rect {
                y,
                height: 1,
                ..body
            };
            let [label_area, control] = Layout::horizontal([
                Constraint::Length(23.min(body.width / 2)),
                Constraint::Min(0),
            ])
            .areas(surface);
            let name = row.label(self.config.provider);
            let label = theme.list_row(0, focused, [theme.key_label(name)]);
            frame
                .buffer_mut()
                .set_style(surface, theme.background.patch(label.style));
            frame.render_widget(Paragraph::new(label), label_area);
            if let Some(input) = self.input.as_ref().filter(|_| focused) {
                let widget = input.field(theme);
                let widget = if matches!(row, Row::ApiKey) {
                    widget.mask_char('•')
                } else {
                    widget
                };
                frame.render_widget(widget, control);
            } else {
                let value = crate::components::display_text(&row.value(&self.config));
                match row {
                    Row::Enabled => frame.render_widget(
                        ratcn::CheckboxWidget::new(&value, self.config.enabled)
                            .style(theme.checkbox_style())
                            .focused(focused),
                        control,
                    ),
                    Row::Provider => frame.render_widget(
                        ratcn::CycleWidget::new(&value)
                            .markers("‹", "›")
                            .style(theme.cycle_style())
                            .focused(focused),
                        Rect {
                            width: control.width.min(20),
                            ..control
                        },
                    ),
                    _ => frame.render_widget(Paragraph::new(value), control),
                }
            }
        }
        if let Some(message) = &self.message {
            frame.render_widget(
                Paragraph::new(message.escape_debug().to_string()).style(theme.muted),
                notice,
            );
        }
        true
    }

    pub(super) fn draw_model_picker(&self, frame: &mut Frame, area: Rect, theme: &Theme) -> bool {
        let Some(cursor) = self.picker else {
            return false;
        };
        let models = self.matching_models();
        if area.width < 24 || area.height < 6 || models.is_empty() {
            return false;
        }
        let [title, search_area, picker, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(u16::from(self.model_search.is_some())),
            Constraint::Min(4),
            Constraint::Length(u16::from(self.message.is_some())),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new("AI / Models").style(theme.accent), title);
        if let Some(search) = &self.model_search {
            frame.render_widget(
                search.widget(Span::styled("Search  ", theme.accent), theme),
                search_area,
            );
        }
        let names: Vec<_> = models
            .iter()
            .map(|model| crate::components::display_text(&model.name))
            .collect();
        let options: Vec<_> = names.iter().map(String::as_str).collect();
        let visible = self
            .viewport
            .visible(&models, cursor, usize::from(picker.height - 3));
        let mut visible = visible.peekable();
        let first = visible.peek().map_or(0, |(index, _)| *index);
        let rows: Vec<_> = visible
            .map(|(_, model)| Text::from(self.model_line(model, theme)))
            .collect();
        let current = crate::components::display_text(&self.config.model);
        frame.render_widget(
            ratcn::SelectWidget::new((!current.is_empty()).then_some(current.as_str()))
                .placeholder("Choose model")
                .style(theme.select_style())
                .open(true)
                .focused(self.model_search.is_none())
                .options(&options)
                .visible_item_rows(&rows)
                .focused_item(Some(cursor))
                .selected_item(
                    models
                        .iter()
                        .position(|model| model.name == self.config.model),
                )
                .first_item(first),
            picker,
        );
        if let Some(message) = &self.message {
            frame.render_widget(
                Paragraph::new(message.escape_debug().to_string())
                    .style(theme.muted)
                    .wrap(Wrap { trim: true }),
                footer,
            );
        }
        true
    }

    fn model_line(&self, model: &Model, theme: &Theme) -> Line<'static> {
        let name = crate::components::display_text(&model.name);
        let label = if model.name == self.config.model {
            format!("{name} (selected)")
        } else {
            name
        };
        match model.size {
            Some(size) => Line::from(Vec::from(
                theme.key_value(label, format!("{:.1} GB", size as f64 / 1e9)),
            )),
            None => Line::from(label),
        }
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
            lines.extend(selectable_rows(
                self.viewport.visible(&models, cursor, available),
                Some(cursor),
                0,
                theme,
                |model| self.model_line(model, theme),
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
                    let label = row.label(self.config.provider);
                    let mut spans =
                        Vec::from(theme.key_value(label, crate::components::display_text(&value)));
                    if let Some(input) = input {
                        spans.truncate(1);
                        spans.extend(input.spans(theme));
                    }
                    if matches!(row, Row::Test) {
                        spans = vec![theme.key_label(label)];
                    }
                    theme.list_row(0, selected, spans)
                },
            ));
        }
        if let Some(message) = &self.message {
            lines.push(Line::styled(
                message.escape_debug().to_string(),
                theme.muted,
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
        let app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        let mut settings = AiSettings::open(&app).unwrap();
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
        settings.key(KeyCode::Char('/'), &app);
        for character in "bETA".chars() {
            settings.key(KeyCode::Char(character), &app);
        }
        let rendered = settings.view(20, &Theme::default()).to_string();
        assert!(!rendered.contains("alpha"));
        assert!(rendered.contains("Beta:9b"));
        use crossterm::event::KeyModifiers;
        for (letter, cursor) in [('n', 1), ('p', 0), ('n', 1)] {
            let code = settings
                .navigation_key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL));
            settings.key(code, &app);
            assert_eq!(settings.picker, Some(cursor));
        }
        assert!(settings.key(KeyCode::Enter, &app));
        assert_eq!(app.ai_config().unwrap().model, "Beta:9b");
    }

    #[test]
    fn api_key_is_masked_and_cleared_when_changing_endpoints() {
        let app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        let mut settings = AiSettings::open(&app).unwrap();
        settings.key(KeyCode::Down, &app);
        assert!(settings.key(KeyCode::Enter, &app));
        settings.key(KeyCode::Down, &app);
        settings.key(KeyCode::Down, &app);
        settings.key(KeyCode::Enter, &app);
        for character in "fixture-key".chars() {
            settings.key(KeyCode::Char(character), &app);
        }
        let theme = Theme::default();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        let mut assert_masked = |settings: &AiSettings| {
            terminal
                .draw(|frame| assert!(settings.draw_controls(frame, frame.area(), &theme)))
                .unwrap();
            let screen = terminal.backend().to_string();
            assert!(screen.contains("••••"));
            assert!(!screen.contains("fixture-key"));
        };
        assert_masked(&settings);
        assert!(settings.key(KeyCode::Enter, &app));
        assert_eq!(app.ai_config().unwrap().api_key, "fixture-key");
        assert_masked(&settings);

        settings.key(KeyCode::Home, &app);
        settings.key(KeyCode::Down, &app);
        settings.key(KeyCode::Down, &app);
        settings.key(KeyCode::Enter, &app);
        settings.key(KeyCode::Delete, &app);
        for character in "https://example.test/gateway/v1".chars() {
            settings.key(KeyCode::Char(character), &app);
        }
        assert!(settings.key(KeyCode::Enter, &app));
        let config = app.ai_config().unwrap();
        assert_eq!(config.endpoint, "https://example.test/gateway/v1");
        assert!(config.api_key.is_empty());
    }
}
