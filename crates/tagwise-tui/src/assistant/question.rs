use crate::{
    components::{self, Edit, InputKind, TextInput},
    list,
    theme::Theme,
};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    text::{Line, Span, Text},
    widgets::{Paragraph, Wrap},
};
use std::cell::Cell;
use tagwise_app::Question;

pub(super) struct Dialog {
    text: String,
    question: Question,
    cursor: usize,
    input: Option<TextInput>,
    scroll: Cell<u16>,
}

impl Dialog {
    pub fn new(text: String, question: Question) -> Self {
        let input = question
            .choices
            .is_empty()
            .then(|| TextInput::new(String::new(), InputKind::Text));
        Self {
            text,
            question,
            cursor: 0,
            input,
            scroll: Cell::new(0),
        }
    }

    pub fn key(&mut self, key: KeyCode) -> Edit<String> {
        match key {
            KeyCode::PageUp => {
                self.scroll.set(self.scroll.get().saturating_sub(3));
                return Edit::Pending;
            }
            KeyCode::PageDown => {
                self.scroll.set(self.scroll.get().saturating_add(3));
                return Edit::Pending;
            }
            _ => {}
        }
        if let Some(input) = &mut self.input {
            return match input.key(key) {
                Edit::Confirm(text) if !text.trim().is_empty() && text.len() <= 4000 => {
                    Edit::Confirm(text.trim().to_owned())
                }
                Edit::Cancel if !self.question.choices.is_empty() => {
                    self.input = None;
                    Edit::Pending
                }
                Edit::Cancel => Edit::Cancel,
                _ => Edit::Pending,
            };
        }
        let choices = &self.question.choices;
        let size = choices.len() + usize::from(self.question.allow_other);
        if let Some(cursor) = list::navigate(self.cursor, key, size) {
            self.cursor = cursor;
        } else if choices.len() == 2 && choices[0] == "Yes" && choices[1] == "No" {
            match key {
                KeyCode::Char('y' | 'Y') => return Edit::Confirm("Yes".into()),
                KeyCode::Char('n' | 'N') => return Edit::Confirm("No".into()),
                _ => {}
            }
        }
        match key {
            KeyCode::Esc => Edit::Cancel,
            KeyCode::Enter if self.cursor < choices.len() => {
                Edit::Confirm(choices[self.cursor].clone())
            }
            KeyCode::Enter => {
                self.input = Some(TextInput::new(String::new(), InputKind::Text));
                Edit::Pending
            }
            _ => Edit::Pending,
        }
    }

    pub fn draw(&self, frame: &mut Frame, theme: &Theme) {
        let area = frame.area();
        let options = self.question.choices.len() + usize::from(self.question.allow_other);
        let inner = components::modal::panel(
            frame,
            area,
            76,
            12 + options as u16,
            " Assistant question ",
            theme.assistant_surface,
            theme,
        );
        let option_rows = if self.input.is_some() {
            1
        } else {
            options as u16
        };
        let [prompt, controls, footer] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(option_rows.min(inner.height.saturating_sub(2))),
            Constraint::Length(1),
        ])
        .areas(inner);
        let text = Paragraph::new(Text::from(super::markdown::render(&self.text, theme)))
            .wrap(Wrap { trim: true });
        self.scroll
            .set(components::clamp_scroll(&text, prompt, self.scroll.get()));
        frame.render_widget(text.scroll((self.scroll.get(), 0)), prompt);
        if let Some(input) = &self.input {
            frame.render_widget(
                input
                    .field(theme)
                    .prefix(Span::styled("Answer  ", theme.accent)),
                controls,
            );
        } else {
            let mut labels: Vec<_> = self.question.choices.iter().map(String::as_str).collect();
            if self.question.allow_other {
                labels.push("Other…");
            }
            let palette = theme.ratcn();
            let labels: Vec<_> = labels
                .into_iter()
                .map(|label| Text::raw(label.to_owned()))
                .collect();
            let start = (self.cursor + 1).saturating_sub(usize::from(controls.height));
            frame.render_widget(
                ratcn::ListWidget::new(&labels[start..])
                    .first_item(start)
                    .focused_item(Some(self.cursor))
                    .focused(true)
                    .style(ratcn::ListStyle {
                        background: palette.surface,
                        focused_background: palette.surface,
                        focused_foreground: palette.secondary_foreground,
                        focused_row_background: palette.secondary,
                        ..ratcn::ListStyle::from_theme(&palette)
                    }),
                controls,
            );
        }
        frame.render_widget(
            Paragraph::new(Line::styled(
                "Enter Answer · Esc Dismiss · PgUp/PgDn Scroll",
                theme.muted,
            )),
            footer,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_confirmation_or_option_with_keyboard() {
        let mut yes_no = Dialog::new(
            "Continue?".into(),
            Question {
                choices: vec!["Yes".into(), "No".into()],
                allow_other: false,
            },
        );
        assert!(matches!(yes_no.key(KeyCode::Char('n')), Edit::Confirm(text) if text == "No"));

        let mut options = Dialog::new(
            "Which tag?".into(),
            Question {
                choices: vec!["Artist".into(), "Album artist".into()],
                allow_other: true,
            },
        );
        assert!(matches!(options.key(KeyCode::Down), Edit::Pending));
        assert!(
            matches!(options.key(KeyCode::Enter), Edit::Confirm(text) if text == "Album artist")
        );
        options.key(KeyCode::Down);
        assert!(matches!(options.key(KeyCode::Enter), Edit::Pending));
        options.key(KeyCode::Char('x'));
        assert!(matches!(options.key(KeyCode::Enter), Edit::Confirm(text) if text == "x"));
    }

    #[test]
    fn free_text_dialog_dismisses_without_answer() {
        let mut dialog = Dialog::new("Which title?".into(), Question::default());
        assert!(matches!(dialog.key(KeyCode::Enter), Edit::Pending));
        assert!(matches!(dialog.key(KeyCode::Esc), Edit::Cancel));
    }
}
