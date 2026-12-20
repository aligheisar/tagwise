mod plugins;
mod welcome;
mod workspace;

use std::{io, path::Path};

use anyhow::Result;
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend, widgets::Paragraph};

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
    enable_raw_mode()?;
    let result = (|| -> Result<()> {
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
        let mut show_plugins = false;
        let mut discovered = false;
        loop {
            terminal.draw(|frame| workspace::draw(frame, &welcome, &plugins, show_plugins))?;
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                continue;
            }
            if show_plugins {
                if key.code == KeyCode::Esc && !plugins.editing() {
                    show_plugins = false;
                } else if plugins.key(key.code) {
                    break;
                }
            } else {
                match welcome.key(key.code, &mut plugins.conn) {
                    welcome::Action::Quit => break,
                    welcome::Action::Plugins => {
                        if !discovered {
                            terminal.draw(|frame| {
                                frame.render_widget(
                                    Paragraph::new("Discovering TagWise plugins…"),
                                    frame.area(),
                                );
                            })?;
                            plugins.refresh();
                            discovered = true;
                        }
                        show_plugins = true;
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
