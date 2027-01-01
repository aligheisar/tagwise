use std::{cell::Cell, collections::BTreeMap, path::PathBuf, sync::Arc, thread::JoinHandle};

use anyhow::Result;
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use tagwise_app::domain::{ArgumentKind, ArgumentValue, ProducerArgument};
use tagwise_app::{
    AI_INSTRUCTION_PRESETS, AI_INSTRUCTIONS_ID, App, OrderedProducers, ProducerCatalog,
    ProducerChange, ProducerImpact, ProducerMetadata, ProducerRunHistory, ProducerStep,
    ProposalSummary, RunEstimate, Template,
};

use crate::{
    components::{Edit, InputKind, TextInput},
    producer_config::{Config, display_value},
    theme::Theme,
    undo::{Direction, Undo},
};

pub struct PendingRun {
    pub library: String,
    pub catalog: Arc<ProducerCatalog>,
    pub steps: Vec<ProducerStep>,
    detail: String,
    estimated_scope: String,
}

type SavedRuns = BTreeMap<String, ProposalSummary>;

pub struct Producers {
    config: Option<Config>,
    pending_run: Option<PendingRun>,
    estimating: Option<JoinHandle<Result<PendingRun>>>,
    removing: Option<String>,
    creation: Option<Config>,
    creating: Option<JoinHandle<Result<()>>>,
    worker: Option<JoinHandle<Result<OrderedProducers>>>,
    catalog: Arc<ProducerCatalog>,
    catalog_invalidated: bool,
    last_runs: Option<Arc<ProducerRunHistory>>,
    saved_runs: SavedRuns,
    history_library: Option<String>,
    history_worker: Option<JoinHandle<Result<SavedRuns>>>,
    ids: Vec<String>,
    cursor: usize,
    details_scroll: Cell<u16>,
    steps: Vec<ProducerStep>,
    undo: Undo<Vec<ProducerStep>>,
    picker: Option<usize>,
    replacing_step: bool,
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
    pub fn start(app: &App) -> Self {
        let spawn = app.start_ordered_producer_discovery();
        let worker = match spawn {
            Ok(worker) => Some(worker),
            Err(error) => {
                crate::notifications::error(error);
                None
            }
        };
        Self {
            config: None,
            pending_run: None,
            estimating: None,
            removing: None,
            creation: None,
            creating: None,
            worker,
            catalog: Arc::new(ProducerCatalog::default()),
            catalog_invalidated: false,
            last_runs: None,
            saved_runs: BTreeMap::new(),
            history_library: None,
            history_worker: None,
            ids: Vec::new(),
            cursor: 0,
            details_scroll: Cell::new(0),
            steps: Vec::new(),
            undo: Undo::default(),
            picker: None,
            replacing_step: false,
            templates: None,
            template_name: None,
            deleting_template: false,
            message: None,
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
                "Uses",
                "Comma-separated inputs, such as artist tag or relative file path",
                false,
            ),
            (
                "May propose",
                "Comma-separated possible changes, such as Update artist tag",
                false,
            ),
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

    pub fn begin_picker(&mut self, replace: bool) {
        if replace && self.steps.is_empty() {
            crate::notifications::error("Add a producer before replacing a step");
            return;
        }
        self.replacing_step = replace;
        self.details_scroll.set(0);
        self.message = None;
        self.picker = Some(0);
    }

    pub fn templates_open(&self) -> bool {
        self.templates.is_some() || self.template_name.is_some()
    }

    pub fn begin_templates(&mut self, app: &App) {
        self.message = None;
        self.details_scroll.set(0);
        match app.producer_templates() {
            Ok(templates) => self.templates = Some((templates, 0)),
            Err(error) => crate::notifications::error(error),
        }
    }

    pub fn begin_save_template(&mut self) {
        if self.steps.is_empty() {
            crate::notifications::error("Add a producer before saving a template");
            return;
        }
        self.message = None;
        self.template_name = Some(TextInput::new(String::new(), InputKind::Text));
    }

    fn apply_template(&mut self, app: &App) -> Result<()> {
        let (templates, cursor) = self.templates.as_ref().expect("template picker is open");
        let steps = app.instantiate_template(&self.catalog, &templates[*cursor])?;
        let before = std::mem::replace(&mut self.steps, steps);
        self.undo.record(before, self.steps.clone());
        self.cursor = 0;
        self.templates = None;
        self.message = None;
        Ok(())
    }

    fn reload_templates(&mut self, app: &App, selected: Option<&str>, message: &str) {
        let previous = self.templates.as_ref().map_or(0, |(_, cursor)| *cursor);
        match app.producer_templates() {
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
                self.show_message(message);
                crate::notifications::error(format!("Could not reload templates: {error}"));
            }
        }
    }

