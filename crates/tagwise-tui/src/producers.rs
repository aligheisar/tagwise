use std::{
    cell::Cell,
    path::PathBuf,
    sync::Arc,
    thread::{self, JoinHandle},
};

use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use rusqlite::Connection;
use tagwise_core::{ArgumentKind, ArgumentValue, ProducerArgument};
use tagwise_producer_manager::{ProducerManager, ProducerMetadata, ProducerStep, Registry};

use crate::{
    components::{Edit, InputKind, TextInput},
    plugins::Plugins,
    producer_config::{Config, display_value},
    producer_templates::{Template, TemplateStep},
    theme::Theme,
    undo::{Direction, Undo},
};

pub struct PendingRun {
    pub library: String,
    pub registry: Arc<Registry>,
    pub steps: Vec<ProducerStep>,
    detail: String,
    estimated_scope: String,
}

pub struct Producers {
    config: Option<Config>,
    pending_run: Option<PendingRun>,
    removing: Option<String>,
    creation: Option<Config>,
    creating: Option<JoinHandle<Result<()>>>,
    worker: Option<JoinHandle<Result<Registry>>>,
    registry: Arc<Registry>,
    ids: Vec<String>,
    cursor: usize,
    details_scroll: Cell<u16>,
    steps: Vec<ProducerStep>,
    undo: Undo<Vec<ProducerStep>>,
    picker: Option<usize>,
    templates: Option<(Vec<Template>, usize)>,
    template_name: Option<TextInput>,
    deleting_template: bool,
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
            config: None,
            pending_run: None,
            removing: None,
            creation: None,
            creating: None,
            worker,
            registry: Arc::new(Registry::default()),
            ids: Vec::new(),
            cursor: 0,
            details_scroll: Cell::new(0),
            steps: Vec::new(),
            undo: Undo::default(),
            picker: None,
            templates: None,
            template_name: None,
            deleting_template: false,
            message,
        }
    }

    pub fn editing(&self) -> bool {
        self.pending_run.is_some()
            || self.config.is_some()
            || self.creation.is_some()
            || self.removing.is_some()
            || self.picker.is_some()
            || self.templates_open()
    }

    pub fn confirming(&self) -> bool {
        self.pending_run.is_some() || self.removing.is_some() || self.deleting_template
    }

    pub fn typing(&self) -> bool {
        self.template_name.is_some()
            || self.config.as_ref().is_some_and(Config::typing)
            || self.creation.as_ref().is_some_and(Config::typing)
    }

    pub fn can_remove(&self) -> bool {
        !self.editing()
            || (self.templates.is_some() && !self.typing() && !self.confirming())
            || (self.picker.is_some() && self.removing.is_none() && self.creation.is_none())
    }

    pub fn begin_create(&mut self) {
        self.details_scroll.set(0);
        let fields = [
            ("Name", "Cargo package and directory name", true),
            ("ID", "Unique producer ID. Defaults to Name", false),
            ("Title", "Display title. Defaults to Name", false),
            ("Description", "Description shown in the inspector", false),
            ("Version", "Cargo package version. Defaults to 0.1.0", false),
            ("Tags", "Comma-separated category tags", false),
            (
                "Local SDK override",
                "Leave blank to download from crates.io",
                false,
            ),
        ]
        .into_iter()
        .map(|(name, description, required)| ProducerArgument {
            name: name.into(),
            description: description.into(),
            required,
            kind: ArgumentKind::String { choices: None },
            value: None,
        })
        .collect();
        self.creation = Some(Config::new(
            String::new(),
            "Create custom producer".into(),
            fields,
            Default::default(),
        ));
    }

    pub fn begin_picker(&mut self) {
        self.details_scroll.set(0);
        self.message = None;
        self.picker = Some(0);
    }

    pub fn templates_open(&self) -> bool {
        self.templates.is_some() || self.template_name.is_some()
    }

    pub fn begin_templates(&mut self, conn: &Connection) {
        self.message = None;
        self.details_scroll.set(0);
        match Template::load(conn) {
            Ok(templates) => self.templates = Some((templates, 0)),
            Err(error) => self.show_message(&error.to_string()),
        }
    }

    pub fn begin_save_template(&mut self) {
        if self.steps.is_empty() {
            self.show_message("Add a producer before saving a template");
            return;
        }
        self.message = None;
        self.template_name = Some(TextInput::new(String::new(), InputKind::Text));
    }

    fn apply_template(&mut self, conn: &Connection) -> Result<()> {
        let (templates, cursor) = self.templates.as_ref().expect("template picker is open");
        let mut steps = Vec::new();
        for step in &templates[*cursor].steps {
            anyhow::ensure!(
                self.registry.producers.contains_key(&step.producer_id),
                "Producer {:?} is unavailable",
                step.producer_id
            );
            steps.push(ProducerStep {
                instance_id: conn
                    .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?,
                producer_id: step.producer_id.clone(),
                arguments: step.arguments.clone(),
            });
        }
        let before = std::mem::replace(&mut self.steps, steps);
        self.undo.record(before, self.steps.clone());
        self.cursor = 0;
        self.templates = None;
        self.message = None;
        Ok(())
    }

    fn reload_templates(&mut self, conn: &Connection, selected: Option<&str>, message: &str) {
        let previous = self.templates.as_ref().map_or(0, |(_, cursor)| *cursor);
        match Template::load(conn) {
            Ok(templates) => {
                let cursor = templates
                    .iter()
                    .position(|template| !template.built_in && selected == Some(&template.name))
                    .unwrap_or_else(|| previous.min(templates.len().saturating_sub(1)));
                self.templates = Some((templates, cursor));
                self.show_message(message);
            }
            Err(error) => {
                self.templates = None;
                self.show_message(&format!("{message}. Could not reload templates: {error}"));
            }
        }
    }

    fn edit_template(&mut self, key: KeyCode, conn: &Connection) {
        if self.deleting_template {
            self.deleting_template = false;
            if key == KeyCode::Enter
                && let Some((templates, cursor)) = &self.templates
            {
                match Template::delete(conn, &templates[*cursor].name) {
                    Ok(()) => self.reload_templates(conn, None, "Template deleted"),
                    Err(error) => self.show_message(&error.to_string()),
                }
            }
        } else if let Some(input) = &mut self.template_name {
            self.message = None;
            match input.key(key) {
                Edit::Cancel => self.template_name = None,
                Edit::Confirm(name) => {
                    if let Some((templates, cursor)) = &self.templates {
                        let name = name.trim().to_owned();
                        match Template::rename(conn, &templates[*cursor].name, &name) {
                            Ok(()) => {
                                self.template_name = None;
                                self.reload_templates(conn, Some(&name), "Template renamed");
                            }
                            Err(error) => self.show_message(&error.to_string()),
                        }
                        return;
                    }
                    let steps = self
                        .steps
                        .iter()
                        .map(|step| {
                            let mut arguments = step.arguments.clone();
                            if let Some(producer) = self.registry.producers.get(&step.producer_id) {
                                for field in &producer.metadata().arguments {
                                    if let Some(value) = &field.value {
                                        arguments
                                            .entry(field.name.clone())
                                            .or_insert_with(|| value.clone());
                                    }
                                }
                            }
                            TemplateStep {
                                producer_id: step.producer_id.clone(),
                                arguments,
                            }
                        })
                        .collect::<Vec<_>>();
                    match Template::save(conn, name, &steps) {
                        Ok(()) => {
                            self.template_name = None;
                            self.show_message("Template saved");
                        }
                        Err(error) => self.show_message(&error.to_string()),
                    }
                }
                Edit::Pending => {}
            }
        } else if let Some((templates, cursor)) = &mut self.templates {
            match key {
                KeyCode::Esc => {
                    self.templates = None;
                    self.message = None;
                }
                KeyCode::Enter => {
                    if let Err(error) = self.apply_template(conn) {
                        self.show_message(&error.to_string());
                    }
                }
                KeyCode::Char('r') | KeyCode::Delete => {
                    let template = &templates[*cursor];
                    if template.built_in {
                        self.show_message("Only custom templates can be renamed or deleted");
                    } else {
                        self.message = None;
                        if key == KeyCode::Delete {
                            self.deleting_template = true;
                        } else {
                            self.template_name =
                                Some(TextInput::new(template.name.clone(), InputKind::Text));
                        }
                    }
                }
                _ => {
                    self.message = None;
                    *cursor = destination(*cursor, templates.len(), key);
                }
            }
        }
    }

    pub fn remove_step(&mut self) {
        self.details_scroll.set(0);
        if self.cursor < self.steps.len() {
            let before = self.steps.clone();
            self.steps.remove(self.cursor);
            self.undo.record(before, self.steps.clone());
            self.cursor = self.cursor.min(self.steps.len().saturating_sub(1));
        }
    }

    pub fn begin_arguments(&mut self) {
        self.details_scroll.set(0);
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
        let mut config = Config::new(
            step.instance_id.clone(),
            metadata.title.clone(),
            metadata.arguments.clone(),
            step.arguments.clone(),
        );
        if step.producer_id == tagwise_producer_manager::AI_INSTRUCTIONS_ID {
            config.instruction_presets = Some(&tagwise_producer_manager::AI_INSTRUCTION_PRESETS);
        }
        self.config = Some(config);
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
        self.config.is_some() || self.creation.is_some()
    }

    pub fn edit_shortcuts(&self) -> &'static str {
        if self.deleting_template {
            return "y Delete template  ·  n Cancel";
        }
        if self.template_name.is_some() {
            return if self.templates.is_some() {
                "Enter Rename template  ·  Esc Cancel"
            } else {
                "Enter Save template  ·  Esc Cancel"
            };
        }
        if self.templates.is_some() {
            return "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  PgUp/PgDn Scroll details  ·  Enter Replace steps  ·  r Rename  ·  dd/Delete Delete template  ·  Esc Back";
        }
        if self.removing.is_some() {
            return "y OK  ·  n No";
        }
        if let Some(form) = &self.creation {
            return if form.editing() {
                form.shortcuts()
            } else {
                "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  Enter Edit  ·  s Create  ·  Esc Cancel"
            };
        }
        if self.picker.is_some() {
            return "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  PgUp/PgDn Scroll details  ·  Enter Add  ·  n Create  ·  dd/Delete Remove  ·  Esc Back";
        }
        self.config.as_ref().map_or("", Config::shortcuts)
    }

    pub fn edit(&mut self, key: KeyCode, plugins: &mut Plugins) {
        if self.templates_open() {
            if self.templates.is_some() && !self.typing() && !self.confirming() {
                if self.scroll_details(key) {
                    return;
                }
                self.details_scroll.set(0);
            }
            self.edit_template(key, &plugins.conn);
            return;
        }
        if self.picker.is_some()
            && !self.configuring()
            && !self.confirming()
            && self.scroll_details(key)
        {
            return;
        }
        self.details_scroll.set(0);
        if let Some(form) = &mut self.creation {
            match key {
                KeyCode::Esc if !form.editing() => self.creation = None,
                KeyCode::Char('s') if !form.editing() => {
                    let field = |key| match form.values.get(key) {
                        Some(ArgumentValue::String(value)) => value.trim(),
                        _ => "",
                    };
                    let fallback = |key, default| {
                        let value = field(key);
                        if value.is_empty() { default } else { value }
                    };
                    let name = field("Name");
                    let sdk = field("Local SDK override");
                    let sdk = (!sdk.is_empty()).then(|| PathBuf::from(sdk));
                    let metadata = ProducerMetadata {
                        id: fallback("ID", name).into(),
                        name: name.into(),
                        title: fallback("Title", name).into(),
                        description: field("Description").into(),
                        version: fallback("Version", "0.1.0").into(),
                        tags: field("Tags")
                            .split(',')
                            .map(str::trim)
                            .filter(|tag| !tag.is_empty())
                            .map(str::to_owned)
                            .collect(),
                        arguments: Vec::new(),
                    };
                    if self.registry.producers.contains_key(&metadata.id) {
                        form.error = Some(format!("Producer ID {:?} already exists", metadata.id));
                    } else {
                        let manager = plugins.manager.clone();
                        match thread::Builder::new()
                            .name("tagwise-create-producer".into())
                            .spawn(move || manager.create_project(&metadata, sdk.as_deref()))
                        {
                            Ok(worker) => self.creating = Some(worker),
                            Err(error) => form.error = Some(error.to_string()),
                        }
                    }
                }
                _ => form.key(key),
            }
            return;
        }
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
                KeyCode::Char('n') => self.begin_create(),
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
        }
    }

    fn missing_required_argument<'a>(&'a self, step: &ProducerStep) -> Option<&'a str> {
        self.registry
            .producers
            .get(&step.producer_id)?
            .metadata()
            .arguments
            .iter()
            .find(|field| {
                field.required
                    && match step.arguments.get(&field.name).or(field.value.as_ref()) {
                        None => true,
                        Some(ArgumentValue::String(value)) => value.trim().is_empty(),
                        Some(ArgumentValue::MultiSelect(values)) => values.is_empty(),
                        _ => false,
                    }
            })
            .map(|field| field.name.as_str())
    }

    pub fn proposal_source(
        &mut self,
        selected: bool,
    ) -> Result<Option<(Arc<Registry>, Vec<ProducerStep>)>> {
        let start = if selected { self.cursor } else { 0 };
        let steps = if selected {
            self.steps
                .get(self.cursor)
                .map_or(&[][..], std::slice::from_ref)
        } else {
            &self.steps
        };
        if steps.is_empty() {
            anyhow::bail!("Add a producer before generating proposals");
        }
        if let Some((index, name)) = steps.iter().enumerate().find_map(|(index, step)| {
            self.missing_required_argument(step)
                .map(|name| (index, name.to_owned()))
        }) {
            self.cursor = start + index;
            self.begin_arguments();
            if let Some(config) = &mut self.config {
                config.focus_required(&name);
            }
            return Ok(None);
        }
        Ok(Some((Arc::clone(&self.registry), steps.to_vec())))
    }

    pub fn preview_run(
        &mut self,
        conn: &Connection,
        library: &str,
        registry: Arc<Registry>,
        steps: Vec<ProducerStep>,
    ) -> Result<Option<PendingRun>> {
        let ai_steps = steps
            .iter()
            .filter(|step| step.producer_id == tagwise_producer_manager::AI_INSTRUCTIONS_ID)
            .count();
        let mut run = PendingRun {
            library: library.into(),
            registry,
            steps,
            detail: String::new(),
            estimated_scope: String::new(),
        };
        if ai_steps == 0 {
            return Ok(Some(run));
        }

        let config = tagwise_review::load_config(conn)?;
        let files = tagwise_database::indexed_files_for_tags(conn, library)?;
        let mut folders = std::collections::BTreeMap::new();
        let mut tracks = 0;
        for file in files.iter().filter(|file| !file.missing) {
            tracks += 1;
            let path = std::path::Path::new(&file.path);
            *folders.entry(path.parent().unwrap_or(path)).or_insert(0) += 1;
        }
        let whole_directories = run.steps.iter().any(|step| {
            step.producer_id == tagwise_producer_manager::AI_INSTRUCTIONS_ID
                && matches!(
                    step.arguments.get("whole_directories"),
                    Some(ArgumentValue::Boolean(true))
                )
        });
        anyhow::ensure!(
            !whole_directories || run.steps.len() == 1,
            "Run AI Instructions with whole directories individually using X"
        );
        let budget = config.max_calls.saturating_mul(ai_steps);
        let provider = config.provider.label();
        let model = config.model.escape_debug();
        run.detail = format!(
            "{tracks} indexed tracks in {} folders · {provider} · {model}",
            folders.len()
        );
        let evidence = if whole_directories {
            "filenames, selected tags, grouped values, or folder summaries"
        } else {
            "filenames and selected tags in related-track pages or grouped values"
        };
        let estimate = tagwise_producer_manager::estimate_folder_requests(
            folders.into_values(),
            ai_steps,
            config.max_calls,
        );
        let budget = if tracks == 0 { 0 } else { budget };
        run.estimated_scope = format!(
            "Track-page estimate {estimate} model requests · Maximum {budget}. The planner may choose another mode. Evidence may include {evidence}."
        );
        self.pending_run = Some(run);
        Ok(None)
    }

    pub fn has_run_preview(&self) -> bool {
        self.pending_run.is_some()
    }

    pub fn resolve_run_preview(&mut self, confirmed: bool) -> Option<PendingRun> {
        self.pending_run.take().filter(|_| confirmed)
    }

    pub fn show_message(&mut self, message: &str) {
        self.message = Some(message.into());
    }

    pub fn refresh(&mut self, plugins: &Plugins) {
        let mut refreshed = Self::start(plugins.manager.clone(), plugins.database.clone());
        refreshed.steps = std::mem::take(&mut self.steps);
        refreshed.cursor = self.cursor;
        refreshed.picker = self.picker;
        refreshed.undo = std::mem::take(&mut self.undo);
        *self = refreshed;
    }

    pub fn loading(&self) -> bool {
        self.worker.is_some() || self.creating.is_some()
    }

    pub fn update(&mut self, plugins: &Plugins) {
        if self
            .creating
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            match self.creating.take().unwrap().join() {
                Ok(Ok(())) => {
                    self.refresh(plugins);
                    self.show_message("Custom producer project created");
                }
                result => {
                    let message = match result {
                        Ok(Err(error)) => error.to_string(),
                        _ => "Producer creation stopped unexpectedly".into(),
                    };
                    if let Some(form) = &mut self.creation {
                        form.error = Some(message);
                    }
                }
            }
        }
        let conn = &plugins.conn;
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
                            if let Some(cursor) = &mut self.picker {
                                *cursor = (*cursor).min(self.ids.len().saturating_sub(1));
                            }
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

    pub fn searchable(&self) -> bool {
        !self.loading() && !self.typing() && self.removing.is_none()
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        if let Some(config) = self.creation.as_mut().or(self.config.as_mut()) {
            return config.find(query);
        }
        if let Some((templates, cursor)) = &mut self.templates {
            if let Some(index) = query.find(*cursor, templates.len(), |index| {
                query.matches(&[&templates[index].name])
            }) {
                *cursor = index;
                self.details_scroll.set(0);
                return true;
            }
            return false;
        }
        let matches = |id: &str| {
            query.matches(&[id])
                || self.registry.producers.get(id).is_some_and(|producer| {
                    let metadata = producer.metadata();
                    query.matches(&[&metadata.title, &metadata.name])
                })
        };
        let found = if let Some(cursor) = &mut self.picker {
            query
                .find(*cursor, self.ids.len(), |index| matches(&self.ids[index]))
                .map(|index| (cursor, index))
        } else {
            query
                .find(self.cursor, self.steps.len(), |index| {
                    matches(&self.steps[index].producer_id)
                })
                .map(|index| (&mut self.cursor, index))
        };
        if let Some((cursor, index)) = found {
            *cursor = index;
            self.details_scroll.set(0);
            return true;
        }
        false
    }

    pub fn key(&mut self, key: KeyCode) {
        if self.scroll_details(key) {
            return;
        }
        self.details_scroll.set(0);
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

    pub fn confirmation(&self, theme: &crate::theme::Theme) -> Option<Text<'static>> {
        if let Some(run) = &self.pending_run {
            return Some(Text::from(vec![
                Line::styled("Run AI Instructions on the current library?", theme.warning),
                Line::default(),
                Line::styled(run.detail.clone(), theme.text),
                Line::styled(run.estimated_scope.clone(), theme.text),
            ]));
        }

        if self.deleting_template
            && let Some((templates, cursor)) = &self.templates
        {
            return Some(crate::components::confirmation(
                format!("Delete template {:?}?", templates[*cursor].name),
                None,
                theme,
            ));
        }
        if let Some(id) = &self.removing {
            return Some(crate::components::confirmation(
                format!(
                    "Remove {} ({})?",
                    self.registry.producers[id].metadata().title.escape_debug(),
                    id.escape_debug()
                ),
                None,
                theme,
            ));
        }
        None
    }

    pub fn view(&self, height: u16, theme: &crate::theme::Theme) -> Text<'static> {
        if self.creating.is_some() {
            return Text::from("Creating custom producer…");
        }
        if self.loading() {
            return Text::from("Discovering producers…");
        }
        if let Some(config) = self.creation.as_ref().or(self.config.as_ref()) {
            return config.view(height, theme);
        }
        let mut lines = Vec::new();
        if let Some(message) = &self.message {
            lines.push(message.escape_debug().to_string());
        }
        if let Some(input) = &self.template_name {
            let mut rows: Vec<Line> = lines.into_iter().map(Line::raw).collect();
            rows.push(Line::from_iter(
                std::iter::once(Span::raw("Template name: ")).chain(input.spans(theme)),
            ));
            return Text::from(rows);
        }
        if let Some((templates, cursor)) = &self.templates {
            let count = usize::from(height).saturating_sub(lines.len());
            let mut rows: Vec<Line> = lines.into_iter().map(Line::raw).collect();
            for (index, template) in crate::list::visible(templates, *cursor, count) {
                let origin = if template.built_in {
                    "Built-in"
                } else {
                    "Custom"
                };
                rows.push(theme.list_row(
                    0,
                    index == *cursor,
                    theme.key_value(template.name.escape_debug(), origin),
                ));
            }
            return Text::from(rows);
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
                let title = &self.registry.producers[id].metadata().title;
                lines.push(self.producer_row(
                    id,
                    title.escape_debug().to_string(),
                    index == cursor,
                    false,
                    theme,
                ));
            }
        } else {
            if self.steps.is_empty() {
                lines.push(
                    crate::components::Status::Muted
                        .line("Press a to add a producer or t to choose a template", theme),
                );
            }
            for (index, step) in crate::list::visible(&self.steps, self.cursor, count) {
                let title = self
                    .registry
                    .producers
                    .get(&step.producer_id)
                    .map(|producer| producer.metadata().title.as_str())
                    .unwrap_or(&step.producer_id);
                lines.push(self.producer_row(
                    &step.producer_id,
                    format!("{:>2}. {}", index + 1, title.escape_debug()),
                    index == self.cursor,
                    self.missing_required_argument(step).is_some(),
                    theme,
                ));
            }
        }
        Text::from(lines)
    }

    fn producer_row(
        &self,
        id: &str,
        label: String,
        selected: bool,
        missing_required: bool,
        theme: &crate::theme::Theme,
    ) -> Line<'static> {
        let mut spans = vec![Span::raw(label)];
        if self.registry.producers.contains_key(id) && !self.registry.removable(id) {
            spans.push(Span::styled("  [Built-in]", theme.accent));
        }
        if missing_required {
            spans.push(Span::styled("  [Missing args]", theme.warning));
        }
        theme.list_row(0, selected, spans)
    }

    fn scroll_details(&self, key: KeyCode) -> bool {
        let offset = self.details_scroll.get();
        let next = match key {
            KeyCode::PageUp => offset.saturating_sub(1),
            KeyCode::PageDown => offset.saturating_add(1),
            _ => return false,
        };
        self.details_scroll.set(next);
        true
    }

    pub fn inspector(
        &self,
        area: ratatui::layout::Rect,
        theme: &Theme,
    ) -> ratatui::widgets::Paragraph<'static> {
        crate::components::scrollable_inspector(
            self.details(theme),
            theme,
            area,
            &self.details_scroll,
        )
    }

    fn details(&self, theme: &Theme) -> Text<'static> {
        if let Some((templates, cursor)) = &self.templates {
            let template = &templates[*cursor];
            let mut lines = vec![Line::styled("Template steps", theme.heading)];
            for (index, step) in template.steps.iter().enumerate() {
                let title = self
                    .registry
                    .producers
                    .get(&step.producer_id)
                    .map(|producer| producer.metadata().title.escape_debug().to_string())
                    .unwrap_or_else(|| {
                        format!("{} · Unavailable", step.producer_id.escape_debug())
                    });
                lines.push(Line::raw(format!("{}. {title}", index + 1)));
                lines.extend(
                    step.arguments
                        .iter()
                        .map(|(name, value)| argument_line(name, Some(value), "", theme)),
                );
            }
            return Text::from(lines);
        }
        if let Some(config) = self.creation.as_ref().or(self.config.as_ref()) {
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
        let mut details;
        let arguments: Vec<_>;
        if let Some(producer) = self.registry.producers.get(id) {
            let metadata = producer.metadata();
            details = vec![
                Line::raw(metadata.title.escape_debug().to_string()),
                Line::styled(
                    format!(
                        "{} · v{}",
                        id.escape_debug(),
                        metadata.version.escape_debug()
                    ),
                    theme.muted,
                ),
            ];
            if !metadata.tags.is_empty() {
                details.push(Line::from_iter(theme.key_value(
                    "Tags",
                    metadata.tags.join(", ").escape_debug().to_string(),
                )));
            }
            if !metadata.description.is_empty() {
                details.extend([
                    Line::default(),
                    Line::raw(metadata.description.escape_debug().to_string()),
                ]);
            }
            arguments = metadata
                .arguments
                .iter()
                .map(|field| {
                    let configured_value = step.and_then(|step| step.arguments.get(&field.name));
                    let value = configured_value.or(field.value.as_ref());
                    let suffix = if configured_value.is_none() && value.is_some() {
                        " [default]"
                    } else {
                        ""
                    };
                    argument_line(&field.name, value, suffix, theme)
                })
                .collect();
        } else {
            details = vec![Line::raw(format!("{} · Unavailable", id.escape_debug()))];
            arguments = step
                .into_iter()
                .flat_map(|step| &step.arguments)
                .map(|(name, value)| argument_line(name, Some(value), "", theme))
                .collect();
        }
        if !arguments.is_empty() {
            details.extend([Line::default(), Line::styled("Arguments", theme.heading)]);
            details.extend(arguments);
        }
        if let Some(step) = step {
            details.extend([
                Line::default(),
                Line::from_iter(theme.key_value("Step ID", step.instance_id.to_string())),
            ]);
        }
        Text::from(details)
    }
}

fn argument_line(
    name: &str,
    value: Option<&ArgumentValue>,
    suffix: &str,
    theme: &Theme,
) -> Line<'static> {
    let value = value.map_or_else(|| "(unset)".into(), display_value);
    Line::from_iter(theme.key_value(
        name.escape_debug(),
        format!("{}{suffix}", value.escape_debug()),
    ))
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
