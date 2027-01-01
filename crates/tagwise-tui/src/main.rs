use tagwise_app::{App, Scan, ScanMode};
mod apply;
mod assistant;
mod cli;
mod components;
mod history;
mod list;
mod logging;
mod metadata_editor;
mod notifications;
mod overview;
mod producer_config;
mod producers;
mod review;
mod scan;
mod settings;
mod shortcuts;
mod theme;
mod tree;
mod triage;
mod undo;
mod welcome;
mod workspace;

use std::{
    io,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::Result;
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        MouseEvent, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};

fn main() -> Result<()> {
    logging::init(std::env::args_os().len() <= 2);
    tracing::info!("TagWise started");
    if let Err(error) = run() {
        tracing::error!(%error, "application stopped with an error");
        return Err(error);
    }
    Ok(())
}

fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mut app = App::open()?;
    let folder = match args.as_slice() {
        [] => None,
        [folder] => Some(Path::new(folder)),
        [command, producer, library, batch] if command == "run-producer" => {
            return cli::prepare(&mut app, utf8(producer)?, utf8(library)?, utf8(batch)?);
        }
        [command, library, ids @ ..] if command == "preview-producers" && !ids.is_empty() => {
            let ids = ids
                .iter()
                .map(|id| utf8(id).map(str::to_owned))
                .collect::<Result<Vec<_>>>()?;
            return cli::preview(&mut app, utf8(library)?, &ids);
        }
        _ => anyhow::bail!(
            "usage: tagwise [FOLDER | run-producer PRODUCER_ID LIBRARY_ID BATCH_ID | preview-producers LIBRARY_ID PRODUCER_ID...]"
        ),
    };
    let mut welcome = welcome::Welcome::new(&mut app, folder)?;
    let mut preferences = match settings::Preferences::load(&app) {
        Ok(preferences) => preferences,
        Err(error) => {
            notifications::error(format!("Could not load preferences: {error}"));
            settings::Preferences::default()
        }
    };
    enable_raw_mode()?;
    let result = (|| -> Result<_> {
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
        let mut overview: Option<overview::Overview> = None;
        let mut scan = welcome
            .startup_library()
            .map(|id| app.scan(id, ScanMode::Scan));
        let mut index_load: Option<Scan> = None;
        let mut overview_requested = false;
        let mut triage_batch: Option<tagwise_app::TriageBatchWorker> = None;
        let mut queued_scan = None;
        let mut help: Option<workspace::Help> = None;
        let mut search: Option<components::Search> = None;
        let mut last_find = None;
        let mut last_scope = None;
        let mut shortcuts = shortcuts::Shortcuts::default();
        let mut producers: Option<producers::Producers> = None;
        let mut cached_producers: Option<producers::Producers> = None;
        let mut review: Option<review::Review> = None;
        let mut apply: Option<apply::Apply> = None;
        let mut history: Option<history::History> = None;
        let mut background_review: Option<review::Review> = None;
        let mut background_apply: Option<apply::Apply> = None;
        let mut background_history: Option<history::History> = None;
        let mut settings: Option<settings::Settings> = None;
        let mut workspace_chat = assistant::Panel::default();
        let folder_check_interval = Duration::from_secs(2);
        let mut next_folder_check = Instant::now() + folder_check_interval;
        let mut notifications = notifications::Notifications::default();
        loop {
            let libraries_changed = workspace_chat.poll()
                && match welcome.sync_libraries(&mut app) {
                    Ok(changed) => changed,
                    Err(error) => {
                        notifications::error(format!("Could not refresh libraries: {error}"));
                        false
                    }
                };
            if libraries_changed {
                workspace_chat.sync_workspace_library(
                    welcome.active_library().map(|library| library.id.clone()),
                );
                let reopen_overview = overview_requested || overview.is_some();
                overview = None;
                overview_requested = reopen_overview;
                index_load = welcome
                    .active_library()
                    .filter(|_| reopen_overview)
                    .map(|library| app.scan(library.id.clone(), ScanMode::Load));
                if let Some(screen) = review.take().filter(review::Review::running) {
                    background_review = Some(screen);
                }
                if let Some(screen) = history.take().filter(history::History::running) {
                    background_history = Some(screen);
                }
                last_find = None;
            }
            if triage_batch
                .as_ref()
                .is_some_and(std::thread::JoinHandle::is_finished)
                && let Some(worker) = triage_batch.take()
            {
                let result = worker
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Repair worker stopped unexpectedly")));
                match &result {
                    Ok(report) if report.failed_count() > 0 => notifications::error(format!(
                        "Batch repair failed for {} files. See Triage for details.",
                        report.failed_count()
                    )),
                    Err(error) => notifications::error(format!("Batch repair failed: {error:#}")),
                    _ => {}
                }
                if let Some(screen) = &mut overview
                    && screen.report_triage_batch(result)
                    && let Some(library) = welcome.active_library()
                {
                    overview_requested = true;
                    index_load = None;
                    scan = Some(app.scan(library.id.clone(), ScanMode::Refresh));
                }
            }
            if Instant::now() >= next_folder_check {
                welcome.refresh_folders();
                if let Some(review) = &mut review {
                    review.refresh_folders();
                }
                if triage_batch.is_none() && welcome.active_library().is_none() {
                    overview = None;
                }
                next_folder_check = Instant::now() + folder_check_interval;
            }
            for screen in history.iter_mut().chain(background_history.iter_mut()) {
                screen.update(&app);
            }
            let show_apply_refresh = apply.is_some() || overview.is_some();
            for screen in apply.iter_mut().chain(background_apply.iter_mut()) {
                if let Some(refresh) = screen.update(&app)
                    && show_apply_refresh
                    && !scan.as_ref().is_some_and(Scan::running)
                    && welcome
                        .active_library()
                        .is_some_and(|library| library.id == refresh.library)
                {
                    scan = Some(refresh);
                }
            }
            if apply.as_ref().is_some_and(apply::Apply::finished_tag_edit) {
                apply = None;
            }
            if let Some(review) = &mut review {
                review.update(&app);
            }
            if let Some(review) = &mut background_review
                && review.running()
            {
                review.update(&app);
            }
            if let Some(screen) = &mut settings {
                screen.update();
            }
            let active_library = welcome.active_library().map(|library| library.id.as_str());
            for screen in producers.iter_mut().chain(cached_producers.iter_mut()) {
                screen.update(&app, active_library);
            }
            if let Some(worker) = &mut index_load {
                worker.update();
                if let Some(error) = worker.error() {
                    notifications::error(format!("Could not load library index: {error}"));
                    index_load = None;
                } else if !worker.running() && worker.succeeded() {
                    overview = worker.take_index().map(overview::Overview::from_index);
                    index_load = None;
                }
            }
            if let Some(worker) = &mut scan {
                let was_running = worker.running();
                worker.update();
                let show_index = overview_requested
                    && welcome
                        .active_library()
                        .is_some_and(|lib| lib.id == worker.library);
                if let Some(preview) = worker.take_preview()
                    && show_index
                    && overview.is_none()
                {
                    overview = Some(overview::Overview::from_index(preview));
                }
                if let Some(error) = worker.error() {
                    notifications::error(format!("Scan failed: {error}"));
                    scan = None;
                } else if was_running && worker.succeeded() {
                    if let Some((_, _, _, failed)) = worker.progress().summary
                        && failed > 0
                    {
                        notifications::error(format!(
                            "Scan could not index {failed} files. See Triage for details."
                        ));
                    }
                    let index = worker.take_index();
                    if show_index {
                        if let Some(mut loaded) = index.map(overview::Overview::from_index) {
                            let refreshing = overview.is_some();
                            if let Some(previous) = &overview {
                                loaded.retain_selection(previous);
                            }
                            overview = Some(loaded);
                            index_load = None;
                            if worker.opening() && !refreshing && apply.is_none() {
                                scan = None;
                            }
                        } else if worker.opening() && overview.is_some() {
                            scan = None;
                        } else if worker.mode() == ScanMode::Scan {
                            index_load = Some(app.scan(worker.library.clone(), ScanMode::Load));
                        }
                    }
                }
            }
            if !scan.as_ref().is_some_and(Scan::running) {
                welcome.save_pending_selection(&mut app);
                if let Some((library, mode)) = queued_scan.take() {
                    scan = Some(app.scan(library, mode));
                }
            }
            let theme = theme::Theme::new(preferences.theme);
            let mut workspace = workspace::Workspace {
                theme: &theme,
                assistant: &workspace_chat,
                welcome: &welcome,
                overview: overview.as_ref(),
                scan: scan.as_ref().or(index_load.as_ref()),
                producers: producers.as_ref(),
                review: review.as_ref(),
                apply: apply.as_ref(),
                history: history.as_ref(),
                settings: settings.as_ref(),
                show_inspector: preferences.show_inspector,
                review_diff_layout: preferences.review_diff_layout,
                help: help.as_mut(),
                search: search.as_ref(),
                last_find: None,
                background_review: background_review.as_ref(),
                background_apply: background_apply.as_ref(),
                background_history: background_history.as_ref(),
                background_producers: cached_producers.as_ref(),
            };
            let scope = workspace.search_scope();
            if last_scope != Some(scope) {
                last_find = None;
                last_scope = Some(scope);
            }
            let searchable = workspace.searchable();
            workspace.last_find = last_find.as_ref().filter(|_| searchable);
            let mut navigation_height = 0;
            notifications.update(Instant::now());
            terminal.draw(|frame| {
                navigation_height = workspace::draw(frame, workspace);
                notifications.draw(frame, &theme);
            })?;
            let working = workspace_chat.running()
                || review
                    .as_ref()
                    .and_then(review::Review::assistant_panel)
                    .is_some_and(assistant::Panel::running)
                || history
                    .iter()
                    .chain(background_history.iter())
                    .any(history::History::running)
                || apply
                    .iter()
                    .chain(background_apply.iter())
                    .any(apply::Apply::running)
                || review
                    .iter()
                    .chain(background_review.iter())
                    .any(review::Review::running)
                || review.as_ref().is_some_and(review::Review::opening)
                || producers
                    .iter()
                    .chain(cached_producers.iter())
                    .any(producers::Producers::loading);
            let scan_running = scan.as_ref().is_some_and(Scan::running);
            let until_folder_check = next_folder_check.saturating_duration_since(Instant::now());
            let timeout = if working
                || triage_batch.is_some()
                || scan_running
                || index_load.as_ref().is_some_and(Scan::running)
            {
                until_folder_check.min(Duration::from_millis(25))
            } else {
                until_folder_check
            };
            if !event::poll(timeout)? {
                continue;
            }
            let key = match event::read()? {
                Event::Key(key) => key,
                // Without mouse capture, terminals can emit several arrow keys per wheel tick.
                Event::Mouse(
                    mouse @ MouseEvent {
                        kind: kind @ (MouseEventKind::ScrollUp | MouseEventKind::ScrollDown),
                        modifiers,
                        ..
                    },
                ) => {
                    if (workspace_chat.focused
                        || workspace_chat.question_open()
                        || (help.is_none() && search.is_none()))
                        && let Some(chat) = workspace_chat
                            .visible
                            .then_some(&workspace_chat)
                            .or_else(|| review.as_ref().and_then(review::Review::assistant_panel))
                        && chat.mouse_scroll(mouse)
                    {
                        continue;
                    }
                    let code = if kind == MouseEventKind::ScrollUp {
                        KeyCode::Up
                    } else {
                        KeyCode::Down
                    };
                    KeyEvent::new(code, modifiers)
                }
                _ => continue,
            };
            if key.kind == KeyEventKind::Press
                && key.code == KeyCode::F(12)
                && notifications.dismiss()
            {
                continue;
            }
            if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                continue;
            }
            if key.code == KeyCode::F(9)
                && key.kind == KeyEventKind::Press
                && (review
                    .as_ref()
                    .is_some_and(review::Review::finish_generation)
                    || background_review
                        .as_ref()
                        .is_some_and(review::Review::finish_generation))
            {
                continue;
            }
            if key.code == shortcuts::WORKSPACE_ASSISTANT {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                shortcuts.clear();
                if workspace_chat.focused || workspace_chat.question_open() {
                    workspace_chat.focused = false;
                    workspace_chat.visible = false;
                } else if workspace_chat.running() {
                    workspace_chat.visible = true;
                    workspace_chat.focused = true;
                } else {
                    workspace_chat.open_workspace(assistant_context(
                        &welcome,
                        overview.as_ref(),
                        producers.as_ref(),
                        review.as_ref(),
                        history.as_ref(),
                        settings.is_some(),
                        apply.is_some(),
                    ));
                }
                continue;
            }
            if workspace_chat.visible
                && (workspace_chat.focused || workspace_chat.question_open())
                && (key.code != KeyCode::F(7) || workspace_chat.question_open())
            {
                workspace_chat.workspace_key(key, &mut app);
                continue;
            }
            if triage_batch.is_some() {
                continue;
            }
            let half_page = shortcuts::half_page_direction(key);
            let half_page_rows = shortcuts::half_page_rows(navigation_height);
            if let Some(help_modal) = &mut help {
                if let Some(input) = &mut help_modal.search {
                    match key.code {
                        KeyCode::Esc if key.kind == KeyEventKind::Press => {
                            help_modal.search = None;
                            help_modal.scroll = 0;
                            continue;
                        }
                        KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {}
                        _ if half_page.is_some() => {}
                        _ => {
                            let previous = input.value().to_owned();
                            if let Some(code) = shortcuts.key(key, true, false, false, false) {
                                input.key(code);
                            }
                            if input.value() != previous {
                                help_modal.scroll = 0;
                            }
                            continue;
                        }
                    }
                } else if key.code == KeyCode::Char('/')
                    && key.modifiers.is_empty()
                    && key.kind == KeyEventKind::Press
                {
                    help_modal.search = Some(components::TextInput::new(
                        String::new(),
                        components::InputKind::Text,
                    ));
                    help_modal.scroll = 0;
                    continue;
                }
                let scroll = &mut help_modal.scroll;
                if let Some(down) = half_page {
                    *scroll = if down {
                        scroll.saturating_add(half_page_rows)
                    } else {
                        scroll.saturating_sub(half_page_rows)
                    };
                    continue;
                }
                match key.code {
                    KeyCode::Esc | KeyCode::Char('?') if key.kind == KeyEventKind::Press => {
                        help = None;
                    }
                    KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
                    KeyCode::PageUp => {
                        *scroll =
                            scroll.saturating_sub(terminal.size()?.height.saturating_sub(8).max(1))
                    }
                    KeyCode::PageDown => {
                        *scroll =
                            scroll.saturating_add(terminal.size()?.height.saturating_sub(8).max(1))
                    }
                    KeyCode::Home => *scroll = 0,
                    KeyCode::End => *scroll = u16::MAX,
                    _ => {}
                }
                continue;
            }
            if settings.is_none()
                && apply.is_none()
                && history.is_none()
                && let Some(screen) = &mut review
                && screen.question_panel().is_some()
            {
                screen.assistant_key(key, &mut app);
                continue;
            }
            if let Some(screen) = overview.as_mut().filter(|screen| screen.editing_tags()) {
                let typing = screen.tag_editor_typing();
                if !typing && key.code == KeyCode::Char('?') {
                    if key.kind == KeyEventKind::Press {
                        shortcuts.clear();
                        help = Some(workspace::Help::default());
                    }
                } else if let Some(code) = shortcuts.key(key, typing, !typing, false, false) {
                    apply = screen.edit_tags(code, &app);
                }
                continue;
            }
            let (typing, remove) = if let Some(screen) = &settings {
                (screen.typing(), false)
            } else if history.is_some() || apply.is_some() {
                (false, false)
            } else if let Some(screen) = &review {
                (screen.typing(), screen.can_remove_row())
            } else if let Some(screen) = &producers {
                (screen.typing() && !screen.loading(), screen.can_remove())
            } else if overview.is_some() {
                (false, false)
            } else {
                (welcome.typing(), !welcome.editing())
            };
            if key.code == KeyCode::Char('?') && !typing && search.is_none() {
                if key.kind == KeyEventKind::Press {
                    shortcuts.clear();
                    help = Some(workspace::Help::default());
                }
                continue;
            }
            if history.as_ref().is_some_and(history::History::confirming)
                || apply.as_ref().is_some_and(apply::Apply::confirming)
                || (settings.is_none()
                    && producers
                        .as_ref()
                        .is_some_and(producers::Producers::confirming))
                || overview
                    .as_ref()
                    .is_some_and(overview::Overview::triage_confirming)
                || welcome.confirming()
            {
                if key.kind != KeyEventKind::Press
                    || key.modifiers.intersects(
                        crossterm::event::KeyModifiers::CONTROL
                            | crossterm::event::KeyModifiers::ALT,
                    )
                {
                    continue;
                }
                let code = match key.code {
                    KeyCode::Char('y' | 'Y') | KeyCode::Enter => KeyCode::Enter,
                    KeyCode::Char('n' | 'N') | KeyCode::Esc => KeyCode::Esc,
                    _ => continue,
                };
                if let Some(screen) = history.as_mut().filter(|screen| screen.confirming()) {
                    screen.key(code, &app);
                } else if let Some(screen) = apply.as_mut().filter(|screen| screen.confirming()) {
                    match code {
                        KeyCode::Enter => {
                            background_apply = None;
                            screen.start(&app);
                        }
                        _ => apply = None,
                    }
                } else if let Some(screen) = overview
                    .as_mut()
                    .filter(|screen| screen.triage_confirming())
                {
                    if code == KeyCode::Esc || scan_running || welcome.active_library().is_none() {
                        screen.close_triage();
                    } else {
                        if let Some(library) = welcome.active_library() {
                            scan = None;
                            if let Some(batch) = screen.start_triage_batch(&app, library) {
                                match batch {
                                    Ok(worker) => triage_batch = Some(worker),
                                    Err(error) => {
                                        notifications::error(format!(
                                            "Could not start batch repair: {error}"
                                        ));
                                        screen.report_triage_batch(Err(error.into()));
                                    }
                                }
                                continue;
                            }
                            match screen.confirm_triage_repair(&app, library) {
                                Some(true) => {
                                    overview_requested = true;
                                    index_load = None;
                                    scan = Some(app.scan(library.id.clone(), ScanMode::Refresh));
                                }
                                Some(false) => {}
                                None => {}
                            }
                        }
                    }
                } else if let Some(screen) = producers.as_mut().filter(|screen| screen.confirming())
                {
                    if screen.has_run_preview() {
                        if let Some(run) = screen.resolve_run_preview(code == KeyCode::Enter) {
                            review = Some(review::Review::generate(
                                &app,
                                run.library,
                                run.catalog,
                                run.steps,
                                preferences.initial_review,
                            ));
                        }
                    } else {
                        screen.edit(code, &mut app);
                    }
                } else {
                    welcome.key(code, &mut app);
                }
                continue;
            }
            let mut find = |query: &components::SearchQuery| {
                if let Some(screen) = &mut settings {
                    screen.find(query)
                } else if let Some(screen) = &mut history {
                    screen.find(query)
                } else if let Some(screen) = &mut apply {
                    screen.find(query)
                } else if let Some(screen) = &mut review {
                    screen.find(query)
                } else if let Some(screen) = &mut producers {
                    screen.find(query)
                } else if let Some(screen) = &mut overview {
                    screen.find(query)
                } else {
                    welcome.find(query)
                }
            };
            if let Some(prompt) = &mut search {
                if let Some(code) = shortcuts.key(key, true, false, false, false)
                    && prompt.key(code, &mut find)
                {
                    if code == KeyCode::Enter {
                        last_find = prompt.query();
                    }
                    search = None;
                }
                continue;
            }
            if searchable && let Some(query) = &mut last_find {
                match key.code {
                    KeyCode::Char('n' | 'N')
                        if !key.modifiers.intersects(
                            crossterm::event::KeyModifiers::CONTROL
                                | crossterm::event::KeyModifiers::ALT,
                        ) =>
                    {
                        shortcuts.clear();
                        query.set_backward(key.code == KeyCode::Char('N'));
                        find(query);
                        continue;
                    }
                    KeyCode::Esc => {
                        last_find = None;
                        continue;
                    }
                    _ => {}
                }
            }
            if searchable
                && key.code == KeyCode::Char('/')
                && key.modifiers.is_empty()
                && key.kind == KeyEventKind::Press
            {
                shortcuts.clear();
                search = Some(components::Search::new());
                continue;
            }
            let replace_producer = settings.is_none()
                && history.is_none()
                && apply.is_none()
                && review.is_none()
                && producers
                    .as_ref()
                    .is_some_and(|screen| !screen.editing() && !screen.loading());
            let busy_screen = settings.is_none()
                && (history.as_ref().is_some_and(history::History::running)
                    || apply.as_ref().is_some_and(apply::Apply::running)
                    || review
                        .as_ref()
                        .is_some_and(|screen| screen.running() || screen.opening())
                    || producers
                        .as_ref()
                        .is_some_and(producers::Producers::loading));
            if let Some(down) = half_page {
                shortcuts.clear();
                if let Some(screen) = review.as_mut().filter(|_| {
                    settings.is_none() && history.is_none() && apply.is_none() && !busy_screen
                }) && screen.assistant_key(key, &mut app)
                {
                    continue;
                }
                if typing || busy_screen {
                    continue;
                }
                let code = if down { KeyCode::Down } else { KeyCode::Up };
                let movement = KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);
                for _ in 0..half_page_rows {
                    if let Some(screen) = &mut settings {
                        if !screen.ai_key(movement, &app) {
                            screen.key(code, &app, &mut preferences);
                        }
                    } else if let Some(screen) = &mut history {
                        screen.key(code, &app);
                    } else if let Some(screen) = &mut apply {
                        screen.scroll(down);
                    } else if let Some(screen) = &mut review {
                        screen.key(code, &mut app);
                    } else if let Some(screen) = &mut producers {
                        if screen.editing() {
                            screen.edit(code, &mut app);
                        } else {
                            screen.key(code);
                        }
                    } else if let Some(screen) = &mut overview {
                        if !scan_running {
                            scan = None;
                        }
                        screen.key(code);
                    } else {
                        welcome.key(code, &mut app);
                    }
                }
                continue;
            }
            if settings.is_none() && apply.is_none() && search.is_none() {
                if key.code == KeyCode::F(7)
                    && key.kind == KeyEventKind::Press
                    && !busy_screen
                    && !history.as_ref().is_some_and(history::History::running)
                    && !review
                        .as_ref()
                        .is_some_and(|screen| screen.blocks_navigation())
                    && let Some((library, batch)) = workspace_chat.workspace_batch.take()
                {
                    workspace_chat.focused = false;
                    workspace_chat.visible = false;
                    history = None;
                    cached_producers = producers.take().or(cached_producers);
                    review = Some(review::Review::start_opening_batch(
                        &app,
                        library,
                        batch,
                        preferences.initial_review,
                    ));
                    continue;
                }
                if !typing
                    && !busy_screen
                    && key.kind == KeyEventKind::Press
                    && key.code == KeyCode::F(3)
                    && review.as_ref().is_none_or(review::Review::in_tag_summary)
                {
                    if !workspace_chat.running() {
                        let mut context = assistant_context(
                            &welcome,
                            overview.as_ref(),
                            producers.as_ref(),
                            review.as_ref(),
                            history.as_ref(),
                            false,
                            false,
                        );
                        context.references = if let Some(screen) = &mut history {
                            screen.take_assistant_references()
                        } else if let Some(screen) = &mut review {
                            screen.take_assistant_references()
                        } else if producers.is_none()
                            && let Some(screen) = &mut overview
                        {
                            screen.take_assistant_references()
                        } else {
                            Vec::new()
                        };
                        workspace_chat.open_workspace(context);
                    } else {
                        workspace_chat.visible = true;
                        workspace_chat.focused = true;
                    }
                    continue;
                }
            }
            let Some(code) = shortcuts.key(key, typing, remove, busy_screen, replace_producer)
            else {
                continue;
            };
            let key = crossterm::event::KeyEvent { code, ..key };
            let can_navigate = !typing
                && !welcome.editing()
                && !review.as_ref().is_some_and(|s| s.blocks_navigation())
                && !producers
                    .as_ref()
                    .is_some_and(|s| !s.loading() && s.editing());
            let writing_files = apply
                .iter()
                .chain(background_apply.iter())
                .any(apply::Apply::running)
                || history
                    .iter()
                    .chain(background_history.iter())
                    .any(history::History::running);
            if !typing && key.code == KeyCode::F(6) && scan_running {
                if let Some(worker) = &scan {
                    worker.cancel();
                }
                continue;
            }
            if writing_files && !typing && key.code == KeyCode::Char('q') {
                continue;
            }
            if can_navigate
                && key.code == KeyCode::F(5)
                && apply.is_none()
                && background_apply.is_some()
            {
                apply = background_apply.take();
                settings = None;
                if let Some(screen) = history.take().filter(history::History::running) {
                    background_history = Some(screen);
                }
                if let Some(screen) = review.take().filter(review::Review::running) {
                    background_review = Some(screen);
                }
                cached_producers = producers.take().or(cached_producers);
                continue;
            }
            if can_navigate && matches!(key.code, KeyCode::Char('1'..='6')) {
                let target = key.code;
                if matches!(target, KeyCode::Char('2' | '3' | '5' | '6'))
                    && welcome.active_library().is_none()
                {
                    continue;
                }
                settings = None;
                scan.take_if(|worker| !worker.running());
                if let Some(screen) = history.take().filter(history::History::running) {
                    background_history = Some(screen);
                }
                if let Some(screen) = review.take().filter(review::Review::running) {
                    background_review = Some(screen);
                }
                background_apply = apply.take().or(background_apply);
                cached_producers = producers.take().or(cached_producers);
                match target {
                    KeyCode::Char('1') => {
                        overview_requested = false;
                        overview = None;
                        index_load = None;
                    }
                    KeyCode::Char('2') => {
                        if let Some(library) = welcome.active_library() {
                            overview_requested = true;
                            index_load = Some(app.scan(library.id.clone(), ScanMode::Load));
                        }
                    }
                    KeyCode::Char('3') => {
                        review = welcome.active_library().map(|library| {
                            review::Review::start_opening(
                                &app,
                                library.id.clone(),
                                preferences.initial_review,
                                true,
                            )
                        });
                    }
                    KeyCode::Char('4') => {
                        producers = Some(
                            cached_producers
                                .take()
                                .unwrap_or_else(|| producers::Producers::start(&app)),
                        );
                    }
                    KeyCode::Char('5') => {
                        review = welcome.active_library().map(|library| {
                            open_review(
                                &app,
                                &library.id,
                                preferences.initial_review,
                                &mut background_review,
                            )
                        });
                    }
                    KeyCode::Char('6') => {
                        history = welcome.active_library().map(|library| {
                            open_history(
                                &app,
                                &library.id,
                                preferences.history_layout,
                                &mut background_history,
                            )
                        });
                    }
                    _ => unreachable!(),
                }
                continue;
            }
            if let Some(screen) = &mut settings {
                if screen.ai_key(key, &app) {
                    if screen.take_ai_changed() {
                        if let Some(producers) = &mut cached_producers {
                            producers.invalidate_catalog();
                        }
                        if let Some(producers) = &mut producers {
                            producers.invalidate_catalog();
                        }
                    }
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Esc => settings = None,
                    _ => {
                        screen.key(key.code, &app, &mut preferences);
                        if let Some(review) = &mut review {
                            review.set_initial_review(preferences.initial_review);
                        }
                        if let Some(history) = &mut history {
                            history.set_layout(preferences.history_layout);
                        }
                    }
                }
            } else if key.code == KeyCode::Char(',') && can_navigate {
                settings = Some(settings::Settings::new(preferences));
            } else if let Some(screen) = &mut history {
                if key.code == KeyCode::Char(' ') && key.kind != KeyEventKind::Press {
                    continue;
                }
                if screen.running() && matches!(key.code, KeyCode::Esc | KeyCode::Char('b')) {
                    background_history = history.take();
                    continue;
                }
                if writing_files && matches!(key.code, KeyCode::Char('u' | 'U')) {
                    continue;
                }
                if key.code == KeyCode::Char('q') && !screen.running() {
                    break;
                }
                if key.code == KeyCode::F(2) && !screen.running() {
                    if let Some(archived) = screen.archived_review(&app) {
                        review = Some(archived);
                        history = None;
                    }
                    continue;
                }
                if screen.key(key.code, &app) {
                    history = None;
                    if let Some(library) = welcome.active_library() {
                        overview_requested = true;
                        index_load = Some(app.scan(library.id.clone(), ScanMode::Load));
                    }
                }
            } else if let Some(screen) = &mut apply {
                if screen.running() && matches!(key.code, KeyCode::Esc | KeyCode::Char('b')) {
                    background_apply = apply.take();
                    review = None;
                    cached_producers = producers.take().or(cached_producers);
                    continue;
                }
                if !screen.running() {
                    match key.code {
                        KeyCode::Char('q') => break,
                        KeyCode::Char('G') | KeyCode::Home | KeyCode::End => screen.jump(key.code),
                        KeyCode::Up | KeyCode::Char('k') => screen.scroll(false),
                        KeyCode::Down | KeyCode::Char('j') => screen.scroll(true),
                        KeyCode::Enter | KeyCode::Esc => {
                            apply = None;
                            review = None;
                            cached_producers = producers.take().or(cached_producers);
                            if overview.is_none()
                                && let Some(library) = welcome.active_library()
                            {
                                overview_requested = true;
                                index_load = Some(app.scan(library.id.clone(), ScanMode::Load));
                            }
                        }
                        _ => {}
                    }
                }
            } else if let Some(screen) = &mut review {
                if screen.opening() {
                    match key.code {
                        KeyCode::Char('q') => break,
                        KeyCode::Esc | KeyCode::Char('b') => review = None,
                        _ => {}
                    }
                    continue;
                }
                if screen.running() {
                    match key.code {
                        KeyCode::F(4) => screen.cancel_generation(),
                        KeyCode::Esc | KeyCode::Char('b') => background_review = review.take(),
                        _ => {}
                    }
                    continue;
                }
                if screen.assistant_key(key, &mut app) {
                    if key.code == KeyCode::F(3) {
                        workspace_chat.visible = false;
                    }
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') if !screen.typing() => break,
                    KeyCode::Enter
                        if screen.in_tag_summary() && key.kind != KeyEventKind::Press => {}
                    KeyCode::Char(' ')
                        if screen.in_tag_summary()
                            && !screen.typing()
                            && key.kind != KeyEventKind::Press => {}
                    _ if screen.editing() => screen.key(
                        components::Autocomplete::navigation_key(key, screen.typing()),
                        &mut app,
                    ),
                    KeyCode::Esc | KeyCode::Char('b') => {
                        if screen.archived() {
                            history = welcome.active_library().map(|library| {
                                history::History::open(
                                    &app,
                                    library.id.clone(),
                                    preferences.history_layout,
                                )
                            });
                        }
                        review = None;
                    }
                    KeyCode::Enter if key.kind == KeyEventKind::Press => {
                        if writing_files {
                            continue;
                        }
                        apply = screen.batch_to_apply().map(|batch| {
                            apply::Apply::new(batch, screen.apply_summary(), screen.version())
                        });
                    }
                    _ => screen.key(key.code, &mut app),
                }
            } else if let Some(screen) = &mut producers {
                if screen.loading() && matches!(key.code, KeyCode::Esc | KeyCode::Char('b')) {
                    cached_producers = producers.take();
                    continue;
                }
                if !screen.loading() {
                    match key.code {
                        KeyCode::Char('q') if !screen.typing() => break,
                        key if screen.editing() => screen.edit(key, &mut app),
                        KeyCode::Esc | KeyCode::Char('b') => cached_producers = producers.take(),
                        KeyCode::Char('n') => screen.begin_create(),
                        KeyCode::Delete => screen.remove_step(),
                        KeyCode::Char('x' | 'X') => {
                            if background_review
                                .as_ref()
                                .is_some_and(review::Review::running)
                            {
                                screen.show_message("A batch is already generating. Open Review to see its progress.");
                                continue;
                            }
                            if let Some(library) = welcome.active_library() {
                                let source = screen
                                    .proposal_source(key.code == KeyCode::Char('X'))
                                    .and_then(|proposal| match proposal {
                                        Some((catalog, steps)) => {
                                            screen.preview_run(&app, &library.id, catalog, steps)
                                        }
                                        None => Ok(None),
                                    });
                                match source {
                                    Ok(Some(run)) => {
                                        review = Some(review::Review::generate(
                                            &app,
                                            run.library,
                                            run.catalog,
                                            run.steps,
                                            preferences.initial_review,
                                        ));
                                    }
                                    Ok(None) => {}
                                    Err(error) => notifications::error(error),
                                }
                            } else {
                                notifications::error("Open a library before generating proposals");
                            }
                        }
                        KeyCode::Char('a') => screen.begin_picker(false),
                        shortcuts::REPLACE_PRODUCER => screen.begin_picker(true),
                        KeyCode::Char('t') => screen.begin_templates(&app),
                        KeyCode::Char('s') => screen.begin_save_template(),
                        KeyCode::Enter => screen.begin_arguments(),
                        KeyCode::Char('r') => screen.refresh(&app),
                        _ => screen.key(key.code),
                    }
                }
            } else if let Some(screen) = &mut overview {
                if key.code == KeyCode::Char(' ')
                    && key.kind != KeyEventKind::Press
                    && !screen.triage_open()
                {
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Esc if scan_running => {
                        if let Some(progress) = &scan {
                            progress.cancel();
                        }
                    }
                    KeyCode::Char('e')
                        if !scan_running
                            && !writing_files
                            && !index_load.as_ref().is_some_and(Scan::running)
                            && key.kind == KeyEventKind::Press =>
                    {
                        screen.open_tag_editor();
                    }
                    KeyCode::Char('t') if !scan_running && screen.open_triage() => scan = None,
                    KeyCode::Esc | KeyCode::Char('b') if screen.close_triage() => {}
                    KeyCode::Esc if scan.is_some() => scan = None,
                    KeyCode::Enter
                        if screen.triage_open()
                            && !scan_running
                            && !writing_files
                            && key.kind == KeyEventKind::Press =>
                    {
                        screen.key(KeyCode::Enter);
                    }
                    KeyCode::Char('s') if !scan_running => {
                        if let Some(library) = welcome.active_library() {
                            scan = Some(app.scan(library.id.clone(), ScanMode::Refresh));
                        }
                    }
                    key if screen.triage_open() => screen.key(key),
                    KeyCode::Esc | KeyCode::Char('b') => {
                        scan.take_if(|worker| !worker.running());
                        overview_requested = false;
                        index_load = None;
                        overview = None;
                    }
                    _ => {
                        let movement = crate::shortcuts::horizontal_key(key.code);
                        if !scan_running
                            && (matches!(
                                movement,
                                KeyCode::Left | KeyCode::Right | KeyCode::Char('-' | '+')
                            ) || list::navigate(0, movement, 0).is_some())
                        {
                            scan = None;
                        }
                        screen.key(key.code);
                    }
                }
            } else {
                if let Some(progress) = &scan {
                    match key.code {
                        KeyCode::Esc if !welcome.editing() => {
                            if scan_running {
                                progress.cancel();
                            } else {
                                scan = None;
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
                if !welcome.editing()
                    && matches!(key.code, KeyCode::Enter | KeyCode::Char(' '))
                    && key.kind == KeyEventKind::Repeat
                {
                    continue;
                }
                let action = if scan_running
                    && !welcome.editing()
                    && matches!(key.code, KeyCode::Enter | KeyCode::Char(' '))
                {
                    welcome.select_highlighted(&mut app, key.code, true)
                } else {
                    welcome.key(
                        components::Autocomplete::navigation_key(key, welcome.typing()),
                        &mut app,
                    )
                };
                match action {
                    welcome::Action::Quit if writing_files => {}
                    welcome::Action::Quit => break,
                    welcome::Action::History(id) => {
                        scan.take_if(|worker| !worker.running());
                        history = Some(open_history(
                            &app,
                            &id,
                            preferences.history_layout,
                            &mut background_history,
                        ));
                    }
                    welcome::Action::Scan(mode) => {
                        if let Some(library) = welcome.active_library() {
                            overview_requested = mode == ScanMode::Open;
                            index_load = None;
                            if scan_running {
                                if overview_requested {
                                    index_load = Some(app.scan(library.id.clone(), ScanMode::Load));
                                }
                                queued_scan = scan
                                    .as_ref()
                                    .filter(|worker| worker.library != library.id)
                                    .map(|_| (library.id.clone(), mode));
                            } else {
                                scan = Some(app.scan(library.id.clone(), mode));
                            }
                        }
                    }
                    welcome::Action::Stay => {}
                }
            }
        }
        Ok((scan, welcome))
    })();
    let raw = disable_raw_mode();
    let screen = execute!(
        io::stdout(),
        DisableMouseCapture,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
    let (scan, mut welcome) = result?;
    raw?;
    screen?;
    if welcome.selection_pending() {
        if let Some(scan) = scan {
            scan.cancel_and_wait();
        }
        welcome.save_pending_selection(&mut app);
    }
    Ok(())
}

fn assistant_context(
    welcome: &welcome::Welcome,
    overview: Option<&overview::Overview>,
    producers: Option<&producers::Producers>,
    review: Option<&review::Review>,
    history: Option<&history::History>,
    settings: bool,
    apply: bool,
) -> tagwise_app::AssistantContext {
    let library = welcome.active_library().map(|library| library.id.clone());
    let (view, library) = if settings {
        ("Settings", library)
    } else if apply {
        ("Apply", library)
    } else if let Some(screen) = history {
        ("History", Some(screen.library().to_owned()))
    } else if let Some(screen) = review {
        (
            if screen.in_tag_summary() {
                "Tag Summary"
            } else {
                "Review"
            },
            Some(screen.library().to_owned()),
        )
    } else if producers.is_some() {
        ("Producers", library)
    } else if overview.is_some() {
        ("Library Overview", library)
    } else {
        ("Libraries", library)
    };
    tagwise_app::AssistantContext {
        view,
        library,
        references: Vec::new(),
    }
}

fn open_review(
    app: &App,
    library: &str,
    initial_review: settings::InitialReview,
    background: &mut Option<review::Review>,
) -> review::Review {
    if background
        .as_ref()
        .is_some_and(|screen| screen.library() == library)
    {
        let mut screen = background.take().unwrap();
        screen.set_initial_review(initial_review);
        return screen;
    }
    review::Review::start_opening(app, library.into(), initial_review, false)
}

fn open_history(
    app: &App,
    library: &str,
    layout: settings::HistoryLayout,
    background: &mut Option<history::History>,
) -> history::History {
    if background
        .as_ref()
        .is_some_and(|screen| screen.library() == library)
    {
        let mut screen = background.take().unwrap();
        screen.set_layout(layout);
        return screen;
    }
    history::History::open(app, library.into(), layout)
}

fn utf8(arg: &std::ffi::OsStr) -> Result<&str> {
    arg.to_str()
        .ok_or_else(|| anyhow::anyhow!("producer command arguments must be UTF-8"))
}

#[cfg(test)]
fn test_app(conn: rusqlite::Connection) -> App {
    App::with_connection(conn, Path::new("."), Path::new("."))
}
