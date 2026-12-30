use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout},
    text::{Line, Span},
    widgets::{Clear, Paragraph, Wrap},
};

use tagwise_app::Scan;

use crate::{
    apply::Apply,
    components::{self, Search, SearchQuery},
    history::History,
    overview::Overview,
    producers::Producers,
    review::Review,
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
    pub review_diff_layout: crate::settings::ReviewDiffLayout,
    pub help: Option<&'a mut u16>,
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
        } else if let Some(producers) = self.producers {
            ("Producers", producers.editing())
        } else if self.overview.is_some() {
            ("Overview", false)
        } else {
            ("Libraries", self.welcome.editing())
        }
    }

    pub fn searchable(&self) -> bool {
        if let Some(settings) = self.settings {
            settings.searchable()
        } else if let Some(screen) = self.history {
            !screen.running() && !screen.confirming()
        } else if let Some(screen) = self.apply {
            !screen.running() && !screen.confirming()
        } else if let Some(screen) = self.review {
            screen.searchable()
        } else if self.scan.is_some_and(Scan::running) {
            false
        } else if let Some(screen) = self.producers {
            screen.searchable()
        } else {
            self.overview.is_some() || !self.welcome.editing()
        }
    }
}

pub fn draw(frame: &mut Frame, workspace: Workspace<'_>) {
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
        review_diff_layout,
        help,
        search,
        last_find,
    } = workspace;
    let area = frame.area();
    if let Some(chat) = review.and_then(Review::assistant_panel) {
        chat.clear_area();
    }
    frame.buffer_mut().set_style(area, theme.background);
    let section = if settings.is_some() {
        "Settings"
    } else if history.is_some() {
        "History"
    } else if review.is_some_and(Review::in_tag_summary) {
        "Tag Summary"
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
    let rail_visible = area.width >= 70;
    let review_shortcuts = review.map(Review::shortcuts);
    let shortcuts = if search.is_some() {
        "Enter Jump to match  ·  Esc Cancel search"
    } else if let Some(settings) = settings {
        settings.shortcuts()
    } else if let Some(history) = history {
        history.shortcuts()
    } else if let Some(apply) = apply {
        apply.shortcuts()
    } else if let Some(shortcuts) = review_shortcuts.as_deref() {
        shortcuts
    } else if let Some(producers) = producers {
        if producers.loading() {
            "Discovering producers…"
        } else if producers.editing() {
            producers.edit_shortcuts()
        } else {
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  PgUp/PgDn Scroll details  ·  J/K Reorder  ·  a Add producer  ·  t Templates  ·  s Save template  ·  Enter Configure  ·  x Run steps  ·  X Run selected  ·  n Create custom  ·  dd/Delete Remove step  ·  u/R Undo/redo  ·  r Refresh  ·  Esc/b Back"
        }
    } else if overview.is_some() && scan.is_some_and(Scan::running) {
        "↑↓ j/k Browse  ·  Home/gg and End/G First/last  ·  -/+ Collapse/expand  ·  PgUp/PgDn Scroll details  ·  Esc Cancel scan"
    } else if overview.is_some() && scan.is_some() {
        "↑↓ j/k Browse  ·  Home/gg and End/G First/last  ·  -/+ Collapse/expand  ·  PgUp/PgDn Scroll details  ·  s Scan  ·  Esc Dismiss scan  ·  b Libraries"
    } else if overview.is_some() {
        "↑↓ j/k Browse  ·  Home/gg and End/G First/last  ·  -/+ Collapse/expand  ·  PgUp/PgDn Scroll details  ·  s Scan  ·  Esc/b Libraries"
    } else if scan.is_some_and(Scan::running) && !welcome.editing() {
        "↑↓ j/k Move  ·  Esc Cancel scan"
    } else {
        welcome.shortcuts()
    };
    let footer_shortcuts =
        if search.is_none() && settings.is_none() && history.is_none() && apply.is_none() {
            review
                .and_then(Review::footer_shortcuts)
                .unwrap_or(shortcuts)
        } else {
            shortcuts
        };
    let hints = footer_shortcuts
        .split("  ·  ")
        .filter(|hint| {
            !matches!(
                *hint,
                "↑↓ j/k Move"
                    | "↑↓ j/k Browse"
                    | "Home/gg and End/G First/last"
                    | "q Quit"
                    | "Esc/q Quit"
                    | "Ctrl+Backspace/Ctrl+W Delete word"
                    | "Delete Clear text"
            )
        })
        .collect::<Vec<_>>()
        .join("  ·  ");
    let help_hint = "? Help";
    let status_text = if hints.is_empty() {
        help_hint.to_owned()
    } else {
        format!("{hints}  ·  {help_hint}")
    };
    let status = Paragraph::new(status_text)
        .style(theme.muted)
        .wrap(Wrap { trim: true });
    let status_lines = status.line_count(area.width);
    let status_height = status_lines.min(3) as u16;
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(status_height),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(Line::styled(" TagWise", theme.accent)),
        header,
    );
    if status_lines > usize::from(footer.height) && footer.height > 0 {
        let [hints_area, help_area] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(footer);
        frame.render_widget(
            Paragraph::new(hints)
                .style(theme.muted)
                .wrap(Wrap { trim: true }),
            hints_area,
        );
        frame.render_widget(Paragraph::new(help_hint).style(theme.muted), help_area);
    } else {
        frame.render_widget(status, footer);
    }

    let inspector_visible = show_inspector && settings.is_none() && body.width >= 100;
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
                " 6 Tag Summary",
                if section == "Tag Summary" {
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

    let live_query = search.and_then(Search::query);
    let active_apply = apply.filter(|screen| !screen.confirming());
    let activity_height = if active_apply.is_some() {
        (workspace.height / 3).clamp(7, 12) + 2 * u16::from(scan.is_some())
    } else if scan.is_some() {
        5
    } else {
        0
    };
    let [workspace, activity] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(activity_height.min(workspace.height.saturating_sub(1))),
    ])
    .areas(workspace);
    if let Some(apply) = active_apply {
        let panel = theme.panel(" Apply ");
        let inner = panel.inner(activity);
        frame.render_widget(panel, activity);
        let meter_height = u16::from(apply.running() && activity.height >= 5);
        let [details, meter] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(meter_height)]).areas(inner);
        let mut text = apply.view(scan, theme);
        if let Some(query) = &live_query {
            text = query.filter_text(text, details.height, theme);
        }
        if let Some(query) = live_query
            .as_ref()
            .or(last_find.filter(|_| search.is_none()))
        {
            query.highlight(&mut text, theme);
        }
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), details);
        if meter_height > 0 {
            frame.render_widget(components::progress_meter(apply.ratio(), theme), meter);
        }
    } else if let Some(scan) = scan {
        frame.render_widget(
            Paragraph::new(crate::scan::view(scan, theme))
                .block(theme.panel(" Scan "))
                .wrap(Wrap { trim: false }),
            activity,
        );
    }

    let progress = history.and_then(History::progress_ratio);
    let block = theme.panel(if settings.is_some() {
        " Preferences "
    } else if history.is_some() {
        " Operation history "
    } else if review.is_some_and(Review::in_tag_summary) {
        " Tag Summary "
    } else if review.is_some_and(Review::editing_proposal) {
        " Edit proposal "
    } else if review.is_some() {
        " Operation review "
    } else if producers.is_some_and(Producers::templates_open) {
        " Producer templates "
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
        && (section == "Libraries" && !welcome.editing()
            || review.is_some()
            || overview.is_some()
            || producers.is_some())
        && !inspector_visible
        && workspace.height >= 12
    {
        Layout::vertical([Constraint::Min(6), Constraint::Length(6)]).areas(workspace)
    } else {
        Layout::vertical([Constraint::Min(0), Constraint::Length(0)]).areas(workspace)
    };
    let [content_area, meter] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(u16::from(progress.is_some() && workspace.height >= 8)),
    ])
    .areas(block.inner(workspace));
    frame.render_widget(block.style(theme.text), workspace);
    let mut content_area = content_area;
    if settings.is_none()
        && history.is_none()
        && review.is_none()
        && producers.is_none()
        && overview.is_none()
        && content_area.height > 0
    {
        let list_height = 1 + u16::from(search.is_some());
        let add_height = content_area.height.saturating_sub(list_height).max(1);
        let framed = add_height >= 3;
        let border_height = if framed { 2 } else { 0 };
        let add = welcome.add_view(add_height - border_height, theme);
        let [add_area, libraries_area] = Layout::vertical([
            Constraint::Length((add.height() as u16 + border_height).min(add_height)),
            Constraint::Min(0),
        ])
        .areas(content_area);
        let panel = Paragraph::new(add).style(theme.text);
        let panel = if framed {
            panel.block(theme.panel(" Add library "))
        } else {
            panel
        };
        frame.render_widget(panel, add_area);
        content_area = libraries_area;
    }
    let [prompt, content_area] = Layout::vertical([
        Constraint::Length(u16::from(search.is_some())),
        Constraint::Min(0),
    ])
    .areas(content_area);
    let view = |height| {
        if let Some(settings) = settings {
            settings.view(height, theme)
        } else if let Some(history) = history {
            history.view(height, theme)
        } else if let Some(review) = review {
            review.view(height, theme)
        } else if let Some(producers) = producers {
            producers.view(height, theme)
        } else if let Some(overview) = overview {
            overview.view(height, theme)
        } else {
            welcome.view(height, theme)
        }
    };
    let mut content_area = content_area;
    if settings.is_none()
        && apply.is_none()
        && let Some(chat) = review.and_then(Review::assistant_panel)
    {
        let height = content_area.height;
        let panel_height = if chat.focused {
            (height - height / 3).max(5)
        } else {
            (height / 3).clamp(5, 10)
        }
        .min(height);
        if panel_height >= 4 {
            let [list, panel] =
                Layout::vertical([Constraint::Min(0), Constraint::Length(panel_height)])
                    .areas(content_area);
            chat.draw(frame, panel, theme);
            content_area = list;
        }
    }
    let height = content_area.height;
    let mut text = if let Some(query) = live_query.as_ref().filter(|_| apply.is_none()) {
        if settings.is_none() && history.is_none() && apply.is_none() {
            if let Some(review) = review {
                review.filter(height, theme, query)
            } else if producers.is_none()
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
        .filter(|_| apply.is_none())
    {
        query.highlight(&mut text, theme);
    }
    let content = Paragraph::new(text).style(theme.text);
    let content = if settings.is_some()
        || producers.is_some_and(|screen| screen.editing() && !screen.configuring())
        || welcome.editing()
    {
        content.wrap(Wrap { trim: false })
    } else {
        content
    };
    frame.render_widget(content, content_area);
    if let Some(search) = search {
        frame.render_widget(Paragraph::new(search.line(theme)), prompt);
    }
    if let Some(ratio) = progress.filter(|_| meter.height > 0) {
        frame.render_widget(components::progress_meter(ratio, theme), meter);
    }

    if inspector_visible || compact_details.height > 0 {
        let area = if inspector_visible {
            inspector
        } else {
            compact_details
        };
        let widget = if let Some(history) = history {
            components::inspector(history.inspector(theme), theme)
        } else if let Some(review) = review {
            review.inspector(area, theme, review_diff_layout)
        } else if let Some(producers) = producers {
            producers.inspector(area, theme)
        } else if let Some(overview) = overview {
            overview.inspector(area, theme)
        } else {
            components::inspector(welcome.inspector(theme), theme)
        };
        frame.render_widget(widget, area);
    }
    let dialog = history
        .and_then(|screen| {
            screen
                .confirmation(theme)
                .map(|text| (" Confirm rollback ", text))
        })
        .or_else(|| {
            apply.and_then(|screen| {
                screen
                    .confirmation(theme)
                    .map(|text| (" Confirm apply ", text))
            })
        })
        .or_else(|| {
            producers.and_then(|screen| {
                screen.confirmation(theme).map(|text| {
                    let title = if screen.has_run_preview() {
                        " AI run preview "
                    } else if screen.templates_open() {
                        " Delete template "
                    } else {
                        " Remove producer "
                    };
                    (title, text)
                })
            })
        })
        .or_else(|| {
            welcome
                .confirmation(theme)
                .map(|text| (" Remove library ", text))
        });
    if let Some((title, text)) = dialog {
        let [overlay] = Layout::horizontal([Constraint::Length(64.min(area.width))])
            .flex(Flex::Center)
            .areas(area);
        let height = if producers.is_some_and(Producers::has_run_preview) {
            13
        } else {
            9
        };
        let [overlay] = Layout::vertical([Constraint::Length(height.min(area.height))])
            .flex(Flex::Center)
            .areas(overlay);
        let panel = theme.panel(title);
        let [message, buttons] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)])
            .areas(panel.inner(overlay));
        frame.render_widget(Clear, overlay);
        frame.buffer_mut().set_style(overlay, theme.background);
        frame.render_widget(panel, overlay);
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), message);
        frame.render_widget(
            Paragraph::new(Line::styled("[y] OK    [n] No", theme.accent)).centered(),
            buttons,
        );
    }
    if settings.is_none()
        && apply.is_none()
        && history.is_none()
        && help.is_none()
        && let Some(chat) = review.and_then(Review::question_panel)
    {
        chat.draw_question(frame, theme);
    }
    if let Some(scroll) = help {
        let [overlay] = Layout::horizontal([Constraint::Length(body.width.min(76))])
            .flex(Flex::Center)
            .areas(body);
        let [overlay] = Layout::vertical([Constraint::Length(body.height.saturating_sub(2))])
            .flex(Flex::Center)
            .areas(overlay);
        let panel = theme.panel(" Keyboard shortcuts ");
        let [inner, controls] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)])
            .areas(panel.inner(overlay));
        let mut lines = vec![Line::styled(section.to_owned(), theme.heading)];
        lines.extend(shortcuts.split("  ·  ").map(|hint| {
            if let Some((keys, action)) = hint.split_once(' ').filter(|_| !hint.ends_with('…')) {
                help_row(keys, action, theme)
            } else {
                Line::raw(hint)
            }
        }));
        for (heading, bindings) in [
            (
                "Switch screens",
                &[
                    ("1", "Libraries"),
                    ("2", "Overview"),
                    ("3", "Review"),
                    ("4", "History"),
                    ("5", "Producers"),
                    ("6", "Tag Summary"),
                    (",", "Settings"),
                    ("q", "Quit"),
                ][..],
            ),
            (
                "Lists and trees",
                &[
                    ("↑↓ / j/k", "Move through rows"),
                    ("Home / gg", "First row"),
                    ("End / G", "Last row"),
                    ("← / h", "Collapse or move to parent"),
                    ("→ / l", "Expand"),
                ][..],
            ),
            (
                "Search",
                &[
                    ("/", "Find on supported screens"),
                    ("n / N", "Next or previous match"),
                    ("Esc", "Clear the active match"),
                ][..],
            ),
            (
                "Text editing",
                &[
                    ("← / →", "Move the cursor"),
                    ("Home / End", "Start or end of text"),
                    ("Ctrl+← / →", "Move by word"),
                    ("Backspace", "Delete previous character"),
                    ("Delete", "Clear text"),
                    ("Ctrl+W", "Delete previous word"),
                ][..],
            ),
            (
                "Confirmations",
                &[("y / Enter", "Confirm"), ("n / Esc", "Cancel")][..],
            ),
        ] {
            lines.push(Line::raw(""));
            lines.push(Line::styled(heading, theme.heading));
            lines.extend(
                bindings
                    .iter()
                    .map(|(keys, action)| help_row(keys, action, theme)),
            );
        }
        let paragraph = Paragraph::new(lines)
            .style(theme.text)
            .wrap(Wrap { trim: true });
        let max_scroll = paragraph
            .line_count(inner.width)
            .saturating_sub(usize::from(inner.height));
        *scroll = (*scroll).min(max_scroll.try_into().unwrap_or(u16::MAX));
        frame.render_widget(Clear, overlay);
        frame.buffer_mut().set_style(overlay, theme.background);
        frame.render_widget(panel, overlay);
        frame.render_widget(paragraph.scroll((*scroll, 0)), inner);
        frame.render_widget(
            Paragraph::new(Line::styled(
                "↑↓ Scroll  ·  PgUp/PgDn  ·  Esc/? Close",
                theme.muted,
            )),
            controls,
        );
    }
}

fn help_row(keys: &str, action: &str, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{keys:<15}"), theme.accent),
        Span::raw("  "),
        Span::raw(action.to_owned()),
    ])
}
