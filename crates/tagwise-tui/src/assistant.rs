pub(crate) mod markdown;
mod question;

use crate::{
    components::{Autocomplete, Edit, InputKind, TextInput, draw_panel},
    theme::Theme,
};
use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    text::{Line, Span, Text},
    widgets::{Paragraph, Wrap},
};
use std::{
    sync::mpsc::{self, Receiver},
    time::Instant,
};
use tagwise_app::{
    App, AssistantContext, AssistantEvent as Event, AssistantPermission, Cancel, Question,
    ToolActivity, Turn, Version,
};

const WORKING: &str = "Working…";

pub const COMMAND_MENU_SHORTCUTS: &str =
    "↑↓/Ctrl+N/P Select  ·  Enter Run  ·  Tab Complete  ·  Esc Dismiss";

const COMMANDS: [(&str, &str); 8] = [
    ("/clear", "Start a fresh conversation"),
    ("/detach", "Remove attached workspace items"),
    ("/help", "Show chat commands"),
    ("/exit", "Close the assistant"),
    ("/latest", "Jump to the newest message"),
    ("/next", "Focus the next proposal flagged by the assistant"),
    ("/permission", "Choose assistant access"),
    ("/question", "Reopen the latest unanswered question"),
];

const PERMISSIONS: [(AssistantPermission, &str); 3] = [
    (AssistantPermission::Read, "Read · Inspect only"),
    (
        AssistantPermission::Review,
        "Review · Prepare and review proposals",
    ),
    (
        AssistantPermission::Full,
        "Full · Apply changes and manage libraries",
    ),
];

pub struct Panel {
    pub focused: bool,
    pub visible: bool,
    prompt: TextInput,
    command_selection: Autocomplete,
    suggestions_dismissed: bool,
    turn: Option<(Cancel, Receiver<Event>)>,
    transcript: Vec<Turn>,
    tools: Vec<ToolActivity>,
    turn_tools: std::collections::BTreeMap<i64, Vec<ToolActivity>>,
    streaming: String,
    status: String,
    started_at: Option<Instant>,
    scroll: std::cell::Cell<usize>,
    area: std::cell::Cell<Rect>,
    page: std::cell::Cell<usize>,
    pending: Option<String>,
    failed: bool,
    command_help: bool,
    pub focus_proposal: Option<String>,
    attention: Vec<(String, String)>,
    attention_index: usize,
    attention_turn: Option<i64>,
    batch: String,
    question: Option<question::Dialog>,
    seen_question: Option<i64>,
    permission_picker: Option<usize>,
    workspace: Option<AssistantContext>,
    pub workspace_batch: Option<(String, String)>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            focused: false,
            visible: false,
            prompt: TextInput::new(String::new(), InputKind::Text),
            command_selection: Autocomplete::default(),
            suggestions_dismissed: false,
            turn: None,
            transcript: Vec::new(),
            tools: Vec::new(),
            turn_tools: Default::default(),
            streaming: String::new(),
            status: String::new(),
            started_at: None,
            scroll: Default::default(),
            area: Default::default(),
            page: std::cell::Cell::new(1),
            pending: None,
            failed: false,
            command_help: false,
            focus_proposal: None,
            attention: Vec::new(),
            attention_index: 0,
            attention_turn: None,
            batch: String::new(),
            question: None,
            seen_question: None,
            permission_picker: None,
            workspace: None,
            workspace_batch: None,
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some((cancel, _)) = &self.turn {
            cancel.cancel();
        }
    }
}

impl Panel {
    pub fn open_workspace(&mut self, mut context: AssistantContext) {
        if let Some(previous) = self
            .workspace
            .as_mut()
            .filter(|previous| previous.library == context.library)
        {
            previous.references.append(&mut context.references);
            let mut seen = std::collections::HashSet::new();
            previous
                .references
                .retain(|reference| seen.insert(reference.clone()));
            context.references = std::mem::take(&mut previous.references);
        }
        if self
            .workspace
            .as_ref()
            .is_some_and(|previous| previous.library != context.library)
        {
            self.transcript.clear();
            self.question = None;
            self.seen_question = None;
            self.turn_tools.clear();
            self.workspace_batch = None;
            self.pending = None;
            self.prompt = TextInput::new(String::new(), InputKind::Text);
            self.status.clear();
        }
        self.workspace = Some(context);
        self.visible = true;
        self.focused = true;
        self.sync_question();
    }

