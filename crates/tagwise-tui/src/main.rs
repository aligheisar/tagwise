mod apply;
mod assistant;
mod components;
mod history;
mod list;
mod logging;
mod metadata_editor;
mod overview;
mod plugins;
mod producer_config;
mod producer_templates;
mod producers;
mod review;
mod scan;
mod settings;
mod shortcuts;
mod theme;
mod tree;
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
    let mut plugins = plugins::Plugins::open()?;
    let folder = match args.as_slice() {
        [] => None,
        [folder] => Some(Path::new(folder)),
        [command, producer, library, batch] if command == "run-producer" => {
            return plugins.prepare(utf8(producer)?, utf8(library)?, utf8(batch)?);
        }
        [command, library, ids @ ..] if command == "preview-producers" && !ids.is_empty() => {
            let ids = ids
                .iter()
                .map(|id| utf8(id).map(str::to_owned))
                .collect::<Result<Vec<_>>>()?;
            return plugins.preview(utf8(library)?, &ids);
        }
        _ => anyhow::bail!(
            "usage: tagwise [FOLDER | run-producer PRODUCER_ID LIBRARY_ID BATCH_ID | preview-producers LIBRARY_ID PRODUCER_ID...]"
        ),
    };
    let mut welcome = welcome::Welcome::new(&mut plugins.conn, folder)?;
    let (mut preferences, mut settings_warning) = match settings::Preferences::load(&plugins.conn) {
        Ok(preferences) => (preferences, None),
        Err(error) => (
            settings::Preferences::default(),
            Some(format!("Could not load preferences: {error}")),
        ),
    };
    enable_raw_mode()?;
    let result = (|| -> Result<()> {
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
        let mut overview = None;
        let mut scan = welcome
            .startup_library()
            .map(|id| scan::Scan::start(plugins.database.clone(), id, scan::Mode::Scan));
        let mut scanned_library = None;
        let mut help: Option<u16> = None;
        let mut search: Option<components::Search> = None;
        let mut last_find = None;
        let mut last_scope = None;
        let mut shortcuts = shortcuts::Shortcuts::default();
        let mut producers: Option<producers::Producers> = None;
        let mut cached_producers = None;
        let mut review: Option<review::Review> = None;
        let mut apply: Option<apply::Apply> = None;
        let mut history: Option<history::History> = None;
        let mut settings: Option<settings::Settings> = None;
        let folder_check_interval = Duration::from_secs(2);
        let mut next_folder_check = Instant::now() + folder_check_interval;
        loop {
            if Instant::now() >= next_folder_check {
                welcome.refresh_folders();
                if welcome.active_library().is_none() {
                    overview = None;
                }
                next_folder_check = Instant::now() + folder_check_interval;
            }
            if let Some(history) = &mut history {
                history.update(&plugins.conn);
            }
            if let Some(library) = apply.as_mut().and_then(apply::Apply::update) {
                scan = Some(scan::Scan::start(
                    plugins.database.clone(),
                    library.to_owned(),
                    scan::Mode::AfterApply,
                ));
            }
            if let Some(review) = &mut review {
                review.update(&plugins.conn);
            }
            if let Some(screen) = &mut settings {
                screen.update();
            }
            if let Some(producers) = &mut producers {
                producers.update(&plugins);
            }
            if let Some(worker) = &mut scan {
                let was_running = worker.running();
                worker.update();
                if welcome
                    .active_library()
                    .is_some_and(|lib| lib.id == worker.library)
                {
                    if let Some(preview) = worker.take_preview() {
                        overview = Some(preview);
                    }
                    if was_running && worker.succeeded() {
                        if let Some(mut loaded) = worker.take_overview() {
                            let refreshing = overview.is_some();
                            if worker.opening()
                                && let Some(previous) = &overview
                            {
                                loaded.retain_selection(previous);
                            }
                            overview = Some(loaded);
                            if !refreshing && apply.is_none() {
                                scan = None;
                            }
                        } else if overview.is_none() {
                            scanned_library = Some(worker.library.clone());
                        } else if worker.opening() {
                            scan = None;
                        }
                    }
                }
            }
            let theme = theme::Theme::new(preferences.theme);
            let mut workspace = workspace::Workspace {
                theme: &theme,
                welcome: &welcome,
                overview: overview.as_ref(),
                scan: scan.as_ref(),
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
            };
            let scope = workspace.search_scope();
            if last_scope != Some(scope) {
                last_find = None;
                last_scope = Some(scope);
            }
            let searchable = workspace.searchable();
            workspace.last_find = last_find.as_ref().filter(|_| searchable);
            terminal.draw(|frame| workspace::draw(frame, workspace))?;
            let working = history.as_ref().is_some_and(history::History::running)
                || apply.as_ref().is_some_and(apply::Apply::running)
                || review.as_ref().is_some_and(review::Review::running)
                || producers
                    .as_ref()
                    .is_some_and(producers::Producers::loading);
            if working {
                shortcuts.clear();
            }
            let scan_running = scan.as_ref().is_some_and(scan::Scan::running);
            let until_folder_check = next_folder_check.saturating_duration_since(Instant::now());
            let timeout = if working || scan_running {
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
                    if help.is_none()
                        && search.is_none()
                        && let Some(chat) =
                            review.as_ref().and_then(review::Review::assistant_panel)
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
            if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                continue;
            }
            if let Some(scroll) = &mut help {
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
                screen.assistant_key(key, &mut plugins.conn, &plugins.database);
                continue;
            }
            let (typing, remove) = if let Some(screen) = &settings {
                (screen.typing(), false)
            } else if history.is_some() || apply.is_some() {
                (false, false)
            } else if let Some(screen) = &review {
                (screen.typing(), screen.can_remove_row())
            } else if let Some(screen) = &producers {
                (screen.typing(), screen.can_remove())
            } else if overview.is_some() {
                (false, false)
            } else {
                (welcome.typing(), !welcome.editing())
            };
            if key.code == KeyCode::Char('?') && !typing && search.is_none() {
                if key.kind == KeyEventKind::Press {
                    shortcuts.clear();
                    help = Some(0);
                }
                continue;
            }
            if history.as_ref().is_some_and(history::History::confirming)
                || apply.as_ref().is_some_and(apply::Apply::confirming)
                || producers
                    .as_ref()
                    .is_some_and(producers::Producers::confirming)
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
                    screen.key(code, &plugins.conn, &plugins.database);
                } else if let Some(screen) = apply.as_mut().filter(|screen| screen.confirming()) {
                    match code {
                        KeyCode::Enter => screen.start(plugins.database.clone()),
                        _ => apply = None,
                    }
                } else if let Some(screen) = producers.as_mut().filter(|screen| screen.confirming())
                {
                    if screen.has_run_preview() {
                        if let Some(run) = screen.resolve_run_preview(code == KeyCode::Enter) {
                            review = Some(review::Review::generate(
                                plugins.database.clone(),
                                run.library,
                                run.registry,
                                run.steps,
                                preferences.initial_review,
                            ));
                        }
                    } else {
                        screen.edit(code, &mut plugins);
                    }
                } else {
                    welcome.key(code, &mut plugins.conn);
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
                if let Some(code) = shortcuts.key(key, true, false, false)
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
            let Some(code) = shortcuts.key(key, typing, remove, working) else {
                continue;
            };
            let key = crossterm::event::KeyEvent { code, ..key };
            // Global navigation is available while browsing.
            let can_navigate = !typing
                && !welcome.editing()
                && !review.as_ref().is_some_and(|s| s.editing() || s.running())
                && !producers
                    .as_ref()
                    .is_some_and(|s| s.editing() || s.loading())
                && !history.as_ref().is_some_and(history::History::running)
                && apply.is_none()
                && !scan_running;
            if can_navigate && matches!(key.code, KeyCode::Char('1'..='6')) {
                let target = key.code;
                if matches!(target, KeyCode::Char('2'..='4' | '6'))
                    && welcome.active_library().is_none()
                {
                    continue;
                }
                settings = None;
                scan = None;
                history = None;
                review = None;
                cached_producers = producers.take().or(cached_producers);
                match target {
                    KeyCode::Char('1') => overview = None,
                    KeyCode::Char('2') => {
                        if let Some(library) = welcome.active_library() {
                            overview = None;
                            scan = Some(scan::Scan::start(
                                plugins.database.clone(),
                                library.id.clone(),
                                scan::Mode::Load,
                            ));
                        }
                    }
                    KeyCode::Char('3') => {
                        review = welcome.active_library().map(|library| {
                            review::Review::open(
                                &plugins.conn,
                                library.id.clone(),
                                preferences.initial_review,
                            )
                        });
                    }
                    KeyCode::Char('4') => {
                        history = welcome.active_library().map(|library| {
                            history::History::open(
                                &plugins.conn,
                                library.id.clone(),
                                preferences.history_layout,
                            )
                        });
                    }
                    KeyCode::Char('6') => {
                        review = welcome.active_library().map(|library| {
                            review::Review::open_tag_summary(
                                &plugins.conn,
                                library.id.clone(),
                                preferences.initial_review,
                            )
                        });
                    }
                    KeyCode::Char('5') => {
                        producers = Some(cached_producers.take().unwrap_or_else(|| {
                            producers::Producers::start(
                                plugins.manager.clone(),
                                plugins.database.clone(),
                            )
                        }));
                    }
                    _ => unreachable!(),
                }
                continue;
            }
            if let Some(screen) = &mut settings {
                if screen.ai_key(key, &plugins.conn) {
                    if screen.take_ai_changed() {
                        cached_producers = None;
                        if let Some(producers) = &mut producers {
                            producers.refresh(&plugins);
                        }
                    }
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Esc => settings = None,
                    _ => {
                        screen.key(key.code, &plugins.conn, &mut preferences);
                        if let Some(review) = &mut review {
                            review.set_initial_review(preferences.initial_review);
                        }
                        if let Some(history) = &mut history {
                            history.set_layout(preferences.history_layout);
                        }
                    }
                }
            } else if key.code == KeyCode::Char(',') && can_navigate {
                scan = None;
                settings = Some(settings::Settings::new(
                    preferences,
                    settings_warning.take(),
                ));
            } else if let Some(screen) = &mut history {
                if key.code == KeyCode::Char('q') && !screen.running() {
                    break;
                }
                if key.code == KeyCode::F(2) && !screen.running() {
                    if let Some(archived) = screen.archived_review(&plugins.conn) {
                        review = Some(archived);
                        history = None;
                    }
                    continue;
                }
                if screen.key(key.code, &plugins.conn, &plugins.database) {
                    history = None;
                    if let Some(library) = welcome.active_library() {
                        overview = None;
                        scan = Some(scan::Scan::start(
                            plugins.database.clone(),
                            library.id.clone(),
                            scan::Mode::Load,
                        ));
                    }
                }
            } else if let Some(screen) = &mut apply {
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
                            if scan.is_none()
                                && let Some(library) = welcome.active_library()
                            {
                                overview = None;
                                scan = Some(scan::Scan::start(
                                    plugins.database.clone(),
                                    library.id.clone(),
                                    scan::Mode::Load,
                                ));
                            }
                        }
                        _ => {}
                    }
                }
            } else if let Some(screen) = &mut review {
                if screen.running() && key.code == KeyCode::F(4) {
                    screen.cancel_generation();
                }
                if !screen.running() {
                    if screen.assistant_key(key, &mut plugins.conn, &plugins.database) {
                        continue;
                    }
                    match key.code {
                        KeyCode::Char('q') if !screen.typing() => break,
                        KeyCode::Enter
                            if screen.in_tag_summary() && key.kind != KeyEventKind::Press => {}
                        _ if screen.editing() => screen.key(
                            components::Autocomplete::navigation_key(key, screen.typing()),
                            &mut plugins.conn,
                        ),
                        KeyCode::Esc | KeyCode::Char('b') => {
                            if screen.archived() {
                                history = welcome.active_library().map(|library| {
                                    history::History::open(
                                        &plugins.conn,
                                        library.id.clone(),
                                        preferences.history_layout,
                                    )
                                });
                            }
                            review = None;
                        }
                        KeyCode::Enter if key.kind == KeyEventKind::Press => {
                            apply = screen.batch_to_apply().map(|batch| {
                                apply::Apply::new(batch, screen.apply_summary(), screen.version())
                            });
                        }
                        _ => screen.key(key.code, &mut plugins.conn),
                    }
                }
            } else if let Some(screen) = &mut producers {
                if !screen.loading() {
                    match key.code {
                        KeyCode::Char('q') if !screen.typing() => break,
                        key if screen.editing() => screen.edit(key, &mut plugins),
                        KeyCode::Esc | KeyCode::Char('b') => cached_producers = producers.take(),
                        KeyCode::Char('n') => screen.begin_create(),
                        KeyCode::Delete => screen.remove_step(),
                        KeyCode::Char('x' | 'X') => {
                            if let Some(library) = welcome.active_library() {
                                let source = screen
                                    .proposal_source(key.code == KeyCode::Char('X'))
                                    .and_then(|proposal| match proposal {
                                        Some((registry, steps)) => screen.preview_run(
                                            &plugins.conn,
                                            &library.id,
                                            registry,
                                            steps,
                                        ),
                                        None => Ok(None),
                                    });
                                match source {
                                    Ok(Some(run)) => {
                                        review = Some(review::Review::generate(
                                            plugins.database.clone(),
                                            run.library,
                                            run.registry,
                                            run.steps,
                                            preferences.initial_review,
                                        ));
                                    }
                                    Ok(None) => {}
                                    Err(error) => screen.show_message(&error.to_string()),
                                }
                            } else {
                                screen.show_message("Open a library before generating proposals");
                            }
                        }
                        KeyCode::Char('a') => screen.begin_picker(),
                        KeyCode::Char('t') => screen.begin_templates(&plugins.conn),
                        KeyCode::Char('s') => screen.begin_save_template(),
                        KeyCode::Enter => screen.begin_arguments(),
                        KeyCode::Char('r') => screen.refresh(&plugins),
                        _ => screen.key(key.code),
                    }
                }
            } else if let Some(screen) = &mut overview {
                match key.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Esc if scan_running => {
                        if let Some(progress) = &scan {
                            progress.cancel();
                        }
                    }
                    KeyCode::Char('b' | 'p' | 'H' | 'v' | 's') if scan_running => {}
                    KeyCode::Esc if scan.is_some() => scan = None,
                    KeyCode::Esc | KeyCode::Char('b') => {
                        scan = None;
                        overview = None;
                    }
                    KeyCode::Char('p') => {
                        scan = None;
                        producers = Some(cached_producers.take().unwrap_or_else(|| {
                            producers::Producers::start(
                                plugins.manager.clone(),
                                plugins.database.clone(),
                            )
                        }));
                    }
                    KeyCode::Char('H') => {
                        scan = None;
                        if let Some(library) = welcome.active_library() {
                            history = Some(history::History::open(
                                &plugins.conn,
                                library.id.clone(),
                                preferences.history_layout,
                            ));
                        }
                    }
                    KeyCode::Char('v') => {
                        scan = None;
                        if let Some(library) = welcome.active_library() {
                            review = Some(review::Review::open(
                                &plugins.conn,
                                library.id.clone(),
                                preferences.initial_review,
                            ));
                        }
                    }
                    KeyCode::Char('s') => {
                        if let Some(library) = welcome.active_library() {
                            scan = Some(scan::Scan::start(
                                plugins.database.clone(),
                                library.id.clone(),
                                scan::Mode::Refresh,
                            ));
                        }
                    }
                    _ => {
                        let movement = tree::navigation_key(key.code);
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
                        KeyCode::Enter if scan_running => continue,
                        KeyCode::Char('p' | 'H') if scan_running && !welcome.editing() => continue,
                        _ => {}
                    }
                }
                let opening_row = !welcome.editing() && key.code == KeyCode::Enter;
                if opening_row && key.kind == KeyEventKind::Repeat {
                    continue;
                }
                match welcome.key(
                    components::Autocomplete::navigation_key(key, welcome.typing()),
                    &mut plugins.conn,
                ) {
                    welcome::Action::Quit => break,
                    welcome::Action::Producers => {
                        scan = None;
                        producers = Some(cached_producers.take().unwrap_or_else(|| {
                            producers::Producers::start(
                                plugins.manager.clone(),
                                plugins.database.clone(),
                            )
                        }));
                    }
                    welcome::Action::History(id) => {
                        scan = None;
                        history = Some(history::History::open(
                            &plugins.conn,
                            id,
                            preferences.history_layout,
                        ));
                    }
                    welcome::Action::Scan => {
                        if let Some(library) = welcome.active_library() {
                            let mode = if !opening_row {
                                scan::Mode::Scan
                            } else if scanned_library.as_ref() == Some(&library.id) {
                                scan::Mode::Load
                            } else {
                                scan::Mode::Open
                            };
                            scanned_library = None;
                            scan = Some(scan::Scan::start(
                                plugins.database.clone(),
                                library.id.clone(),
                                mode,
                            ));
                        }
                    }
                    welcome::Action::Stay => {}
                }
            }
        }
        Ok(())
    })();
    let raw = disable_raw_mode();
    let screen = execute!(
        io::stdout(),
        DisableMouseCapture,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
    result?;
    raw?;
    screen?;
    Ok(())
}

fn utf8(arg: &std::ffi::OsStr) -> Result<&str> {
    arg.to_str()
        .ok_or_else(|| anyhow::anyhow!("producer command arguments must be UTF-8"))
}
