pub mod modal;

use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier},
    text::{Line, Span, Text},
    widgets::{Block, Paragraph},
};

use crate::{
    list,
    shortcuts::{DELETE_WORD, NEXT_WORD, PREVIOUS_WORD},
    theme::Theme,
};

/// Keep literal punctuation while making control sequences safe to display.
pub fn display_text(value: &str) -> String {
    let mut display = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\'' | '"' | '\\' => display.push(character),
            _ => display.extend(character.escape_debug()),
        }
    }
    display
}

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

    pub fn ratcn_state(&self) -> ratcn::InputState {
        ratcn::InputState::from_editor(self.editor())
    }

    fn editor(&self) -> ratcn::text_edit::Editor<'static> {
        use ratcn::text_edit::{CursorMove, Editor};

        let mut editor = Editor::new(vec![display_text(&self.value)]);
        let column = display_text(&self.value[..self.cursor]).chars().count();
        editor.move_cursor(CursorMove::Jump(
            0,
            u16::try_from(column).unwrap_or(u16::MAX),
        ));
        editor
    }

    pub fn text_area(&self, theme: &Theme) -> ratcn::TextAreaWidget<'static> {
        let state = ratcn::TextAreaState::from_editor(self.editor());
        let palette = theme.ratcn();
        ratcn::TextAreaWidget::new(&state)
            .focused(true)
            .style(ratcn::TextAreaStyle {
                foreground: palette.secondary_foreground,
                focused_background: palette.secondary,
                ..ratcn::TextAreaStyle::from_theme(&palette)
            })
    }

    pub fn widget<'a>(&self, prefix: Span<'a>, theme: &Theme) -> ratcn::InputWidget<'a> {
        ratcn::InputWidget::new(&self.ratcn_state())
            .themed(&theme.ratcn())
            .prefix(prefix)
            .focused(true)
    }

    pub fn field(&self, theme: &Theme) -> ratcn::InputWidget<'static> {
        let palette = theme.ratcn();
        self.widget(Span::raw(""), theme).style(ratcn::InputStyle {
            foreground: palette.secondary_foreground,
            focused_background: palette.secondary,
            ..ratcn::InputStyle::from_theme(&palette)
        })
    }

    pub fn line(&self, prefix: Span<'static>, theme: &Theme) -> Line<'static> {
        Line::from_iter(std::iter::once(prefix).chain(self.spans(theme)))
    }

    pub fn spans(&self, theme: &Theme) -> [Span<'static>; 4] {
        let display = Span::raw(display_text(&self.value));
        let cursor = display_text(&self.value[..self.cursor]).len();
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

/// Draw the frame and return the space available for its child widgets.
pub fn draw_panel(frame: &mut Frame, area: Rect, panel: Block<'_>) -> Rect {
    let inner = panel.inner(area);
    frame.render_widget(panel, area);
    inner
}

/// Reserve rows at the bottom of a panel for controls or status.
pub fn split_footer(area: Rect, height: u16) -> [Rect; 2] {
    Layout::vertical([Constraint::Min(0), Constraint::Length(height)]).areas(area)
}

/// Clamp a top-relative scroll offset to the rendered paragraph.
pub fn clamp_scroll(paragraph: &Paragraph<'_>, area: Rect, offset: u16) -> u16 {
    let bottom = paragraph
        .line_count(area.width)
        .saturating_sub(area.height.into());
    usize::from(offset).min(bottom) as u16
}

pub fn field_row(
    field: &str,
    value: Option<&str>,
    draft: Option<(bool, &TextInput)>,
    depth: usize,
    selected: bool,
    theme: &Theme,
) -> Line<'static> {
    let mut row = Vec::new();
    match draft {
        Some((true, input)) => row.extend(input.spans(theme)),
        _ => row.push(Span::styled(display_text(field), theme.folder)),
    }
    if let Some(value) = value {
        row.push(Span::raw("  "));
        match draft {
            Some((false, input)) => row.extend(input.spans(theme)),
            _ => row.push(Span::styled(display_text(value), theme.text)),
        }
    }
    theme.list_row(depth, selected, row)
}

/// Render visible list entries with a shared selection marker and indentation.
pub fn selectable_rows<T, C>(
    entries: impl Iterator<Item = (usize, T)>,
    selected: Option<usize>,
    depth: usize,
    theme: &Theme,
    mut content: impl FnMut(T) -> C,
) -> impl Iterator<Item = Line<'static>>
where
    C: IntoIterator<Item = Span<'static>>,
{
    entries.map(move |(index, item)| theme.list_row(depth, selected == Some(index), content(item)))
}

/// Tracks the highlighted item in an autocomplete list.
#[derive(Clone, Default)]
pub struct Autocomplete {
    index: usize,
}

impl Autocomplete {
    pub fn reset(&mut self) {
        self.index = 0;
    }

    pub fn navigation_key(key: crossterm::event::KeyEvent, typing: bool) -> KeyCode {
        use crossterm::event::KeyModifiers;
        match (typing, key.modifiers, key.code) {
            (true, KeyModifiers::CONTROL, KeyCode::Char('n')) => KeyCode::Down,
            (true, KeyModifiers::CONTROL, KeyCode::Char('p')) => KeyCode::Up,
            _ => key.code,
        }
    }

    pub fn navigate(&mut self, key: KeyCode, len: usize, wrap: bool) -> bool {
        if len == 0 {
            return false;
        }
        let index = self.index.min(len - 1);
        self.index = match key {
            KeyCode::Up if wrap && index == 0 => len - 1,
            KeyCode::Down if wrap && index == len - 1 => 0,
            KeyCode::Up => index.saturating_sub(1),
            KeyCode::Down => (index + 1).min(len - 1),
            _ => return false,
        };
        true
    }

    pub fn selected<'a, T>(&self, items: &'a [T]) -> Option<&'a T> {
        items.get(self.index.min(items.len().saturating_sub(1)))
    }

    pub fn rows<T>(
        &self,
        items: &[T],
        height: usize,
        depth: usize,
        theme: &Theme,
        label: impl Fn(&T) -> Span<'static>,
    ) -> Vec<Line<'static>> {
        let selected = self.index.min(items.len().saturating_sub(1));
        list::visible(items, selected, height)
            .map(|(index, item)| {
                if index == selected {
                    let background = theme.background.bg.filter(|color| *color != Color::Reset);
                    Line::from_iter([
                        Span::raw(format!("> {}", "  ".repeat(depth))),
                        Span::raw(label(item).content),
                    ])
                    .style(
                        theme
                            .accent
                            .bg(theme.accent.fg.unwrap_or(Color::LightCyan))
                            .fg(background.unwrap_or(Color::Black)),
                    )
                } else {
                    theme.list_row(depth, false, [label(item)])
                }
            })
            .collect()
    }
}

