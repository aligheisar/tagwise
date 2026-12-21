mod apply;
mod history;
mod overview;
mod plugins;
mod producer_config;
mod producers;
mod review;
mod scan;
mod settings;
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
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "tagwise=info".into()),
        )
        .with_writer(io::stderr)
        .init();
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
        let mut overview = None;
        let mut scan: Option<scan::Scan> = None;
        let mut producers: Option<producers::Producers> = None;
        let mut review: Option<review::Review> = None;
        let mut apply: Option<apply::Apply> = None;
        let mut history: Option<history::History> = None;
        let mut settings: Option<settings::Settings> = None;
        loop {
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
                    &welcome,
                    &plugins,
                    overview.as_ref(),
                    scan.as_ref(),
                    producers.as_ref(),
                    review.as_ref(),
                    apply.as_ref(),
                    history.as_ref(),
                    settings.as_ref(),
                    preferences.show_inspector,
                )
            })?;
            if (history.as_ref().is_some_and(history::History::running)
                || apply.as_ref().is_some_and(apply::Apply::running)
                || review.as_ref().is_some_and(review::Review::running)
                || scan.as_ref().is_some_and(scan::Scan::running)
                || producers
                    .as_ref()
                    .is_some_and(producers::Producers::loading))
                && !event::poll(Duration::from_millis(100))?
            {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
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
                        KeyCode::Up | KeyCode::Char('k') => screen.scroll(false),
                        KeyCode::Down | KeyCode::Char('j') => screen.scroll(true),
                        KeyCode::Enter | KeyCode::Esc => {
                            apply = None;
                            review = None;
                            producers = None;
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
                if !progress.running() {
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
                        KeyCode::Esc | KeyCode::Char('b') => producers = None,
                        KeyCode::Char('i') => screen.begin_install(),
                        KeyCode::Char('g') => {
                            match (welcome.active_library(), screen.proposal_source()) {
                                (Some(library), Some((registry, id))) => {
                                    review = Some(review::Review::generate(
                                        plugins.database.clone(),
                                        library.id.clone(),
                                        registry,
                                        id,
                                    ));
                                }
                                (None, _) => screen
                                    .show_message("Open a library before generating proposals"),
                                (_, None) => screen.show_message("Select a producer first"),
                            }
                        }
                        KeyCode::Enter | KeyCode::Char('a') => {
                            screen.begin_arguments(&plugins.conn)
                        }
                        KeyCode::Char('r') => {
                            *screen = producers::Producers::start(
                                plugins.manager.clone(),
                                plugins.database.clone(),
                            )
                        }
                        _ => screen.key(key.code, &mut plugins.conn),
                    }
                }
            } else if let Some(screen) = &mut overview {
                match key.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Esc | KeyCode::Char('b') => overview = None,
                    KeyCode::Char('p') => {
                        producers = Some(producers::Producers::start(
                            plugins.manager.clone(),
                            plugins.database.clone(),
                        ));
                    }
                    KeyCode::Char('h') => {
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
                        producers = Some(producers::Producers::start(
                            plugins.manager.clone(),
                            plugins.database.clone(),
                        ));
                    }
                    welcome::Action::Overview => {
                        if let Some(library) = welcome.active_library() {
                            overview = Some(overview::Overview::load(&plugins.conn, library));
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