    fn edit_template(&mut self, key: KeyCode, app: &App) {
        if self.deleting_template {
            self.deleting_template = false;
            if key == KeyCode::Enter
                && let Some((templates, cursor)) = &self.templates
            {
                match app.delete_producer_template(&templates[*cursor].name) {
                    Ok(()) => self.reload_templates(app, None, "Template deleted"),
                    Err(error) => crate::notifications::error(error),
                }
            }
        } else if let Some(input) = &mut self.template_name {
            self.message = None;
            match input.key(key) {
                Edit::Cancel => self.template_name = None,
                Edit::Confirm(name) => {
                    if let Some((templates, cursor)) = &self.templates {
                        let name = name.trim().to_owned();
                        match app.rename_producer_template(&templates[*cursor].name, &name) {
                            Ok(()) => {
                                self.template_name = None;
                                self.reload_templates(app, Some(&name), "Template renamed");
                            }
                            Err(error) => crate::notifications::error(error),
                        }
                        return;
                    }
                    match app.save_producer_template(name, &self.catalog, &self.steps) {
                        Ok(()) => {
                            self.template_name = None;
                            self.show_message("Template saved");
                        }
                        Err(error) => crate::notifications::error(error),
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
                    if let Err(error) = self.apply_template(app) {
                        crate::notifications::error(error);
                    }
                }
                KeyCode::Char('r') | KeyCode::Delete => {
                    let template = &templates[*cursor];
                    if template.built_in {
                        crate::notifications::error(
                            "Only custom templates can be renamed or deleted",
                        );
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
                    *cursor =
                        crate::list::navigate(*cursor, key, templates.len()).unwrap_or(*cursor);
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
        let Some(metadata) = self.catalog.metadata(&step.producer_id) else {
            crate::notifications::error("Producer is unavailable");
            return;
        };
        if metadata.arguments.is_empty() {
            return;
        }
        let mut config = Config::new(
            step.instance_id.clone(),
            metadata.title.clone(),
            metadata.arguments.clone(),
            step.arguments.clone(),
        );
        if step.producer_id == AI_INSTRUCTIONS_ID {
            config.instruction_presets = Some(&AI_INSTRUCTION_PRESETS);
        }
        self.config = Some(config);
    }

    fn choose_producer(&mut self, app: &App, producer_id: String) -> Result<()> {
        let step = app.new_producer_step(&self.catalog, producer_id)?;
        let before = self.steps.clone();
        if std::mem::take(&mut self.replacing_step) {
            self.steps[self.cursor] = step;
        } else {
            self.steps.push(step);
            self.cursor = self.steps.len() - 1;
        }
        self.undo.record(before, self.steps.clone());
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
            if self.replacing_step {
                return "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  PgUp/PgDn Scroll details  ·  Enter Replace  ·  n Create  ·  dd/Delete Remove  ·  Esc Back";
            }
            return "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  PgUp/PgDn Scroll details  ·  Enter Add  ·  n Create  ·  dd/Delete Remove  ·  Esc Back";
        }
        self.config.as_ref().map_or("", Config::shortcuts)
    }

    pub fn edit(&mut self, key: KeyCode, app: &mut App) {
        if self.templates_open() {
            if self.templates.is_some() && !self.typing() && !self.confirming() {
                if self.scroll_details(key) {
                    return;
                }
                self.details_scroll.set(0);
            }
            self.edit_template(key, app);
            return;
        }
        if ((self.picker.is_some() && !self.configuring() && !self.confirming())
            || self.config.as_ref().is_some_and(|form| !form.editing()))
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
                    let list = |key| {
                        field(key)
                            .split(',')
                            .map(str::trim)
                            .filter(|item| !item.is_empty())
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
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
                        tags: list("Tags"),
                        impact: Some(ProducerImpact {
                            uses: list("Uses"),
                            changes: list("May propose")
                                .into_iter()
                                .map(ProducerChange::new)
                                .collect(),
                        }),
                        arguments: Vec::new(),
                    };
                    if self.catalog.metadata(&metadata.id).is_some() {
                        crate::notifications::error(format!(
                            "Producer ID {:?} already exists",
                            metadata.id
                        ));
                    } else {
                        match app.start_create_producer(metadata, sdk) {
                            Ok(worker) => self.creating = Some(worker),
                            Err(error) => crate::notifications::error(error),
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
                KeyCode::Enter => match app.uninstall_producer(&self.catalog, id) {
                    Ok(()) => self.refresh(app),
                    Err(error) => {
                        self.removing = None;
                        crate::notifications::error(error);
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
                    self.replacing_step = false;
                    self.message = None;
                }
                KeyCode::Enter => {
                    if let Some(id) = self.ids.get(cursor).cloned()
                        && let Err(error) = self.choose_producer(app, id)
                    {
                        crate::notifications::error(error);
                    }
                }
                KeyCode::Char('n') => self.begin_create(),
                KeyCode::Delete => {
                    if let Some(id) = self.ids.get(cursor) {
                        if self.catalog.removable(id) {
                            self.removing = Some(id.clone());
                        } else {
                            crate::notifications::error("Built-in producers cannot be removed");
                        }
                    }
                }
                _ => {
                    self.picker =
                        Some(crate::list::navigate(cursor, key, self.ids.len()).unwrap_or(cursor))
                }
            }
        }
    }

    pub fn proposal_source(
        &mut self,
        selected: bool,
    ) -> Result<Option<(Arc<ProducerCatalog>, Vec<ProducerStep>)>> {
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
            self.catalog
                .missing_required_argument(step)
                .map(|name| (index, name.to_owned()))
        }) {
            self.cursor = start + index;
            self.begin_arguments();
            if let Some(config) = &mut self.config {
                config.focus_required(&name);
            }
            return Ok(None);
        }
        Ok(Some((Arc::clone(&self.catalog), steps.to_vec())))
    }

    pub fn preview_run(
        &mut self,
        app: &App,
        library: &str,
        catalog: Arc<ProducerCatalog>,
        steps: Vec<ProducerStep>,
    ) -> Result<Option<PendingRun>> {
        let run = PendingRun {
            library: library.into(),
            catalog,
            steps,
            detail: String::new(),
            estimated_scope: String::new(),
        };
        if !run
            .steps
            .iter()
            .any(|step| step.producer_id == AI_INSTRUCTIONS_ID)
        {
            return Ok(Some(run));
        }
        self.estimating = Some(app.start_background("tagwise-run-estimate", move |app| {
            let mut run = run;
            if let Some(estimate) = app.estimate_run(&run.library, &run.steps)? {
                Self::describe_estimate(&mut run, estimate);
            }
            Ok(run)
        })?);
        Ok(None)
    }

    fn describe_estimate(run: &mut PendingRun, estimate: RunEstimate) {
        run.detail = format!(
            "{} indexed tracks in {} folders · {} · {}",
            estimate.tracks,
            estimate.folders,
            estimate.provider,
            estimate.model.escape_debug()
        );
        let evidence = if estimate.whole_directories {
            "filenames, selected tags, grouped values, or folder summaries"
        } else {
            "filenames and selected tags in related-track pages or grouped values"
        };
        run.estimated_scope = format!(
            "Track-page estimate {} model requests · Maximum {}. The planner may choose another mode. Evidence may include {evidence}.",
            estimate.estimated_requests, estimate.max_requests
        );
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

    pub fn invalidate_catalog(&mut self) {
        self.catalog_invalidated = true;
    }

    pub fn refresh(&mut self, app: &App) {
        let mut refreshed = Self::start(app);
        refreshed.steps = std::mem::take(&mut self.steps);
        refreshed.cursor = self.cursor;
        refreshed.picker = self.picker;
        refreshed.replacing_step = self.replacing_step;
        refreshed.undo = std::mem::take(&mut self.undo);
        *self = refreshed;
    }

    pub fn loading(&self) -> bool {
        self.worker.is_some()
            || self.creating.is_some()
            || self.estimating.is_some()
            || self.history_worker.is_some()
    }

    pub fn update(&mut self, app: &App, active_library: Option<&str>) {
        self.last_runs = active_library.and_then(|library| app.latest_producer_runs(library));
        if self.history_library.as_deref() != active_library {
            self.history_library = active_library.map(str::to_owned);
            self.saved_runs.clear();
            self.history_worker = self.history_library.clone().and_then(|library| {
                match app.start_saved_producer_runs(library) {
                    Ok(worker) => Some(worker),
                    Err(error) => {
                        crate::notifications::error(format!(
                            "Could not load producer history: {error}"
                        ));
                        None
                    }
                }
            });
        }
        if self
            .history_worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            match self.history_worker.take().unwrap().join() {
                Ok(Ok(runs)) => self.saved_runs = runs,
                Ok(Err(error)) => {
                    crate::notifications::error(format!("Could not load producer history: {error}"))
                }
                Err(_) => crate::notifications::error("Producer history stopped unexpectedly"),
            }
        }
        if self
            .estimating
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            match self.estimating.take().unwrap().join() {
                Ok(Ok(run)) if Some(run.library.as_str()) == active_library => {
                    self.pending_run = Some(run)
                }
                Ok(Ok(_)) => crate::notifications::error(
                    "Active library changed. Run the steps again to preview them.",
                ),
                Ok(Err(error)) => crate::notifications::error(error),
                Err(_) => crate::notifications::error("Run estimate stopped unexpectedly"),
            }
        }
        if self
            .pending_run
            .as_ref()
            .is_some_and(|run| Some(run.library.as_str()) != active_library)
        {
            self.pending_run = None;
        }
        if self
            .creating
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            match self.creating.take().unwrap().join() {
                Ok(Ok(())) => {
                    self.refresh(app);
                    self.show_message("Custom producer project created");
                }
                result => {
                    let message = match result {
                        Ok(Err(error)) => error.to_string(),
                        _ => "Producer creation stopped unexpectedly".into(),
                    };
                    crate::notifications::error(message);
                }
            }
        }
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            match self.worker.take().unwrap().join() {
                Ok(Ok((catalog, ids))) => {
                    self.ids = ids;
                    if let Some(cursor) = &mut self.picker {
                        *cursor = (*cursor).min(self.ids.len().saturating_sub(1));
                    }
                    for diagnostic in catalog.diagnostics() {
                        crate::notifications::error(format!(
                            "Producer unavailable at {}: {}",
                            diagnostic.path.display(),
                            diagnostic.message
                        ));
                    }
                    self.catalog = Arc::new(catalog);
                }
                Ok(Err(error)) => crate::notifications::error(error),
                Err(_) => crate::notifications::error("Producer discovery stopped unexpectedly"),
            }
        }
        if self.catalog_invalidated && !self.loading() && !self.editing() {
            self.refresh(app);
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
                || self
                    .catalog
                    .metadata(id)
                    .is_some_and(|metadata| query.matches(&[&metadata.title, &metadata.name]))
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
                    self.catalog
                        .metadata(id)
                        .map_or(id.as_str(), |metadata| &metadata.title)
                        .escape_debug(),
                    id.escape_debug()
                ),
                None,
                theme,
            ));
        }
        None
    }

    pub fn draw_inputs(
        &self,
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        theme: &crate::theme::Theme,
    ) -> bool {
        use ratatui::{
            layout::{Constraint, Layout},
            widgets::{Paragraph, Wrap},
        };

        if self.estimating.is_some() || self.creating.is_some() || self.loading() {
            return false;
        }
        if let Some(config) = self.creation.as_ref().or(self.config.as_ref()) {
            config.draw(frame, area, theme);
        } else if let Some(input) = &self.template_name {
            let message = Paragraph::new(
                self.message
                    .as_ref()
                    .map_or_else(String::new, |message| message.escape_debug().to_string()),
            )
            .wrap(Wrap { trim: false });
            let height = message
                .line_count(area.width)
                .min(usize::from(area.height.saturating_sub(1))) as u16;
            let [notice, field] =
                Layout::vertical([Constraint::Length(height), Constraint::Length(1)]).areas(area);
            frame.render_widget(message, notice);
            frame.render_widget(input.widget(Span::raw("Template name: "), theme), field);
        } else {
            return false;
        }
        true
    }

    pub fn view(&self, height: u16, theme: &crate::theme::Theme) -> Text<'static> {
        if self.estimating.is_some() {
            return Text::from("Estimating AI run…");
        }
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
            rows.push(input.line(Span::raw("Template name: "), theme));
            return Text::from(rows);
        }
        if let Some((templates, cursor)) = &self.templates {
            let count = usize::from(height).saturating_sub(lines.len());
            let mut rows: Vec<Line> = lines.into_iter().map(Line::raw).collect();
            rows.extend(crate::components::selectable_rows(
                crate::list::visible(templates, *cursor, count),
                Some(*cursor),
                0,
                theme,
                |template| {
                    let origin = if template.built_in {
                        "Built-in"
                    } else {
                        "Custom"
                    };
                    theme.key_value(template.name.escape_debug(), origin)
                },
            ));
            return Text::from(rows);
        }
        let mut lines: Vec<Line> = lines.into_iter().map(Line::raw).collect();
        let count = usize::from(height).saturating_sub(lines.len());
        if let Some(cursor) = self.picker {
            if self.ids.is_empty() {
                lines.push(crate::components::Status::Muted.line("No producers available", theme));
            }
            for (index, id) in crate::list::visible(&self.ids, cursor, count) {
                let title = self
                    .catalog
                    .metadata(id)
                    .map_or(id.as_str(), |metadata| &metadata.title);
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
                    .catalog
                    .metadata(&step.producer_id)
                    .map(|metadata| metadata.title.as_str())
                    .unwrap_or(&step.producer_id);
                lines.push(self.producer_row(
                    &step.producer_id,
                    format!("{:>2}. {}", index + 1, title.escape_debug()),
                    index == self.cursor,
                    self.catalog.missing_required_argument(step).is_some(),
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
        if self.catalog.metadata(id).is_some() && !self.catalog.removable(id) {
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
                    .catalog
                    .metadata(&step.producer_id)
                    .map(|metadata| metadata.title.escape_debug().to_string())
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
        if let Some(config) = &self.creation {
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
        if let Some(config) = &self.config {
            let mut details = config.inspector();
            if let Some(metadata) = self.catalog.metadata(id) {
                append_impact(&mut details.lines, metadata, Some(&config.values), theme);
            }
            return details;
        }
        let mut details;
        let arguments: Vec<_>;
        if let Some(metadata) = self.catalog.metadata(id) {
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
            append_impact(
                &mut details,
                metadata,
                step.map(|step| &step.arguments),
                theme,
            );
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
        let step_run = step.and_then(|step| {
            self.last_runs
                .as_ref()?
                .by_step
                .get(&step.instance_id)
                .map(Arc::as_ref)
        });
        let producer_run = || {
            self.last_runs
                .as_ref()
                .and_then(|runs| runs.by_producer.get(id))
                .map(Arc::as_ref)
                .or_else(|| self.saved_runs.get(id))
        };
        if let Some(run) = step_run.or_else(producer_run) {
            let heading = if step.is_some() && step_run.is_none() {
                "Last producer run  "
            } else {
                "Last run  "
            };
            let noun = if run.total == 1 {
                "proposal"
            } else {
                "proposals"
            };
            let width = run.total.to_string().len();
            details.extend([
                Line::default(),
                Line::from(vec![
                    Span::styled(heading, theme.heading),
                    Span::styled(format!("{} {noun}", run.total), theme.accent),
                ]),
            ]);
            details.extend(run.changes.iter().map(|(change, count)| {
                Line::from_iter(
                    std::iter::once(Span::styled(format!("{count:>width$}  "), theme.accent))
                        .chain(change_description_spans(change, &[], theme)),
                )
            }));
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

fn append_impact(
    lines: &mut Vec<Line<'static>>,
    metadata: &ProducerMetadata,
    values: Option<&std::collections::BTreeMap<String, ArgumentValue>>,
    theme: &Theme,
) {
    let Some(impact) = &metadata.impact else {
        return;
    };
    lines.extend([Line::default(), Line::styled("Uses", theme.heading)]);
    let mut tags = Vec::new();
    let mut paths = Vec::new();
    let mut other = Vec::new();
    for input in &impact.uses {
        if let Some(tag) = input.strip_suffix(" tag") {
            tags.push(tag);
        } else if input.ends_with(" argument") || input.ends_with(" arguments") {
            continue;
        } else if matches!(
            input.to_ascii_lowercase().as_str(),
            "file extension" | "relative file path" | "relative file paths"
        ) {
            paths.push(input.as_str());
        } else {
            other.push(input.as_str());
        }
    }
    if tags.is_empty() && paths.is_empty() && other.is_empty() {
        lines.push(Line::styled("None", theme.muted));
    }
    for (label, inputs) in [("Tags", &tags), ("Paths", &paths), ("Other", &other)] {
        if !inputs.is_empty() {
            lines.push(Line::from(vec![
                Span::styled(format!("{label:<5}  "), theme.muted),
                Span::styled(inputs.join(" · ").escape_debug().to_string(), theme.accent),
            ]));
        }
    }
    lines.extend([Line::default(), Line::styled("May propose", theme.heading)]);
    if impact.changes.is_empty() {
        lines.push(Line::styled("None", theme.muted));
    }
    for change in &impact.changes {
        let mut spans = change_description_spans(&change.description, &tags, theme);
        if let Some(name) = &change.enabled_by {
            match values {
                None => spans.extend([
                    Span::styled(" · when ", theme.muted),
                    Span::styled(name.escape_debug().to_string(), theme.accent),
                    Span::styled(" is enabled", theme.muted),
                ]),
                Some(values) => {
                    let value = values.get(name).or_else(|| {
                        metadata
                            .arguments
                            .iter()
                            .find(|field| field.name == *name)?
                            .value
                            .as_ref()
                    });
                    let (status, style) = match value {
                        Some(ArgumentValue::Boolean(true)) => ("[Enabled]", theme.accent),
                        Some(ArgumentValue::Boolean(false)) => ("[Off]", theme.muted),
                        _ => ("[Unset]", theme.muted),
                    };
                    spans.extend([Span::raw("  "), Span::styled(status, style)]);
                }
            }
        }
        lines.push(Line::from(spans));
    }
}

fn change_description_spans(
    description: &str,
    declared_tags: &[&str],
    theme: &Theme,
) -> Vec<Span<'static>> {
    let is_word_char = |c: char| c.is_alphanumeric() || c == '_';
    let mentions_tags = description
        .split(|c| !is_word_char(c))
        .any(|word| matches!(word.to_ascii_lowercase().as_str(), "tag" | "tags"));

    description
        .split_inclusive(|c| !is_word_char(c))
        .map(|part| {
            let word = part.trim_end_matches(|c| !is_word_char(c));
            let style = match word.to_ascii_lowercase().as_str() {
                "add" | "append" | "clear" | "combine" | "copy" | "delete" | "merge" | "move"
                | "normalize" | "overwrite" | "remove" | "rename" | "replace" | "set" | "split"
                | "update" | "write" => theme.heading,
                _ if mentions_tags
                    && (tagwise_app::canonical_field(word).is_ok()
                        || declared_tags
                            .iter()
                            .any(|tag| tag.eq_ignore_ascii_case(word))) =>
                {
                    theme.accent
                }
                _ => theme.text,
            };
            Span::styled(part.escape_debug().to_string(), style)
        })
        .collect()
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