/// A find prompt that can be shared by screens with selectable rows.
pub struct Search {
    input: TextInput,
    no_match: bool,
}

impl Search {
    pub fn new() -> Self {
        Self {
            input: TextInput::new(String::new(), InputKind::Text),
            no_match: false,
        }
    }

    /// Return true when the prompt should close.
    pub fn key(&mut self, key: KeyCode, find: impl FnOnce(&SearchQuery) -> bool) -> bool {
        let previous = self.input.value().to_owned();
        match self.input.key(key) {
            Edit::Cancel => true,
            Edit::Confirm(value) => {
                let value = value.trim();
                if value.is_empty()
                    || find(&SearchQuery {
                        text: value.to_lowercase(),
                        backward: false,
                    })
                {
                    return true;
                }
                self.no_match = true;
                false
            }
            Edit::Pending => {
                if self.input.value() != previous {
                    self.no_match = false;
                }
                false
            }
        }
    }

    pub fn query(&self) -> Option<SearchQuery> {
        let value = self.input.value().trim();
        (!value.is_empty()).then(|| SearchQuery {
            text: value.to_lowercase(),
            backward: false,
        })
    }

    pub fn widget(&self, theme: &Theme) -> ratcn::InputWidget<'static> {
        let input = self
            .input
            .widget(Span::styled(" Find / ", theme.accent), theme);
        if self.no_match {
            input.suffix(Span::styled("  No matches", theme.warning))
        } else {
            input
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct SearchQuery {
    text: String,
    backward: bool,
}

impl SearchQuery {
    pub fn matches(&self, fields: &[&str]) -> bool {
        fields
            .iter()
            .any(|field| field.to_lowercase().contains(&self.text))
    }

    pub fn set_backward(&mut self, backward: bool) {
        self.backward = backward;
    }

    pub fn highlight(&self, text: &mut Text<'static>, theme: &Theme) {
        for line in &mut text.lines {
            let label = line.to_string();
            if !label.starts_with('>') && self.matches(&[&label]) {
                line.style = line.style.patch(theme.search_match);
            }
        }
    }

    pub fn filter_text(
        &self,
        mut text: Text<'static>,
        height: u16,
        theme: &Theme,
    ) -> Text<'static> {
        text.lines.retain(|line| self.matches(&[&line.to_string()]));
        if text.lines.is_empty() {
            text.lines.push(Line::styled("No matches", theme.warning));
        }
        text.lines.truncate(usize::from(height));
        text
    }

    pub fn find(
        &self,
        cursor: usize,
        len: usize,
        matches: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        let start = cursor.saturating_add(1).min(len);
        if self.backward {
            let split = cursor.min(len);
            (0..split)
                .rev()
                .chain((split..len).rev())
                .find(|&index| matches(index))
        } else {
            (start..len).chain(0..start).find(|&index| matches(index))
        }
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
    ordered: bool,
}

impl<T: Clone + PartialEq> MultiSelect<T> {
    pub fn new(selected: Vec<T>) -> Self {
        Self {
            cursor: 0,
            selected,
            ordered: true,
        }
    }

    pub fn single(choices: &[T], selected: Option<&T>) -> Self {
        Self {
            cursor: choices
                .iter()
                .position(|choice| Some(choice) == selected)
                .unwrap_or_default(),
            selected: selected.cloned().into_iter().collect(),
            ordered: false,
        }
    }

    pub fn single_key(&mut self, key: KeyCode, choices: &[T]) -> Edit<T> {
        if let Some(cursor) = list::navigate_choices(self.cursor, key, choices.len()) {
            self.cursor = cursor;
        } else {
            match key {
                KeyCode::Esc => return Edit::Cancel,
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if let Some(choice) = choices.get(self.cursor) {
                        return Edit::Confirm(choice.clone());
                    }
                }
                _ => {}
            }
        }
        Edit::Pending
    }

    pub fn key(&mut self, key: KeyCode, choices: &[T]) -> Edit<&[T]> {
        if let Some(cursor) = list::navigate_choices(self.cursor, key, choices.len()) {
            self.cursor = cursor;
        } else {
            match key {
                KeyCode::Esc => return Edit::Cancel,
                KeyCode::Enter => return Edit::Confirm(&self.selected),
                KeyCode::Char(' ') => {
                    let choice = self
                        .rows(choices)
                        .get(self.cursor)
                        .map(|choice| (*choice).clone());
                    if let Some(choice) = choice {
                        if self.cursor < self.selected.len() {
                            self.selected.remove(self.cursor);
                            if let Some(index) =
                                self.rows(choices).iter().position(|row| **row == choice)
                            {
                                self.cursor = index;
                            }
                        } else {
                            self.cursor = self.selected.len();
                            self.selected.push(choice);
                        }
                    }
                }
                KeyCode::Char('J' | 'K') if self.cursor < self.selected.len() => {
                    let destination = if key == KeyCode::Char('K') {
                        self.cursor.saturating_sub(1)
                    } else {
                        (self.cursor + 1).min(self.selected.len() - 1)
                    };
                    self.selected.swap(self.cursor, destination);
                    self.cursor = destination;
                }
                _ => {}
            }
        }
        Edit::Pending
    }

    fn rows<'a>(&'a self, choices: &'a [T]) -> Vec<&'a T> {
        if !self.ordered {
            return choices.iter().collect();
        }
        self.selected
            .iter()
            .chain(
                choices
                    .iter()
                    .filter(|choice| !self.selected.contains(choice)),
            )
            .collect()
    }

    pub fn find(&mut self, query: &SearchQuery, choices: &[T], label: impl Fn(&T) -> &str) -> bool {
        let choices = self.rows(choices);
        let found = query.find(self.cursor, choices.len(), |index| {
            query.matches(&[label(choices[index])])
        });
        if let Some(index) = found {
            self.cursor = index;
        }
        found.is_some()
    }

    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        choices: &[T],
        theme: &Theme,
        label: impl Fn(&T) -> String,
    ) {
        if !self.ordered && area.height >= 4 {
            let labels: Vec<_> = choices.iter().map(&label).collect();
            let options: Vec<_> = labels.iter().map(String::as_str).collect();
            let selected = choices
                .iter()
                .position(|choice| self.selected.contains(choice));
            let first = (self.cursor + 1).saturating_sub(usize::from(area.height - 3));
            frame.render_widget(
                ratcn::SelectWidget::new(selected.map(|index| options[index]))
                    .placeholder("Choose a value")
                    .options(&options)
                    .open(true)
                    .focused(true)
                    .focused_item(Some(self.cursor))
                    .selected_item(selected)
                    .first_item(first)
                    .style(theme.select_style()),
                area,
            );
            return;
        }
        let rows = self.rows(choices);
        let style = theme.checkbox_style();
        for (y, (index, choice)) in
            (area.y..area.bottom()).zip(list::visible(&rows, self.cursor, usize::from(area.height)))
        {
            let selected = index == self.cursor;
            let row = Rect {
                y,
                height: 1,
                ..area
            };
            let [marker, item] =
                Layout::horizontal([Constraint::Length(2), Constraint::Min(0)]).areas(row);
            let line = theme.list_row(0, selected, []);
            frame
                .buffer_mut()
                .set_style(row, theme.background.patch(line.style));
            frame.render_widget(Paragraph::new(line), marker);
            frame.render_widget(
                ratcn::CheckboxWidget::new(&label(choice), self.selected.contains(*choice))
                    .checked_marker(checkbox_marker(true))
                    .unchecked_marker(checkbox_marker(false))
                    .style(style)
                    .focused(selected),
                item,
            );
        }
    }

