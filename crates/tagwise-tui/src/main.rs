mod apply;
mod history;
mod legacy;
mod list;
mod logging;
mod metadata_editor;
mod overview;
mod plugins;
mod producer_config;
mod producers;
mod review;
mod scan;
mod settings;
mod theme;
mod tree;
mod welcome;
mod workspace;

use std::{io, path::Path, time::Duration};

use anyhow::Result;
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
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
        execute!(stdout, EnterAlternateScreen)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
        let theme = theme::Theme::default();
        let mut overview = None;
        let mut scan = welcome
            .startup_library()
            .map(|id| scan::Scan::start(plugins.database.clone(), id, preferences.scan_mode()));
        let mut help = false;
        let mut import = None::<legacy::Import>;
        let mut producers: Option<producers::Producers> = None;
        let mut cached_producers = None;
        let mut review: Option<review::Review> = None;
        let mut apply: Option<apply::Apply> = None;
        let mut history: Option<history::History> = None;
        let mut settings: Option<settings::Settings> = None;
        loop {
            if let Some(worker) = &mut import
                && let Some(result) = worker.update()
            {
                import = None;
                welcome.imported(&mut plugins.conn, result);
            }
            if let Some(history) = &mut history {
                history.update(&plugins.conn);
            }
            if let Some(apply) = &mut apply {
                apply.update();
            }
            if let Some(review) = &mut review {
                review.update(&plugins.conn);
            }
            if let Some(producers) = &mut producers {
                producers.update(&plugins.conn);
            }
            if let Some(scan) = &mut scan {
                scan.update();
            }
            terminal.draw(|frame| {
                workspace::draw(
                    frame,
                    workspace::Workspace {
                        theme: &theme,
                        welcome: &welcome,
                        plugins: &plugins,
                        overview: overview.as_ref(),
                        scan: scan.as_ref(),
                        producers: producers.as_ref(),
                        review: review.as_ref(),
                        apply: apply.as_ref(),
                        history: history.as_ref(),
                        settings: settings.as_ref(),
                        show_inspector: preferences.show_inspector,
                        help,
                        importing: import.is_some(),
                    },
                )
            })?;
            if (import.is_some()
                || history.as_ref().is_some_and(history::History::running)
                || apply.as_ref().is_some_and(apply::Apply::running)
                || review.as_ref().is_some_and(review::Review::running)
                || scan.as_ref().is_some_and(scan::Scan::running)
                || producers
                    .as_ref()
                    .is_some_and(producers::Producers::loading))
                && !event::poll(Duration::from_millis(25))?
            {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                continue;
            }
            if import.is_some() {
                continue;
            }
            if help {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) {
                    help = false;
                }
                continue;
            }
            if key.code == KeyCode::Char('?')
                && !welcome.editing()
                && !review.as_ref().is_some_and(review::Review::editing)
                && !producers
                    .as_ref()
                    .is_some_and(producers::Producers::editing)
            {
                help = true;
                continue;
            }
            // Number keys switch top-level views only when no operation or editor is active.
            let can_navigate = !welcome.editing()
                && !review.as_ref().is_some_and(|s| s.editing() || s.running())
                && !producers
                    .as_ref()
                    .is_some_and(|s| s.editing() || s.loading())
                && !history.as_ref().is_some_and(history::History::running)
                && apply.is_none()
                && scan.is_none();
            if can_navigate && matches!(key.code, KeyCode::Char('1'..='5')) {
                let target = key.code;
                if matches!(target, KeyCode::Char('2' | '3' | '4'))
                    && welcome.active_library().is_none()
                {
                    continue;
                }
                settings = None;
                history = None;
                review = None;
                cached_producers = producers.take().or(cached_producers);
                match target {
                    KeyCode::Char('1') => overview = None,
                    KeyCode::Char('2') => {
                        overview = welcome
                            .active_library()
                            .map(|library| overview::Overview::load(&plugins.conn, library));
                    }
                    KeyCode::Char('3') => {
                        review = welcome
                            .active_library()
                            .map(|library| review::Review::open(&plugins.conn, library.id.clone()));
                    }
                    KeyCode::Char('4') => {
                        history = welcome.active_library().map(|library| {
                            history::History::open(&plugins.conn, library.id.clone())
                        });
                    }
                    KeyCode::Char('5') => {
                        producers = Some(cached_producers.take().unwrap_or_else(|| {
                            producers::Producers::start(
                                plugins.manager.clone(),
                                plugins.database.clone(),
                                plugins.legacy.clone(),
                            )
                        }));
                    }
                    _ => unreachable!(),
                }
                continue;
            }
            if let Some(screen) = &mut settings {
                match key.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Esc => settings = None,
                    _ => screen.key(key.code, &plugins.conn, &mut preferences),
                }
            } else if key.code == KeyCode::Char(',')
                && apply.is_none()
                && review.is_none()
                && scan.is_none()
                && producers.is_none()
                && history.is_none()
                && !welcome.editing()
            {
                settings = Some(settings::Settings::new(
                    preferences,
                    settings_warning.take(),
                ));
            } else if let Some(screen) = &mut history {
                if key.code == KeyCode::Char('q') && !screen.running() {
                    break;
                }
                if screen.key(key.code, &plugins.conn, &plugins.database) {
                    history = None;
                    if let Some(library) = welcome.active_library() {
                        overview = Some(overview::Overview::load(&plugins.conn, library));
                    }
                }
            } else if let Some(screen) = &mut apply {
                if screen.confirming() {
                    match key.code {
                        KeyCode::Enter => screen.start(plugins.database.clone()),
                        KeyCode::Esc => apply = None,
                        _ => {}
                    }
                } else if !screen.running() {
                    match key.code {
                        KeyCode::Char('q') => break,
                        KeyCode::Char('g' | 'G') | KeyCode::Home | KeyCode::End => {
                            screen.jump(key.code)
                        }
                        KeyCode::Up | KeyCode::Char('k') => screen.scroll(false),
                        KeyCode::Down | KeyCode::Char('j') => screen.scroll(true),
                        KeyCode::Enter | KeyCode::Esc => {
                            apply = None;
                            review = None;
                            cached_producers = producers.take().or(cached_producers);
                            if let Some(library) = welcome.active_library() {
                                overview = Some(overview::Overview::load(&plugins.conn, library));
                            }
                        }
                        _ => {}
                    }
                }
            } else if let Some(screen) = &mut review {
                if !screen.running() {
                    match key.code {
                        key if screen.editing() => screen.key(key, &mut plugins.conn),
                        KeyCode::Char('q') => break,
                        KeyCode::Esc | KeyCode::Char('b') => review = None,
                        KeyCode::Char('a') => {
                            apply = screen.batch_to_apply().map(apply::Apply::new);
                        }
                        _ => screen.key(key.code, &mut plugins.conn),
                    }
                }
            } else if let Some(progress) = &scan {
                if progress.running() {
                    if key.code == KeyCode::Esc {
                        progress.cancel();
                    }
                } else {
                    match key.code {
                        KeyCode::Char('q') => break,
                        KeyCode::Enter | KeyCode::Esc => {
                            scan = None;
                            if let Some(library) = welcome.active_library() {
                                overview = Some(overview::Overview::load(&plugins.conn, library));
                            }
                        }
                        _ => {}
                    }
                }
            } else if let Some(screen) = &mut producers {
                if !screen.loading() {
                    match key.code {
                        key if screen.editing() => screen.edit(key, &mut plugins),
                        KeyCode::Char('q') => break,
                        KeyCode::Esc | KeyCode::Char('b') => cached_producers = producers.take(),
                        KeyCode::Char('i') => screen.begin_install(),
                        KeyCode::Delete => screen.begin_remove(),
                        KeyCode::Char('x' | 'X') => {
                            match (
                                welcome.active_library(),
                                screen
                                    .proposal_source(&plugins.conn, key.code == KeyCode::Char('X')),
                            ) {
                                (Some(library), Ok((registry, ids))) => {
                                    review = Some(review::Review::generate(
                                        plugins.database.clone(),
                                        library.id.clone(),
                                        registry,
                                        ids,
                                    ));
                                }
                                (None, _) => screen
                                    .show_message("Open a library before generating proposals"),
                                (_, Err(error)) => screen.show_message(&error.to_string()),
                            }
                        }
                        KeyCode::Enter | KeyCode::Char('a') => {
                            screen.begin_arguments(&plugins.conn)
                        }
                        KeyCode::Char('r') => screen.refresh(&plugins),
                        _ => screen.key(key.code, &mut plugins.conn),
                    }
                }
            } else if let Some(screen) = &mut overview {
                match key.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Esc | KeyCode::Char('b') => overview = None,
                    KeyCode::Char('p') => {
                        producers = Some(cached_producers.take().unwrap_or_else(|| {
                            producers::Producers::start(
                                plugins.manager.clone(),
                                plugins.database.clone(),
                                plugins.legacy.clone(),
                            )
                        }));
                    }
                    KeyCode::Char('H') => {
                        if let Some(library) = welcome.active_library() {
                            history =
                                Some(history::History::open(&plugins.conn, library.id.clone()));
                        }
                    }
                    KeyCode::Char('v') => {
                        if let Some(library) = welcome.active_library() {
                            review = Some(review::Review::open(&plugins.conn, library.id.clone()));
                        }
                    }
                    KeyCode::Char('s') => {
                        if let Some(library) = welcome.active_library() {
                            scan = Some(scan::Scan::start(
                                plugins.database.clone(),
                                library.id.clone(),
                                preferences.scan_mode(),
                            ));
                        }
                    }
                    _ => screen.key(key.code),
                }
            } else {
                match welcome.key(key.code, &mut plugins.conn) {
                    welcome::Action::Quit => break,
                    welcome::Action::Producers => {
                        producers = Some(cached_producers.take().unwrap_or_else(|| {
                            producers::Producers::start(
                                plugins.manager.clone(),
                                plugins.database.clone(),
                                plugins.legacy.clone(),
                            )
                        }));
                    }
                    welcome::Action::Overview => {
                        if let Some(library) = welcome.active_library() {
                            overview = Some(overview::Overview::load(&plugins.conn, library));
                        }
                    }
                    welcome::Action::Scan => {
                        if let Some(library) = welcome.active_library() {
                            scan = Some(scan::Scan::start(
                                plugins.database.clone(),
                                library.id.clone(),
                                preferences.scan_mode(),
                            ));
                        }
                    }
                    welcome::Action::Import => {
                        match legacy::Import::start(plugins.database.clone()) {
                            Ok(worker) => import = Some(worker),
                            Err(error) => welcome.imported(&mut plugins.conn, Err(error)),
                        }
                    }
                    welcome::Action::Stay => {}
                }
            }
        }
        Ok(())
    })();
    let raw = disable_raw_mode();
    let screen = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    result?;
    raw?;
    screen?;
    Ok(())
}

fn utf8(arg: &std::ffi::OsStr) -> Result<&str> {
    arg.to_str()
        .ok_or_else(|| anyhow::anyhow!("producer command arguments must be UTF-8"))
}
