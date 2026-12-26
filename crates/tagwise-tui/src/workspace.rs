use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    text::{Line, Span},
    widgets::{Clear, Paragraph, Wrap},
};

use crate::{
    apply::Apply,
    components::{self, Search, SearchQuery, Shortcuts, Status},
    history::History,
    overview::Overview,
    producers::Producers,
    review::Review,
    scan::Scan,
    settings::Settings,
    theme::Theme,
    welcome::Welcome,
};

pub struct Workspace<'a> {
    pub theme: &'a Theme,
    pub welcome: &'a Welcome,
    pub overview: Option<&'a Overview>,
    pub scan: Option<&'a Scan>,
    pub producers: Option<&'a Producers>,
    pub review: Option<&'a Review>,
    pub apply: Option<&'a Apply>,
    pub history: Option<&'a History>,
    pub settings: Option<&'a Settings>,
    pub show_inspector: bool,
    pub help: bool,
    pub search: Option<&'a Search>,
    pub last_find: Option<&'a SearchQuery>,
}

impl Workspace<'_> {
    pub fn search_scope(&self) -> (&'static str, bool) {
        if self.settings.is_some() {
            ("Settings", false)
        } else if self.history.is_some() {
            ("History", false)
        } else if self.apply.is_some() {
            ("Apply", false)
        } else if let Some(review) = self.review {
            ("Review", review.editing())
        } else if self.scan.is_some() {
            ("Scan", false)
        } else if let Some(producers) = self.producers {
            ("Producers", producers.editing())
        } else if self.overview.is_some() {
            ("Overview", false)
        } else {
            ("Libraries", self.welcome.editing())
        }
    }

    pub fn searchable(&self) -> bool {
        if self.settings.is_some() {
            true
        } else if let Some(screen) = self.history {
            !screen.running() && !screen.confirming()
        } else if let Some(screen) = self.apply {
            !screen.running() && !screen.confirming()
        } else if let Some(screen) = self.review {
            !screen.running() && !screen.typing()
        } else if self.scan.is_some() {
            false
        } else if let Some(screen) = self.producers {
            screen.searchable()
        } else {
            self.overview.is_some() || !self.welcome.editing()
        }
    }
}

pub fn draw(frame: &mut Frame, workspace: Workspace<'_>) {
    let searchable = workspace.searchable();
    let Workspace {
        theme,
        welcome,
        overview,
        scan,
        producers,
        review,
        apply,
        history,
        settings,
        show_inspector,
        help,
        search,
        last_find,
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
        "Ready" | "Scan complete" | "Apply complete" => Status::Success,
        "Scan failed" | "Apply stopped" | "No operations applied" => Status::Error,
        _ => Status::Working,
    };
    let shortcuts = if settings.is_some() {
        "↑↓ j/k Move  ·  Enter/Space Change  ·  d Defaults  ·  u/R Undo/redo  ·  Esc Back"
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
            "↑↓ j/k Move  ·  J/K Reorder  ·  a Add producer  ·  Enter Configure  ·  x Run steps  ·  X Run selected  ·  n Create custom  ·  dd/Delete Remove step  ·  u/R Undo/redo  ·  r Refresh  ·  , Settings  ·  Esc/b Back  ·  q Quit"
        }
    } else if overview.is_some() {
        "j/k Browse  ·  h/l Collapse/expand  ·  s Scan  ·  p Producers  ·  v Review  ·  H History  ·  , Settings  ·  Esc/b Libraries  ·  q Quit"
    } else {
        welcome.shortcuts()
    };
    let search_shortcuts;
    let shortcuts = if search.is_some() {
        "Enter Jump to match  ·  Esc Clear filter"
    } else if searchable {
        search_shortcuts = if last_find.is_some() {
            format!("{shortcuts}  ·  / Find  ·  n/N Next/previous match")
        } else {
            format!("{shortcuts}  ·  / Find")
        };
        &search_shortcuts
    } else {
        shortcuts
    };
    let shortcuts = Shortcuts::new(shortcuts, search.is_none());
    let footer_height = shortcuts.height(area.width);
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
            Span::styled(status, status_style.style(theme)),
        ])),
        header,
    );
    frame.render_widget(shortcuts.footer(theme), footer);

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

    let progress = history.and_then(History::progress_ratio).or_else(|| {
        apply
            .filter(|screen| !screen.confirming())
            .map(Apply::ratio)
    });
    let block = theme.panel(if settings.is_some() {
        " Preferences "
    } else if history.is_some() {
        " Operation history "
    } else if apply.is_some() {
        " Apply progress "
    } else if review.is_some_and(Review::editing) {
        " Edit proposal "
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
    let [prompt, content_area, meter] = Layout::vertical([
        Constraint::Length(u16::from(search.is_some())),
        Constraint::Min(0),
        Constraint::Length(u16::from(progress.is_some() && workspace.height >= 8)),
    ])
    .areas(block.inner(workspace));
    let view = |height| {
        if let Some(settings) = settings {
            settings.view()
        } else if let Some(history) = history {
            history.view(height, theme)
        } else if let Some(apply) = apply {
            apply.view(theme)
        } else if let Some(review) = review {
            review.view(height, theme)
        } else if let Some(scan) = scan {
            scan.view(theme)
        } else if let Some(producers) = producers {
            producers.view(height, theme)
        } else if let Some(overview) = overview {
            overview.view(height, theme)
        } else {
            welcome.view(height, theme)
        }
    };
    let height = content_area.height;
    let live_query = search.and_then(Search::query);
    let mut text = if let Some(query) = &live_query {
        if settings.is_none() && history.is_none() && apply.is_none() {
            if let Some(review) = review {
                review.filter(height, theme, query)
            } else if scan.is_none()
                && producers.is_none()
                && let Some(overview) = overview
            {
                overview.filter(height, theme, query)
            } else {
                query.filter_text(view(u16::MAX), height, theme)
            }
        } else {
            query.filter_text(view(u16::MAX), height, theme)
        }
    } else {
        view(height)
    };
    if let Some(query) = live_query
        .as_ref()
        .or(last_find.filter(|_| search.is_none()))
    {
        query.highlight(&mut text, theme);
    }
    let content = Paragraph::new(text).style(theme.text);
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
    frame.render_widget(block.style(theme.text), workspace);
    frame.render_widget(content, content_area);
    if let Some(search) = search {
        frame.render_widget(Paragraph::new(search.line(theme)), prompt);
    }
    if let Some(ratio) = progress.filter(|_| meter.height > 0) {
        frame.render_widget(components::progress_meter(ratio, theme), meter);
    }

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
            components::inspector(details, theme),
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
            shortcuts.help("Use h/l or ←/→ to collapse and expand tree branches. Enter toggles the selected branch.\nSpace and r act on the selected folder, file or operation in Review.\ngg/G jumps to the first/last item. [/] switches saved review batches. Esc or ? closes help.", theme), overlay,
        );
    }
}