    pub fn workspace_key(&mut self, event: KeyEvent, app: &mut App) {
        if let Some(down) = crate::shortcuts::half_page_direction(event) {
            if !self.question_open() {
                self.scroll_half_page(down);
            }
            return;
        }
        let key = self.navigation_key(event);
        let mut version = Version {
            revision: 0,
            generation: 0,
            turn: None,
        };
        if let Err(error) = self.key(key, app, String::new(), &mut version, None) {
            self.status.clear();
            crate::notifications::error(format!("{error:#}"));
        }
    }

    pub fn sync_workspace_library(&mut self, library: Option<String>) {
        if let Some(context) = &mut self.workspace {
            context.library = library;
            context.references.clear();
        }
    }

    pub fn running(&self) -> bool {
        self.turn.is_some()
    }

    pub fn load(&mut self, app: &App, batch: &str, version: Version) {
        self.transcript = match app.conversation(batch, version.turn, 24) {
            Ok(transcript) => transcript,
            Err(error) => {
                crate::notifications::error(format!(
                    "Could not load assistant conversation: {error:#}"
                ));
                Vec::new()
            }
        };
        if self.batch != batch
            || self.attention_turn != version.turn
            || !self
                .transcript
                .iter()
                .any(|turn| Some(turn.id) == self.attention_turn)
        {
            self.attention.clear();
        }
        if self.batch != batch {
            self.question = None;
            self.seen_question = None;
        }
        batch.clone_into(&mut self.batch);
        self.sync_question();
        self.scroll.set(0);
        self.command_help = false;
    }

    pub fn sync_question(&mut self) {
        let question = self.transcript.last().and_then(|turn| {
            Question::from_outcome(&turn.outcome).map(|question| (turn, question))
        });
        if let Some((turn, question)) = question {
            if self.visible && self.seen_question != Some(turn.id) {
                self.seen_question = Some(turn.id);
                self.question = Some(question::Dialog::new(turn.reply.clone(), question));
            }
        } else {
            self.seen_question = None;
            self.question = None;
        }
    }

    pub fn question_open(&self) -> bool {
        self.visible && (self.question.is_some() || self.permission_picker.is_some())
    }