    pub fn view(
        &self,
        choices: &[T],
        height: usize,
        theme: &Theme,
        label: impl Fn(&T) -> String,
    ) -> Vec<Line<'static>> {
        let choices = self.rows(choices);
        selectable_rows(
            list::visible(&choices, self.cursor, height),
            Some(self.cursor),
            0,
            theme,
            move |choice| {
                [checkbox(
                    self.selected.contains(*choice),
                    label(choice),
                    theme,
                )]
            },
        )
        .collect()
    }
}

pub fn checkbox_marker(checked: bool) -> &'static str {
    if checked { "[x]" } else { "[ ]" }
}

pub fn checkbox(checked: bool, label: String, theme: &Theme) -> Span<'static> {
    let marker = checkbox_marker(checked);
    let style = if checked { theme.success } else { theme.text };
    Span::styled(format!("{marker} {label}"), style)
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
    Warning,
    Error,
}

impl Status {
    pub fn style(&self, theme: &Theme) -> ratatui::style::Style {
        match self {
            Self::Muted => theme.muted,
            Self::Working | Self::Warning => theme.warning,
            Self::Success => theme.success,
            Self::Error => theme.danger,
        }
    }

    pub fn line(&self, label: impl Into<String>, theme: &Theme) -> Line<'static> {
        Line::styled(label.into(), self.style(theme))
    }
}

