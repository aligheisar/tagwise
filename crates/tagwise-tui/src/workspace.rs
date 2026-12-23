use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    text::{Line, Span},
    widgets::{Clear, Gauge, Paragraph, Wrap},
};

use crate::{
    apply::Apply, history::History, overview::Overview, plugins::Plugins, producers::Producers,
    review::Review, scan::Scan, settings::Settings, theme::Theme, welcome::Welcome,
};

pub struct Workspace<'a> {
    pub theme: &'a Theme,
    pub welcome: &'a Welcome,
    pub plugins: &'a Plugins,
    pub overview: Option<&'a Overview>,
    pub scan: Option<&'a Scan>,
    pub producers: Option<&'a Producers>,
    pub review: Option<&'a Review>,
    pub apply: Option<&'a Apply>,
    pub history: Option<&'a History>,
    pub settings: Option<&'a Settings>,
    pub show_inspector: bool,
    pub help: bool,
    pub importing: bool,
}

pub fn draw(frame: &mut Frame, workspace: Workspace<'_>) {
    let Workspace {
        theme,
        welcome,
        plugins,
        overview,
        scan,
        producers,
        review,
        apply,
        history,
        settings,
        show_inspector,
        help,
        importing,
    } = workspace;
    let area = frame.area();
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
    } else if overview.is_some() {
        "Overview"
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
    let status_style = match status {
        "Ready" | "Scan complete" | "Apply complete" => theme.success,
        "Scan failed" | "Apply stopped" | "No operations applied" => theme.danger,
        _ => theme.warning,
    };
    let shortcuts = if settings.is_some() {
        "↑↓ j/k Move  ·  Enter/Space Change  ·  d Defaults  ·  Esc Back"
    } else if let Some(history) = history {
        history.shortcuts()
    } else if let Some(apply) = apply {
        apply.shortcuts()
    } else if let Some(review) = review {
        review.shortcuts()
    } else if let Some(scan) = scan {
        if scan.running() {
            "Esc Cancel scan"
        } else {
            "Enter/Esc Overview  ·  q Quit"
        }
    } else if let Some(producers) = producers {
        if producers.loading() {
            "Discovering producers…"
        } else if producers.editing() {
            producers.edit_shortcuts()
        } else {
            "↑↓ j/k Move  ·  Space Toggle  ·  J/K Reorder  ·  a Arguments  ·  x Run enabled  ·  X Run selected  ·  i Install  ·  Delete Remove  ·  r Refresh  ·  Esc/b Back  ·  q Quit"
        }
    } else if overview.is_some() {
        "j/k Browse  ·  h/l Collapse/expand  ·  s Scan  ·  p Producers  ·  v Review  ·  H History  ·  , Settings  ·  Esc/b Libraries  ·  q Quit"
    } else {
        welcome.shortcuts()
    };
    let shortcuts = format!("{shortcuts}  ·  ? Help");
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
            Span::styled(" TagWise ", theme.accent),
            Span::styled(
                concat!("v", env!("CARGO_PKG_VERSION"), "  ·  "),
                theme.muted,
            ),
            Span::styled(section, theme.heading),
            Span::styled("  ·  Library: ", theme.muted),
            Span::styled(active.as_str(), theme.text),
            Span::styled("  ·  ", theme.muted),
            Span::styled(status, status_style),
        ])),
        header,
    );
    frame.render_widget(
        Paragraph::new(shortcuts.as_str())
            .style(theme.muted)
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
                " 1 Libraries",
                if section == "Libraries" {
                    theme.accent
                } else {
                    theme.muted
                },
            ),
            Line::styled(
                " 2 Overview",
                if section == "Overview" {
                    theme.accent
                } else {
                    theme.muted
                },
            ),
            Line::styled(
                " 3 Review",
                if section == "Review" {
                    theme.accent
                } else {
                    theme.muted
                },
            ),
            Line::styled(
                " 4 History",
                if section == "History" {
                    theme.accent
                } else {
                    theme.muted
                },
            ),
            Line::styled(
                " 5 Producers",
                if section == "Producers" {
                    theme.accent
                } else {
                    theme.muted
                },
            ),
            Line::styled(
                " , Settings",
                if settings.is_some() {
                    theme.accent
                } else {
                    theme.muted
                },
            ),
            Line::default(),
            Line::styled(" Active library", theme.heading),
            Line::raw(format!(" {active}")),
        ];
        frame.render_widget(
            Paragraph::new(nav)
                .block(theme.panel(" Navigate "))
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
            Gauge::default()
                .gauge_style(theme.accent)
                .ratio(apply.ratio()),
            meter,
        );
    }

    let block = theme.panel(if settings.is_some() {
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
    let text = if importing {
        "Importing Bun libraries…".into()
    } else if let Some(settings) = settings {
        settings.view()
    } else if let Some(history) = history {
        history.view(block.inner(workspace).height, theme)
    } else if let Some(apply) = apply {
        apply.view()
    } else if let Some(review) = review {
        review.view(block.inner(workspace).height, theme)
    } else if let Some(scan) = scan {
        scan.view()
    } else if let Some(producers) = producers {
        producers.view(&plugins.conn, block.inner(workspace).height, theme)
    } else if let Some(overview) = overview {
        overview.view(block.inner(workspace).height, theme)
    } else {
        welcome.view(block.inner(workspace).height, theme)
    };
    let content = Paragraph::new(text).style(theme.text).block(block);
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
            history.inspector(theme)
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
                .style(theme.text)
                .block(theme.panel(" Inspector "))
                .wrap(Wrap { trim: true }),
            if inspector_visible {
                inspector
            } else {
                compact_details
            },
        );
    }
    if help {
        let [_, overlay, _] = Layout::horizontal([
            Constraint::Percentage(12),
            Constraint::Percentage(76),
            Constraint::Percentage(12),
        ])
        .areas(body);
        let [_, overlay, _] = Layout::vertical([
            Constraint::Percentage(14),
            Constraint::Percentage(72),
            Constraint::Percentage(14),
        ])
        .areas(overlay);
        frame.render_widget(Clear, overlay);
        frame.render_widget(
            Paragraph::new(format!("{shortcuts}\n\nUse h/l or ←/→ to collapse and expand tree branches. Enter toggles the selected branch.\nSpace and r act on the selected folder, file or operation in Review.\ng/G jumps to the first/last item. [/] switches saved review batches. Esc or ? closes help."))
                .block(theme.panel(" Keyboard shortcuts "))
                .wrap(Wrap { trim: true }), overlay,
        );
    }
}
