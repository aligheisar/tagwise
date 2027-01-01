mod tag_summary;

use crate::settings::InitialReview;
use crate::settings::ReviewDiffLayout;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    thread::JoinHandle,
};

use anyhow::{Result, anyhow};
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use tagwise_app::domain::{
    BatchNotice, ExpectedFileState, Operation, OperationBatch, OperationKind, ReviewStatus, Tags,
};
use tagwise_app::{
    AI_REVIEW_PRODUCER, App, FolderState, MANUAL_REVIEW_PRODUCER, ProducerCatalog, ProducerStep,
    ProposalControl, ProposalProgress, ReviewBatch, ReviewDecision, Revision, Version,
    apply_tag_changes, baseline_tags, effective_proposals, folder_state, has_accepted_operations,
    is_review_producer, renamer_title_inputs,
};

use crate::{
    theme::Theme,
    tree::{self, Entry, Tree},
    undo::Direction,
};

#[derive(Clone, PartialEq, Eq)]
enum Row {
    Folder(String),
    File(String),
    Operation(usize),
    Diagnostics,
    Skipped,
    Blocked(usize),
}

enum TreeItem {
    Group(usize),
    Blocked(usize),
}

struct FileEditorRow {
    operation: usize,
    source: String,
    field: String,
    value: Option<String>,
}

#[derive(Default)]
struct MoveCounts {
    total: usize,
    accepted: usize,
}

#[derive(Default)]
struct ReviewSummary {
    accepted: usize,
    rejected: usize,
    organizer: bool,
    folder_moves: HashMap<PathBuf, MoveCounts>,
    organizer_selected: usize,
    organizer_reused: usize,
    organizer_folders: HashSet<PathBuf>,
    blocked: usize,
    skipped: usize,
    messages: usize,
}

#[derive(Default)]
struct GenerationProgress {
    steps: usize,
    completed_steps: usize,
    step_fraction: f64,
    saved: bool,
}

impl GenerationProgress {
    fn ratio(&self) -> f64 {
        if self.saved {
            return 1.0;
        }
        (self.completed_steps as f64 + self.step_fraction) / (self.steps as f64 + 1.0)
    }

    fn update(&mut self, event: ProposalProgress) -> Option<String> {
        match event {
            ProposalProgress::Message(message) => return Some(message),
            ProposalProgress::TracksChecked { completed, total } => {
                if total > 0 {
                    self.step_fraction = completed.min(total) as f64 / total as f64;
                }
                return Some(format!("Checked {completed} of {total} tracks"));
            }
            ProposalProgress::StepCompleted => {
                self.completed_steps += 1;
                self.step_fraction = 0.0;
            }
            ProposalProgress::Saved => self.saved = true,
        }
        None
    }
}

pub struct Review {
    library: String,
    initial_review: InitialReview,
    root: Option<PathBuf>,
    folder_states: HashMap<PathBuf, FolderState>,
    diagnostics: Vec<BatchNotice>,
    missing_paths: HashSet<String>,
    album_counts: HashMap<(String, String), usize>,
    generation: Option<JoinHandle<Result<String>>>,
    generated_review: Option<JoinHandle<Result<Box<Self>>>>,
    opening: Option<JoinHandle<Result<Box<Self>>>>,
    opening_tag_summary: bool,
    generation_control: Option<ProposalControl>,
    generation_events: Option<std::sync::mpsc::Receiver<ProposalProgress>>,
    generation_progress: GenerationProgress,
    generation_stages: std::collections::VecDeque<String>,
    batches: Vec<String>,
    batch: Option<OperationBatch>,
    summary: ReviewSummary,
    tags: HashMap<String, (ExpectedFileState, Tags)>,
    tag_summary: Option<tag_summary::TagSummary>,
    track_paths: HashMap<String, String>,
    rows: Vec<(usize, Row)>,
    title_inputs: HashMap<usize, usize>,
    show_all_changes: bool,
    collapsed_folders: HashSet<String>,
    collapsed_files: HashSet<String>,
    cursor: usize,
    viewport: crate::list::Viewport,
    details_scroll: std::cell::Cell<u16>,
    metadata_editor: Option<crate::metadata_editor::MetadataEditor>,
    file_editor_cursor: Option<usize>,
    adding_manual: bool,
    version: Option<Version>,
    revisions: Vec<Revision>,
    revision_menu: Option<usize>,
    historical: bool,
    legacy_ai_proposals: HashSet<String>,
    archived: bool,
    historical_revision: Option<i64>,
    ai_enabled: bool,
    assistant: crate::assistant::Panel,
    message: Option<String>,
}

impl Review {
    fn new(library: String) -> Self {
        Self {
            library,
            initial_review: InitialReview::default(),
            root: None,
            folder_states: HashMap::new(),
            diagnostics: Vec::new(),
            missing_paths: HashSet::new(),
            album_counts: HashMap::new(),
            generation: None,
            generated_review: None,
            opening: None,
            opening_tag_summary: false,
            generation_control: None,
            generation_events: None,
            generation_progress: GenerationProgress::default(),
            generation_stages: Default::default(),
            batches: Vec::new(),
            batch: None,
            summary: ReviewSummary::default(),
            tags: HashMap::new(),
            tag_summary: None,
            track_paths: HashMap::new(),
            rows: Vec::new(),
            title_inputs: HashMap::new(),
            show_all_changes: false,
            collapsed_folders: HashSet::new(),
            collapsed_files: HashSet::new(),
            cursor: 0,
            viewport: crate::list::Viewport::default(),
            details_scroll: std::cell::Cell::new(0),
            metadata_editor: None,
            file_editor_cursor: None,
            adding_manual: false,
            version: None,
            revisions: Vec::new(),
            revision_menu: None,
            historical: false,
            legacy_ai_proposals: HashSet::new(),
            archived: false,
            historical_revision: None,
            ai_enabled: false,
            assistant: Default::default(),
            message: None,
        }
    }

    fn open(app: &App, library: String, initial_review: InitialReview) -> Self {
        let mut screen = Self::new(library);
        screen.initial_review = initial_review;
        screen.load(app, None);
        screen
    }

    pub fn start_opening(
        app: &App,
        library: String,
        initial_review: InitialReview,
        tag_summary: bool,
    ) -> Self {
        let mut screen = Self::new(library.clone());
        screen.initial_review = initial_review;
        screen.opening_tag_summary = tag_summary;
        match app.start_background("tagwise-open-review", move |app| {
            Ok(Box::new(if tag_summary {
                Self::open_tag_summary(app, library, initial_review)
            } else {
                Self::open(app, library, initial_review)
            }))
        }) {
            Ok(worker) => screen.opening = Some(worker),
            Err(error) => screen.open_failed(error.to_string()),
        }
        screen
    }

    pub fn opening(&self) -> bool {
        self.opening.is_some()
    }

    fn open_failed(&mut self, message: String) {
        crate::notifications::error(message);
        if std::mem::take(&mut self.opening_tag_summary) {
            self.tag_summary = Some(tag_summary::TagSummary::new(self));
        }
    }

    fn open_tag_summary(app: &App, library: String, initial_review: InitialReview) -> Self {
        let mut screen = Self::new(library);
        screen.initial_review = initial_review;
        if let Err(error) = screen.load_library(app) {
            crate::notifications::error(error);
        }
        screen.tag_summary = Some(tag_summary::TagSummary::new(&screen));
        screen
    }

    pub fn open_archived(app: &App, library: String, batch_id: &str) -> Result<Self> {
        let ReviewBatch {
            batch,
            notices,
            version,
            legacy_ai_proposals,
        } = app.archived_review(batch_id)?;
        let mut screen = Self::new(library);
        screen.archived = true;
        screen.historical = true;
        screen.historical_revision = Some(version.revision);
        screen.version = Some(version);
        screen.legacy_ai_proposals = legacy_ai_proposals;
        screen.batch = Some(batch);
        screen.diagnostics = notices;
        if let Ok(library) = app.review_library(&screen.library) {
            screen.tags = library
                .files
                .into_iter()
                .map(|file| (file.id, (file.state, file.metadata.tags)))
                .collect();
        }
        screen.assistant.load(app, batch_id, version);
        screen.rebuild_rows();
        Ok(screen)
    }

    pub fn start_opening_batch(
        app: &App,
        library: String,
        id: String,
        initial_review: InitialReview,
    ) -> Self {
        let mut screen = Self::new(library.clone());
        screen.initial_review = initial_review;
        match app.start_background("tagwise-open-review", move |app| {
            let mut review = Self::new(library);
            review.initial_review = initial_review;
            review.load(app, Some(&id));
            Ok(Box::new(review))
        }) {
            Ok(worker) => screen.opening = Some(worker),
            Err(error) => screen.open_failed(error.to_string()),
        }
        screen
    }

    pub fn take_assistant_references(&mut self) -> Vec<tagwise_app::AssistantReference> {
        self.tag_summary
            .as_mut()
            .map_or_else(Vec::new, tag_summary::TagSummary::take_assistant_references)
    }

    pub fn archived(&self) -> bool {
        self.archived
    }

    pub fn generate(
        app: &App,
        library: String,
        catalog: Arc<ProducerCatalog>,
        steps: Vec<ProducerStep>,
        initial_review: InitialReview,
    ) -> Self {
        let mut screen = Self::new(library.clone());
        screen.initial_review = initial_review;
        let control = ProposalControl::default();
        screen.generation_control = Some(control.clone());
        screen.generation_progress.steps = steps.len();
        screen
            .generation_stages
            .push_back("Loading indexed library".into());
        let (send, receive) = std::sync::mpsc::channel();
        screen.generation_events = Some(receive);
        let spawn = app.start_batch_generation(
            library,
            catalog,
            steps,
            initial_review,
            control,
            move |message| {
                let _ = send.send(message);
            },
        );
        match spawn {
            Ok(worker) => screen.generation = Some(worker),
            Err(error) => crate::notifications::error(error),
        }
        screen
    }

    pub fn set_initial_review(&mut self, initial_review: InitialReview) {
        self.initial_review = initial_review;
    }

    pub fn cancel_generation(&self) {
        if let Some(cancel) = &self.generation_control {
            cancel.cancel();
        }
    }

    pub fn finish_generation(&self) -> bool {
        let Some(control) = &self.generation_control else {
            return false;
        };
        control.finish();
        true
    }

