use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};

use crate::{plugins::Plugins, welcome::Welcome};

pub fn draw(frame: &mut Frame, welcome: &Welcome, plugins: &Plugins, show_plugins: bool) {
    let area = frame.area();
    let accent = Style::default()
        .fg(Color::Green)
        .add_modifier(Modifier::BOLD);
    let muted = Style::default().fg(Color::Gray);
    let panel = |title| {
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(muted)
    };
    let section = if show_plugins { "Plugins" } else { "Libraries" };
    let active = welcome.active_library().map_or_else(
        || "No active library".into(),
        |library| library.name.escape_debug().to_string(),
    );
    let status = if (show_plugins && plugins.editing()) || (!show_plugins && welcome.editing()) {
        "Editing"
    } else {
        "Ready"
    };
    let shortcuts = if show_plugins {
        plugins.shortcuts()
    } else {
        welcome.shortcuts()
    };
    let footer_height = shortcuts
        .chars()
        .count()
        .div_ceil(usize::from(area.width).max(1))
        .min(3) as u16;
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(footer_height),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" TagWise ", accent),
            Span::styled(concat!("v", env!("CARGO_PKG_VERSION"), "  ·  "), muted),
            Span::raw(format!("{section}  ·  Library: {active}  ·  ")),
            Span::styled(status, accent),
        ])),
        header,
    );
    frame.render_widget(
        Paragraph::new(shortcuts)
            .style(muted)
            .wrap(Wrap { trim: true }),
        footer,
    );

    let rail_visible = body.width >= 70;
    let inspector_visible = body.width >= 100;
    let [rail, workspace, inspector] = Layout::horizontal([
        Constraint::Length(if rail_visible { 17 } else { 0 }),
        Constraint::Min(1),
        Constraint::Length(if inspector_visible { body.width / 3 } else { 0 }),
    ])
    .areas(body);

    if rail_visible {
        let nav = vec![
            Line::styled(" Libraries", if show_plugins { muted } else { accent }),
            Line::styled(" Plugins", if show_plugins { accent } else { muted }),
            Line::default(),
            Line::styled(" Active library", muted),
            Line::raw(format!(" {active}")),
        ];
        frame.render_widget(
            Paragraph::new(nav)
                .block(panel(" Navigate "))
                .wrap(Wrap { trim: true }),
            rail,
        );
    }

    let block = panel(if show_plugins {
        " Plugin management "
    } else {
        " Library selection "
    });
    let text = if show_plugins {
        plugins.view(!inspector_visible)
    } else {
        welcome.view(block.inner(workspace).height)
    };
    let content = Paragraph::new(text).block(block);
    let content = if show_plugins || welcome.editing() {
        content.wrap(Wrap { trim: false })
    } else {
        content
    };
    frame.render_widget(content, workspace);

    if inspector_visible {
        let details = if show_plugins {
            plugins.inspector()
        } else {
            welcome.inspector()
        };
        frame.render_widget(
            Paragraph::new(details)
                .block(panel(" Inspector "))
                .wrap(Wrap { trim: true }),
            inspector,
        );
    }
}
