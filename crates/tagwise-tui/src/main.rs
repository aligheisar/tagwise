mod plugins;

use std::io;

use anyhow::Result;
use crossterm::{
    event::{self, Event, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    widgets::{Block, Borders, Paragraph, Wrap},
};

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
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mut plugins = plugins::Plugins::open()?;
    match args.as_slice() {
        [] => {}
        [command, producer, library, batch] if command == "run-producer" => {
            return plugins.prepare(producer, library, batch);
        }
        [command, library, ids @ ..] if command == "preview-producers" && !ids.is_empty() => {
            return plugins.preview(library, ids);
        }
        _ => anyhow::bail!(
            "usage: tagwise [run-producer PRODUCER_ID LIBRARY_ID BATCH_ID | preview-producers LIBRARY_ID PRODUCER_ID...]"
        ),
    }
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let result = (|| -> Result<()> {
        terminal.draw(|frame| {
            frame.render_widget(Paragraph::new("Discovering TagWise plugins…"), frame.area());
        })?;
        plugins.refresh();
        loop {
            terminal.draw(|frame| {
                let area = frame.area();
                frame.render_widget(
                    Paragraph::new(plugins.view())
                        .wrap(Wrap { trim: false })
                        .block(Block::default().borders(Borders::ALL)),
                    area,
                );
            })?;
            if let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
                && plugins.key(key.code)
            {
                break;
            }
        }
        Ok(())
    })();
    // Always restore terminal state, including when drawing or input handling fails.
    let restore = (|| -> Result<()> {
        disable_raw_mode()?;
        execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
        terminal.show_cursor()?;
        Ok(())
    })();
    result?;
    restore?;
    Ok(())
}