    pub fn generation_label(&self) -> &'static str {
        if self
            .generation_control
            .as_ref()
            .is_some_and(ProposalControl::finishing)
        {
            "Saving partial proposals"
        } else if self
            .generation_control
            .as_ref()
            .is_some_and(ProposalControl::cancelled)
        {
            "Cancelling proposal generation"
        } else {
            "Generating proposals"
        }
    }

    pub fn version(&self) -> Option<Version> {
        self.version
    }

    pub fn running(&self) -> bool {
        self.generation.is_some() || self.generated_review.is_some()
    }

    pub fn generation_ratio(&self) -> Option<f64> {
        self.running().then(|| self.generation_progress.ratio())
    }

    pub fn library(&self) -> &str {
        &self.library
    }
    pub fn editing(&self) -> bool {
        self.tag_summary.is_some()
            || self.editing_proposal()
            || self.revision_menu.is_some()
            || self.assistant.focused
    }

    pub fn blocks_navigation(&self) -> bool {
        self.editing_proposal()
            || self.revision_menu.is_some()
            || self.assistant.focused
            || self
                .tag_summary
                .as_ref()
                .is_some_and(|summary| !summary.searchable())
    }

    pub fn editing_proposal(&self) -> bool {
        self.metadata_editor.is_some() || self.file_editor_cursor.is_some()
    }

    pub fn typing(&self) -> bool {
        self.assistant.focused
            || self
                .tag_summary
                .as_ref()
                .is_some_and(tag_summary::TagSummary::typing)
            || self
                .metadata_editor
                .as_ref()
                .is_some_and(crate::metadata_editor::MetadataEditor::typing)
    }

    pub fn in_tag_summary(&self) -> bool {
        self.opening_tag_summary || self.tag_summary.is_some()
    }

    pub fn searchable(&self) -> bool {
        !self.opening()
            && !self.running()
            && !self.typing()
            && self
                .tag_summary
                .as_ref()
                .is_none_or(tag_summary::TagSummary::searchable)
    }

    pub fn can_remove_row(&self) -> bool {
        if let Some(summary) = &self.tag_summary {
            return summary.can_remove_group();
        }
        self.metadata_editor
            .as_ref()
            .is_some_and(|editor| !editor.is_destination())
            || (self.file_editor_cursor.is_some()
                && self
                    .editor_index()
                    .is_some_and(|index| self.is_review_addition(index)))
    }

    pub fn update(&mut self, app: &App) {
        if let Some(worker) = &self.opening {
            if !worker.is_finished() {
                return;
            }
            match self.opening.take().unwrap().join() {
                Ok(Ok(loaded)) => *self = *loaded,
                Ok(Err(error)) => self.open_failed(error.to_string()),
                Err(_) => self.open_failed("Loading stopped unexpectedly".into()),
            }
        }

        if let Some(events) = &self.generation_events {
            for event in events.try_iter() {
                if let Some(message) = self.generation_progress.update(event) {
                    if self.generation_stages.len() == 16 {
                        self.generation_stages.pop_front();
                    }
                    self.generation_stages.push_back(message);
                }
            }
        }

        if self
            .generated_review
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            match self.generated_review.take().unwrap().join() {
                Ok(Ok(mut loaded)) => {
                    loaded.initial_review = self.initial_review;
                    *self = *loaded;
                }
                Ok(Err(error)) => crate::notifications::error(error),
                Err(_) => crate::notifications::error("Review loading stopped unexpectedly"),
            }
        }
        if !self.running() {
            self.ai_enabled = app.ai_config().is_ok_and(|config| config.enabled);
        }
        if self.assistant.poll() && !self.historical {
            self.reload_active(app);
            self.focus_assistant_proposal();
        }

        if self
            .generation
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            self.generation_control = None;
            self.generation_events = None;
            match self.generation.take().unwrap().join() {
                Ok(Ok(id)) => {
                    self.generation_stages
                        .push_back("Loading proposals for review".into());
                    let library = self.library.clone();
                    match app.start_background("tagwise-load-generated-review", move |app| {
                        let mut screen = Box::new(Self::new(library));
                        screen.load(app, Some(&id));
                        Ok(screen)
                    }) {
                        Ok(worker) => self.generated_review = Some(worker),
                        Err(error) => crate::notifications::error(error),
                    }
                }
                Ok(Err(error)) => {
                    tracing::warn!(library = %self.library, %error, "proposal generation failed");
                    crate::notifications::error(error);
                }
                Err(_) => crate::notifications::error("Producer stopped unexpectedly"),
            }
        }
    }

    fn load(&mut self, app: &App, id: Option<&str>) {
        let result = crate::logging::timed("load review batch", || -> Result<()> {
            self.historical = false;
            self.revision_menu = None;
            self.version = None;
            self.legacy_ai_proposals.clear();
            self.batches = app.prepared_batches(&self.library)?;
            if let Some(id) = id.or_else(|| self.batches.first().map(String::as_str)) {
                let ReviewBatch {
                    batch,
                    notices,
                    version,
                    legacy_ai_proposals,
                } = app.review_batch(&self.library, id)?;
                self.diagnostics = notices;
                self.assistant.load(app, &batch.id, version);
                self.version = Some(version);
                self.legacy_ai_proposals = legacy_ai_proposals;
                self.batch = Some(batch);
            }
            self.load_library(app)?;
            Ok(())
        });
        self.rebuild_rows();
        self.cursor = 0;
        self.details_scroll.set(0);
        crate::notifications::report(result);
    }

    fn load_library(&mut self, app: &App) -> Result<()> {
        let library = app.review_library(&self.library)?;
        self.root = library.root;
        self.missing_paths = library.missing_paths;
        let files = library.files;
        self.album_counts.clear();
        for file in files.iter().filter(|file| !file.missing) {
            if let Some((_, artist, Some(album), _)) =
                tagwise_app::organization_tags(&file.metadata.tags)
            {
                *self
                    .album_counts
                    .entry((artist.into(), album.into()))
                    .or_default() += 1;
            }
        }
        self.track_paths = files
            .iter()
            .filter(|file| !file.missing)
            .map(|file| (file.id.clone(), file.path.clone()))
            .collect();
        self.tags = files
            .into_iter()
            .map(|file| (file.id, (file.state, file.metadata.tags)))
            .collect();
        Ok(())
    }

    pub fn batch_to_apply(&mut self) -> Option<OperationBatch> {
        if self.historical || self.assistant.running() {
            crate::notifications::error(
                "Return to current review and finish the assistant turn before applying",
            );
            return None;
        }
        let batch = self
            .batch
            .as_ref()
            .filter(|batch| has_accepted_operations(batch));
        if batch.is_none() {
            crate::notifications::error("Accept at least one operation before applying");
        }
        batch.cloned()
    }

    pub fn apply_summary(&self) -> Option<String> {
        (self.batch.is_some() && self.summary.organizer).then(|| self.organizer_summary())
    }

    pub fn footer_shortcuts(&self) -> Option<&'static str> {
        if self.opening() {
            None
        } else if let Some(summary) = &self.tag_summary {
            summary.footer_shortcuts()
        } else if self.running()
            || self.metadata_editor.is_some()
            || self.assistant.focused
            || self.revision_menu.is_some()
            || self.historical
        {
            None
        } else if self.file_editor_cursor.is_some() {
            Some(if self.editing_manual_file_row() {
                "+ Add value  ·  f Edit field  ·  Enter Edit  ·  n Add field  ·  Esc Close"
            } else {
                "+ Add value  ·  Enter Edit  ·  n Add field  ·  Esc Close"
            })
        } else {
            if self.ai_enabled {
                Some(
                    "a/r Accept/reject  ·  e Edit  ·  T Tag summary  ·  F2 Revisions  ·  F3 Assistant  ·  Enter Apply",
                )
            } else {
                Some(
                    "a/r Accept/reject  ·  e Edit  ·  T Tag summary  ·  F2 Revisions  ·  Enter Apply",
                )
            }
        }
    }

    pub fn shortcuts(&self) -> std::borrow::Cow<'static, str> {
        let shortcuts = if self.opening() {
            "Esc/b Back"
        } else if self.assistant.focused && self.assistant.suggesting_commands() {
            crate::assistant::COMMAND_MENU_SHORTCUTS
        } else if self.assistant.focused {
            "Enter Send  ·  Tab Review  ·  Esc Hide  ·  F4 Cancel  ·  PgUp/PgDn Conversation"
        } else if self.revision_menu.is_some() && self.archived {
            "↑↓ Select  ·  Enter Inspect  ·  Esc Close"
        } else if self.revision_menu.is_some() {
            "↑↓ Select  ·  Enter Inspect  ·  c Continue here  ·  s Resume chat  ·  Esc Close"
        } else if self.archived {
            return format!(
                "Archived revision {}  ·  F2 Revisions  ·  F3 Conversation  ·  Esc History",
                self.historical_revision.unwrap_or_default()
            )
            .into();
        } else if self.historical {
            return format!(
                "Inspecting revision {}  ·  F2 Revisions  ·  F3 Back to current",
                self.historical_revision.unwrap_or_default()
            )
            .into();
        } else if self.running() {
            "F9 Stop & review  ·  F4 Cancel  ·  Esc/b Back"
        } else if let Some(summary) = &self.tag_summary {
            summary.shortcuts()
        } else if let Some(editor) = &self.metadata_editor {
            if self.file_editor_cursor.is_some() && editor.typing_value() {
                "Enter Save  ·  Tab Save and edit next  ·  Esc Cancel"
            } else {
                editor.shortcuts()
            }
        } else if self.file_editor_cursor.is_some() {
            if self.editing_manual_file_row() {
                "+ Add value  ·  f Edit field  ·  Enter Edit change  ·  ↑↓ j/k Move  ·  n Add manual field  ·  dd/Delete Remove manual change  ·  u/R Undo/redo  ·  Esc Close"
            } else {
                "+ Add value  ·  Enter Edit change  ·  ↑↓ j/k Move  ·  n Add manual field  ·  dd/Delete Remove manual change  ·  u/R Undo/redo  ·  Esc Close"
            }
        } else {
            return format!(
                "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  -/+ Collapse/expand  ·  {}  ·  a/r Accept/reject  ·  A/D Accept/reject all  ·  u/R Undo/redo  ·  e Edit  ·  T Tag summary  ·  Enter Apply  ·  [/] Switch batch  ·  v All proposals/effects  ·  PgUp/PgDn Details  ·  Esc/b Back  ·  q Quit",
                format_args!("{}  ·  F2 Revisions{}",self.space_shortcut(),if self.ai_enabled {"  ·  F3 Assistant"} else {""})
            )
            .into();
        };
        shortcuts.into()
    }

    fn space_shortcut(&self) -> &'static str {
        if self.initial_review == InitialReview::Pending {
            "Space Accept/reset"
        } else {
            "Space Accept/reject"
        }
    }

    pub fn key(&mut self, key: KeyCode, app: &mut App) {
        if self.tag_summary.is_some() {
            match key {
                KeyCode::PageUp => {
                    self.details_scroll
                        .set(self.details_scroll.get().saturating_sub(1));
                    return;
                }
                KeyCode::PageDown => {
                    self.details_scroll
                        .set(self.details_scroll.get().saturating_add(1));
                    return;
                }
                _ => self.details_scroll.set(0),
            }
        }
        if let Some(mut summary) = self.tag_summary.take() {
            if summary.key(key, self, app) && self.revision_menu.is_none() {
                self.tag_summary = Some(summary);
            }
            return;
        }
        if key == KeyCode::Char('T') && !self.historical && !self.editing() {
            if self.assistant.running() {
                crate::notifications::error("Finish the assistant turn before opening Tag Summary");
            } else {
                self.details_scroll.set(0);
                self.tag_summary = Some(tag_summary::TagSummary::new(self));
            }
            return;
        }
        if self.revision_menu.is_some() || (key == KeyCode::F(2) && !self.editing()) {
            crate::notifications::report(self.revision_key(key, app));
            return;
        }
        if self.historical && !self.archived && key == KeyCode::F(3) {
            self.reload_active(app);
            return;
        }
        if self.historical
            && !matches!(
                key,
                KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::Char('v' | 'j' | 'k')
            )
        {
            return;
        }
        if !self.typing()
            && let Some(direction) = Direction::from_key(key)
        {
            crate::notifications::report(self.restore_review(app, direction));
            return;
        }
        if let Some(mut editor) = self.metadata_editor.take() {
            if key == KeyCode::Esc && !editor.typing() {
                self.adding_manual = false;
                self.message = None;
                return;
            }
            if self.adding_manual && key == KeyCode::Esc {
                self.adding_manual = false;
                return;
            }
            let advance =
                key == KeyCode::Tab && self.file_editor_cursor.is_some() && editor.typing_value();
            let key = if advance { KeyCode::Enter } else { key };
            let previous = matches!(key, KeyCode::Enter | KeyCode::Delete).then(|| editor.clone());
            let selected = self.editor_index();
            match editor.key(key).and_then(|kind| {
                if let Some(kind) = kind {
                    if self.adding_manual {
                        let index = self.add_manual(app, kind)?;
                        self.adding_manual = false;
                        self.select_file_editor_operation(index, 0);
                        self.open_operation_editor(index);
                        if let Some(editor) = &mut self.metadata_editor {
                            let _ = editor.key(KeyCode::Enter);
                        }
                        editor = self.metadata_editor.take().unwrap();
                        return Ok(false);
                    }
                    if let Some(index) = selected
                        && self.batch.as_ref().unwrap().operations[index].kind != kind
                    {
                        self.edit_proposal(app, index, kind)?;
                    }
                    return Ok(self.file_editor_cursor.is_some()
                        || editor.is_destination()
                        || self.editor_index() != selected);
                }
                Ok(self.file_editor_cursor.is_some() && !editor.typing())
            }) {
                Ok(close) => {
                    self.metadata_editor = (!close).then_some(editor);
                    self.message = None;
                    if advance
                        && close
                        && let Some(cursor) = self.file_editor_cursor
                    {
                        let rows = self.file_editor_rows();
                        if cursor + 1 < rows.len() {
                            self.file_editor_cursor = Some(cursor + 1);
                            self.edit_file_row(&rows, cursor + 1, KeyCode::Enter);
                        }
                    }
                }
                Err(error) => {
                    self.metadata_editor = previous.or(Some(editor));
                    crate::notifications::error(error);
                }
            }
            return;
        }
        if let Some(cursor) = self.file_editor_cursor {
            let rows = self.file_editor_rows();
            if let Some(next) = crate::list::navigate(cursor, key, rows.len()) {
                self.file_editor_cursor = Some(next);
            } else {
                match key {
                    KeyCode::Esc => self.file_editor_cursor = None,
                    KeyCode::Enter => self.edit_file_row(&rows, cursor, key),
                    KeyCode::Char('+' | 'f') => self.edit_file_row(&rows, cursor, key),
                    KeyCode::Delete => {
                        crate::notifications::report(self.remove_manual_row(app, &rows, cursor));
                    }
                    KeyCode::Char('n') => {
                        if let Some(row) = rows.get(cursor) {
                            self.open_manual_editor(row.operation);
                        }
                    }
                    _ => {}
                }
            }
            return;
        }
        let key = crate::shortcuts::horizontal_key(key);
        if let Some(position) = crate::list::edge(key, self.rows.len()) {
            self.cursor = position;
            self.details_scroll.set(0);
            return;
        }
        if matches!(key, KeyCode::Char('[' | ']')) {
            if let Some(index) = self
                .batch
                .as_ref()
                .and_then(|batch| self.batches.iter().position(|id| id == &batch.id))
            {
                let next = if key == KeyCode::Char('[') {
                    index.saturating_sub(1)
                } else {
                    (index + 1).min(self.batches.len() - 1)
                };
                let id = self.batches[next].clone();
                self.batch = None;
                self.assistant = Default::default();
                self.collapsed_folders.clear();
                self.collapsed_files.clear();
                self.load(app, Some(&id));
            }
            return;
        }
        match key {
            KeyCode::Left | KeyCode::Right => self.tree_key(key),
            KeyCode::Char('-' | '+') => self.tree_level(key),
            KeyCode::Up | KeyCode::Char('k') => {
                self.cursor = self.cursor.saturating_sub(1);
                self.details_scroll.set(0);
                self.message = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(self.rows.len().saturating_sub(1));
                self.details_scroll.set(0);
                self.message = None;
            }
            KeyCode::PageUp => self
                .details_scroll
                .set(self.details_scroll.get().saturating_sub(1)),
            KeyCode::PageDown => {
                self.details_scroll
                    .set(self.details_scroll.get().saturating_add(1));
            }
            KeyCode::Char('v') => {
                self.show_all_changes = !self.show_all_changes;
                self.refresh_rows();
            }
            KeyCode::Char('e') => {
                if let Some(index) = self.selected_index() {
                    self.open_operation_editor(index);
                } else if matches!(self.rows.get(self.cursor), Some((_, Row::File(_)))) {
                    self.file_editor_cursor = Some(0);
                    self.message = None;
                }
            }
            KeyCode::Char(' ' | 'a' | 'r' | 'A' | 'D') => {
                let indices = self.scope(matches!(key, KeyCode::Char('A' | 'D')));
                let decision = match key {
                    KeyCode::Char('r' | 'D') => ReviewDecision::Reject,
                    KeyCode::Char(' ') => ReviewDecision::Toggle(self.initial_review),
                    _ => ReviewDecision::Accept,
                };
                let result = self.save_scope(app, &indices, decision);
                if result.is_ok() && !indices.is_empty() {
                    self.advance_after_review(key);
                    self.refresh_rows();
                }
                crate::notifications::report(result);
            }
            _ => {}
        }
    }

    fn advance_after_review(&mut self, key: KeyCode) {
        if !matches!(key, KeyCode::Char('a' | 'r')) {
            return;
        }
        match self.rows.get(self.cursor) {
            Some((_, Row::File(_))) => {
                if let Some(next) = self
                    .rows
                    .iter()
                    .enumerate()
                    .skip(self.cursor + 1)
                    .find_map(|(index, (_, row))| matches!(row, Row::File(_)).then_some(index))
                {
                    self.cursor = next;
                }
                self.details_scroll.set(0);
            }
            Some((_, Row::Operation(_))) => {
                self.cursor = (self.cursor + 1).min(self.rows.len().saturating_sub(1));
                self.details_scroll.set(0);
            }
            _ => {}
        }
    }

    fn editing_manual_file_row(&self) -> bool {
        self.editor_index().is_some_and(|index| {
            self.batch.as_ref().unwrap().operations[index].producer_id == MANUAL_REVIEW_PRODUCER
        })
    }

    fn editor_index(&self) -> Option<usize> {
        match self.file_editor_cursor {
            Some(cursor) => self.file_editor_rows().get(cursor).map(|row| row.operation),
            None => self.selected_index(),
        }
    }

    fn edit_file_row(&mut self, rows: &[FileEditorRow], cursor: usize, key: KeyCode) {
        if let Some(selected) = rows.get(cursor) {
            let row = rows[..cursor]
                .iter()
                .filter(|row| row.operation == selected.operation)
                .count();
            self.open_operation_editor(selected.operation);
            if let Some(editor) = &mut self.metadata_editor {
                editor.select_row(row);
                let _ = editor.key(key);
                if !editor.typing() {
                    self.metadata_editor = None;
                }
            }
        }
    }

    fn open_operation_editor(&mut self, index: usize) {
        let op = &self.batch.as_ref().unwrap().operations[index];
        self.metadata_editor =
            crate::metadata_editor::MetadataEditor::new(&op.kind).map(|editor| {
                editor
                    .with_target(&op.target)
                    .restrict_fields(op.producer_id == MANUAL_REVIEW_PRODUCER)
            });
        if self.metadata_editor.is_none() {
            crate::notifications::error("Artwork changes are no longer supported");
        }
    }

    fn open_manual_editor(&mut self, index: usize) -> bool {
        let op = &self.batch.as_ref().unwrap().operations[index];
        if op.file_id.is_none() {
            crate::notifications::error("Manual fields require an indexed file");
            return false;
        }
        let mut editor = crate::metadata_editor::MetadataEditor::new(&OperationKind::UpdateTags {
            tags: Tags::new(),
        })
        .unwrap()
        .with_target(&op.target);
        let _ = editor.key(KeyCode::Char('n'));
        self.metadata_editor = Some(editor);
        self.adding_manual = true;
        self.message = None;
        true
    }

    fn file_editor_rows(&self) -> Vec<FileEditorRow> {
        let Some(batch) = &self.batch else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        let mut source_order = HashMap::new();
        for index in self.scope(false) {
            let op = &batch.operations[index];
            let source = self.proposal_source(op);
            let next_group = source_order.len();
            source_order.entry(source).or_insert(next_group);
            let mut push = |field: String, value: Option<String>| {
                rows.push(FileEditorRow {
                    operation: index,
                    source: source.to_owned(),
                    field,
                    value,
                });
            };
            match &op.kind {
                OperationKind::UpdateTags { tags } => {
                    for (field, values) in tags {
                        if values.is_empty() {
                            push(field.clone(), Some("(clear field)".into()));
                        }
                        for value in values {
                            push(field.clone(), Some(value.clone()));
                        }
                    }
                }
                OperationKind::RemoveTags { fields } => {
                    for field in fields {
                        push(format!("Remove {field}"), None);
                    }
                }
                kind => {
                    if let Some(path) = destination(kind) {
                        push("Destination".into(), Some(path.into()));
                    } else {
                        push(label(kind).into(), None);
                    }
                }
            }
        }
        rows.sort_by(|left, right| {
            source_order[left.source.as_str()]
                .cmp(&source_order[right.source.as_str()])
                .then_with(|| left.field.cmp(&right.field))
        });
        rows
    }

    fn add_manual(&mut self, app: &mut App, kind: OperationKind) -> Result<usize> {
        let source = self
            .editor_index()
            .ok_or_else(|| anyhow!("no file selected"))?;
        let batch = self.batch.as_mut().unwrap();
        let (index, version) = app.add_manual_proposal(
            batch,
            self.version
                .ok_or_else(|| anyhow!("review is unavailable"))?,
            source,
            kind,
            self.initial_review,
        )?;
        self.version = Some(version);
        self.refresh_rows();
        Ok(index)
    }

    fn proposal_source<'a>(&self, op: &'a Operation) -> &'a str {
        if self.legacy_ai_proposals.contains(&op.id) {
            "AI Assistant"
        } else {
            review_editor_source(op)
        }
    }

    fn is_review_addition(&self, index: usize) -> bool {
        is_review_producer(&self.batch.as_ref().unwrap().operations[index].producer_id)
    }

    fn remove_manual_row(
        &mut self,
        app: &mut App,
        rows: &[FileEditorRow],
        cursor: usize,
    ) -> Result<()> {
        let Some(row) = rows.get(cursor) else {
            return Ok(());
        };
        let index = row.operation;
        if !self.is_review_addition(index) {
            return Ok(());
        }
        let related = rows.iter().filter(|row| row.operation == index).count();
        let batch = self.batch.as_mut().unwrap();
        let op = &batch.operations[index];
        if related > 1 {
            let mut editor = crate::metadata_editor::MetadataEditor::new(&op.kind).unwrap();
            let position = rows[..cursor]
                .iter()
                .filter(|row| row.operation == index)
                .count();
            editor.select_row(position);
            if let Some(kind) = editor.key(KeyCode::Delete)? {
                self.edit_proposal(app, index, kind)?;
            }
        } else {
            self.version = Some(
                app.remove_manual_proposal(
                    batch,
                    self.version
                        .ok_or_else(|| anyhow!("review is unavailable"))?,
                    index,
                )?,
            );
            self.refresh_rows();
            self.clamp_file_editor_cursor();
        }
        Ok(())
    }

    fn clamp_file_editor_cursor(&mut self) {
        if let Some(cursor) = self.file_editor_cursor {
            self.file_editor_cursor =
                Some(cursor.min(self.file_editor_rows().len().saturating_sub(1)));
        }
    }

    fn edit_proposal(&mut self, app: &mut App, index: usize, kind: OperationKind) -> Result<()> {
        let batch = self
            .batch
            .as_mut()
            .ok_or_else(|| anyhow!("no prepared batch"))?;
        self.version = Some(
            app.edit_proposal(
                batch,
                self.version
                    .ok_or_else(|| anyhow!("review is unavailable"))?,
                index,
                kind,
                self.initial_review,
            )?,
        );
        self.refresh_rows();
        if let Some(cursor) = self.file_editor_cursor {
            self.select_file_editor_operation(index, cursor);
        }
        Ok(())
    }

    fn select_file_editor_operation(&mut self, index: usize, cursor: usize) {
        let rows = self.file_editor_rows();
        self.file_editor_cursor = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.operation == index)
            .min_by_key(|(position, _)| position.abs_diff(cursor))
            .map(|(position, _)| position);
    }

    fn refresh_rows(&mut self) {
        let focused = self.rows.get(self.cursor).map(|(_, row)| row.clone());
        let target = self.selected().map(|op| Row::File(op.target.clone()));
        self.rebuild_rows();
        self.cursor = focused
            .iter()
            .chain(target.iter())
            .find_map(|focused| self.rows.iter().position(|(_, row)| row == focused))
            .unwrap_or_else(|| self.cursor.min(self.rows.len().saturating_sub(1)));
        self.details_scroll.set(0);
    }

    fn rebuild_rows(&mut self) {
        self.summary = self.summarize();
        self.title_inputs = self.batch.as_ref().map_or_else(HashMap::new, |batch| {
            renamer_title_inputs(&batch.operations)
        });
        self.rows = self.build_rows(false);
        self.refresh_folders();
    }

    pub fn refresh_folders(&mut self) {
        self.folder_states.clear();
        if self.summary.folder_moves.is_empty() && !self.summary.organizer {
            return;
        }
        let Some(root) = self.root.as_deref() else {
            return;
        };
        let Some(batch) = &self.batch else {
            return;
        };
        let paths = batch
            .operations
            .iter()
            .flat_map(|op| {
                [Some(op.target.as_str()), destination(&op.kind)]
                    .into_iter()
                    .flatten()
            })
            .chain(
                self.placements()
                    .filter_map(|placement| placement.destination.as_deref()),
            );
        let mut states = HashMap::new();
        for path in paths {
            for directory in Path::new(path)
                .ancestors()
                .skip(1)
                .take_while(|path| !path.as_os_str().is_empty())
            {
                states
                    .entry(directory.to_path_buf())
                    .or_insert_with(|| folder_state(Some(root), directory));
            }
        }
        self.folder_states = states;
    }

    fn summarize(&self) -> ReviewSummary {
        let mut summary = ReviewSummary::default();
        let Some(batch) = &self.batch else {
            return summary;
        };
        for notice in &self.diagnostics {
            match notice {
                BatchNotice::Placement(notice) if notice.destination.is_some() => {
                    summary.blocked += 1;
                }
                BatchNotice::Placement(_) => summary.skipped += 1,
                BatchNotice::Message(_) => summary.messages += 1,
                BatchNotice::Evidence(_) => {}
            }
        }
        summary.organizer = summary.blocked > 0 || summary.skipped > 0;
        for op in &batch.operations {
            let accepted = op.review == ReviewStatus::Accepted;
            summary.accepted += usize::from(accepted);
            summary.rejected += usize::from(op.review == ReviewStatus::Rejected);
            let OperationKind::MoveFile { destination, .. } = &op.kind else {
                continue;
            };
            let organizer = organizer_move(op);
            summary.organizer |= organizer;
            if organizer && accepted {
                summary.organizer_selected += 1;
                summary.organizer_reused += usize::from(self.reuses_missing_path(&op.kind));
            }
            for folder in Path::new(destination)
                .ancestors()
                .skip(1)
                .take_while(|path| !path.as_os_str().is_empty())
            {
                if organizer && accepted && !summary.organizer_folders.contains(folder) {
                    summary.organizer_folders.insert(folder.to_owned());
                }
                if let Some(counts) = summary.folder_moves.get_mut(folder) {
                    counts.total += 1;
                    counts.accepted += usize::from(accepted);
                } else {
                    summary.folder_moves.insert(
                        folder.to_owned(),
                        MoveCounts {
                            total: 1,
                            accepted: usize::from(accepted),
                        },
                    );
                }
            }
        }
        summary
    }

    fn build_rows(&self, expanded: bool) -> Vec<(usize, Row)> {
        let mut result = Vec::new();
        let Some(batch) = &self.batch else {
            return result;
        };
        let mut blocked = Vec::new();
        for (index, notice) in self.diagnostics.iter().enumerate() {
            if let BatchNotice::Placement(notice) = notice
                && let Some(path) = &notice.destination
            {
                blocked.push((index, path));
            }
        }
        let messages = self.summary.messages > 0;
        let skipped = self.summary.skipped > 0;
        if messages && !self.summary.organizer {
            result.push((0, Row::Diagnostics));
        }
        let trailing_rows = [
            (messages && self.summary.organizer).then_some((0, Row::Diagnostics)),
            skipped.then_some((0, Row::Skipped)),
        ];
        let mut tree = Tree::default();
        let mut groups = Vec::<(&str, Vec<usize>)>::new();
        let mut file_indices = HashMap::new();
        let manual_destinations = manual_move_destinations(batch);
        for (index, op) in batch.operations.iter().enumerate() {
            if let OperationKind::MoveFile { destination, .. } = &op.kind
                && manual_move_destination(op).is_none()
            {
                let group = groups.len();
                groups.push((&op.target, vec![index]));
                tree.push(destination, TreeItem::Group(group));
                continue;
            }
            let file_index = *file_indices.entry(op.target.as_str()).or_insert_with(|| {
                let index = groups.len();
                groups.push((&op.target, Vec::new()));
                let path = manual_destinations
                    .get(op.target.as_str())
                    .copied()
                    .unwrap_or(&op.target);
                tree.push(path, TreeItem::Group(index));
                index
            });
            groups[file_index].1.push(index);
        }
        for (index, path) in blocked {
            tree.push(path, TreeItem::Blocked(index));
        }
        let empty = HashSet::new();
        let collapsed = if expanded {
            &empty
        } else {
            &self.collapsed_folders
        };
        tree.visit(collapsed, |depth, entry| match entry {
            Entry::Folder(path) => result.push((depth, Row::Folder(path.into()))),
            Entry::File(TreeItem::Blocked(index)) => result.push((depth, Row::Blocked(*index))),
            Entry::File(TreeItem::Group(index)) => {
                let (path, operations) = &groups[*index];
                if let [index] = operations.as_slice()
                    && matches!(
                        batch.operations[*index].kind,
                        OperationKind::MoveFile { .. }
                    )
                {
                    result.push((depth, Row::Operation(*index)));
                    return;
                }
                result.push((depth, Row::File((*path).into())));
                if expanded || !self.collapsed_files.contains(*path) {
                    let effects =
                        (!self.show_all_changes).then(|| self.effect_indices(batch, operations));
                    let mut previous = None;
                    for &index in operations {
                        if effects
                            .as_ref()
                            .is_some_and(|effects| !effects.contains(&index))
                        {
                            continue;
                        }
                        let dependent = previous.is_some()
                            && self.title_inputs.get(&index).copied() == previous;
                        result.push((depth + 1 + usize::from(dependent), Row::Operation(index)));
                        previous = Some(index);
                    }
                }
            }
        });
        result.extend(trailing_rows.into_iter().flatten());
        result
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        if let Some(summary) = &mut self.tag_summary {
            let found = summary.find(query);
            if found {
                self.details_scroll.set(0);
            }
            return found;
        }
        if let Some(editor) = &mut self.metadata_editor {
            return editor.find(query);
        }
        if let Some(cursor) = self.file_editor_cursor {
            let rows = self.file_editor_rows();
            if let Some(index) = query.find(cursor, rows.len(), |index| {
                let row = &rows[index];
                query.matches(&[&format!(
                    "{}  {}  {}",
                    row.source,
                    row.field,
                    row.value.as_deref().unwrap_or_default()
                )])
            }) {
                self.file_editor_cursor = Some(index);
                return true;
            }
            return false;
        }
        let Some(batch) = &self.batch else {
            return false;
        };
        let rows = self.build_rows(true);
        let cursor = self
            .rows
            .get(self.cursor)
            .and_then(|row| rows.iter().position(|candidate| candidate == row));
        let Some(index) = query.find(cursor.unwrap_or(usize::MAX), rows.len(), |index| {
            self.matches(query, batch, &rows[index].1)
        }) else {
            return false;
        };
        for ancestor in tree::ancestors(&rows, index) {
            match ancestor {
                Row::Folder(path) => {
                    self.collapsed_folders.remove(path);
                }
                Row::File(path) => {
                    self.collapsed_files.remove(path);
                }
                _ => {}
            }
        }
        self.rows = self.build_rows(false);
        self.cursor = self
            .rows
            .iter()
            .position(|row| row == &rows[index])
            .unwrap_or(self.cursor);
        self.details_scroll.set(0);
        true
    }

    fn matches(
        &self,
        query: &crate::components::SearchQuery,
        batch: &OperationBatch,
        row: &Row,
    ) -> bool {
        match row {
            Row::Folder(path) | Row::File(path) => query.matches(&[path]),
            Row::Operation(index) => {
                let op = &batch.operations[*index];
                query.matches(&[
                    &op.target,
                    destination(&op.kind).unwrap_or_default(),
                    label(&op.kind),
                    self.proposal_source(op),
                    &format!("{:?}", op.review),
                ])
            }
            Row::Blocked(index) => match &self.diagnostics[*index] {
                BatchNotice::Placement(notice) => query.matches(&[
                    &notice.source,
                    notice.destination.as_deref().unwrap_or_default(),
                    &notice.reason,
                ]),
                BatchNotice::Message(_) | BatchNotice::Evidence(_) => false,
            },
            Row::Diagnostics => query.matches(&["Diagnostics"]),
            Row::Skipped => query.matches(&["Skipped"]),
        }
    }

    fn baseline(&self, op: &Operation) -> Option<&Tags> {
        baseline_tags(&self.tags, op)
    }

    fn effect_indices(&self, batch: &OperationBatch, indices: &[usize]) -> HashSet<usize> {
        effective_proposals(batch, indices, &self.tags, &self.title_inputs)
    }

    fn tree_key(&mut self, key: KeyCode) {
        let Some((_, row)) = self.rows.get(self.cursor) else {
            return;
        };
        let branch = match row {
            Row::Folder(path) => Some((path, &mut self.collapsed_folders)),
            Row::File(path) => Some((path, &mut self.collapsed_files)),
            Row::Operation(_) | Row::Diagnostics | Row::Skipped | Row::Blocked(_) => None,
        };
        if let Some((path, collapsed)) = branch
            && tree::update_branch(key, path, collapsed)
        {
            self.rebuild_rows();
            self.details_scroll.set(0);
        } else if key == KeyCode::Left
            && let Some(parent) = tree::parent(&self.rows, self.cursor)
        {
            self.cursor = parent;
            self.details_scroll.set(0);
        }
    }

    fn tree_level(&mut self, key: KeyCode) {
        let collapse = key == KeyCode::Char('-');
        let Some(depth) = tree::branch_level(&self.rows, collapse, |row| match row {
            Row::Folder(path) => Some(self.collapsed_folders.contains(path)),
            Row::File(path) => Some(self.collapsed_files.contains(path)),
            _ => None,
        }) else {
            return;
        };
        if collapse {
            self.cursor = tree::level_cursor(&self.rows, self.cursor, depth);
        }
        for (_, row) in self.rows.iter().filter(|(level, _)| *level == depth) {
            match row {
                Row::Folder(path) => tree::update_branch(key, path, &mut self.collapsed_folders),
                Row::File(path) => tree::update_branch(key, path, &mut self.collapsed_files),
                _ => false,
            };
        }
        self.refresh_rows();
    }

    fn selected_index(&self) -> Option<usize> {
        match &self.rows.get(self.cursor)?.1 {
            Row::Operation(index) => Some(*index),
            _ => None,
        }
    }

    fn selected(&self) -> Option<&Operation> {
        self.batch.as_ref()?.operations.get(self.selected_index()?)
    }

    fn scope(&self, all: bool) -> Vec<usize> {
        let Some(batch) = &self.batch else {
            return Vec::new();
        };
        let selected = self.rows.get(self.cursor).map(|(_, row)| row);
        let destinations = if !all && matches!(selected, Some(Row::Folder(_))) {
            manual_move_destinations(batch)
        } else {
            HashMap::new()
        };
        batch
            .operations
            .iter()
            .enumerate()
            .filter_map(|(index, op)| {
                if all {
                    return Some(index);
                }
                let matches = match selected {
                    Some(Row::Folder(directory)) => {
                        let path = if matches!(op.kind, OperationKind::MoveFile { .. }) {
                            review_path(op)
                        } else {
                            destinations
                                .get(op.target.as_str())
                                .copied()
                                .unwrap_or(&op.target)
                        };
                        Path::new(path).starts_with(directory)
                    }
                    Some(Row::File(target)) => {
                        &op.target == target
                            && (!matches!(op.kind, OperationKind::MoveFile { .. })
                                || manual_move_destination(op).is_some())
                    }
                    Some(Row::Operation(selected)) => index == *selected,
                    Some(Row::Diagnostics | Row::Skipped | Row::Blocked(_)) | None => false,
                };
                matches.then_some(index)
            })
            .collect()
    }

    fn save_scope(
        &mut self,
        app: &mut App,
        indices: &[usize],
        decision: ReviewDecision,
    ) -> Result<()> {
        let Some(batch) = &mut self.batch else {
            return Ok(());
        };
        self.version = Some(
            app.review_operations(
                batch,
                self.version
                    .ok_or_else(|| anyhow!("review is unavailable"))?,
                indices,
                decision,
            )?,
        );
        Ok(())
    }

    fn restore_review(&mut self, app: &mut App, direction: Direction) -> Result<()> {
        let Some(batch) = &self.batch else {
            return Ok(());
        };
        let version = self
            .version
            .ok_or_else(|| anyhow!("review is unavailable"))?;
        let revisions = app.review_revisions(&batch.id)?;
        let target = match direction {
            Direction::Undo => revisions
                .iter()
                .find(|rev| rev.id == version.revision)
                .and_then(|rev| rev.parent),
            Direction::Redo => {
                let mut children = revisions
                    .iter()
                    .filter(|rev| rev.parent == Some(version.revision));
                let first = children.next().map(|rev| rev.id);
                if children.next().is_some() {
                    self.revision_menu = Some(
                        revisions
                            .iter()
                            .position(|rev| Some(rev.id) == first)
                            .unwrap_or(0),
                    );
                    self.revisions = revisions;
                    return Ok(());
                }
                first
            }
        };
        let Some(target) = target else {
            return Ok(());
        };
        let selection = self
            .editor_index()
            .and_then(|i| batch.operations.get(i))
            .map(|op| op.id.clone());
        let editor = self.metadata_editor.take();
        self.batch = Some(app.activate_review(&batch.id, version, target, true)?);
        self.refresh_version(app)?;
        self.refresh_rows();
        self.clamp_file_editor_cursor();
        if let Some(index) = self.batch.as_ref().and_then(|batch| {
            batch
                .operations
                .iter()
                .position(|op| Some(&op.id) == selection.as_ref())
        }) {
            if let Some(cursor) = self.file_editor_cursor {
                self.select_file_editor_operation(index, cursor);
            }
            if self.editor_index() == Some(index) {
                self.metadata_editor = editor.and_then(|editor| {
                    editor.refreshed(&self.batch.as_ref().unwrap().operations[index].kind)
                });
            }
        }
        self.adding_manual = false;
        Ok(())
    }

    fn refresh_version(&mut self, app: &App) -> Result<()> {
        if let Some(batch) = &self.batch {
            let version = app.review_version(&batch.id)?;
            self.version = Some(version);
            self.assistant.load(app, &batch.id, version);
        }
        Ok(())
    }

    fn reload_active(&mut self, app: &App) {
        let Some(id) = self.batch.as_ref().map(|batch| batch.id.clone()) else {
            return;
        };
        let selected = self.selected().map(|op| op.id.clone());
        self.load(app, Some(&id));
        if let Some(selected) = selected
            && let Some(index) = self.rows.iter().position(|(_,row)| matches!(row,Row::Operation(i) if self.batch.as_ref().unwrap().operations[*i].id == selected))
        { self.cursor = index; }
        self.metadata_editor = None;
        self.file_editor_cursor = None;
    }

    fn revision_key(&mut self, key: KeyCode, app: &mut App) -> Result<()> {
        let Some(batch) = &self.batch else {
            return Ok(());
        };
        let version = self
            .version
            .ok_or_else(|| anyhow!("review is unavailable"))?;
        let Some(cursor) = self.revision_menu else {
            self.revisions = app.review_revisions(&batch.id)?;
            self.revision_menu = Some(
                self.revisions
                    .iter()
                    .position(|rev| rev.id == version.revision)
                    .unwrap_or(0),
            );
            return Ok(());
        };
        if let Some(next) = crate::list::navigate(cursor, key, self.revisions.len()) {
            self.revision_menu = Some(next);
        } else {
            match key {
                KeyCode::Esc => self.revision_menu = None,
                KeyCode::Char('c' | 's') if self.archived => {}
                KeyCode::Enter | KeyCode::Char('c' | 's') => {
                    let revision_id = self.revisions[cursor].id;
                    let turn = self.revisions[cursor].turn;
                    let id = batch.id.clone();
                    if key == KeyCode::Enter {
                        if revision_id == version.revision && !self.archived {
                            self.reload_active(app);
                        } else {
                            self.batch = Some(app.review_at(&id, revision_id)?);
                            self.historical = true;
                            self.assistant.load(app, &id, Version { turn, ..version });
                            self.refresh_rows();
                            self.historical_revision = Some(revision_id);
                        }
                    } else {
                        self.batch = Some(app.activate_review(
                            &id,
                            version,
                            revision_id,
                            key == KeyCode::Char('s'),
                        )?);
                        self.historical = false;
                        self.refresh_version(app)?;
                        self.refresh_rows();
                    }
                    self.revision_menu = None;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn focus_assistant_proposal(&mut self) {
        if let Some(id) = self.assistant.focus_proposal.take()
            && let Some(index) = self
                .batch
                .as_ref()
                .and_then(|batch| batch.operations.iter().position(|op| op.id == id))
        {
            self.collapsed_files.clear();
            self.collapsed_folders.clear();
            self.show_all_changes = true;
            self.refresh_rows();
            if let Some(cursor) = self
                .rows
                .iter()
                .position(|(_, row)| *row == Row::Operation(index))
            {
                self.cursor = cursor;
            }
        }
    }

    pub fn assistant_key(&mut self, event: crossterm::event::KeyEvent, app: &mut App) -> bool {
        if let Some(down) = crate::shortcuts::half_page_direction(event)
            && (self.assistant.focused || self.assistant.question_open())
        {
            if !self.assistant.question_open() {
                self.assistant.scroll_half_page(down);
            }
            return true;
        }
        let key = self.assistant.navigation_key(event);
        if self.archived {
            if key == KeyCode::F(3) && !self.editing() {
                self.assistant.visible = !self.assistant.visible;
                return true;
            }
            return false;
        }
        if self.historical {
            return false;
        }
        if self.assistant.focused || self.assistant.question_open() {
            if let (Some(batch), Some(mut version)) = (&self.batch, self.version) {
                let focus = self.selected().map(|op| op.id.clone());
                crate::notifications::report(self.assistant.key(
                    key,
                    app,
                    batch.id.clone(),
                    &mut version,
                    focus,
                ));
                self.version = Some(version);
                self.focus_assistant_proposal();
            }
            return true;
        }
        if key == KeyCode::F(3)
            && self.ai_enabled
            && !self.historical
            && !self.editing()
            && self.batch.is_some()
        {
            self.assistant.visible = true;
            self.assistant.focused = true;
            self.assistant.sync_question();
            return true;
        }
        false
    }

    pub fn question_panel(&self) -> Option<&crate::assistant::Panel> {
        (!self.archived && !self.historical)
            .then(|| self.assistant_panel())
            .flatten()
            .filter(|panel| panel.question_open())
    }

    pub fn assistant_panel(&self) -> Option<&crate::assistant::Panel> {
        (self.assistant.visible && self.tag_summary.is_none()).then_some(&self.assistant)
    }

    pub fn draw_inputs(
        &self,
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        theme: &Theme,
    ) -> bool {
        use ratatui::{layout::Rect, widgets::Paragraph};
        if self.opening() || self.running() {
            return false;
        }
        if let Some(summary) = &self.tag_summary {
            return summary.draw_input(frame, area, theme)
                || summary.draw_groups(frame, area, theme);
        }
        if !self.editing_proposal() {
            return false;
        }
        let Some(editor) = self
            .metadata_editor
            .as_ref()
            .filter(|editor| editor.typing())
        else {
            return false;
        };
        let (text, row) = self.proposal_fields(area.height, theme);
        frame.render_widget(Paragraph::new(text).style(theme.text), area);
        if let Some(row) = row.filter(|row| *row < usize::from(area.height)) {
            editor.draw_input(
                frame,
                Rect {
                    y: area.y + row as u16,
                    height: 1,
                    ..area
                },
                theme,
            );
        }
        true
    }

    pub fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        if self.opening() {
            let label = if self.in_tag_summary() {
                "Loading Tag Summary…"
            } else {
                "Loading Review…"
            };
            return Text::from(Line::styled(label, theme.accent));
        }
        if self.running() {
            let mut lines = vec![Line::styled(self.generation_label(), theme.heading)];
            let skip = self
                .generation_stages
                .len()
                .saturating_sub(usize::from(height.saturating_sub(1)));
            lines.extend(self.generation_stages.iter().enumerate().skip(skip).map(
                |(index, stage)| {
                    let latest = index + 1 == self.generation_stages.len();
                    Line::styled(
                        stage.clone(),
                        if latest { theme.accent } else { theme.muted },
                    )
                },
            ));
            return Text::from(lines);
        }

        if let Some(summary) = &self.tag_summary {
            return summary.view(height, theme);
        }
        if let Some(cursor) = self.revision_menu {
            let start = cursor.saturating_sub(usize::from(height.saturating_sub(2)));
            return Text::from(
                self.revisions
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(usize::from(height))
                    .map(|(i, rev)| {
                        theme.list_row(
                            0,
                            i == cursor,
                            Line::from(format!(
                                "{}R{}  {}  {}",
                                if self
                                    .version
                                    .is_some_and(|version| version.revision == rev.id)
                                {
                                    "• "
                                } else {
                                    "  "
                                },
                                rev.id,
                                rev.source,
                                rev.description.escape_debug()
                            )),
                        )
                    })
                    .collect::<Vec<_>>(),
            );
        }

        self.render(height, theme, &self.rows, None)
    }

    pub fn filter(
        &self,
        height: u16,
        theme: &Theme,
        query: &crate::components::SearchQuery,
    ) -> Text<'static> {
        if self.editing() {
            return query.filter_text(self.view(u16::MAX, theme), height, theme);
        }
        let rows = self.batch.as_ref().map_or_else(Vec::new, |batch| {
            tree::filter(self.build_rows(true), |row| self.matches(query, batch, row))
        });
        self.render(height, theme, &rows, Some(query))
    }

    fn proposal_fields(&self, height: u16, theme: &Theme) -> (Text<'static>, Option<usize>) {
        let mut lines = Vec::new();
        let mut draft = None;
        let title = if let Some((_, Row::File(path))) = self.rows.get(self.cursor) {
            format!("Editing {}", path.escape_debug())
        } else {
            match tree::parent(&self.rows, self.cursor).map(|index| &self.rows[index].1) {
                Some(Row::File(path)) => format!("Editing {}", path.escape_debug()),
                _ => "Edit proposal".into(),
            }
        };
        lines.push(Line::styled(title, theme.heading));
        if let Some(message) = &self.message {
            lines.push(
                crate::components::Status::Working.line(message.escape_debug().to_string(), theme),
            );
        }
        lines.truncate(usize::from(height).saturating_sub(1));
        let remaining = usize::from(height).saturating_sub(lines.len());
        if let Some(mut cursor) = self.file_editor_cursor {
            let mut rows = self.file_editor_rows();
            if self.adding_manual {
                cursor = rows.len();
                rows.push(FileEditorRow {
                    operation: 0,
                    source: "Manual".into(),
                    field: String::new(),
                    value: None,
                });
            }
            if self
                .metadata_editor
                .as_ref()
                .is_some_and(|editor| editor.inserting_value())
                && let Some(row) = rows.get(cursor)
            {
                let draft = FileEditorRow {
                    operation: row.operation,
                    source: row.source.clone(),
                    field: String::new(),
                    value: None,
                };
                cursor += 1;
                rows.insert(cursor, draft);
            }
            let mut inline = self
                .metadata_editor
                .as_ref()
                .map(|editor| editor.inline_lines(remaining, theme).into_iter());
            let active = inline.as_mut().and_then(Iterator::next);
            let start = lines.len();
            let mut active_line = None;
            let mut entries = Vec::new();
            let mut selected = 0;
            let mut previous_source = None;
            for (position, change) in rows.iter().enumerate() {
                if previous_source != Some(change.source.as_str()) {
                    entries.push((position, true));
                    previous_source = Some(change.source.as_str());
                }
                if position == cursor {
                    selected = entries.len();
                }
                entries.push((position, false));
            }
            for (_, &(position, heading)) in crate::list::visible(&entries, selected, remaining) {
                let change = &rows[position];
                if heading {
                    lines.push(Line::styled(
                        format!("{}:", change.source.escape_debug()),
                        theme.heading,
                    ));
                } else if position == cursor
                    && let Some(row) = &active
                {
                    active_line = Some(lines.len());
                    lines.push(row.clone());
                } else {
                    lines.push(crate::components::field_row(
                        &change.field,
                        change.value.as_deref(),
                        None,
                        0,
                        position == cursor,
                        theme,
                    ));
                }
            }
            if let Some(active) = active_line {
                draft = Some(active);
                let below = (start + remaining).saturating_sub(active + 1);
                let popup_height = inline.as_ref().map_or(0, ExactSizeIterator::len);
                let popup = inline.into_iter().flatten();
                let above = popup_height > below && active - start > below;
                let available = if above { active - start } else { below };
                crate::metadata_editor::overlay_suggestions(
                    &mut lines,
                    active,
                    above,
                    popup.take(available).collect(),
                );
            }
        } else if let Some(editor) = &self.metadata_editor {
            let (fields, field_row) = editor.lines_with_input(remaining, theme);
            draft = field_row.map(|row| lines.len() + row);
            lines.extend(fields);
        }
        (Text::from(lines), draft)
    }

    fn render(
        &self,
        height: u16,
        theme: &Theme,
        rows: &[(usize, Row)],
        query: Option<&crate::components::SearchQuery>,
    ) -> Text<'static> {
        let filtering = query.is_some();
        if self.editing_proposal() {
            return self.proposal_fields(height, theme).0;
        }
        let mut lines = Vec::new();
        if let Some(message) = &self.message {
            lines.push(Line::styled(
                message.escape_debug().to_string(),
                theme.warning,
            ));
        }
        let Some(batch) = &self.batch else {
            lines.push(Line::styled(
                "No prepared batch · generate proposals from Producers",
                theme.muted,
            ));
            return Text::from(lines);
        };
        let accepted = self.summary.accepted;
        let rejected = self.summary.rejected;
        let position = self
            .batches
            .iter()
            .position(|id| id == &batch.id)
            .unwrap_or_default()
            + 1;
        lines.push(Line::styled(
            format!(
                "Batch {position}/{} · {:.8} · {} operations",
                self.batches.len(),
                batch.id,
                batch.operations.len()
            ),
            theme.heading,
        ));
        let organizer = self.summary.organizer;
        if organizer {
            lines.push(Line::styled(self.organizer_summary(), theme.text));
        } else {
            lines.push(Line::from(vec![
                Span::styled(format!("{accepted} accepted"), theme.success),
                Span::styled(" · ", theme.muted),
                Span::styled(format!("{rejected} rejected"), theme.danger),
            ]));
        }
        if batch.operations.is_empty() && !organizer {
            lines.push(crate::components::Status::Muted.line("No proposed changes", theme));
        }
        let count = usize::from(height).saturating_sub(lines.len());
        if filtering && rows.is_empty() {
            lines.push(Line::styled("No matches", theme.warning));
        }
        let cursor = if filtering { 0 } else { self.cursor };
        let visible = if filtering {
            crate::list::Viewport::default().visible(rows, cursor, count)
        } else {
            self.viewport.visible(rows, cursor, count)
        };
        for (index, (depth, row)) in visible {
            let content = match row {
                Row::Folder(path) => tree::folder_label(
                    tree::name(path),
                    !filtering && self.collapsed_folders.contains(path),
                    &self.folder_summary(path),
                    theme,
                ),
                Row::File(path) => vec![
                    tree::branch_label(!filtering && self.collapsed_files.contains(path), theme),
                    Span::styled(tree::name(path).escape_debug().to_string(), theme.file),
                ],
                Row::Diagnostics => vec![Span::styled(
                    format!("{} producer notices", self.summary.messages),
                    theme.warning,
                )],
                Row::Skipped => vec![Span::styled(
                    format!("Skipped · {}", self.summary.skipped),
                    theme.warning,
                )],
                Row::Blocked(index) => {
                    let BatchNotice::Placement(notice) = &self.diagnostics[*index] else {
                        unreachable!()
                    };
                    let path = notice.destination.as_deref().unwrap_or(&notice.source);
                    vec![Span::styled(
                        format!(
                            "! {} · {}",
                            tree::name(path).escape_debug(),
                            notice.reason.escape_debug()
                        ),
                        theme.danger,
                    )]
                }
                Row::Operation(index) if organizer_move(&batch.operations[*index]) => {
                    self.organizer_row(batch, *index, theme)
                }
                Row::Operation(index) => {
                    let op = &batch.operations[*index];
                    let (status, style) = match op.review {
                        ReviewStatus::Accepted => ("Accepted", theme.success),
                        ReviewStatus::Rejected => ("Rejected", theme.danger),
                        ReviewStatus::Pending => ("Pending", theme.warning),
                    };
                    let mut spans = vec![
                        Span::styled(format!("  {status}"), style),
                        Span::styled(
                            format!(
                                " · {} · {}",
                                label(&op.kind),
                                self.proposal_source(op).escape_debug()
                            ),
                            theme.muted,
                        ),
                    ];
                    if let OperationKind::MoveFile { destination, .. } = &op.kind {
                        spans.insert(
                            0,
                            Span::styled(
                                tree::name(destination).escape_debug().to_string(),
                                theme.file,
                            ),
                        );
                        spans.push(Span::styled(
                            format!(" · from {}", op.target.escape_debug()),
                            theme.muted,
                        ));
                    }
                    if self.reuses_missing_path(&op.kind) {
                        spans.push(Span::styled(" · Reusing a missing path", theme.warning));
                    }
                    if let Some(title_index) = self.title_inputs.get(index) {
                        let title = &batch.operations[*title_index];
                        spans.push(Span::styled(
                            format!(" · title ({}) → rename", apply_label(title)),
                            if title.review == ReviewStatus::Accepted {
                                theme.muted
                            } else {
                                theme.warning
                            },
                        ));
                    }
                    spans
                }
            };
            lines.push(theme.tree_row(
                *depth,
                !filtering && index == cursor,
                query.is_some_and(|query| self.matches(query, batch, row)),
                content,
            ));
        }
        Text::from(lines)
    }

    fn folder_summary(&self, path: &str) -> String {
        if path.is_empty() {
            return String::new();
        }
        let (moves, accepted) = self
            .summary
            .folder_moves
            .get(Path::new(path))
            .map_or((0, 0), |counts| (counts.total, counts.accepted));
        let organizer = self.summary.organizer;
        if moves == 0 && !organizer {
            return String::new();
        }
        let state = match self.folder_states.get(Path::new(path)) {
            Some(FolderState::Existing) => "existing folder",
            Some(FolderState::Missing) if organizer && accepted > 0 => "will be created",
            Some(FolderState::Missing) => "new folder",
            _ => "folder unavailable",
        };
        if moves == 0 {
            format!(" · {state}")
        } else if organizer {
            format!(" · {accepted}/{moves} moves selected · {state}")
        } else {
            format!(" · {accepted}/{moves} moves accepted · {state}")
        }
    }

    fn placements(&self) -> impl Iterator<Item = &tagwise_app::domain::PlacementNotice> {
        self.diagnostics.iter().filter_map(|notice| match notice {
            BatchNotice::Placement(notice) => Some(notice),
            BatchNotice::Message(_) | BatchNotice::Evidence(_) => None,
        })
    }

    fn folder_is_new(&self, path: &Path) -> bool {
        self.folder_states.get(path) == Some(&FolderState::Missing)
    }

    fn organizer_summary(&self) -> String {
        let selected = self.summary.organizer_selected;
        let reused = self.summary.organizer_reused;
        let blocked = self.summary.blocked;
        let new_folders = self
            .summary
            .organizer_folders
            .iter()
            .filter(|folder| self.folder_is_new(folder))
            .count();
        format!(
            "Moves selected {selected} · Folders to create {new_folders} · Paths to reuse {reused} · Blocked {blocked}"
        )
    }

    fn organizer_row(
        &self,
        batch: &OperationBatch,
        index: usize,
        theme: &Theme,
    ) -> Vec<Span<'static>> {
        let op = &batch.operations[index];
        let path = destination(&op.kind).unwrap_or(&op.target);
        let (status, style) = match op.review {
            ReviewStatus::Accepted => ("Accepted", theme.success),
            ReviewStatus::Pending => ("Pending", theme.warning),
            ReviewStatus::Rejected => ("Rejected", theme.danger),
        };
        let mut spans = vec![
            Span::styled(status, style),
            Span::styled(
                format!(" · {}", tree::name(path).escape_debug()),
                if op.review == ReviewStatus::Rejected {
                    theme.muted
                } else {
                    theme.file
                },
            ),
        ];
        let tags = self.projected_tags(batch, index);
        if let Some((_, artist, album, single)) =
            tags.as_ref().and_then(tagwise_app::organization_tags)
        {
            let reason = match (album, single, Path::new(path).components().count()) {
                (_, true, _) => "Tagged single",
                (None, false, _) => "No album tag",
                (Some(album), false, 2) if self.is_one_track_album(artist, album) => {
                    "One-track album"
                }
                (Some(_), false, 2) => "Album folder omitted",
                (Some(_), false, _) => "Album track",
            };
            spans.push(Span::styled(format!(" · {reason}"), theme.muted));
        }
        if self.reuses_missing_path(&op.kind) {
            spans.push(Span::styled(" · Reusing a missing path", theme.warning));
        }
        spans
    }

    fn is_one_track_album(&self, artist: &str, album: &str) -> bool {
        self.album_counts.get(&(artist.into(), album.into())) == Some(&1)
    }

    fn projected_tags(&self, batch: &OperationBatch, index: usize) -> Option<Tags> {
        let op = &batch.operations[index];
        let mut tags = self.baseline(op)?.clone();
        for earlier in &batch.operations[..index] {
            if earlier.file_id == op.file_id {
                apply_tag_changes(&mut tags, &earlier.kind);
            }
        }
        Some(tags)
    }

    pub fn inspector(
        &self,
        area: ratatui::layout::Rect,
        theme: &Theme,
        layout: ReviewDiffLayout,
    ) -> ratatui::widgets::Paragraph<'static> {
        let lines = if self.opening() {
            Vec::new()
        } else if let Some(summary) = &self.tag_summary {
            summary.details(theme)
        } else {
            self.detail_lines(theme, layout)
        };
        crate::components::scrollable_inspector(
            Text::from(lines),
            theme,
            area,
            &self.details_scroll,
        )
    }

    fn file_details(
        &self,
        path: &str,
        batch: &OperationBatch,
        theme: &Theme,
        layout: ReviewDiffLayout,
    ) -> Vec<Line<'static>> {
        let indices = self.scope(false);
        let mut lines = vec![Line::raw(path.escape_debug().to_string())];
        let baseline = indices
            .first()
            .and_then(|&index| self.baseline(&batch.operations[index]));
        let mut final_tags = Tags::new();
        let mut final_path = path;
        let mut artwork = None;
        for &index in &indices {
            let op = &batch.operations[index];
            if op.review == ReviewStatus::Accepted {
                apply_tag_changes(&mut final_tags, &op.kind);
                if let Some(path) = destination(&op.kind) {
                    final_path = path;
                }
                if matches!(
                    op.kind,
                    OperationKind::UpdateArtwork { .. } | OperationKind::RemoveArtwork {}
                ) {
                    artwork = Some(label(&op.kind));
                }
            }
        }
        lines.extend([
            Line::default(),
            Line::styled("Accepted effects", theme.heading),
        ]);
        if final_path != path {
            lines.extend(location_diff(path, final_path, theme, layout).lines);
        }
        for (field, values) in &final_tags {
            if baseline.is_none_or(|tags| tags.get(field).map_or(&[][..], Vec::as_slice) != values)
            {
                lines.extend(tag_diff(baseline, field, values, theme, layout).lines);
            }
        }
        if artwork.is_some() {
            lines.push(Line::styled("Artwork change queued", theme.success));
        }
        if lines.len() == 3 {
            lines.push(Line::styled("No net change", theme.muted));
        }
        lines.extend([
            Line::default(),
            Line::styled("Proposed producer steps", theme.heading),
        ]);
        let effects = (!self.show_all_changes).then(|| self.effect_indices(batch, &indices));
        let mut projected = baseline.cloned().unwrap_or_default();
        for index in indices {
            let op = &batch.operations[index];
            if self.title_inputs.contains_key(&index)
                && effects
                    .as_ref()
                    .is_some_and(|effects| !effects.contains(&index))
            {
                continue;
            }
            lines.push(Line::from(vec![
                Span::styled(
                    self.proposal_source(op).escape_debug().to_string(),
                    theme.file.add_modifier(ratatui::style::Modifier::BOLD),
                ),
                Span::styled(" · ", theme.muted),
                apply_status(op, theme),
            ]));
            if let Some(&input) = self.title_inputs.get(&index) {
                lines.push(title_read(&batch.operations[input], theme));
            }
            if let Some(path) = destination(&op.kind) {
                lines.extend(location_diff(&op.target, path, theme, layout).lines);
            }
            let mut changes = Tags::new();
            apply_tag_changes(&mut changes, &op.kind);
            for (field, values) in changes {
                lines.extend(
                    tag_diff(baseline.map(|_| &projected), &field, &values, theme, layout).lines,
                );
            }
            apply_tag_changes(&mut projected, &op.kind);
        }
        lines
    }

    fn reuses_missing_path(&self, kind: &OperationKind) -> bool {
        matches!(kind, OperationKind::MoveFile { destination, .. } | OperationKind::RenameFile { destination }
            if self.missing_paths.contains(destination))
    }

    fn organizer_details(
        &self,
        batch: &OperationBatch,
        index: usize,
        path: &str,
        theme: &Theme,
        layout: ReviewDiffLayout,
    ) -> Vec<Line<'static>> {
        let op = &batch.operations[index];
        let mut lines = location_diff(&op.target, path, theme, layout).lines;
        let tags = self.projected_tags(batch, index);
        if let Some((field, artist, album, single)) =
            tags.as_ref().and_then(tagwise_app::organization_tags)
        {
            let reason = match album {
                Some(album)
                    if Path::new(path).components().count() == 2
                        && self.is_one_track_album(artist, album) =>
                {
                    format!(
                        "Only one track from {} in the library. One-track album folder omitted.",
                        album.escape_debug()
                    )
                }
                Some(album) if Path::new(path).components().count() == 2 => {
                    format!("Album folder omitted for {}", album.escape_debug())
                }
                Some(album) => format!("Album track from {}", album.escape_debug()),
                None if single => "Tagged single".into(),
                None => "No album tag".into(),
            };
            lines.push(Line::from_iter(theme.key_value("Why", reason)));
            lines.push(Line::from_iter(
                theme.key_value(field, artist.escape_debug().to_string()),
            ));
        }
        if matches!(
            op.kind,
            OperationKind::MoveFile {
                remove_empty_source_folders: true,
                ..
            }
        ) {
            lines.push(Line::styled(
                "Remove source folders if empty after the move",
                theme.muted,
            ));
        }
        if self.reuses_missing_path(&op.kind) {
            lines.push(Line::styled(
                "Reusing a missing path. The earlier entry stays in history.",
                theme.warning,
            ));
        }
        lines
    }

    fn detail_lines(&self, theme: &Theme, layout: ReviewDiffLayout) -> Vec<Line<'static>> {
        match self.rows.get(self.cursor).map(|(_, row)| row) {
            Some(Row::Diagnostics) => {
                let mut lines = vec![Line::styled("Producer notices", theme.heading)];
                for notice in &self.diagnostics {
                    if let BatchNotice::Message(message) = notice {
                        lines.push(Line::default());
                        lines.extend(crate::assistant::markdown::render(message, theme));
                    }
                }
                return lines;
            }
            Some(Row::Skipped) => {
                return self
                    .placements()
                    .filter(|notice| notice.destination.is_none())
                    .map(|notice| {
                        Line::from(vec![
                            Span::raw(notice.source.escape_debug().to_string()),
                            Span::styled(" · ", theme.muted),
                            Span::styled(notice.reason.escape_debug().to_string(), theme.warning),
                        ])
                    })
                    .collect();
            }
            Some(Row::Blocked(index)) => {
                let BatchNotice::Placement(notice) = &self.diagnostics[*index] else {
                    unreachable!()
                };
                return vec![
                    Line::from_iter(
                        theme.key_value("From", notice.source.escape_debug().to_string()),
                    ),
                    Line::from_iter(
                        theme.key_value(
                            "To",
                            notice
                                .destination
                                .as_deref()
                                .unwrap_or_default()
                                .escape_debug()
                                .to_string(),
                        ),
                    ),
                    Line::from_iter(
                        theme.key_value("Blocked", notice.reason.escape_debug().to_string()),
                    ),
                ];
            }
            _ => {}
        }
        if let (Some((_, Row::File(path))), Some(batch)) = (self.rows.get(self.cursor), &self.batch)
        {
            return self.file_details(path, batch, theme, layout);
        }
        let Some(op) = self.selected() else {
            let scope = self.scope(false);
            return if scope.is_empty() {
                Vec::new()
            } else {
                vec![
                    Line::raw(format!("{} operations", scope.len())),
                    Line::styled(format!("{} · r Reject", self.space_shortcut()), theme.muted),
                ]
            };
        };
        if organizer_move(op)
            && let (Some(batch), Some(index), Some(path)) =
                (&self.batch, self.selected_index(), destination(&op.kind))
        {
            return self.organizer_details(batch, index, path, theme, layout);
        }
        let mut lines = vec![
            Line::raw(op.target.escape_debug().to_string()),
            Line::from_iter(theme.key_value(
                "Producer",
                self.proposal_source(op).escape_debug().to_string(),
            )),
        ];
        if let Some(evidence) = self.diagnostics.iter().find_map(|notice| match notice {
            BatchNotice::Evidence(evidence) if evidence.operation_id == op.id => Some(evidence),
            _ => None,
        }) {
            lines.push(Line::styled("Producer evidence", theme.heading));
            lines.extend(crate::assistant::markdown::render(&evidence.reason, theme));
        }
        if let (Some(batch), Some(index)) = (&self.batch, self.selected_index()) {
            if let Some(title_index) = self.title_inputs.get(&index) {
                let title = &batch.operations[*title_index];
                lines.push(title_read(title, theme));
                lines.push(title_rename_flow(
                    format!(
                        "Proposed title ({}, ",
                        self.proposal_source(title).escape_debug()
                    ),
                    title,
                    op,
                    theme,
                ));
                lines.push(Line::styled("An accepted rename uses the reviewed destination even if the title edit is skipped.", theme.muted));
            }
            let mut renames: Vec<_> = self
                .title_inputs
                .iter()
                .filter_map(|(&rename, &title)| (title == index).then_some(rename))
                .collect();
            renames.sort_unstable();
            for rename in renames {
                lines.push(title_rename_flow(
                    "Title (",
                    op,
                    &batch.operations[rename],
                    theme,
                ));
            }
        }
        let projected = self
            .batch
            .as_ref()
            .zip(self.selected_index())
            .and_then(|(batch, index)| self.projected_tags(batch, index));
        let before = projected.as_ref();
        if let Some(path) = destination(&op.kind) {
            lines.extend(location_diff(&op.target, path, theme, layout).lines);
        }
        if self.reuses_missing_path(&op.kind) {
            lines.push(Line::styled(
                "Reusing a missing path. The earlier entry stays in history.",
                theme.warning,
            ));
        }
        match &op.kind {
            OperationKind::UpdateTags { tags } => {
                lines.extend(tags.iter().flat_map(|(field, values)| {
                    tag_diff(before, field, values, theme, layout).lines
                }))
            }
            OperationKind::RemoveTags { fields } => lines.extend(
                fields
                    .iter()
                    .flat_map(|field| tag_diff(before, field, &[], theme, layout).lines),
            ),
            OperationKind::UpdateArtwork { artwork } => {
                lines.push(Line::from_iter(theme.key_value(
                    "New artwork",
                    format!(
                        "{} ({} bytes)",
                        artwork.mime_type.escape_debug(),
                        artwork.data.len()
                    ),
                )))
            }
            OperationKind::RemoveArtwork {} => {
                lines.push(Line::styled("Remove existing artwork", theme.warning))
            }
            _ => {}
        }
        lines
    }
}

