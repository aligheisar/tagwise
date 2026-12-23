use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};

use crate::{list, theme::Theme};

pub enum Edit<T> {
    Pending,
    Confirm(T),
    Cancel,
}

#[derive(Clone)]
pub enum InputKind {
    Text,
    Integer,
    Number,
}

#[derive(Clone)]
pub struct TextInput {
    value: String,
    kind: InputKind,
}

impl TextInput {
    pub fn new(value: String, kind: InputKind) -> Self {
        Self { value, kind }
    }

    pub fn key(&mut self, key: KeyCode) -> Edit<&str> {
        match key {
            KeyCode::Esc => return Edit::Cancel,
            KeyCode::Enter => return Edit::Confirm(&self.value),
            KeyCode::Char(c) if key != crate::shortcuts::DELETE_WORD && !self.accepts(c) => {}
            key => edit_text(&mut self.value, key),
        }
        Edit::Pending
    }

    fn accepts(&self, c: char) -> bool {
        match self.kind {
            InputKind::Text => true,
            InputKind::Integer => c.is_ascii_digit() || (c == '-' && self.value.is_empty()),
            InputKind::Number => c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'),
        }
    }

    pub fn span(&self, theme: &Theme) -> Span<'static> {
        Span::styled(format!("{}▏", self.value.escape_debug()), theme.accent)
    }
}

pub fn cycle_choice<'a, T: PartialEq>(
    choices: &'a [T],
    current: Option<&T>,
    backwards: bool,
) -> Option<&'a T> {
    let position = choices.iter().position(|choice| Some(choice) == current);
    match (backwards, position) {
        (true, Some(index)) if index > 0 => choices.get(index - 1),
        (true, _) => choices.last(),
        (false, Some(index)) => choices.get(index + 1).or_else(|| choices.first()),
        (false, None) => choices.first(),
    }
}

pub struct MultiSelect<T> {
    cursor: usize,
    selected: Vec<T>,
}

impl<T: Clone + PartialEq> MultiSelect<T> {
    pub fn new(selected: Vec<T>) -> Self {
        Self {
            cursor: 0,
            selected,
        }
    }

    pub fn key(&mut self, key: KeyCode, choices: &[T]) -> Edit<&[T]> {
        if let Some(cursor) = list::navigate(self.cursor, key, choices.len()) {
            self.cursor = cursor;
        } else {
            match key {
                KeyCode::Esc => return Edit::Cancel,
                KeyCode::Enter => return Edit::Confirm(&self.selected),
                KeyCode::Char(' ') => {
                    if let Some(choice) = choices.get(self.cursor) {
                        if let Some(index) = self.selected.iter().position(|value| value == choice)
                        {
                            self.selected.remove(index);
                        } else {
                            self.selected.push(choice.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        Edit::Pending
    }

    pub fn view(
        &self,
        choices: &[T],
        height: usize,
        theme: &Theme,
        label: impl Fn(&T) -> String,
    ) -> impl Iterator<Item = Line<'static>> {
        list::visible(choices, self.cursor, height).map(move |(index, choice)| {
            theme.list_row(
                0,
                index == self.cursor,
                [checkbox(
                    self.selected.contains(choice),
                    label(choice),
                    theme,
                )],
            )
        })
    }
}

pub fn checkbox(checked: bool, label: String, theme: &Theme) -> Span<'static> {
    let marker = if checked { "x" } else { " " };
    let style = if checked { theme.success } else { theme.text };
    Span::styled(format!("[{marker}] {label}"), style)
}

pub fn edit_text(value: &mut String, key: KeyCode) {
    match key {
        KeyCode::Backspace => {
            value.pop();
        }
        KeyCode::Delete => value.clear(),
        crate::shortcuts::DELETE_WORD => {
            let without_space = value.trim_end_matches(char::is_whitespace);
            let remaining = without_space.trim_end_matches(|c: char| !c.is_whitespace());
            value.truncate(remaining.len());
        }
        KeyCode::Char(character) => value.push(character),
        _ => {}
    }
}

pub fn input_line(label: &str, value: &str, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(label.to_owned(), theme.accent),
        Span::styled(value.escape_debug().to_string(), theme.text),
    ])
}

pub fn confirmation(prompt: String, detail: Option<&str>, theme: &Theme) -> Text<'static> {
    let mut lines = vec![Line::styled(prompt, theme.warning)];
    if let Some(detail) = detail {
        lines.extend([Line::default(), Line::styled(detail.to_owned(), theme.text)]);
    }
    Text::from(lines)
}

pub enum Status {
    Muted,
    Working,
    Success,
    Error,
}

impl Status {
    pub fn style(&self, theme: &Theme) -> ratatui::style::Style {
        match self {
            Self::Muted => theme.muted,
            Self::Working => theme.warning,
            Self::Success => theme.success,
            Self::Error => theme.danger,
        }
    }

    pub fn line(&self, label: impl Into<String>, theme: &Theme) -> Line<'static> {
        Line::styled(label.into(), self.style(theme))
    }
}

pub fn inspector<'a>(mut details: Text<'a>, theme: &Theme) -> ratatui::widgets::Paragraph<'a> {
    if let Some(first) = details.lines.first_mut() {
        *first = std::mem::take(first).patch_style(theme.heading);
    }
    ratatui::widgets::Paragraph::new(details)
        .style(theme.text)
        .block(theme.panel(" Inspector "))
        .wrap(ratatui::widgets::Wrap { trim: true })
}

pub struct Shortcuts(String);

impl Shortcuts {
    pub fn new(keys: &str) -> Self {
        Self(format!("{keys}  ·  ? Help"))
    }

    pub fn height(&self, width: u16) -> u16 {
        self.0
            .chars()
            .count()
            .div_ceil(usize::from(width).max(1))
            .min(3) as u16
    }

    pub fn footer(&self, theme: &Theme) -> ratatui::widgets::Paragraph<'_> {
        ratatui::widgets::Paragraph::new(self.0.as_str())
            .style(theme.muted)
            .wrap(ratatui::widgets::Wrap { trim: true })
    }

    pub fn help(&self, details: &str, theme: &Theme) -> ratatui::widgets::Paragraph<'static> {
        ratatui::widgets::Paragraph::new(format!("{}\n\n{details}", self.0))
            .style(theme.text)
            .block(theme.panel(" Keyboard shortcuts "))
            .wrap(ratatui::widgets::Wrap { trim: true })
    }
}

pub fn progress(
    title: impl Into<String>,
    status: Status,
    details: impl IntoIterator<Item = String>,
    theme: &Theme,
) -> Text<'static> {
    Text::from(
        std::iter::once(status.line(title, theme))
            .chain(
                details
                    .into_iter()
                    .map(|line| Line::styled(line, theme.text)),
            )
            .collect::<Vec<_>>(),
    )
}

pub fn progress_meter(ratio: f64, theme: &Theme) -> ratatui::widgets::Gauge<'static> {
    ratatui::widgets::Gauge::default()
        .gauge_style(theme.accent)
        .ratio(ratio)
}
