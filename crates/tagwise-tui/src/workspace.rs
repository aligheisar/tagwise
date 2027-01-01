use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    text::{Line, Span, Text},
    widgets::{Paragraph, Wrap},
};

use tagwise_app::Scan;

use crate::{
    apply::Apply,
    components::{self, Search, SearchQuery, TextInput},
    history::History,
    overview::Overview,
    producers::Producers,
    review::Review,
    settings::Settings,
    theme::Theme,
    welcome::Welcome,
};

#[derive(Default)]
pub struct Help {
    pub scroll: u16,
    pub search: Option<TextInput>,
}

pub struct Workspace<'a> {
    pub theme: &'a Theme,
    pub assistant: &'a crate::assistant::Panel,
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
    pub help: Option<&'a mut Help>,
    pub search: Option<&'a Search>,
    pub last_find: Option<&'a SearchQuery>,
    pub background_review: Option<&'a Review>,
    pub background_apply: Option<&'a Apply>,
    pub background_history: Option<&'a History>,
    pub background_producers: Option<&'a Producers>,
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
            let section = if review.in_tag_summary() {
                "Tag Summary"
            } else {
                "Review"
            };
            (section, review.editing())
        } else if let Some(producers) = self.producers {
            ("Producers", producers.editing())
        } else if self.overview.is_some_and(Overview::triage_open) {
            ("Triage", false)
        } else if let Some(overview) = self.overview {
            ("Overview", overview.editing_tags())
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
        } else if let Some(screen) = self.producers {
            screen.searchable()
        } else if let Some(overview) = self.overview {
            !overview.triage_open() && !overview.editing_tags()
        } else {
            !self.welcome.editing()
        }
    }
}

const SCREEN_SHORTCUTS: [(&str, &str); 7] = [
    ("1", "Libraries"),
    ("2", "Overview"),
    ("3", "Tag Summary"),
    ("4", "Producers"),
    ("5", "Review"),
    ("6", "History"),
    (",", "Settings"),
];