fn title_read(input: &Operation, theme: &Theme) -> Line<'static> {
    let OperationKind::UpdateTags { tags } = &input.kind else {
        return Line::default();
    };
    let title = tags
        .get("title")
        .and_then(|values| values.first())
        .map_or("", String::as_str);
    Line::from_iter(theme.key_value(
        "Title input",
        format!(
            "{} · from {}",
            title.escape_debug(),
            review_editor_source(input).escape_debug()
        ),
    ))
}

fn title_rename_flow(
    label: impl Into<std::borrow::Cow<'static, str>>,
    title: &Operation,
    rename: &Operation,
    theme: &Theme,
) -> Line<'static> {
    Line::from(vec![
        Span::raw(label),
        apply_status(title, theme),
        Span::styled(") → Rename (", theme.muted),
        apply_status(rename, theme),
        Span::raw(")"),
    ])
}

fn apply_status(operation: &Operation, theme: &Theme) -> Span<'static> {
    let style = match operation.review {
        ReviewStatus::Accepted => theme.success,
        ReviewStatus::Rejected => theme.danger,
        ReviewStatus::Pending => theme.warning,
    };
    Span::styled(apply_label(operation), style)
}

fn apply_label(operation: &Operation) -> &'static str {
    match operation.review {
        ReviewStatus::Accepted => "queued",
        ReviewStatus::Rejected => "skipped · rejected",
        ReviewStatus::Pending => "skipped · pending",
    }
}