pub fn inspector<'a>(mut details: Text<'a>, theme: &Theme) -> ratatui::widgets::Paragraph<'a> {
    if let Some(first) = details
        .lines
        .first_mut()
        .filter(|line| line.spans.len() == 1)
    {
        *first = std::mem::take(first).patch_style(theme.heading);
    }
    ratatui::widgets::Paragraph::new(details)
        .style(theme.text)
        .block(theme.panel(" Inspector "))
        .wrap(ratatui::widgets::Wrap { trim: true })
}

pub fn inspector_tags(tags: &tagwise_app::domain::Tags, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (key, values) in tags {
        if key.eq_ignore_ascii_case("lyrics") {
            lines.push(Line::from(theme.key_label("Lyrics")));
            lines.extend(Text::raw(inspector_lyrics(values)).lines);
            continue;
        }
        lines.push(Line::from_iter(
            theme.key_value(display_text(key), display_text(&values.join(", "))),
        ));
    }
    lines
}

pub fn inspector_lyrics(values: &[String]) -> String {
    let lyrics = values
        .join("\n\n")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut display = String::new();
    for character in lyrics.chars() {
        match character {
            '\n' => display.push('\n'),
            '\t' => display.push_str("    "),
            character if character.is_control() => display.extend(character.escape_debug()),
            character => display.push(character),
        }
    }
    display
}

pub fn scrollable_inspector(
    details: Text<'static>,
    theme: &Theme,
    area: ratatui::layout::Rect,
    scroll: &std::cell::Cell<u16>,
) -> ratatui::widgets::Paragraph<'static> {
    let paragraph = inspector(details, theme);
    if scroll.get() == 0 {
        return paragraph;
    }
    let width = theme.panel(" Inspector ").inner(area).width;
    // line_count includes the panel's vertical borders and takes the inner width.
    let offset =
        clamp_scroll(&paragraph, Rect { width, ..area }, scroll.get()).min(u16::MAX - area.height);
    scroll.set(offset);
    paragraph.scroll((offset, 0))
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