    pub fn draw_question(&self, frame: &mut Frame, theme: &Theme) {
        if !self.visible {
            return;
        }
        if let Some(cursor) = self.permission_picker {
            let inner = crate::components::modal::panel(
                frame,
                frame.area(),
                54,
                7,
                " Assistant access ",
                theme.assistant_surface,
                theme,
            );
            let [choices, footer] = crate::components::split_footer(inner, 1);
            let rows = crate::components::selectable_rows(
                crate::list::visible(&PERMISSIONS, cursor, usize::from(choices.height)),
                Some(cursor),
                0,
                theme,
                |(_, label)| [Span::raw(*label)],
            )
            .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(Text::from(rows)), choices);
            frame.render_widget(
                Paragraph::new("Enter Save · Esc Cancel").style(theme.muted),
                footer,
            );
        } else if let Some(question) = &self.question {
            question.draw(frame, theme);
        }
    }

    fn suggestions(&self) -> Vec<(&'static str, &'static str)> {
        let input = self.prompt.value().trim_start();
        let Some(query) = input.strip_prefix('/') else {
            return Vec::new();
        };
        if self.suggestions_dismissed || COMMANDS.iter().any(|(name, _)| *name == input) {
            return Vec::new();
        }
        let query = query.to_ascii_lowercase();
        COMMANDS
            .into_iter()
            .filter(|(name, _)| {
                name[1..].contains(&query) && (*name != "/detach" || self.workspace.is_some())
            })
            .collect()
    }

    pub fn suggesting_commands(&self) -> bool {
        !self.suggestions().is_empty()
    }

    pub fn navigation_key(&self, event: KeyEvent) -> KeyCode {
        crate::shortcuts::word_editing_key(event)
            .unwrap_or_else(|| Autocomplete::navigation_key(event, self.suggesting_commands()))
    }

    fn handle_command_menu_key(&mut self, key: KeyCode) -> bool {
        let matches = self.suggestions();
        if matches.is_empty() {
            return false;
        }
        if self.command_selection.navigate(key, matches.len(), true) {
            return true;
        }
        match key {
            KeyCode::Esc => self.suggestions_dismissed = true,
            KeyCode::Tab | KeyCode::Enter => {
                if let Some((name, _)) = self.command_selection.selected(&matches) {
                    self.prompt = TextInput::new((*name).into(), InputKind::Text);
                }
                // Enter submits the completed command through the regular prompt path.
                return key == KeyCode::Tab;
            }
            _ => return false,
        }
        true
    }

    pub fn key(
        &mut self,
        key: KeyCode,
        app: &mut App,
        batch: String,
        version: &mut Version,
        focus: Option<String>,
    ) -> Result<()> {
        if let Some(cursor) = self.permission_picker {
            match key {
                KeyCode::Esc => self.permission_picker = None,
                KeyCode::Enter => {
                    let permission = PERMISSIONS[cursor].0;
                    app.set_assistant_permission(permission)?;
                    self.status = format!("Assistant access: {}", permission.label());
                    self.failed = false;
                    self.permission_picker = None;
                }
                _ => {
                    self.permission_picker =
                        crate::list::navigate(cursor, key, PERMISSIONS.len()).or(Some(cursor))
                }
            }
            return Ok(());
        }
        let answer = if let Some(question) = self.question.as_mut() {
            match question.key(key) {
                Edit::Cancel => {
                    self.question = None;
                    return Ok(());
                }
                Edit::Pending => return Ok(()),
                Edit::Confirm(text) => Some(text),
            }
        } else {
            None
        };
        if answer.is_none() && !self.running() && self.handle_command_menu_key(key) {
            return Ok(());
        }
        match if answer.is_some() {
            KeyCode::Enter
        } else {
            key
        } {
            KeyCode::Esc => {
                self.visible = false;
                self.focused = false;
                return Ok(());
            }
            KeyCode::Tab => {
                self.focused = false;
                return Ok(());
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                self.scroll_history(key == KeyCode::PageUp, self.page.get());
                return Ok(());
            }
            KeyCode::F(4) => {
                if let Some((cancel, _)) = &self.turn {
                    cancel.cancel();
                    self.status = "Cancelling…".into();
                }
                return Ok(());
            }
            _ => {}
        }
        if self.running() {
            return Ok(());
        }
        let previous = self.prompt.value().to_owned();
        let input = match answer {
            Some(answer) => Some(format!("Answer to your question: {answer}")),
            None => match self.prompt.key(key) {
                Edit::Confirm(text) => Some(text.to_owned()),
                _ => None,
            },
        };
        if let Some(instruction) = input {
            let instruction = instruction.trim().to_owned();
            if instruction.is_empty() {
                return Ok(());
            }
            if instruction.starts_with('/') {
                self.command(app, &batch, version, &instruction)?;
                self.prompt = TextInput::new(String::new(), InputKind::Text);
                self.suggestions_dismissed = false;
                self.command_selection.reset();
                return Ok(());
            }
            let pending = instruction.clone();
            let turn = if let Some(context) = &mut self.workspace {
                let turn =
                    app.start_workspace_turn(context.clone(), &self.transcript, instruction)?;
                context.references.clear();
                turn
            } else {
                app.start_assistant_turn(batch, *version, instruction, focus)?
            };
            self.command_help = false;
            self.turn = Some(turn);
            self.question = None;
            self.pending = Some(pending);
            self.tools.clear();
            self.failed = false;
            self.status = WORKING.into();
            self.started_at = Some(Instant::now());

            self.prompt = TextInput::new(String::new(), InputKind::Text);
            self.streaming.clear();
            self.scroll.set(0);
        }
        if self.prompt.value() != previous {
            self.command_selection.reset();
            self.suggestions_dismissed = false;
        }
        Ok(())
    }

    fn command(
        &mut self,
        app: &mut App,
        batch: &str,
        version: &mut Version,
        command: &str,
    ) -> Result<()> {
        if command == "/permission" {
            let current = app.assistant_permission()?;
            self.permission_picker = PERMISSIONS
                .iter()
                .position(|(permission, _)| *permission == current);
            return Ok(());
        }
        match command {
            "/exit" => {
                self.visible = false;
                self.focused = false;
            }
            "/clear" => {
                if self.workspace.is_some() {
                    self.workspace_batch = None;
                } else {
                    *version = app.clear_conversation(batch, *version)?;
                }
                self.transcript.clear();
                self.question = None;
                self.seen_question = None;
                self.turn_tools.clear();
                self.attention.clear();
                self.tools.clear();
                self.pending = None;
                self.streaming.clear();
                self.command_help = false;
                self.failed = false;
                self.scroll.set(0);
                self.status = "Started a fresh conversation".into();
            }
            "/detach" if let Some(context) = &mut self.workspace => {
                context.references.clear();
                self.status = "Attachments removed".into();
            }
            "/help" => {
                self.command_help = true;
                self.scroll.set(0);
            }
            "/latest" => {
                self.command_help = false;
                self.scroll.set(0);
            }
            "/question" => {
                self.seen_question = None;
                self.sync_question();
                if self.question.is_none() {
                    self.status = "No unanswered question".into();
                }
            }
            "/next" => {
                self.command_help = false;
                self.failed = false;
                self.scroll.set(0);
                if self.attention.is_empty() {
                    self.status = "No proposals flagged for attention".into();
                } else {
                    self.attention_index = (self.attention_index + 1) % self.attention.len();
                    let (id, reason) = &self.attention[self.attention_index];
                    self.focus_proposal = Some(id.clone());
                    self.status = format!(
                        "Attention {}/{} · {reason}",
                        self.attention_index + 1,
                        self.attention.len()
                    );
                }
            }
            _ => {
                self.command_help = true;
                self.status.clear();
                crate::notifications::error("Unknown chat command");
                self.scroll.set(0);
            }
        }
        Ok(())
    }

    pub fn poll(&mut self) -> bool {
        let Some((_, receiver)) = &self.turn else {
            return false;
        };
        loop {
            match receiver.try_recv() {
                Ok(Event::Text(text)) => {
                    if self.streaming.len() < 12_000 {
                        self.streaming.push_str(&text);
                    }
                }
                Ok(Event::Tool(tool)) => {
                    self.streaming.clear();
                    self.tools.push(tool);
                }
                Ok(Event::WorkspaceDone(result)) => {
                    self.turn = None;
                    self.streaming.clear();
                    self.failed = result.is_err();
                    match result {
                        Ok(reply) => {
                            let id = self.transcript.last().map_or(1, |turn| turn.id + 1);
                            self.turn_tools.insert(id, std::mem::take(&mut self.tools));
                            if self.transcript.len() == 24 {
                                self.turn_tools.remove(&self.transcript.remove(0).id);
                            }
                            self.transcript.push(Turn {
                                id,
                                instruction: self.pending.take().unwrap_or_default(),
                                reply: reply.text,
                                outcome: reply.outcome,
                                revision: None,
                            });
                            if reply.batch.is_some() {
                                self.workspace_batch = reply.batch;
                            }
                            self.status.clear();
                            self.sync_question();
                        }
                        Err(error) => {
                            self.status.clear();
                            crate::notifications::error(format!("{error:#}"));
                        }
                    }
                    return true;
                }
                Ok(Event::Done(result)) => {
                    self.turn = None;
                    self.streaming.clear();
                    self.focus_proposal = result
                        .as_ref()
                        .ok()
                        .and_then(|outcome| outcome.focus.clone());
                    self.failed = result.is_err();
                    if !self.failed {
                        self.pending = None;
                        if let Some(id) = result
                            .as_ref()
                            .ok()
                            .and_then(|outcome| outcome.version.turn)
                        {
                            self.turn_tools.insert(id, std::mem::take(&mut self.tools));
                            if self.turn_tools.len() > 24 {
                                self.turn_tools.pop_first();
                            }
                        }
                    }
                    if let Ok(outcome) = &result {
                        self.attention.clone_from(&outcome.attention);
                        self.attention_turn = outcome.version.turn;
                        self.attention_index = self
                            .focus_proposal
                            .as_ref()
                            .and_then(|id| self.attention.iter().position(|(item, _)| item == id))
                            .unwrap_or(self.attention.len().saturating_sub(1));
                    }
                    self.status = match result {
                        Ok(outcome) if outcome.changes > 0 => format!(
                            "Revision {} · {} changed proposals",
                            outcome.version.revision, outcome.changes
                        ),
                        Ok(_) => String::new(),
                        Err(error) => {
                            crate::notifications::error(format!("{error:#}"));
                            String::new()
                        }
                    };
                    if let Some((id, reason)) = self.attention.get(self.attention_index)
                        && self.focus_proposal.as_ref() == Some(id)
                    {
                        if !self.status.is_empty() {
                            self.status.push_str(" · ");
                        }
                        self.status.push_str(&format!(
                            "Attention {}/{} · {reason}",
                            self.attention_index + 1,
                            self.attention.len()
                        ));
                    }
                    return true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.turn = None;
                    self.failed = true;
                    self.status.clear();
                    crate::notifications::error("Assistant worker stopped");
                    return true;
                }
                Err(mpsc::TryRecvError::Empty) => return false,
            }
        }
    }

    pub fn clear_area(&self) {
        self.area.set(Rect::default());
    }

    pub fn mouse_scroll(&self, event: MouseEvent) -> bool {
        if !self
            .area
            .get()
            .contains(Position::new(event.column, event.row))
        {
            return false;
        }
        match event.kind {
            MouseEventKind::ScrollUp => self.scroll_history(true, 3),
            MouseEventKind::ScrollDown => self.scroll_history(false, 3),
            _ => return false,
        }
        true
    }

    pub fn scroll_half_page(&self, down: bool) {
        self.scroll_history(!down, (self.page.get() / 2).max(1));
    }

    fn scroll_history(&self, up: bool, rows: usize) {
        let scroll = self.scroll.get();
        self.scroll.set(if up {
            scroll.saturating_add(rows)
        } else {
            scroll.saturating_sub(rows)
        });
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        self.area.set(area);
        let title = if self.workspace.is_some() {
            " Workspace assistant "
        } else {
            " Assistant "
        };
        let inner = draw_panel(
            frame,
            area,
            theme.panel(title).style(theme.assistant_surface),
        );

        let composing = self.focused && !self.running();
        let matches = if composing {
            self.suggestions()
        } else {
            Vec::new()
        };
        let palette_open = !matches.is_empty() && inner.height >= 6;
        let composer_height = if palette_open {
            // Reserve two border rows, the prompt, and the divider before the results.
            4 + u16::try_from(matches.len())
                .unwrap_or(u16::MAX)
                .min(inner.height - 5)
        } else {
            u16::from(composing)
        };
        let attachment_count = self
            .workspace
            .as_ref()
            .map_or(0, |context| context.references.len());
        let [history, status, attachments, composer] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(u16::from(!self.status.is_empty())),
            Constraint::Length(u16::from(attachment_count > 0)),
            Constraint::Length(composer_height),
        ])
        .areas(inner);

        let mut lines = Vec::new();
        for turn in &self.transcript {
            message(&mut lines, "You", &turn.instruction, theme);
            if let Some(tools) = self.turn_tools.get(&turn.id) {
                tool_rows(&mut lines, tools, theme);
            }
            let question = Question::from_outcome(&turn.outcome);
            let reply = question.as_ref().map_or_else(
                || turn.reply.clone(),
                |question| question.context(&turn.reply),
            );
            message(
                &mut lines,
                if question.is_some() {
                    "Question"
                } else {
                    "Assistant"
                },
                &reply,
                theme,
            );
        }
        if let Some(instruction) = &self.pending {
            message(&mut lines, "You", instruction, theme);
            tool_rows(&mut lines, &self.tools, theme);
        }
        if !self.streaming.is_empty() {
            message(&mut lines, "Assistant", &self.streaming, theme);
        }
        if self.command_help {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::styled("Chat commands", theme.heading));
            lines.extend(
                COMMANDS
                    .into_iter()
                    .filter(|(name, _)| *name != "/detach" || self.workspace.is_some())
                    .map(|(name, description)| Line::from(format!("{name:<8} {description}"))),
            );
        }
        if lines.is_empty() {
            lines.push(Line::styled(
                if self.workspace.is_some() {
                    "Ask about your library or request a change. Type /help for commands."
                } else {
                    "Ask about the proposals in this review. Type /help for commands."
                },
                theme.muted,
            ));
        }
        let transcript = Paragraph::new(Text::from(lines))
            .style(theme.assistant_surface)
            .wrap(Wrap { trim: false });
        let height = usize::from(history.height);
        let bottom = transcript.line_count(history.width).saturating_sub(height);
        let scroll = self.scroll.get().min(bottom);
        self.scroll.set(scroll);
        self.page.set(height.saturating_sub(1).max(1));
        frame.render_widget(
            transcript.scroll(((bottom - scroll).min(u16::MAX as usize) as u16, 0)),
            history,
        );

        let style = if self.failed {
            theme.warning
        } else {
            theme.muted
        };
        let status_line = if self.status == WORKING
            && let Some(start) = self.started_at
        {
            let step = (start.elapsed().as_millis() / 100) % 14;
            let head = step as usize;
            Line::from_iter(WORKING.chars().enumerate().map(|(index, character)| {
                let style = match head.abs_diff(index) {
                    0 => theme.accent,
                    1 => theme.text,
                    _ => theme.muted,
                };
                Span::styled(character.to_string(), style)
            }))
        } else {
            Line::styled(self.status.escape_debug().to_string(), style)
        };
        frame.render_widget(Paragraph::new(status_line), status);
        if attachment_count > 0 {
            frame.render_widget(
                Paragraph::new(format!("{attachment_count} attached · /detach to remove"))
                    .style(theme.accent),
                attachments,
            );
        }
        if palette_open {
            let items: Vec<_> = matches
                .iter()
                .map(|&(name, description)| {
                    ratcn::CommandPaletteItem::new(name, format!("{name:<8} {description}"))
                })
                .collect();
            let state = self.prompt.ratcn_state();
            let mut palette = theme.ratcn();
            palette.field = palette.surface;
            frame.render_widget(
                ratcn::CommandPaletteWidget::new(&items, &state)
                    .style(ratcn::CommandPaletteStyle {
                        border_style: ratcn::BorderStyle::Single,
                        focused_row_foreground: palette.secondary_foreground,
                        focused_row_background: palette.secondary,
                        ..ratcn::CommandPaletteStyle::from_theme(&palette)
                    })
                    .filter(false)
                    .focused(true)
                    .focused_item(
                        self.command_selection
                            .selected(&matches)
                            .map(|(name, _)| name),
                    ),
                composer,
            );
        } else if let Some((name, description)) = self.command_selection.selected(&matches) {
            frame.render_widget(
                self.prompt
                    .widget(Span::styled("> ", theme.accent), theme)
                    .suffix(Span::styled(format!("  {name} {description}"), theme.muted)),
                composer,
            );
        } else if composing {
            let mut palette = theme.ratcn();
            palette.field = palette.surface;
            frame.render_widget(
                self.prompt
                    .widget(Span::styled("> ", theme.accent), theme)
                    .themed(&palette),
                composer,
            );
        }
    }
}