fn tag_diff(
    before: Option<&Tags>,
    field: &str,
    values: &[String],
    theme: &Theme,
    layout: ReviewDiffLayout,
) -> Text<'static> {
    let lyrics = field.eq_ignore_ascii_case("lyrics");
    let display = if lyrics {
        crate::components::inspector_lyrics
    } else {
        display_tag_values
    };
    let old = match before {
        Some(tags) => tags
            .get(field)
            .map_or_else(|| "(unset)".into(), |values| display(values)),
        None => "(unavailable)".into(),
    };
    let removed = values.is_empty();
    let after = if removed {
        "(remove)".into()
    } else {
        display(values)
    };
    if lyrics {
        let after_style = if removed { theme.danger } else { theme.success };
        let mut lines = Vec::new();
        for (heading, value, style) in [
            ("Previous lyrics", old, theme.danger),
            ("Proposed lyrics", after, after_style),
        ] {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::from(theme.key_label(heading)));
            lines.extend(
                Text::raw(value)
                    .lines
                    .into_iter()
                    .map(|line| line.style(style)),
            );
        }
        Text::from(lines)
    } else {
        value_diff(field, old, after, removed, theme, layout)
    }
}

fn location_diff(
    source: &str,
    destination: &str,
    theme: &Theme,
    layout: ReviewDiffLayout,
) -> Text<'static> {
    value_diff(
        "Location",
        source.escape_debug().to_string(),
        destination.escape_debug().to_string(),
        false,
        theme,
        layout,
    )
}

