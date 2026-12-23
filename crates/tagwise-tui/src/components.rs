use crossterm::event::KeyCode;
use ratatui::{
    style::Modifier,
    text::{Line, Span, Text},
};

use crate::{
    list,
    shortcuts::{DELETE_WORD, NEXT_WORD, PREVIOUS_WORD},
    theme::Theme,
};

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
    cursor: usize,
}

impl TextInput {
    pub fn new(value: String, kind: InputKind) -> Self {
        let cursor = value.len();
        Self {
            value,
            kind,
            cursor,
        }
    }

    pub fn key(&mut self, key: KeyCode) -> Edit<&str> {
        match key {
            KeyCode::Esc => return Edit::Cancel,
            KeyCode::Enter => return Edit::Confirm(&self.value),
            key => self.edit(key),
        }
        Edit::Pending
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    fn edit(&mut self, key: KeyCode) {
        match key {
            KeyCode::Left => {
                self.cursor = self
                    .value
                    .floor_char_boundary(self.cursor.saturating_sub(1))
            }
            KeyCode::Right => {
                self.cursor = self
                    .value
                    .ceil_char_boundary((self.cursor + 1).min(self.value.len()))
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.value.len(),
            KeyCode::Backspace => {
                let start = self
                    .value
                    .floor_char_boundary(self.cursor.saturating_sub(1));
                self.value.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Delete => {
                self.value.clear();
                self.cursor = 0;
            }
            PREVIOUS_WORD => self.cursor = self.previous_word(),
            NEXT_WORD => {
                let after = &self.value[self.cursor..];
                let remaining = after.trim_start_matches(|c: char| !c.is_whitespace());
                self.cursor = self.value.len() - remaining.trim_start().len();
            }
            DELETE_WORD => {
                let start = self.previous_word();
                self.value.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Char(character) if self.accepts(character) => {
                self.value.insert(self.cursor, character);
                self.cursor += character.len_utf8();
            }
            _ => {}
        }
    }

    fn previous_word(&self) -> usize {
        self.value[..self.cursor]
            .trim_end()
            .trim_end_matches(|c: char| !c.is_whitespace())
            .len()
    }

    fn accepts(&self, c: char) -> bool {
        match self.kind {
            InputKind::Text => true,
            InputKind::Integer => {
                (c.is_ascii_digit() && (self.cursor > 0 || !self.value.starts_with('-')))
                    || (c == '-' && self.cursor == 0 && !self.value.starts_with('-'))
            }
            InputKind::Number => c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'),
        }
    }

    pub fn spans(&self, theme: &Theme) -> [Span<'static>; 4] {
        let display = Span::raw(self.value.escape_debug().to_string());
        let cursor: usize = self.value[..self.cursor]
            .escape_debug()
            .map(char::len_utf8)
            .sum();
        let mut start = 0;
        for grapheme in display.styled_graphemes(theme.accent) {
            let end = start + grapheme.symbol.len();
            if end > cursor {
                return [
                    Span::styled(display.content[..start].to_owned(), theme.accent),
                    Span::styled(
                        grapheme.symbol.to_owned(),
                        theme.accent.add_modifier(Modifier::REVERSED),
                    ),
                    Span::styled(display.content[end..].to_owned(), theme.accent),
                    Span::raw(" "),
                ];
            }
            start = end;
        }
        [
            display.style(theme.accent),
            Span::styled("▏", theme.accent),
            Span::raw(""),
            Span::raw(""),
        ]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_rendering_keeps_text_and_width_fixed() {
        let theme = Theme::default();
        let mut input = TextInput::new("a界e\u{301}\t".into(), InputKind::Text);
        let at_end = Line::from_iter(input.spans(&theme));
        for _ in 0..5 {
            input.key(KeyCode::Left);
            let spans = input.spans(&theme);
            assert!(spans[1].style.add_modifier.contains(Modifier::REVERSED));
            let line = Line::from_iter(spans);
            assert_eq!(line.width(), at_end.width());
            assert_eq!(line.to_string(), r"a界e\u{301}\t ");
        }
    }

    #[test]
    fn cursor_moves_and_edits_across_multibyte_characters() {
        let mut input = TextInput::new("aé界".into(), InputKind::Text);
        for key in [
            KeyCode::Left,
            KeyCode::Backspace,
            KeyCode::Home,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Char('é'),
            KeyCode::End,
            KeyCode::Right,
            KeyCode::Char('!'),
        ] {
            input.key(key);
        }
        assert_eq!(input.value(), "aé界!");
    }
}