pub fn draw(frame: &mut Frame, workspace: Workspace<'_>) -> u16 {
    let Workspace {
        theme,
        assistant,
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
        background_review,
        background_apply,
        background_history,
        background_producers,
    } = workspace;
    let area = frame.area();
    assistant.clear_area();
    let assistant_overlay = assistant.visible && (assistant.focused || assistant.question_open());
    let active_chat = (assistant.visible && !assistant_overlay)
        .then_some(assistant)
        .or_else(|| review.and_then(Review::assistant_panel));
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
    } else if overview.is_some_and(Overview::triage_open) {
        "Triage"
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
    let shortcuts = if assistant_overlay {
        if assistant.running() {
            "F4 Cancel assistant  ·  Tab Return to application  ·  Esc Hide chat"
        } else if assistant.suggesting_commands() {
            crate::assistant::COMMAND_MENU_SHORTCUTS
        } else {
            "Enter Send  ·  PgUp/PgDn Conversation  ·  Tab Return to application  ·  Esc Hide chat"
        }
    } else if search.is_some() {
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
            "Esc/b Back"
        } else if producers.editing() {
            producers.edit_shortcuts()
        } else {
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  PgUp/PgDn Scroll details  ·  J/K Reorder  ·  a Add producer  ·  cc Replace producer  ·  t Templates  ·  s Save template  ·  Enter Configure  ·  x Run steps  ·  X Run selected  ·  n Create custom  ·  dd/Delete Remove step  ·  u/R Undo/redo  ·  r Refresh  ·  Esc/b Back"
        }
    } else if let Some(shortcuts) = overview.and_then(Overview::tag_editor_shortcuts) {
        shortcuts
    } else if overview.is_some_and(Overview::triage_open) {
        "↑↓ j/k Move  ·  Enter Browse/repair  ·  B Repair group  ·  PgUp/PgDn Scroll details  ·  s Rescan  ·  Esc/b Back"
    } else if overview.is_some() && scan.is_some_and(Scan::running) {
        "↑↓ j/k Browse  ·  Home/gg and End/G First/last  ·  -/+ Collapse/expand  ·  PgUp/PgDn Scroll details  ·  Esc Cancel scan  ·  b Libraries"
    } else if overview.is_some_and(Overview::can_edit_tags) {
        if overview.is_some_and(Overview::has_failures) {
            "e Edit tags  ·  ↑↓ j/k Browse  ·  t Triage failed files  ·  s Scan  ·  Esc/b Back"
        } else {
            "e Edit tags  ·  ↑↓ j/k Browse  ·  Home/gg and End/G First/last  ·  -/+ Collapse/expand  ·  PgUp/PgDn Scroll details  ·  s Scan  ·  Esc/b Back"
        }
    } else if overview.is_some_and(Overview::has_failures) {
        "↑↓ j/k Browse  ·  t Triage failed files  ·  s Scan  ·  Esc/b Back"
    } else if overview.is_some() && scan.is_some() {
        "↑↓ j/k Browse  ·  Home/gg and End/G First/last  ·  -/+ Collapse/expand  ·  PgUp/PgDn Scroll details  ·  s Scan  ·  Esc Dismiss scan  ·  b Libraries"
    } else if overview.is_some() {
        "↑↓ j/k Browse  ·  Home/gg and End/G First/last  ·  -/+ Collapse/expand  ·  PgUp/PgDn Scroll details  ·  s Scan  ·  Esc/b Libraries"
    } else if scan.is_some_and(Scan::running) && !welcome.editing() {
        "↑↓ j/k Move  ·  Esc Cancel scan"
    } else {
        welcome.shortcuts()
    };
    let footer_shortcuts = if search.is_none()
        && settings.is_none()
        && history.is_none()
        && apply.is_none()
        && !assistant.focused
    {
        review
            .and_then(Review::footer_shortcuts)
            .unwrap_or(shortcuts)
    } else {
        shortcuts
    };
    let background_status = [
        scan.filter(|worker| worker.running() && worker.mode() != tagwise_app::ScanMode::Load)
            .map(|_| "F6 Cancel scan"),
        background_review.map(|screen| {
            if screen.running() {
                "5 Generating proposals…  ·  F9 Stop & review"
            } else {
                "5 Proposal run finished"
            }
        }),
        background_apply.map(|screen| {
            if screen.running() {
                "F5 Applying…"
            } else {
                "F5 Apply result"
            }
        }),
        background_history.map(|screen| {
            if screen.running() {
                "6 Rolling back…"
            } else {
                "6 Rollback result"
            }
        }),
        assistant
            .workspace_batch
            .as_ref()
            .map(|_| "F7 Open assistant review"),
        background_producers
            .filter(|screen| screen.loading())
            .map(|_| "4 Producer work in progress…"),
    ];
    let hints = background_status
        .into_iter()
        .flatten()
        .chain(
            footer_shortcuts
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
                .filter(|hint| {
                    section != "Producers"
                        || !matches!(
                            *hint,
                            "PgUp/PgDn Scroll details"
                                | "J/K Reorder"
                                | "cc Replace producer"
                                | "s Save template"
                                | "X Run selected"
                                | "n Create custom"
                                | "u/R Undo/redo"
                                | "r Refresh"
                        )
                }),
        )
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
    let palette = theme.ratcn();
    let selected_section = SCREEN_SHORTCUTS
        .iter()
        .position(|&(_, name)| name == section || (section == "Triage" && name == "Overview"));
    let compact_tabs = ratcn::TabsWidget::new(&[
        "1 Libs", "2 Files", "3 Tags", "4 Steps", "5 Review", "6 Log", ", Setup",
    ])
    .themed(&palette)
    .selected_item(selected_section);
    if !rail_visible && header.width >= 48 {
        frame.render_widget(compact_tabs, header);
    } else {
        frame.render_widget(
            Paragraph::new(Line::styled(" TagWise", theme.accent)),
            header,
        );
    }
    if status_lines > usize::from(footer.height) && footer.height > 0 {
        let [hints_area, help_area] = components::split_footer(footer, 1);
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
        let inner = components::draw_panel(frame, rail, theme.panel(" Navigate "));
        let [navigation, library] = Layout::vertical([
            Constraint::Length(SCREEN_SHORTCUTS.len() as u16),
            Constraint::Min(0),
        ])
        .areas(inner);
        let nav: Vec<_> = SCREEN_SHORTCUTS
            .into_iter()
            .map(|(key, name)| Text::raw(format!(" {key} {name}")))
            .collect();
        frame.render_widget(
            ratcn::ListWidget::new(&nav)
                .style(ratcn::ListStyle {
                    background: palette.background,
                    focused_background: palette.background,
                    focused_foreground: palette.secondary_foreground,
                    focused_row_background: palette.secondary,
                    ..ratcn::ListStyle::from_theme(&palette)
                })
                .focused(true)
                .focused_item(selected_section)
                .focus_symbol(""),
            navigation,
        );
        frame.render_widget(
            Paragraph::new(vec![
                Line::default(),
                Line::styled(" Active library", theme.heading),
                Line::raw(format!(" {active}")),
            ])
            .wrap(Wrap { trim: true }),
            library,
        );
    }

    let live_query = search.and_then(Search::query);
    let active_apply = apply.filter(|screen| !screen.confirming());
    let repair_message = overview
        .filter(|_| section == "Triage")
        .filter(|_| scan.is_none())
        .and_then(Overview::triage_message);
    let activity_height = if active_apply.is_some() {
        (workspace.height / 3).clamp(7, 12) + 2 * u16::from(scan.is_some())
    } else if scan.is_some() || repair_message.is_some() {
        5
    } else {
        0
    };
    let [workspace, activity] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(activity_height.min(workspace.height.saturating_sub(1))),
    ])
    .areas(workspace);
    let mut apply_height = None;
    if let Some(apply) = active_apply {
        let inner = components::draw_panel(frame, activity, theme.panel(" Apply "));
        let meter_height = u16::from(apply.running() && activity.height >= 5);
        let [details, meter] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(meter_height)]).areas(inner);
        apply_height = Some(details.height);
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
            components::draw_progress(frame, meter, apply.ratio(), None, theme);
        }
    } else if let Some(message) = repair_message
        && activity.height >= 3
    {
        let inner = components::draw_panel(frame, activity, theme.panel(" Repair "));
        let ratio = overview
            .and_then(Overview::triage_progress_ratio)
            .filter(|_| inner.height >= 2);
        let [details, meter] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(u16::from(ratio.is_some())),
        ])
        .areas(inner);
        frame.render_widget(
            Paragraph::new(message.escape_debug().to_string()).wrap(Wrap { trim: false }),
            details,
        );
        if let Some(ratio) = ratio {
            components::draw_progress(frame, meter, ratio, None, theme);
        }
    } else if let Some(scan) = scan {
        let inner = components::draw_panel(frame, activity, theme.panel(" Scan "));
        let ratio = crate::scan::progress_ratio(scan).filter(|_| inner.height >= 3);
        let [details, meter] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(u16::from(ratio.is_some())),
        ])
        .areas(inner);
        frame.render_widget(
            Paragraph::new(crate::scan::view(scan, theme)).wrap(Wrap { trim: false }),
            details,
        );
        if let Some(ratio) = ratio {
            components::draw_progress(frame, meter, ratio, None, theme);
        }
    }

    let progress = if section == "Review" {
        review.and_then(|screen| {
            screen.generation_ratio().map(|ratio| {
                let label = format!(
                    "{} · {}%",
                    screen.generation_label(),
                    (100.0 * ratio) as usize
                );
                (ratio, Some(label))
            })
        })
    } else {
        history
            .and_then(History::progress_ratio)
            .map(|ratio| (ratio, None))
    };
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
    } else if overview.is_some_and(Overview::triage_open) {
        " File triage "
    } else if overview.is_some_and(Overview::editing_tags) {
        " Edit tags "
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
    let inner = components::draw_panel(frame, workspace, block.style(theme.text));
    let [content_area, meter] = components::split_footer(
        inner,
        u16::from(progress.is_some() && workspace.height >= 8),
    );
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
        let add_inner = if framed {
            components::draw_panel(frame, add_area, theme.panel(" Add library "))
        } else {
            add_area
        };
        let [field, suggestions] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(add_inner);
        frame.render_widget(welcome.folder_input(theme), field);
        frame.render_widget(
            Paragraph::new(add.lines.into_iter().skip(1).collect::<Vec<_>>()).style(theme.text),
            suggestions,
        );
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
        && let Some(chat) = active_chat
    {
        let height = content_area.height;
        let panel_height = if chat.focused {
            (height - height / 3).max(5)
        } else {
            (height / 3).clamp(5, 10)
        }
        .min(height);
        if panel_height >= 4 {
            let [list, panel] = components::split_footer(content_area, panel_height);
            chat.draw(frame, panel, theme);
            content_area = list;
        }
    }
    let height = content_area.height;
    let drew_content = live_query.is_none()
        && (last_find.is_none()
            || producers.is_some_and(Producers::typing)
            || review.is_some_and(Review::typing)
            || overview.is_some_and(Overview::tag_editor_typing))
        && if let Some(settings) = settings {
            settings.draw_controls(frame, content_area, theme)
        } else if history.is_none() {
            if let Some(review) = review {
                review.draw_inputs(frame, content_area, theme)
            } else if let Some(producers) = producers {
                producers.draw_inputs(frame, content_area, theme)
            } else {
                overview.is_some_and(|screen| screen.draw_input(frame, content_area, theme))
            }
        } else {
            false
        };
    if !drew_content {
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
    }
    if let Some(search) = search {
        frame.render_widget(search.widget(theme), prompt);
    }
    if let Some((ratio, label)) = progress.filter(|_| meter.height > 0) {
        components::draw_progress(frame, meter, ratio, label.as_deref(), theme);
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
            producers.filter(|_| settings.is_none()).and_then(|screen| {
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
            overview?
                .triage_confirmation(theme)
                .map(|text| (" Confirm repair ", text))
        })
        .or_else(|| {
            welcome
                .confirmation(theme)
                .map(|text| (" Remove library ", text))
        });
    if let Some((title, text)) = dialog {
        let height = if producers.is_some_and(Producers::has_run_preview) {
            13
        } else {
            9
        };
        components::modal::confirmation(frame, title, text, height, theme);
    }
    if !assistant_overlay
        && settings.is_none()
        && apply.is_none()
        && help.is_none()
        && let Some(chat) = review.and_then(Review::question_panel)
    {
        chat.draw_question(frame, theme);
    }
    if let Some(help) = help {
        let panel = components::modal::panel(
            frame,
            body,
            76,
            body.height.saturating_sub(2),
            " Keyboard shortcuts ",
            theme.background,
            theme,
        );
        let [inner, controls] =
            components::split_footer(panel, 1 + u16::from(help.search.is_some()));
        let mut lines = vec![Line::styled(section.to_owned(), theme.heading)];
        lines.extend(shortcuts.split("  ·  ").map(|hint| {
            if let Some((keys, action)) = hint.split_once(' ').filter(|_| !hint.ends_with('…')) {
                help_row(keys, action, theme)
            } else {
                Line::raw(hint.to_owned())
            }
        }));
        let screen_bindings: Vec<_> = SCREEN_SHORTCUTS
            .into_iter()
            .chain([("q", "Quit")])
            .collect();
        for (heading, bindings) in [
            ("Switch screens", screen_bindings.as_slice()),
            (
                "Workspace assistant",
                &[
                    ("Space", "Mark tracks, tag groups, or history batches"),
                    ("F3", "Attach marked items and open chat"),
                    ("F8", "Open or close workspace chat from any screen"),
                    ("F7", "Open the assistant’s prepared review"),
                ],
            ),
            (
                "Lists and trees",
                &[
                    ("↑↓ / j/k", "Move through rows"),
                    ("Ctrl+d / Ctrl+u", "Move down or up half a page"),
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
                    ("Ctrl+W / Ctrl+Backspace", "Delete previous word"),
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
        if let Some(query) = help.search.as_ref().map(|input| input.value().trim())
            && !query.is_empty()
        {
            lines = filter_help(lines, &query.to_lowercase());
            if lines.is_empty() {
                lines.push(Line::styled("No matching shortcuts", theme.muted));
            }
        }
        let paragraph = Paragraph::new(lines)
            .style(theme.text)
            .wrap(Wrap { trim: true });
        let content_height =
            u16::try_from(paragraph.line_count(inner.width.saturating_sub(1))).unwrap_or(u16::MAX);
        help.scroll = help.scroll.min(content_height.saturating_sub(inner.height));
        let offset = help.scroll;
        ratcn::runtime::Ratcn::<u16, u16>::new().render(frame, inner, &offset, &palette, |ctx| {
            let viewport = ratcn::ScrollArea::new(content_height)
                .scroll(|offset| *offset, |offset| offset)
                .content({
                    let paragraph = paragraph.clone();
                    move |ctx| ctx.paint_widget(paragraph, ctx.area())
                });
            ctx.component("shortcut-list", viewport, inner);
        });
        let controls = if let Some(input) = &help.search {
            let [prompt, footer] = components::split_footer(controls, 1);
            frame.render_widget(
                input.widget(Span::styled(" Find / ", theme.accent), theme),
                prompt,
            );
            footer
        } else {
            controls
        };
        let hints = if help.search.is_some() {
            "↑↓ Scroll  ·  Ctrl+d/u  ·  PgUp/PgDn  ·  Esc Clear search"
        } else {
            "/ Search  ·  ↑↓ Scroll  ·  Ctrl+d/u  ·  PgUp/PgDn  ·  Esc/? Close"
        };
        frame.render_widget(Paragraph::new(hints).style(theme.muted), controls);
        if assistant_overlay {
            draw_workspace_assistant(frame, assistant, theme);
        }
        return inner.height;
    }
    if assistant_overlay {
        draw_workspace_assistant(frame, assistant, theme);
    }
    apply_height.unwrap_or(height)
}

fn draw_workspace_assistant(frame: &mut Frame, assistant: &crate::assistant::Panel, theme: &Theme) {
    let area = frame.area();
    let horizontal_margin = area.width.saturating_sub(96) / 2;
    let vertical_margin = area.height / 6;
    let area = area.inner(ratatui::layout::Margin {
        horizontal: horizontal_margin,
        vertical: vertical_margin,
    });
    frame.render_widget(ratatui::widgets::Clear, area);
    assistant.draw(frame, area, theme);
    assistant.draw_question(frame, theme);
}

fn help_row(keys: &str, action: &str, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{keys:<15}"), theme.accent),
        Span::raw("  "),
        Span::raw(action.to_owned()),
    ])
}

fn filter_help<'a>(lines: Vec<Line<'a>>, query: &str) -> Vec<Line<'a>> {
    let matches = |line: &Line<'_>| line.to_string().to_lowercase().contains(query);
    let mut filtered = Vec::new();
    for group in lines.split(|line| line.width() == 0) {
        let Some((heading, rows)) = group.split_first() else {
            continue;
        };
        let heading_matches = matches(heading);
        let rows: Vec<_> = rows
            .iter()
            .filter(|row| heading_matches || matches(row))
            .cloned()
            .collect();
        if heading_matches || !rows.is_empty() {
            if !filtered.is_empty() {
                filtered.push(Line::raw(""));
            }
            filtered.push(heading.clone());
            filtered.extend(rows);
        }
    }
    filtered
}