fn value_diff(
    field: &str,
    old: String,
    after: String,
    removed: bool,
    theme: &Theme,
    layout: ReviewDiffLayout,
) -> Text<'static> {
    let after_style = if removed { theme.danger } else { theme.success };
    if layout == ReviewDiffLayout::Stacked {
        return Text::from(vec![
            Line::from(theme.key_label(field.escape_debug().to_string())),
            Line::from(vec![
                Span::styled("  − ", theme.danger),
                Span::styled(old, theme.danger),
            ]),
            Line::from(vec![
                Span::styled(if removed { "    " } else { "  + " }, after_style),
                Span::styled(after, after_style),
            ]),
        ]);
    }
    let prefix = old
        .chars()
        .zip(after.chars())
        .take_while(|(left, right)| left == right)
        .map(|(character, _)| character.len_utf8())
        .sum::<usize>();
    let suffix = old[prefix..]
        .chars()
        .rev()
        .zip(after[prefix..].chars().rev())
        .take_while(|(left, right)| left == right)
        .map(|(character, _)| character.len_utf8())
        .sum::<usize>();
    let old_end = old.len() - suffix;
    let after_end = after.len() - suffix;
    Text::from(Line::from(vec![
        theme.key_label(format!("{}  ", field.escape_debug())),
        Span::raw(old[..prefix].to_owned()),
        Span::styled(
            old[prefix..old_end].to_owned(),
            theme
                .danger
                .add_modifier(ratatui::style::Modifier::CROSSED_OUT),
        ),
        Span::styled(after[prefix..after_end].to_owned(), after_style),
        Span::raw(after[after_end..].to_owned()),
    ]))
}

