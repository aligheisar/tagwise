pub(crate) mod markdown;
mod question;

use crate::{
    components::{Autocomplete, Edit, InputKind, TextInput},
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
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    thread,
};
use tagwise_database::review_store::{self, Turn, Version};
use tagwise_llm::Cancel;
use tagwise_review::{Activity, ToolActivity};

const COMMANDS: [(&str, &str); 5] = [
    ("/clear", "Start a fresh conversation"),
    ("/help", "Show chat commands"),
    ("/latest", "Jump to the newest message"),
    ("/next", "Focus the next proposal flagged by the assistant"),
    ("/question", "Reopen the latest unanswered question"),
];

enum Event {
    Text(String),
    Tool(ToolActivity),
    Done(Result<tagwise_review::Outcome>),
}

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
    pub fn running(&self) -> bool {
        self.turn.is_some()
    }

    pub fn load(&mut self, conn: &rusqlite::Connection, batch: &str, version: Version) {
        self.transcript =
            review_store::conversation(conn, batch, version.turn, 24).unwrap_or_default();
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
            tagwise_review::Question::from_outcome(&turn.outcome).map(|question| (turn, question))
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
        self.visible && self.question.is_some()
    }

    pub fn draw_question(&self, frame: &mut Frame, theme: &Theme) {
        if self.visible
            && let Some(question) = &self.question
        {
            question.draw(frame, theme);
        }
    }

    fn suggestions(&self) -> Vec<(&'static str, &'static str)> {
        let prefix = self.prompt.value().trim_start();
        if self.suggestions_dismissed
            || !prefix.starts_with('/')
            || COMMANDS.iter().any(|(name, _)| *name == prefix)
        {
            return Vec::new();
        }
        COMMANDS
            .into_iter()
            .filter(|(name, _)| name.starts_with(prefix))
            .collect()
    }

    pub fn suggesting_commands(&self) -> bool {
        !self.suggestions().is_empty()
    }

    pub fn navigation_key(&self, event: KeyEvent) -> KeyCode {
        Autocomplete::navigation_key(event, self.suggesting_commands())
    }

    fn complete_command(&mut self, key: KeyCode) -> bool {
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
            }
            _ => return false,
        }
        true
    }

    pub fn key(
        &mut self,
        key: KeyCode,
        conn: &mut rusqlite::Connection,
        database: PathBuf,
        batch: String,
        version: &mut Version,
        focus: Option<String>,
    ) -> Result<()> {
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
        if answer.is_none() && !self.running() && self.complete_command(key) {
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
                self.command(conn, &batch, version, &instruction)?;
                self.prompt = TextInput::new(String::new(), InputKind::Text);
                self.suggestions_dismissed = false;
                self.command_selection.reset();
                return Ok(());
            }
            anyhow::ensure!(instruction.len() <= 4096, "Instruction is too long");
            self.command_help = false;
            let version = *version;
            let config = tagwise_review::load_config(conn)?;
            let provider = config.build_provider()?;
            let cancel = Cancel::default();
            let control = config.control(cancel.clone());
            let (send, receive) = mpsc::sync_channel(64);
            let pending = instruction.clone();
            thread::Builder::new()
                .name("tagwise-review-ai".into())
                .spawn(move || {
                    let result = (|| {
                        let mut conn = tagwise_database::open(database)?;
                        let input = tagwise_review::Input {
                            batch: &batch,
                            version,
                            instruction: &instruction,
                            focus: focus.as_deref(),
                        };
                        tagwise_review::run_with_activity(
                            &mut conn,
                            provider.as_ref(),
                            &config,
                            input,
                            &control,
                            |event| match event {
                                Activity::Text(text) => {
                                    let _ = send
                                        .try_send(Event::Text(text.chars().take(4000).collect()));
                                }
                                Activity::Tool(tool) => {
                                    let _ = send.send(Event::Tool(tool));
                                }
                            },
                        )
                    })();
                    let _ = send.send(Event::Done(result));
                })?;
            self.turn = Some((cancel, receive));
            self.question = None;
            self.pending = Some(pending);
            self.tools.clear();
            self.failed = false;
            self.status = "Working…".into();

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
        conn: &mut rusqlite::Connection,
        batch: &str,
        version: &mut Version,
        command: &str,
    ) -> Result<()> {
        match command {
            "/clear" => {
                *version = review_store::clear_conversation(conn, batch, *version)?;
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
                self.failed = true;
                self.status = "Unknown chat command".into();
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
                        Err(error) => format!("{error:#}"),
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
                    self.status = "Assistant worker stopped".into();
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
        let block = theme.panel(" Assistant ");
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let composing = self.focused && !self.running();
        let matches = if composing {
            self.suggestions()
        } else {
            Vec::new()
        };
        let suggestion_height = (matches.len() as u16).min(inner.height.saturating_sub(2));
        let [history, status, composer, suggestions] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(u16::from(!self.status.is_empty())),
            Constraint::Length(u16::from(composing)),
            Constraint::Length(suggestion_height),
        ])
        .areas(inner);

        let mut lines = Vec::new();
        for turn in &self.transcript {
            message(&mut lines, "You", &turn.instruction, theme);
            if let Some(tools) = self.turn_tools.get(&turn.id) {
                tool_rows(&mut lines, tools, theme);
            }
            let question = tagwise_review::Question::from_outcome(&turn.outcome);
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
                    .map(|(name, description)| Line::from(format!("{name:<8} {description}"))),
            );
        }
        if lines.is_empty() {
            lines.push(Line::styled(
                "Ask about the proposals in this review. Type /help for commands.",
                theme.muted,
            ));
        }
        let transcript = Paragraph::new(Text::from(lines))
            .style(theme.text)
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
        frame.render_widget(
            Paragraph::new(self.status.escape_debug().to_string()).style(style),
            status,
        );
        if suggestion_height > 0 {
            let rows = self.command_selection.rows(
                &matches,
                usize::from(suggestion_height),
                0,
                theme,
                |(name, description)| Span::raw(format!("{name:<8} {description}")),
            );
            frame.render_widget(
                Paragraph::new(Text::from(rows)).style(theme.text),
                suggestions,
            );
        }
        if composing {
            let input = self.prompt.spans(theme);
            let cursor_end = 2 + input[0].width() + input[1].width();
            let line = Line::from(
                [Span::styled("> ", theme.accent)]
                    .into_iter()
                    .chain(input)
                    .collect::<Vec<_>>(),
            );
            let offset = cursor_end.saturating_sub(usize::from(composer.width));
            frame.render_widget(
                Paragraph::new(line).scroll((0, offset.min(u16::MAX as usize) as u16)),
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
                .map(|line| Line::from(line.escape_debug().to_string())),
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
    fn slash_completion_moves_to_a_command_and_fills_the_prompt() {
        use crossterm::event::KeyModifiers;

        let mut panel = Panel::default();
        panel.prompt.key(KeyCode::Char('/'));
        assert_eq!(panel.suggestions().len(), COMMANDS.len());
        let next = panel.navigation_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert!(panel.complete_command(next));
        assert!(panel.complete_command(KeyCode::Tab));
        assert_eq!(panel.prompt.value(), "/help");
        assert!(!panel.suggesting_commands());

        panel.prompt = TextInput::new("/cl".into(), InputKind::Text);
        assert!(panel.complete_command(KeyCode::Enter));
        assert_eq!(panel.prompt.value(), "/clear");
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
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        let mut version = Version {
            revision: 0,
            generation: 1,
            turn: Some(1),
        };
        panel
            .key(
                KeyCode::Esc,
                &mut conn,
                PathBuf::new(),
                "batch".into(),
                &mut version,
                None,
            )
            .unwrap();
        assert!(!panel.question_open());
        assert!(panel.visible);
        panel
            .command(&mut conn, "batch", &mut version, "/question")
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
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        let original = Version {
            revision: 1,
            generation: 1,
            turn: Some(1),
        };
        let mut version = original;
        panel
            .command(&mut conn, "batch", &mut version, "/next")
            .unwrap();
        assert_eq!(panel.focus_proposal.as_deref(), Some("p2"));
        assert_eq!(panel.status, "Attention 2/2 · Check album");
        panel
            .command(&mut conn, "batch", &mut version, "/next")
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
