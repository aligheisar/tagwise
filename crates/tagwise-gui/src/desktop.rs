use std::{
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::Duration,
};

use gpui_kit::assets::IconName;

use anyhow::{Result, anyhow};
use gpui_kit::component::{
    ActiveTheme, Icon,
    alert::Alert,
    button::{Button, ButtonVariants},
    status_bar::StatusBar,
    tab::{Tab, TabBar},
};
use gpui_kit::{Context, Render, Window, div, prelude::*, px};
use tagwise_app::{
    App, ApplyOutcome, Cancel, RegisteredLibrary, Scan, ScanMode, domain::OperationBatch,
};

use crate::{
    appearance::{PREFERENCES_KEY, ThemePreferences},
    grid::Grid,
    library::LibraryView,
    path_tree::PathTree,
    producers::Pipeline,
    review::{AssistantView, HistoryView, ReviewView},
    settings::SettingsView,
    style::*,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Library,
    Producers,
    Review,
    History,
    Settings,
}

impl Page {
    pub fn title(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::Producers => "Producers",
            Self::Review => "Review",
            Self::History => "History",
            Self::Settings => "Settings",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Library => IconName::Library,
            Self::Producers => IconName::Layers,
            Self::Review => IconName::ListChecks,
            Self::History => IconName::Clock,
            Self::Settings => IconName::Settings,
        }
    }
}

pub enum Job {
    Generate(JoinHandle<Result<String>>, Cancel),
    Apply {
        batch: String,
        worker: JoinHandle<Result<ApplyOutcome>>,
    },
    Rollback(JoinHandle<Result<OperationBatch>>),
}

impl Job {
    fn finished(&self) -> bool {
        match self {
            Self::Generate(worker, _) => worker.is_finished(),
            Self::Apply { worker, .. } => worker.is_finished(),
            Self::Rollback(worker) => worker.is_finished(),
        }
    }

    fn writes_files(&self) -> bool {
        matches!(self, Self::Apply { .. } | Self::Rollback(_))
    }
}

pub type Progress = Arc<Mutex<String>>;

pub fn progress_sink(progress: &Progress) -> impl Fn(String) + Send + 'static {
    let progress = Arc::clone(progress);
    move |message| *progress.lock().unwrap() = message
}

fn joined<T>(worker: JoinHandle<Result<T>>) -> Result<T> {
    worker
        .join()
        .map_err(|_| anyhow!("The background worker stopped unexpectedly"))?
}

pub struct Desktop {
    pub app: App,
    pub page: Page,
    pub libraries: Vec<RegisteredLibrary>,
    pub library: Option<RegisteredLibrary>,
    pub library_view: LibraryView,
    pub tracks: Grid,
    pub proposals: Grid,
    pub recorded: Grid,
    pub pipeline: Pipeline,
    pub review: ReviewView,
    pub(crate) review_tree: PathTree,
    pub(crate) assistant: AssistantView,
    pub history: HistoryView,
    pub(crate) settings: SettingsView,
    pub scan: Option<Scan>,
    pub job: Option<Job>,
    pub progress: Progress,
    pub notice: String,
    pub error: Option<String>,
    watching: bool,
}

impl Desktop {
    pub fn new(mut app: App, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let libraries = app.libraries();
        let library = app.selected_library();
        let error = libraries
            .as_ref()
            .err()
            .or_else(|| library.as_ref().err())
            .map(ToString::to_string);
        let library = library.unwrap_or_default();
        let scan = library
            .as_ref()
            .map(|library| app.scan(library.id.clone(), ScanMode::Open));
        let discovery = app.start_producer_discovery();
        let error = error.or_else(|| discovery.as_ref().err().map(ToString::to_string));
        let ai = app.ai_config();
        let initial = app.initial_review();
        let error = error.or_else(|| {
            ai.as_ref()
                .err()
                .or_else(|| initial.as_ref().err())
                .map(ToString::to_string)
        });
        let theme = app.load_presentation_preferences::<ThemePreferences>(PREFERENCES_KEY);
        let error = error.or_else(|| theme.as_ref().err().map(ToString::to_string));
        let theme = theme.unwrap_or_default().unwrap_or_default();
        theme.apply(window, cx);
        let settings = SettingsView::new(
            ai.unwrap_or_default(),
            initial.unwrap_or_default(),
            theme,
            window,
            cx,
        );
        let mut desktop = Self {
            settings,
            app,
            page: Page::Library,
            libraries: libraries.unwrap_or_default(),
            library,
            library_view: LibraryView::new(window, cx),
            tracks: Grid::new(
                ["Track", "Artist", "Status"],
                window,
                cx,
                Self::select_track,
            ),
            proposals: Grid::new(
                ["Target", "Change", "Decision"],
                window,
                cx,
                Self::select_proposal,
            ),
            recorded: Grid::new(
                ["Target", "Change", "Outcome"],
                window,
                cx,
                Self::select_recorded,
            ),
            pipeline: Pipeline::new(discovery.ok(), window, cx),
            review: ReviewView::default(),
            review_tree: PathTree::new(cx, Self::select_tree_proposal),
            history: HistoryView::default(),
            assistant: AssistantView::new(window, cx),
            scan,
            job: None,
            progress: Progress::default(),
            notice: String::new(),
            error,
            watching: false,
        };
        desktop.watch(cx);
        desktop
    }