fn display_tag_values(values: &[String]) -> String {
    match values {
        [value] => format!("{value:?}"),
        _ => format!("{values:?}"),
    }
}

fn review_editor_source(op: &Operation) -> &str {
    match op.producer_id.as_str() {
        MANUAL_REVIEW_PRODUCER => "Manual",
        AI_REVIEW_PRODUCER => "AI Assistant",
        tagwise_app::ONLINE_TAGS_ID => tagwise_app::ONLINE_TAGS_TITLE,
        _ => &op.producer_id,
    }
}

pub(crate) fn label(kind: &OperationKind) -> &'static str {
    match kind {
        OperationKind::UpdateTags { .. } | OperationKind::RemoveTags { .. } => "Tags",
        OperationKind::RenameFile { .. } | OperationKind::RenameDirectory { .. } => "Rename",
        OperationKind::MoveFile { .. } | OperationKind::MoveDirectory { .. } => "Move",
        OperationKind::UpdateArtwork { .. } | OperationKind::RemoveArtwork { .. } => "Artwork",
    }
}

fn organizer_move(op: &Operation) -> bool {
    op.producer_id == "organize-by-artist" && matches!(op.kind, OperationKind::MoveFile { .. })
}

fn manual_move_destination(op: &Operation) -> Option<&str> {
    if op.producer_id == MANUAL_REVIEW_PRODUCER
        && op.review != ReviewStatus::Rejected
        && let OperationKind::MoveFile { destination, .. } = &op.kind
    {
        Some(destination)
    } else {
        None
    }
}

