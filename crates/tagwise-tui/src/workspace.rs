use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Gauge, Paragraph, Wrap},
};

use crate::{
    apply::Apply, history::History, overview::Overview, plugins::Plugins, producers::Producers,
    review::Review, scan::Scan, settings::Settings, welcome::Welcome,
};

pub fn draw(
    frame: &mut Frame,
    welcome: &Welcome,
    plugins: &Plugins,
    overview: Option<&Overview>,
    scan: Option<&Scan>,
    producers: Option<&Producers>,
    review: Option<&Review>,
    apply: Option<&Apply>,
    history: Option<&History>,
    settings: Option<&Settings>,
    show_inspector: bool,
) {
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
    let section = if settings.is_some() {
        "Settings"
    } else if history.is_some() {
        "History"
    } else if apply.is_some() {
        "Apply"
    } else if review.is_some() {
        "Review"
    } else if producers.is_some() {
        "Producers"
    } else {
        "Libraries"
    };
    let active = welcome.active_library().map_or_else(
        || "No active library".into(),
        |library| library.name.escape_debug().to_string(),
    );
    let status = if history.is_some_and(History::running) {
        "Rolling back"
    } else if let Some(apply) = apply {
        apply.status()
    } else if review.is_some_and(Review::running) {
        "Generating"
    } else if review.is_some_and(Review::editing) {
        "Editing"
    } else if let Some(scan) = scan {
        scan.status()
    } else if producers.is_some_and(Producers::loading) {
        "Discovering"
    } else if producers.is_some_and(Producers::editing) || welcome.editing() {
        "Editing"
    } else {
        "Ready"
    };
    let shortcuts = if settings.is_some() {
        "↑↓ j/k Move  ·  Enter/Space Change  ·  d Defaults  ·  s Save  ·  Esc Back"
    } else if let Some(history) = history {
        history.shortcuts()
    } else if let Some(apply) = apply {
        apply.shortcuts()
    } else if let Some(review) = review {
        review.shortcuts()
    } else if let Some(scan) = scan {
        if scan.running() {
            "Indexing library…"
        } else {
            "Enter/Esc Overview  ·  q Quit"
        }
    } else if let Some(producers) = producers {
        if producers.loading() {
            "Discovering producers…"
        } else if producers.editing() {
            producers.edit_shortcuts()
        } else {
            "↑↓ j/k Move  ·  Space Toggle  ·  J/K Reorder  ·  a Arguments  ·  g Generate  ·  i Install  ·  r Refresh  ·  Esc/b Back  ·  q Quit"
        }
    } else if overview.is_some() {
        "↑↓ j/k Browse  ·  s Scan  ·  p Producers  ·  v Review  ·  h History  ·  , Settings  ·  Esc/b Libraries  ·  q Quit"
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
    let inspector_visible = show_inspector
        && settings.is_none()
        && apply.is_none()
        && scan.is_none()
        && body.width >= 100;
    let [rail, workspace, inspector] = Layout::horizontal([
        Constraint::Length(if rail_visible { 17 } else { 0 }),
        Constraint::Min(1),
        Constraint::Length(if inspector_visible { body.width / 3 } else { 0 }),
    ])
    .areas(body);

    if rail_visible {
        let nav = vec![
            Line::styled(
                " Libraries",
                if producers.is_some() || settings.is_some() {
                    muted
                } else {
                    accent
                },
            ),
            Line::styled(
                " Producers",
                if producers.is_some() { accent } else { muted },
            ),
            Line::styled(" Settings", if settings.is_some() { accent } else { muted }),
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

    let [workspace, meter] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(u16::from(
            apply.is_some_and(|screen| !screen.confirming()) && workspace.height >= 8,
        )),
    ])
    .areas(workspace);
    if let Some(apply) = apply.filter(|_| meter.height > 0) {
        frame.render_widget(
            Gauge::default().gauge_style(accent).ratio(apply.ratio()),
            meter,
        );
    }

    let block = panel(if settings.is_some() {
        " Preferences "
    } else if history.is_some() {
        " Operation history "
    } else if apply.is_some() {
        " Apply progress "
    } else if review.is_some() {
        " Operation review "
    } else if scan.is_some() {
        " Scan progress "
    } else if producers.is_some_and(Producers::configuring) {
        " Producer configuration "
    } else if producers.is_some() {
        " Producer selection "
    } else if overview.is_some() {
        " Library overview "
    } else {
        " Library selection "
    });
    let [workspace, compact_details] = if show_inspector
        && settings.is_none()
        && apply.is_none()
        && scan.is_none()
        && (review.is_some() || overview.is_some() || producers.is_some_and(Producers::configuring))
        && !inspector_visible
        && workspace.height >= 12
    {
        Layout::vertical([Constraint::Min(6), Constraint::Length(6)]).areas(workspace)
    } else {
        Layout::vertical([Constraint::Min(0), Constraint::Length(0)]).areas(workspace)
    };
    let text = if let Some(settings) = settings {
        settings.view()
    } else if let Some(history) = history {
        history.view(block.inner(workspace).height)
    } else if let Some(apply) = apply {
        apply.view()
    } else if let Some(review) = review {
        review.view(block.inner(workspace).height)
    } else if let Some(scan) = scan {
        scan.view()
    } else if let Some(producers) = producers {
        producers.view(&plugins.conn, block.inner(workspace).height)
    } else if let Some(overview) = overview {
        overview.view(block.inner(workspace).height)
    } else {
        welcome.view(block.inner(workspace).height)
    };
    let content = Paragraph::new(text).block(block);
    let content = if settings.is_some()
        || apply.is_some()
        || scan.is_some()
        || producers.is_some_and(|screen| screen.editing() && !screen.configuring())
        || welcome.editing()
    {
        content.wrap(Wrap { trim: false })
    } else {
        content
    };
    frame.render_widget(content, workspace);

    if inspector_visible || compact_details.height > 0 {
        let details = if let Some(history) = history {
            history.inspector()
        } else if let Some(review) = review {
            review.inspector()
        } else if let Some(producers) = producers {
            producers.inspector()
        } else if let Some(overview) = overview {
            overview.inspector()
        } else {
            welcome.inspector()
        };
        frame.render_widget(
            Paragraph::new(details)
                .block(panel(" Inspector "))
                .wrap(Wrap { trim: true }),
            if inspector_visible {
                inspector
            } else {
                compact_details
            },
        );
    }
}