    pub fn busy(&self) -> bool {
        self.scan.is_some() || self.job.is_some() || self.assistant.running()
    }

    pub fn can_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.job.as_ref().is_some_and(Job::writes_files) {
            self.error =
                Some("Wait for the file operation to finish before closing Tagwise.".into());
            cx.notify();
            return false;
        }
        true
    }

    pub fn changed(&mut self, result: Result<()>, cx: &mut Context<Self>) {
        self.error = result.err().map(|error| format!("{error:#}"));
        cx.notify();
    }

    pub fn navigate(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        let result = match page {
            Page::Library | Page::Producers => Ok(()),
            Page::Review if !self.busy() => self.refresh_reviews(None, cx),
            Page::History if !self.busy() => self.refresh_history(None, cx),
            _ => Ok(()),
        };
        self.changed(result, cx);
    }

    pub fn watch(&mut self, cx: &mut Context<Self>) {
        if self.watching {
            return;
        }
        self.watching = true;
        cx.spawn(async move |entity, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let active = entity.update(cx, |desktop, cx| {
                    desktop.poll(cx);
                    let active = desktop.busy() || desktop.pipeline.discovery.is_some();
                    desktop.watching = active;
                    cx.notify();
                    active
                });
                if !matches!(active, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        self.poll_assistant(cx);
        if self
            .pipeline
            .discovery
            .as_ref()
            .is_some_and(|job| job.is_finished())
        {
            let result = joined(self.pipeline.discovery.take().unwrap())
                .and_then(|catalog| self.pipeline.load_catalog(catalog, &self.app));
            if let Err(error) = result {
                self.error = Some(format!("{error:#}"));
            }
        }
        if let Some(scan) = &mut self.scan {
            scan.update();
            let finished = !scan.running();
            if let Some(index) = scan.take_index().or_else(|| scan.take_preview()) {
                self.library_view.set_index(index, cx);
                self.update_track_grid(cx);
            }
            if finished {
                let scan = self.scan.take().unwrap();
                if let Some(error) = scan.error() {
                    self.error = Some(error.into());
                } else if scan.cancellation_requested() {
                    self.notice = "Scan stopped".into();
                } else if let Some((indexed, unchanged, missing)) = scan.progress().summary {
                    self.notice =
                        format!("{indexed} indexed · {unchanged} unchanged · {missing} missing");
                }
                if self.page == Page::Review {
                    let result = self.refresh_reviews(None, cx);
                    self.keep_error(result);
                } else if self.page == Page::History {
                    let result = self.refresh_history(None, cx);
                    self.keep_error(result);
                }
            }
        }
        if self.job.as_ref().is_some_and(Job::finished) {
            let result = match self.job.take().unwrap() {
                Job::Generate(worker, cancel) => match joined(worker) {
                    Ok(id) => {
                        self.page = Page::Review;
                        self.notice = "Proposal batch saved".into();
                        self.refresh_reviews(Some(&id), cx)
                    }
                    Err(_) if cancel.cancelled() => {
                        self.notice = "Proposal generation cancelled".into();
                        Ok(())
                    }
                    Err(error) => Err(error),
                },
                Job::Apply { batch, worker } => {
                    let result = joined(worker);
                    self.page = Page::History;
                    let history = self.refresh_history(Some(&batch), cx);
                    self.keep_error(history);
                    result.map(|outcome| {
                        self.notice = format!("Apply finished · {}", batch_status(&outcome.status));
                        self.scan = self.app.refresh_after_apply(&outcome);
                    })
                }
                Job::Rollback(worker) => joined(worker).and_then(|batch| {
                    self.page = Page::History;
                    self.notice = format!("Rollback finished · {}", batch_status(&batch.status));
                    self.scan = Some(self.app.scan(batch.library_id, ScanMode::AfterApply));
                    self.refresh_history(Some(&batch.id), cx)
                }),
            };
            self.keep_error(result);
        }
    }

    fn keep_error(&mut self, result: Result<()>) {
        if let Err(error) = result {
            self.error = Some(format!("{error:#}"));
        }
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let status = if let Some(scan) = &self.scan {
            let progress = scan.progress();
            if scan.cancellation_requested() {
                "Stopping scan…".into()
            } else if let Some(path) = progress.reading {
                format!("Scanning {}", path.display())
            } else if let Some(count) = progress.discovered {
                format!("Scanning {count} files…")
            } else {
                "Checking library…".into()
            }
        } else if self.job.is_some() {
            self.progress.lock().unwrap().clone()
        } else {
            self.notice.clone()
        };

        column()
            .flex_shrink_0()
            .when_some(self.error.clone(), |element, error| {
                element.child(
                    row()
                        .p_2()
                        .gap_3()
                        .child(Alert::error("desktop-error", error).flex_1())
                        .child(
                            Button::new("dismiss-error")
                                .ghost()
                                .label("Dismiss")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.error = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child({
                let bar = StatusBar::new().left(div().truncate().child(if status.is_empty() {
                    "Ready".into()
                } else {
                    status
                }));
                if self
                    .scan
                    .as_ref()
                    .is_some_and(|scan| !scan.cancellation_requested())
                {
                    bar.right(
                        Button::new("cancel-scan")
                            .outline()
                            .label("Cancel scan")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(scan) = &this.scan {
                                    scan.cancel();
                                }
                                cx.notify();
                            })),
                    )
                } else if let Some(Job::Generate(_, cancel)) = &self.job
                    && !cancel.cancelled()
                {
                    let cancel = cancel.clone();
                    bar.right(
                        Button::new("cancel-run")
                            .outline()
                            .label("Cancel run")
                            .on_click(move |_, _, _| cancel.cancel()),
                    )
                } else {
                    bar
                }
            })
    }
}

impl Render for Desktop {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.page {
            Page::Library => self.library_page(cx).into_any_element(),
            Page::Producers => self.producers_page(cx).into_any_element(),
            Page::Review => self.review_page(cx).into_any_element(),
            Page::History => self.history_page(cx).into_any_element(),
            Page::Settings => self.settings_page(cx).into_any_element(),
        };
        let pages = [
            Page::Library,
            Page::Producers,
            Page::Review,
            Page::History,
            Page::Settings,
        ];
        let selected = pages
            .iter()
            .position(|page| *page == self.page)
            .unwrap_or(0);
        column()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_sm()
            .child(
                row()
                    .h(px(64.))
                    .flex_shrink_0()
                    .px_5()
                    .gap_4()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        row()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                row()
                                    .size(px(34.))
                                    .justify_center()
                                    .rounded(cx.theme().radius)
                                    .bg(cx.theme().primary)
                                    .text_color(cx.theme().primary_foreground)
                                    .child(Icon::new(IconName::AudioLines)),
                            )
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child("Tagwise"),
                            ),
                    )
                    .child(
                        row().flex_1().justify_center().child(
                            TabBar::new("workspaces")
                                .pill()
                                .children(pages.map(|page| {
                                    Tab::new().aria_label(page.title()).child(
                                        row()
                                            .gap_2()
                                            .child(Icon::new(page.icon()).size(px(15.)))
                                            .child(page.title()),
                                    )
                                }))
                                .selected_index(selected)
                                .on_click(cx.listener(move |this, index: &usize, _, cx| {
                                    this.navigate(pages[*index], cx);
                                })),
                        ),
                    )
                    .child(self.library_switcher(cx)),
            )
            .child(
                column()
                    .flex_1()
                    .when(self.page != Page::Settings, |view| {
                        view.bg(cx.theme().secondary.opacity(0.32)).px_5().py_4()
                    })
                    .child(content),
            )
            .child(self.footer(cx))
    }
}

pub fn batch_status(status: &tagwise_app::domain::BatchStatus) -> &'static str {
    use tagwise_app::domain::BatchStatus::*;
    match status {
        Prepared => "Prepared",
        Applying => "Applying",
        Applied => "Applied",
        PartiallyApplied => "Partially applied",
        Failed => "Failed",
        Reverted => "Reverted",
        PartiallyReverted => "Partially reverted",
    }
}