fn manual_move_destinations(batch: &OperationBatch) -> HashMap<&str, &str> {
    batch
        .operations
        .iter()
        .filter_map(|op| Some((op.target.as_str(), manual_move_destination(op)?)))
        .collect()
}

fn review_path(op: &Operation) -> &str {
    match &op.kind {
        OperationKind::MoveFile { destination, .. } => destination,
        _ => &op.target,
    }
}

fn destination(kind: &OperationKind) -> Option<&str> {
    match kind {
        OperationKind::RenameFile { destination }
        | OperationKind::MoveFile { destination, .. }
        | OperationKind::RenameDirectory { destination }
        | OperationKind::MoveDirectory { destination } => Some(destination),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tagwise_database::operation_store;

    #[test]
    fn proposal_progress_combines_steps_and_waits_for_save() {
        let mut progress = GenerationProgress {
            steps: 2,
            ..GenerationProgress::default()
        };
        assert_eq!(progress.ratio(), 0.0);
        progress.update(ProposalProgress::StepCompleted);
        assert_eq!(progress.ratio(), 1.0 / 3.0);
        progress.update(ProposalProgress::TracksChecked {
            completed: 1,
            total: 2,
        });
        assert_eq!(progress.ratio(), 0.5);
        progress.update(ProposalProgress::TracksChecked {
            completed: 2,
            total: 2,
        });
        progress.update(ProposalProgress::StepCompleted);
        assert_eq!(progress.ratio(), 2.0 / 3.0);
        progress.update(ProposalProgress::Saved);
        assert_eq!(progress.ratio(), 1.0);
    }

    #[test]
    fn undo_and_redo_persist_proposal_edits_and_bulk_decisions() {
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("tagwise.sqlite3");
        let music = root.path().join("Music");
        std::fs::create_dir(&music).unwrap();
        let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
        std::fs::write(music.join("track.mp3"), audio).unwrap();
        let mut conn = tagwise_database::open(db).unwrap();
        tagwise_database::LibraryService::new(&mut conn)
            .register("music", "Music", &music, "now")
            .unwrap();
        conn.execute(
            "INSERT INTO producers(id,name,version) VALUES ('test','Test','1')",
            [],
        )
        .unwrap();
        tagwise_database::synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {})
            .unwrap();
        let file = tagwise_database::indexed_files(&conn, "music")
            .unwrap()
            .remove(0);
        let kind = OperationKind::UpdateTags {
            tags: [("artist".into(), vec!["First".into(), "Second".into()])].into(),
        };
        let op = tagwise_operations::propose_indexed_file(
            &conn,
            "music",
            &file.id,
            &file.path,
            "test",
            kind.clone(),
        )
        .unwrap();
        let batch = OperationBatch {
            id: "batch".into(),
            library_id: "music".into(),
            status: tagwise_core::BatchStatus::Prepared,
            operations: vec![op],
        };
        operation_store::prepare(&mut conn, &batch, "now").unwrap();
        let mut app = crate::test_app(conn);
        let stored = |app: &App| app.batch("batch").unwrap().unwrap().operations.remove(0);

        let mut review = Review::open(&app, "music".into(), InitialReview::Pending);
        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| *row == Row::Operation(0))
            .unwrap();
        for key in [KeyCode::Char('e'), KeyCode::Char('G'), KeyCode::Delete] {
            review.key(key, &mut app);
        }
        let edited = OperationKind::UpdateTags {
            tags: [("artist".into(), vec!["First".into()])].into(),
        };
        assert_eq!(stored(&app).kind, edited);
        review.key(KeyCode::Char('u'), &mut app);
        assert_eq!(stored(&app).kind, kind);
        review.key(KeyCode::Char('R'), &mut app);
        assert_eq!(stored(&app).kind, edited);
        review.key(KeyCode::Esc, &mut app);

        review.key(KeyCode::Char('D'), &mut app);
        assert_eq!(stored(&app).review, ReviewStatus::Rejected);
        review.key(KeyCode::Char('u'), &mut app);
        assert_eq!(stored(&app).review, ReviewStatus::Pending);
        review.key(KeyCode::Char('R'), &mut app);
        assert_eq!(stored(&app).review, ReviewStatus::Rejected);

        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| matches!(row, Row::File(_)))
            .unwrap();
        review.key(KeyCode::Char('e'), &mut app);
        for key in [
            KeyCode::Char('n'),
            KeyCode::Char('b'),
            KeyCode::Char('p'),
            KeyCode::Char('m'),
            KeyCode::Enter,
            KeyCode::Char('1'),
            KeyCode::Char('2'),
            KeyCode::Char('8'),
            KeyCode::Enter,
        ] {
            review.key(key, &mut app);
            assert!(review.message.is_none(), "{:?}", review.message);
        }
        let view = |review: &Review| review.view(20, &Theme::default()).to_string();
        let grouped = view(&review);
        assert!(grouped.contains("test:"));
        assert!(grouped.contains("artist  First"));
        assert!(grouped.contains("Manual:"));
        assert!(view(&review).contains("bpm  128"));
        review.key(KeyCode::Char('u'), &mut app);
        review.key(KeyCode::Char('u'), &mut app);
        assert!(!view(&review).contains("Manual"));
        review.key(KeyCode::Char('R'), &mut app);
        review.key(KeyCode::Char('R'), &mut app);
        assert!(view(&review).contains("bpm  128"));

        review.key(KeyCode::Home, &mut app);
        review.key(KeyCode::Enter, &mut app);
        for (old, new, confirm) in [
            ("First", "Edited artist", KeyCode::Tab),
            ("128", "130", KeyCode::Enter),
        ] {
            assert!(review.typing());
            assert!(view(&review).contains(old));
            assert!(view(&review).contains("Manual"));
            assert!(view(&review).contains("test"));
            review.key(KeyCode::Delete, &mut app);
            for ch in new.chars() {
                review.key(KeyCode::Char(ch), &mut app);
            }
            review.key(confirm, &mut app);
            assert!(review.message.is_none());
            assert_eq!(review.typing(), confirm == KeyCode::Tab);
            assert!(view(&review).contains(new));
        }

        review.key(KeyCode::Char('n'), &mut app);
        for ch in "genre".chars() {
            review.key(KeyCode::Char(ch), &mut app);
        }
        review.key(KeyCode::Enter, &mut app);
        review.key(KeyCode::Char('X'), &mut app);
        review.key(KeyCode::Enter, &mut app);
        review.key(KeyCode::Home, &mut app);
        review.key(KeyCode::Down, &mut app);
        assert!(review.can_remove_row());
        review.key(KeyCode::Delete, &mut app);
        assert!(review.message.is_none());
        assert!(!view(&review).contains("bpm"));
        assert!(view(&review).contains("Edited artist"));
        review.key(KeyCode::Char('u'), &mut app);
        let restored = view(&review);
        assert!(restored.find("bpm  130").unwrap() < restored.find("genre  X").unwrap());
        review.key(KeyCode::Char('R'), &mut app);
        assert!(!view(&review).contains("bpm"));

        review.key(KeyCode::Home, &mut app);
        review.key(KeyCode::Char('+'), &mut app);
        assert!(review.typing());
        assert!(view(&review).contains("artist  Edited artist"));
        review.key(KeyCode::Char('Y'), &mut app);
        review.key(KeyCode::Enter, &mut app);
        assert!(view(&review).contains("artist  Y"));
        assert!(review.footer_shortcuts().unwrap().contains("+ Add value"));
        review.key(KeyCode::Char('f'), &mut app);
        assert!(!review.typing());

        review.file_editor_cursor = review
            .file_editor_rows()
            .iter()
            .position(|row| row.field == "genre");
        assert!(review.footer_shortcuts().unwrap().contains("f Edit field"));
        review.key(KeyCode::Char('f'), &mut app);
        assert!(review.typing());
        review.key(KeyCode::Delete, &mut app);
        for ch in "comment".chars() {
            review.key(KeyCode::Char(ch), &mut app);
        }
        review.key(KeyCode::Enter, &mut app);
        assert!(review.message.is_none(), "{:?}", review.message);
        assert!(view(&review).contains("comment  X"));
        assert!(view(&review).contains("artist  Edited artist"));

        let theme = Theme::default();
        let first_artist_row = |review: &Review| {
            review
                .view(20, &theme)
                .lines
                .into_iter()
                .find(|line| line.to_string().contains("artist  Edited artist"))
                .unwrap()
        };
        review.key(KeyCode::Home, &mut app);
        let file_row = first_artist_row(&review);

        let mut review = Review::open(&app, "music".into(), InitialReview::Pending);
        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| *row == Row::Operation(0))
            .unwrap();
        review.key(KeyCode::Char('e'), &mut app);
        assert_eq!(file_row, first_artist_row(&review));
        review.key(KeyCode::Char('n'), &mut app);
        assert!(!review.typing());
        assert!(!review.shortcuts().contains("Add field"));
        assert!(!view(&review).contains("bpm"));
        assert!(!review.shortcuts().contains("f Edit field"));
        review.key(KeyCode::Char('f'), &mut app);
        assert!(!review.typing());
        review.key(KeyCode::Enter, &mut app);
        assert!(review.typing());
    }

    #[test]
    fn tag_diff_distinguishes_one_value_from_multiple_values() {
        let before = Tags::from([("artist".into(), vec!["ali, reza".into()])]);

        assert_eq!(
            tag_diff(
                Some(&before),
                "artist",
                &["ali".into(), "reza".into()],
                &Theme::default(),
                ReviewDiffLayout::Overlay,
            )
            .to_string()
            .trim_end(),
            r#"artist  "ali, reza"["ali", "reza"]"#
        );
    }

    #[test]
    fn review_scope_covers_nested_folders_files_and_all_operations() {
        let operations = ["album/song.mp3", "album/disc/song.mp3", "albums/other.mp3"]
            .into_iter()
            .enumerate()
            .map(|(index, target)| Operation {
                id: index.to_string(),
                library_id: "music".into(),
                target: target.into(),
                file_id: None,
                producer_id: "producer".into(),
                kind: OperationKind::RenameFile {
                    destination: format!("{target}.new"),
                },
                expected: ExpectedFileState {
                    size: 0,
                    modified_unix_nanos: 0,
                    content_hash: None,
                    scan_stamp: None,
                },
                review: ReviewStatus::Pending,
                execution: tagwise_core::ExecutionStatus::Pending,
                previous_tags: None,
                backup_reference: None,
                conflict: None,
            })
            .collect();
        let mut review = Review::new("music".into());
        review.batch = Some(OperationBatch {
            id: "batch".into(),
            library_id: "music".into(),
            status: tagwise_core::BatchStatus::Prepared,
            operations,
        });
        review.rebuild_rows();
        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| matches!(row, Row::Folder(path) if path == "album"))
            .unwrap();
        assert_eq!(review.scope(false), vec![0, 1]);
        assert_eq!(review.scope(true), vec![0, 1, 2]);
        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| matches!(row, Row::Operation(1)))
            .unwrap();
        assert_eq!(review.scope(false), vec![1]);
        assert_eq!(review.scope(true), vec![0, 1, 2]);

        review
            .collapsed_folders
            .extend(["album".into(), "albums".into()]);
        review.cursor = 0;
        review.rebuild_rows();
        let target = review.batch.as_ref().unwrap().operations[1].target.clone();
        let mut search = crate::components::Search::new();
        for character in target.to_uppercase().chars() {
            assert!(!search.key(KeyCode::Char(character), |_| unreachable!()));
        }
        assert!(search.key(KeyCode::Enter, |query| review.find(query)));
        assert!(matches!(&review.rows[review.cursor].1, Row::File(path) if path == &target));
        assert_eq!(review.collapsed_folders, HashSet::from(["albums".into()]));
    }

    #[test]
    fn temporary_title_is_visible_only_when_it_contributes_to_an_effect() {
        let expected = ExpectedFileState {
            size: 0,
            modified_unix_nanos: 0,
            content_hash: None,
            scan_stamp: None,
        };
        let operation = |producer: &str, kind| Operation {
            id: producer.into(),
            library_id: "music".into(),
            target: "Track.mp3".into(),
            file_id: Some("track".into()),
            producer_id: producer.into(),
            kind,
            expected: expected.clone(),
            review: ReviewStatus::Accepted,
            execution: tagwise_core::ExecutionStatus::Pending,
            previous_tags: None,
            backup_reference: None,
            conflict: None,
        };
        let title = |value: &str| OperationKind::UpdateTags {
            tags: [("title".into(), vec![value.into()])].into(),
        };
        let mut batch = OperationBatch {
            id: "batch".into(),
            library_id: "music".into(),
            status: tagwise_core::BatchStatus::Prepared,
            operations: vec![
                operation("add-remix", title("Track (Remix)")),
                operation("remove-remix", title("Track")),
            ],
        };
        let mut review = Review::new("music".into());
        review.tags.insert(
            "track".into(),
            (
                expected.clone(),
                [("title".into(), vec!["Track".into()])].into(),
            ),
        );
        batch.operations[0].review = ReviewStatus::Pending;
        batch.operations[1].review = ReviewStatus::Pending;
        assert!(review.effect_indices(&batch, &[0, 1]).is_empty());

        batch.operations[0].review = ReviewStatus::Accepted;
        assert_eq!(
            review.effect_indices(&batch, &[0, 1]),
            HashSet::from([0, 1])
        );

        batch.operations[1].review = ReviewStatus::Accepted;
        assert!(review.effect_indices(&batch, &[0, 1]).is_empty());

        batch.operations.insert(
            1,
            operation(
                "renamer",
                OperationKind::RenameFile {
                    destination: "Track (Remix).mp3".into(),
                },
            ),
        );
        review.batch = Some(batch);
        review.rebuild_rows();
        assert_eq!(
            review
                .rows
                .iter()
                .filter_map(|(_, row)| match row {
                    Row::Operation(index) => Some(*index),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            vec![0, 1],
        );
        assert!(matches!(&review.rows[0], (0, Row::File(path)) if path == "Track.mp3"));
        let theme = Theme::default();
        let details =
            Text::from(review.detail_lines(&theme, ReviewDiffLayout::Overlay)).to_string();
        assert!(details.contains("Location  Track (Remix).mp3"));
        assert!(details.contains("Title input  Track (Remix) · from add-remix"));
        let temporary_tags = Tags::from([("title".into(), vec!["Track (Remix)".into()])]);
        let restoration = tag_diff(
            Some(&temporary_tags),
            "title",
            &["Track".into()],
            &theme,
            ReviewDiffLayout::Overlay,
        )
        .to_string();
        assert!(details.lines().any(|line| line == restoration.trim_end()));

        assert!(matches!(review.rows[1], (1, Row::Operation(0))));
        assert!(matches!(review.rows[2], (2, Row::Operation(1))));
        let batch = review.batch.as_mut().unwrap();
        batch.operations[0].review = ReviewStatus::Rejected;
        batch.operations[1].review = ReviewStatus::Pending;
        review.rebuild_rows();
        assert_eq!(review.rows.len(), 2);
        assert!(matches!(review.rows[1], (1, Row::Operation(0))));
        assert!(
            !Text::from(review.detail_lines(&theme, ReviewDiffLayout::Overlay))
                .to_string()
                .contains("renamer")
        );

        review.show_all_changes = true;
        review.rebuild_rows();
        assert!(matches!(review.rows[2], (2, Row::Operation(1))));

        review.show_all_changes = false;
        review.batch.as_mut().unwrap().operations[0].review = ReviewStatus::Pending;
        review.rebuild_rows();
        assert!(matches!(review.rows[2], (2, Row::Operation(1))));
    }

    #[test]
    fn move_review_groups_approvals_by_destination_and_keeps_notices_on_reopen() {
        let root = tempfile::tempdir().unwrap();
        let music = root.path().join("music");
        std::fs::create_dir(&music).unwrap();
        let audio = include_bytes!("../../tagwise-metadata/tests/fixtures/silence.mp3");
        std::fs::write(music.join("album.mp3"), audio).unwrap();
        std::fs::write(music.join("single.mp3"), audio).unwrap();
        let mut conn = tagwise_database::open(root.path().join("tagwise.sqlite3")).unwrap();
        tagwise_database::LibraryService::new(&mut conn)
            .register("music", "Music", &music, "now")
            .unwrap();
        conn.execute(
            "INSERT INTO producers(id,name,version) VALUES ('organize-by-artist','Organize by Artist','1')",
            [],
        )
        .unwrap();
        tagwise_database::synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {})
            .unwrap();
        let operations = tagwise_database::indexed_files(&conn, "music")
            .unwrap()
            .into_iter()
            .map(|file| {
                let destination = if file.path == "album.mp3" {
                    "Artist/Album/album.mp3"
                } else {
                    "Artist/single.mp3"
                };
                tagwise_operations::propose_indexed_file(
                    &conn,
                    "music",
                    &file.id,
                    &file.path,
                    "organize-by-artist",
                    OperationKind::MoveFile {
                        destination: destination.into(),
                        remove_empty_source_folders: false,
                    },
                )
                .unwrap()
            })
            .collect();
        let batch = OperationBatch {
            id: "batch".into(),
            library_id: "music".into(),
            status: tagwise_core::BatchStatus::Prepared,
            operations,
        };
        operation_store::prepare_with_notices(
            &mut conn,
            &batch,
            "now",
            &[
                BatchNotice::Placement(tagwise_core::PlacementNotice {
                    source: "blocked.mp3".into(),
                    destination: Some("Artist/Album/blocked.mp3".into()),
                    reason: "destination already exists".into(),
                }),
                BatchNotice::Placement(tagwise_core::PlacementNotice {
                    source: "untagged.mp3".into(),
                    destination: None,
                    reason: "missing artist tag".into(),
                }),
            ],
        )
        .unwrap();
        let mut app = crate::test_app(conn);
        let mut review = Review::open(&app, "music".into(), InitialReview::Pending);
        assert!(matches!(&review.rows[0], (0, Row::Folder(path)) if path == "Artist"));
        review.key(KeyCode::Char('-'), &mut app);
        assert!(review.collapsed_folders.contains("Artist/Album"));
        assert!(!review.collapsed_folders.contains("Artist"));
        assert!(!review.rows.iter().any(|(_, row)| *row == Row::Blocked(0)));
        review.key(KeyCode::Char('-'), &mut app);
        assert!(review.collapsed_folders.contains("Artist"));
        review.key(KeyCode::Char('+'), &mut app);
        assert!(!review.collapsed_folders.contains("Artist"));
        assert!(review.collapsed_folders.contains("Artist/Album"));
        review.key(KeyCode::Char('+'), &mut app);
        assert!(!review.collapsed_folders.contains("Artist/Album"));
        let visible = review.view(30, &Theme::default());
        let visible = visible
            .lines
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(visible.contains("! blocked.mp3 · destination already exists"));
        assert!(visible.contains("Skipped · 1"));
        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| *row == Row::Blocked(0))
            .unwrap();
        assert_eq!(
            review
                .detail_lines(&Theme::default(), ReviewDiffLayout::Overlay)
                .iter()
                .map(Line::to_string)
                .collect::<Vec<_>>(),
            [
                "From  blocked.mp3",
                "To  Artist/Album/blocked.mp3",
                "Blocked  destination already exists"
            ]
        );
        assert!(review.scope(false).is_empty());
        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| *row == Row::Folder("Artist/Album".into()))
            .unwrap();
        std::fs::write(music.join("album.mp3"), b"changed after proposal").unwrap();
        review.key(KeyCode::Char(' '), &mut app);
        let batch = review.batch_to_apply().unwrap();
        assert_eq!(
            review.folder_summary("Artist"),
            " · 1/2 moves selected · will be created"
        );
        assert_eq!(
            batch
                .operations
                .iter()
                .filter(|op| op.review == ReviewStatus::Accepted)
                .map(|op| op.target.as_str())
                .collect::<Vec<_>>(),
            ["album.mp3"]
        );
        assert_eq!(
            review.apply_summary().as_deref(),
            Some("Moves selected 1 · Folders to create 2 · Paths to reuse 0 · Blocked 1")
        );
        assert!(!music.join("Artist").exists());
        review.key(KeyCode::Char('u'), &mut app);
        assert_eq!(
            review.folder_summary("Artist"),
            " · 0/2 moves selected · new folder"
        );
        std::fs::create_dir(music.join("Artist")).unwrap();
        review.refresh_folders();
        assert_eq!(
            review.folder_summary("Artist"),
            " · 0/2 moves selected · existing folder"
        );
    }

    #[test]
    fn review_cursor_advances_only_for_lowercase_file_and_operation_actions() {
        let mut review = Review::new("music".into());
        review.rows = vec![
            (0, Row::Folder(String::new())),
            (1, Row::File("first".into())),
            (2, Row::Operation(0)),
            (2, Row::Operation(1)),
            (1, Row::Folder("nested".into())),
            (2, Row::File("nested/second".into())),
            (3, Row::Operation(2)),
        ];
        for key in ['a', 'r'] {
            review.cursor = 1;
            review.advance_after_review(KeyCode::Char(key));
            assert_eq!(review.cursor, 5);
            review.cursor = 2;
            review.advance_after_review(KeyCode::Char(key));
            assert_eq!(review.cursor, 3);
            review.cursor = 0;
            review.advance_after_review(KeyCode::Char(key));
            assert_eq!(review.cursor, 0);
            review.cursor = 5;
            review.advance_after_review(KeyCode::Char(key));
            assert_eq!(review.cursor, 5);
        }
        for key in ['A', 'D', ' '] {
            review.cursor = 1;
            review.advance_after_review(KeyCode::Char(key));
            assert_eq!(review.cursor, 1);
        }
    }
}