pub fn draw_progress(
    frame: &mut Frame,
    area: Rect,
    ratio: f64,
    label: Option<&str>,
    theme: &Theme,
) {
    if area.is_empty() {
        return;
    }
    let palette = theme.ratcn();
    let ratio = if ratio.is_nan() {
        0.0
    } else {
        ratio.clamp(0.0, 1.0)
    };
    let percentage = format!("{:.0}%", ratio * 100.0);
    let max_label_width = area.width.saturating_sub(2).min(area.width / 2);
    let label = label
        .filter(|label| Line::raw(*label).width() <= usize::from(max_label_width))
        .unwrap_or(&percentage);
    let label_width = (Line::raw(label).width() as u16).min(max_label_width);
    let [bar, value] = Layout::horizontal([Constraint::Min(1), Constraint::Length(label_width)])
        .spacing(1)
        .areas(area);
    frame.render_widget(
        ratcn::ProgressWidget::new(ratio).style(ratcn::ProgressStyle {
            track: palette.secondary,
            ..ratcn::ProgressStyle::from_theme(&palette)
        }),
        bar,
    );
    frame.render_widget(Paragraph::new(label).style(theme.text), value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_shows_the_percentage_when_the_status_label_does_not_fit() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut terminal = Terminal::new(TestBackend::new(20, 1)).unwrap();
        terminal
            .draw(|frame| {
                draw_progress(
                    frame,
                    frame.area(),
                    0.5,
                    Some("Generating proposals · 50%"),
                    &Theme::default(),
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(17, 0)].symbol(), "5");
        assert_eq!(buffer[(19, 0)].symbol(), "%");
        assert_eq!(buffer[(0, 0)].symbol(), "█");
        assert_eq!(buffer[(15, 0)].symbol(), " ");
    }

    #[test]
    fn inspector_scroll_reaches_the_end_of_a_wrapped_property() {
        use ratatui::{buffer::Buffer, layout::Rect, widgets::Widget};
        use std::cell::Cell;

        let area = Rect::new(0, 0, 12, 4);
        let theme = Theme::default();
        let scroll = Cell::new(u16::MAX);
        let mut buffer = Buffer::empty(area);
        scrollable_inspector(
            Text::from("Lyrics: first second third finale"),
            &theme,
            area,
            &scroll,
        )
        .render(area, &mut buffer);

        assert_eq!(scroll.get(), 3);
        let last_line: String = (1..11).map(|x| buffer[(x, 2)].symbol()).collect();
        assert_eq!(last_line.trim(), "finale");
    }

    #[test]
    fn search_wraps_and_keeps_the_prompt_open_when_no_row_matches() {
        let mut search = Search::new();
        assert!(!search.key(KeyCode::Char('É'), |_| unreachable!()));
        assert!(!search.key(KeyCode::Enter, |_| false));
        assert!(search.no_match);
        assert!(search.key(KeyCode::Enter, |query| {
            let rows = ["Étude", "Overture"];
            assert_eq!(
                query.find(1, rows.len(), |index| query.matches(&[rows[index]])),
                Some(0)
            );
            true
        }));
        assert!(search.key(KeyCode::Esc, |_| unreachable!()));
    }

    #[test]
    fn repeat_search_wraps_in_both_directions() {
        let mut query = SearchQuery {
            text: "track".into(),
            backward: false,
        };
        let matches = |index| index == 0 || index == 2 || index == 4;
        assert_eq!(query.find(2, 5, matches), Some(4));
        assert_eq!(query.find(4, 5, matches), Some(0));
        query.set_backward(true);
        assert_eq!(query.find(2, 5, matches), Some(0));
        assert_eq!(query.find(0, 5, matches), Some(4));
    }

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
    fn text_input_displays_literal_punctuation_and_escapes_control_characters() {
        use ratatui::{buffer::Buffer, widgets::Widget};
        let theme = Theme::default();
        let value = "It's \"a/b\\c\"\t";
        let expected = r#"It's "a/b\c"\t"#;
        let mut input = TextInput::new(String::new(), InputKind::Text);
        for character in value.chars() {
            input.key(KeyCode::Char(character));
        }
        assert_eq!(input.value(), value);
        input.key(KeyCode::Left);
        let spans = input.spans(&theme);
        assert_eq!(spans[1].content, "\\");
        assert_eq!(Line::from_iter(spans).to_string().trim_end(), expected);
        let state = input.ratcn_state();
        assert_eq!(state.value(), expected);
        assert_eq!(state.cursor(), expected.len() - 2);

        let area = Rect::new(0, 0, 30, 1);
        let mut buffer = Buffer::empty(area);
        input.field(&theme).render(area, &mut buffer);
        let row: String = (0..area.width).map(|x| buffer[(x, 0)].symbol()).collect();
        assert_eq!(row.trim_end(), expected);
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