fn tool_rows(lines: &mut Vec<Line<'static>>, tools: &[ToolActivity], theme: &Theme) {
    if tools.is_empty() {
        return;
    }
    if !lines.is_empty() {
        lines.push(Line::default());
    }
    lines.push(Line::styled("Tool activity", theme.muted));
    lines.extend(tools.iter().map(|tool| {
        let style = if tool.failed {
            theme.warning
        } else {
            theme.accent
        };
        Line::from(vec![
            Span::styled(if tool.failed { "  ! " } else { "  › " }, style),
            Span::styled(tool.label, style),
            Span::styled(format!("  ·  {}", tool.detail), theme.muted),
        ])
    }));
}

fn message(lines: &mut Vec<Line<'static>>, speaker: &'static str, text: &str, theme: &Theme) {
    if !lines.is_empty() {
        lines.push(Line::default());
    }
    lines.push(Line::styled(speaker, theme.accent));
    if speaker == "You" {
        lines.extend(
            text.lines()
                .map(|line| Line::from(crate::components::display_text(line))),
        );
    } else {
        lines.extend(markdown::render(text, theme));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn permission_picker_saves_only_when_confirmed() {
        let mut app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        let mut panel = Panel::default();
        panel.visible = true;
        panel.focused = true;
        let mut version = Version {
            revision: 0,
            generation: 0,
            turn: None,
        };

        for (key, expected) in [
            (KeyCode::Esc, AssistantPermission::Review),
            (KeyCode::Enter, AssistantPermission::Full),
        ] {
            panel.prompt = TextInput::new("/mission".into(), InputKind::Text);
            panel
                .key(KeyCode::Enter, &mut app, String::new(), &mut version, None)
                .unwrap();
            assert_eq!(panel.permission_picker, Some(1));
            assert!(panel.prompt.value().is_empty());
            assert!(panel.question_open());
            panel
                .key(KeyCode::Down, &mut app, String::new(), &mut version, None)
                .unwrap();
            panel
                .key(key, &mut app, String::new(), &mut version, None)
                .unwrap();
            assert!(!panel.question_open());
            assert_eq!(app.assistant_permission().unwrap(), expected);
        }
    }

    #[test]
    fn composer_supports_shared_word_editing_shortcuts() {
        use crossterm::event::KeyModifiers;

        let mut panel = Panel::default();
        for character in "first second third".chars() {
            panel.prompt.key(KeyCode::Char(character));
        }
        for code in [
            KeyCode::Left,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Char('w'),
        ] {
            let key = panel.navigation_key(KeyEvent::new(code, KeyModifiers::CONTROL));
            panel.prompt.key(key);
        }
        assert_eq!(panel.prompt.value(), "first third");
        let key = panel.navigation_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL));
        panel.prompt.key(key);
        assert_eq!(panel.prompt.value(), "third");
    }

    #[test]
    fn slash_completion_moves_to_a_command_and_fills_the_prompt() {
        use crossterm::event::KeyModifiers;

        let mut panel = Panel::default();
        panel.prompt.key(KeyCode::Char('/'));
        assert_eq!(panel.suggestions().len(), COMMANDS.len() - 1);
        let next = panel.navigation_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert!(panel.handle_command_menu_key(next));
        assert!(panel.handle_command_menu_key(KeyCode::Tab));
        assert_eq!(panel.prompt.value(), "/help");
        assert!(!panel.suggesting_commands());

        panel.prompt = TextInput::new("/EAR".into(), InputKind::Text);
        assert!(panel.handle_command_menu_key(KeyCode::Tab));
        assert_eq!(panel.prompt.value(), "/clear");
    }

    #[test]
    fn slash_menu_displays_the_remaining_match_after_typing() {
        let mut panel = Panel::default();
        panel.focused = true;
        panel.prompt.key(KeyCode::Char('/'));
        let mut terminal = Terminal::new(TestBackend::new(72, 14)).unwrap();
        let theme = Theme::default();
        let mut draw = |panel: &Panel| {
            terminal
                .draw(|frame| panel.draw(frame, frame.area(), &theme))
                .unwrap();
            terminal.backend().to_string()
        };
        let all_commands = draw(&panel);
        assert!(all_commands.contains("/clear"));
        assert!(all_commands.contains("Show chat commands"));

        panel.prompt.key(KeyCode::Char('c'));
        let filtered = draw(&panel);
        assert!(filtered.contains("/clear"));
        assert!(!filtered.contains("Show chat commands"));

        panel.prompt = TextInput::new("/ear".into(), InputKind::Text);
        let filtered = draw(&panel);
        assert!(filtered.contains("/clear"));
        assert!(!filtered.contains("Show chat commands"));
    }

    #[test]
    fn question_dialog_opens_when_chat_is_visible_and_can_be_reopened() {
        let mut panel = Panel::default();
        panel.transcript.push(Turn {
            id: 1,
            instruction: "Review artist".into(),
            reply: "**Keep** the existing artist?".into(),
            outcome: r#"clarification:{"choices":["Yes","No"],"allow_other":false}"#.into(),
            revision: None,
        });
        panel.sync_question();
        assert!(!panel.question_open());
        panel.visible = true;
        panel.sync_question();
        assert!(panel.question_open());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| panel.draw_question(frame, &Theme::default()))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Keep the existing artist?"));
        assert!(screen.contains("Yes"));
        assert!(screen.contains("No"));
        let mut app = crate::test_app(rusqlite::Connection::open_in_memory().unwrap());
        let mut version = Version {
            revision: 0,
            generation: 1,
            turn: Some(1),
        };
        panel
            .key(KeyCode::Esc, &mut app, "batch".into(), &mut version, None)
            .unwrap();
        assert!(!panel.question_open());
        assert!(panel.visible);
        panel
            .command(&mut app, "batch", &mut version, "/question")
            .unwrap();
        assert!(panel.question_open());
    }

    #[test]
    fn next_cycles_through_flagged_proposals_without_amending_review() {
        let mut panel = Panel::default();
        panel.attention.extend([
            ("p1".into(), "Check artist".into()),
            ("p2".into(), "Check album".into()),
        ]);
        let mut app = crate::test_app(rusqlite::Connection::open_in_memory().unwrap());
        let original = Version {
            revision: 1,
            generation: 1,
            turn: Some(1),
        };
        let mut version = original;
        panel
            .command(&mut app, "batch", &mut version, "/next")
            .unwrap();
        assert_eq!(panel.focus_proposal.as_deref(), Some("p2"));
        assert_eq!(panel.status, "Attention 2/2 · Check album");
        panel
            .command(&mut app, "batch", &mut version, "/next")
            .unwrap();
        assert_eq!(panel.focus_proposal.as_deref(), Some("p1"));
        assert_eq!(version, original);
    }

    #[test]
    fn tool_activity_has_distinct_rows_and_marks_failed_calls() {
        let theme = Theme::default();
        let mut lines = Vec::new();
        tool_rows(
            &mut lines,
            &[
                ToolActivity {
                    label: "Preview bulk selection",
                    detail: "88 proposals across 88 files".into(),
                    failed: false,
                },
                ToolActivity {
                    label: "Set review decisions",
                    detail: "Arguments rejected · retrying".into(),
                    failed: true,
                },
            ],
            &theme,
        );
        assert_eq!(
            lines[1].to_string(),
            "  › Preview bulk selection  ·  88 proposals across 88 files"
        );
        assert_eq!(lines[2].spans[0].style, theme.warning);
        assert!(lines[2].to_string().contains("Arguments rejected"));
    }

    #[test]
    fn history_scroll_keeps_the_composer_visible() {
        let mut panel = Panel::default();
        panel.focused = true;
        panel.prompt = TextInput::new(
            format!("{} final input", "long ".repeat(20)),
            InputKind::Text,
        );
        panel.transcript.push(Turn {
            id: 1,
            instruction: "First question".into(),
            reply: format!("{} Last answer", "A long wrapped reply. ".repeat(12)),
            outcome: "completed".into(),
            revision: None,
        });
        let mut terminal = Terminal::new(TestBackend::new(36, 9)).unwrap();
        let theme = Theme::default();
        let mut draw = || {
            terminal
                .draw(|frame| panel.draw(frame, frame.area(), &theme))
                .unwrap();
            terminal.backend().to_string()
        };
        let latest = draw();
        assert!(latest.contains("Last answer"));
        assert!(latest.contains("final input"));
        let wheel = |kind, column, row| MouseEvent {
            kind,
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(!panel.mouse_scroll(wheel(MouseEventKind::ScrollUp, 36, 3)));
        for _ in 0..15 {
            assert!(panel.mouse_scroll(wheel(MouseEventKind::ScrollUp, 10, 3)));
        }
        let oldest = draw();
        assert!(oldest.contains("First question"));
        assert!(oldest.contains("final input"));
        for _ in 0..15 {
            assert!(panel.mouse_scroll(wheel(MouseEventKind::ScrollDown, 10, 3)));
        }
        assert!(draw().contains("Last answer"));
    }
}
