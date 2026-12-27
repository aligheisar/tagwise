use std::collections::BTreeMap;

use anyhow::{Context, Result};
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use tagwise_core::{ArgumentKind, ArgumentValue, ProducerArgument};

use crate::{
    components::{Edit, InputKind, MultiSelect, TextInput, checkbox, cycle_choice, field_row},
    list,
    theme::Theme,
    undo::{Direction, Undo},
};

pub struct Config {
    pub instance_id: String,
    title: String,
    fields: Vec<ProducerArgument>,
    pub values: BTreeMap<String, ArgumentValue>,
    cursor: usize,
    undo: Undo<BTreeMap<String, ArgumentValue>>,
    input: Option<TextInput>,
    choices: Option<MultiSelect<String>>,
    pub error: Option<String>,
}

impl Config {
    pub fn new(
        instance_id: String,
        title: String,
        fields: Vec<ProducerArgument>,
        mut values: BTreeMap<String, ArgumentValue>,
    ) -> Self {
        values.retain(|name, _| fields.iter().any(|field| field.name == *name));
        Self {
            instance_id,
            title,
            fields,
            values,
            cursor: 0,
            undo: Undo::default(),
            input: None,
            choices: None,
            error: None,
        }
    }

    pub fn focus_required(&mut self, name: &str) {
        if let Some(index) = self.fields.iter().position(|field| field.name == name) {
            self.cursor = index;
            self.error = Some(format!(
                "Required argument {name:?} is empty. Press Enter to edit."
            ));
        }
    }

    pub fn typing(&self) -> bool {
        self.input.is_some()
    }

    pub fn editing(&self) -> bool {
        self.input.is_some() || self.choices.is_some()
    }

    fn value<'a>(&'a self, field: &'a ProducerArgument) -> Option<&'a ArgumentValue> {
        self.values.get(&field.name).or(field.value.as_ref())
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.choices.is_some() {
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  Space Toggle  ·  Enter Confirm  ·  Esc Cancel edit"
        } else if self.editing() {
            "Enter Set value  ·  Ctrl+Backspace/Ctrl+W Delete word  ·  Delete Clear text  ·  Esc Cancel edit"
        } else {
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  Enter/Space Edit  ·  ←/→ Cycle  ·  d Reset  ·  u/R Undo/redo  ·  Esc Back"
        }
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        if let Some(editor) = &mut self.choices {
            let ArgumentKind::MultiSelect { choices } = &self.fields[self.cursor].kind else {
                unreachable!()
            };
            return editor.find(query, choices, String::as_str);
        }
        let found = query.find(self.cursor, self.fields.len(), |index| {
            query.matches(&[&self.fields[index].name])
        });
        if let Some(index) = found {
            self.cursor = index;
        }
        found.is_some()
    }

    pub fn key(&mut self, key: KeyCode) {
        if !self.editing()
            && let Some(direction) = Direction::from_key(key)
        {
            if let Some((_, values)) = self.undo.change(direction) {
                self.values = values.clone();
                self.undo.complete(direction);
                self.error = None;
            }
            return;
        }

        let can_change = matches!(
            key,
            KeyCode::Enter | KeyCode::Left | KeyCode::Right | KeyCode::Char(' ' | 'd')
        );
        let before = can_change.then(|| self.values.clone());
        self.edit_key(key);
        if let Some(before) = before {
            self.undo.record(before, self.values.clone());
        }
    }

    fn edit_key(&mut self, key: KeyCode) {
        if let Some(editor) = &mut self.choices {
            let field = &self.fields[self.cursor];
            let ArgumentKind::MultiSelect { choices } = &field.kind else {
                unreachable!()
            };
            match editor.key(key, choices) {
                Edit::Confirm(values) => {
                    self.values.insert(
                        field.name.clone(),
                        ArgumentValue::MultiSelect(values.to_vec()),
                    );
                    self.choices = None;
                    self.error = None;
                }
                Edit::Cancel => {
                    self.choices = None;
                    self.error = None;
                }
                Edit::Pending => {}
            }
            return;
        }
        if let Some(input) = &mut self.input {
            match input.key(key) {
                Edit::Cancel => {
                    self.input = None;
                    self.error = None;
                }
                Edit::Confirm(text) => {
                    let field = &self.fields[self.cursor];
                    match parse(field, text) {
                        Ok(value) => {
                            self.values.insert(field.name.clone(), value);
                            self.input = None;
                            self.error = None;
                        }
                        Err(error) => self.error = Some(error.to_string()),
                    }
                }
                Edit::Pending => {}
            }
            return;
        }

        if let Some(position) = list::navigate(self.cursor, key, self.fields.len()) {
            self.cursor = position;
            return;
        }
        let Some(field) = self.fields.get(self.cursor) else {
            return;
        };
        match key {
            KeyCode::Char('d') => {
                self.values.remove(&field.name);
                self.error = None;
            }
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => {
                let current = self.value(field);
                let value = match &field.kind {
                    ArgumentKind::Boolean => ArgumentValue::Boolean(!matches!(
                        current,
                        Some(ArgumentValue::Boolean(true))
                    )),
                    ArgumentKind::String {
                        choices: Some(choices),
                    } => {
                        let current = match current {
                            Some(ArgumentValue::String(value)) => Some(value),
                            _ => None,
                        };
                        let Some(value) = cycle_choice(choices, current, key == KeyCode::Left)
                        else {
                            return;
                        };
                        ArgumentValue::String(value.clone())
                    }
                    ArgumentKind::MultiSelect { .. } => {
                        if matches!(key, KeyCode::Enter | KeyCode::Char(' ')) {
                            let values = match current {
                                Some(ArgumentValue::MultiSelect(values)) => values.clone(),
                                _ => Vec::new(),
                            };
                            self.choices = Some(MultiSelect::new(values));
                            self.error = None;
                        }
                        return;
                    }
                    _ => {
                        if matches!(key, KeyCode::Enter | KeyCode::Char(' ')) {
                            let kind = match field.kind {
                                ArgumentKind::Integer { .. } => InputKind::Integer,
                                ArgumentKind::Number => InputKind::Number,
                                _ => InputKind::Text,
                            };
                            self.input = Some(TextInput::new(
                                current.map(display_value).unwrap_or_default(),
                                kind,
                            ));
                            self.error = None;
                        }
                        return;
                    }
                };
                self.values.insert(field.name.clone(), value);
                self.error = None;
            }
            _ => {}
        }
    }

    pub fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        let mut lines = vec![Line::styled(
            self.title.escape_debug().to_string(),
            theme.heading,
        )];
        if let Some(error) = &self.error {
            lines.push(Line::styled(error.escape_debug().to_string(), theme.danger));
        }
        let count = usize::from(height).saturating_sub(lines.len());
        if let Some(editor) = &self.choices {
            let field = &self.fields[self.cursor];
            let ArgumentKind::MultiSelect { choices } = &field.kind else {
                unreachable!()
            };
            lines.extend(editor.view(choices, count, theme, |choice| {
                choice.escape_debug().to_string()
            }));
        } else if self.fields.is_empty() {
            lines.push(Line::styled("This producer has no arguments", theme.muted));
        } else {
            for (index, field) in list::visible(&self.fields, self.cursor, count) {
                let required = if field.required { "*" } else { "" };
                let label = format!("{}{required}", field.name);
                if let Some(input) = self.input.as_ref().filter(|_| index == self.cursor) {
                    lines.push(field_row(
                        &label,
                        Some(input.value()),
                        Some((false, input)),
                        0,
                        true,
                        theme,
                    ));
                    continue;
                }
                let selected = index == self.cursor;
                let value = self.value(field);
                let mut row = match field.kind {
                    ArgumentKind::String { choices: None }
                    | ArgumentKind::Integer { .. }
                    | ArgumentKind::Number
                    | ArgumentKind::MultiSelect { .. } => {
                        let display = value.map(display_value);
                        let mut row = field_row(
                            &label,
                            Some(display.as_deref().unwrap_or("(unset)")),
                            None,
                            0,
                            selected,
                            theme,
                        );
                        if let Some(span) = row.spans.last_mut() {
                            span.style = if display.is_some() {
                                theme.accent
                            } else {
                                theme.muted
                            };
                        }
                        row
                    }
                    _ => {
                        let label = label.escape_debug().to_string();
                        let content = match value {
                            Some(ArgumentValue::Boolean(checked)) => {
                                checkbox(*checked, label, theme)
                            }
                            Some(value) => Span::styled(
                                format!("{label}: {}", display_value(value).escape_debug()),
                                theme.text,
                            ),
                            None => Span::styled(format!("{label}: (unset)"), theme.muted),
                        };
                        theme.list_row(0, selected, [content])
                    }
                };
                if field.value.is_some() && !self.values.contains_key(&field.name) {
                    row.spans.push(Span::styled(" [default]", theme.muted));
                }
                lines.push(row);
            }
        }
        Text::from(lines)
    }

    pub fn inspector(&self) -> Text<'static> {
        let Some(field) = self.fields.get(self.cursor) else {
            return Text::default();
        };
        let kind = match &field.kind {
            ArgumentKind::Number => "Number".into(),
            ArgumentKind::Boolean => "Boolean · toggle with Space".into(),
            ArgumentKind::Integer { min, max } => {
                let min = min.map_or_else(|| "none".into(), |value| value.to_string());
                let max = max.map_or_else(|| "none".into(), |value| value.to_string());
                format!("Integer · min {min} · max {max}")
            }
            ArgumentKind::String {
                choices: Some(choices),
            } => format!("Choices: {}", choices.join(", ").escape_debug()),
            ArgumentKind::String { choices: None } => "Text".into(),
            ArgumentKind::MultiSelect { .. } => "Multiple choices".into(),
        };
        let required = if field.required {
            "Required"
        } else {
            "Optional"
        };
        Text::from(format!(
            "{}\n{required} · {kind}\n{}",
            field.name.escape_debug(),
            field.description.escape_debug()
        ))
    }
}

pub fn display_value(value: &ArgumentValue) -> String {
    match value {
        ArgumentValue::Boolean(value) => value.to_string(),
        ArgumentValue::Number(value) => value.to_string(),
        ArgumentValue::Integer(value) => value.to_string(),
        ArgumentValue::String(value) => value.clone(),
        ArgumentValue::MultiSelect(values) => format!("{values:?}"),
    }
}

fn parse(field: &ProducerArgument, input: &str) -> Result<ArgumentValue> {
    let value = match field.kind {
        ArgumentKind::Number => {
            ArgumentValue::Number(serde_json::from_str(input.trim()).context("Enter a number")?)
        }
        ArgumentKind::Integer { .. } => {
            ArgumentValue::Integer(input.trim().parse().context("Enter a whole number")?)
        }
        _ => ArgumentValue::String(input.to_owned()),
    };
    let mut field = field.clone();
    field.value = Some(value.clone());
    field.validate().map_err(anyhow::Error::msg)?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separator_picker_preserves_literal_values_and_committed_edits() {
        let field = ProducerArgument {
            name: "separators".into(),
            description: String::new(),
            required: false,
            kind: ArgumentKind::MultiSelect {
                choices: [",", ";", "&", "/"].map(str::to_owned).into(),
            },
            value: Some(ArgumentValue::MultiSelect(
                [",", ";"].map(str::to_owned).into(),
            )),
        };
        let mut config = Config::new("test".into(), "Test".into(), vec![field], BTreeMap::new());
        for key in [
            KeyCode::Enter,
            KeyCode::End,
            KeyCode::Char(' '),
            KeyCode::Enter,
        ] {
            config.key(key);
        }
        let expected = ArgumentValue::MultiSelect([",", ";", "/"].map(str::to_owned).into());
        assert_eq!(config.values["separators"], expected);

        for key in [KeyCode::Enter, KeyCode::Char(' '), KeyCode::Esc] {
            config.key(key);
        }
        assert_eq!(config.values["separators"], expected);
        config.key(KeyCode::Char('d'));
        assert!(config.values.is_empty());

        config.key(KeyCode::Char('u'));
        assert_eq!(config.values["separators"], expected);
        config.key(KeyCode::Char('u'));
        assert!(config.values.is_empty());
        config.key(KeyCode::Char('R'));
        assert_eq!(config.values["separators"], expected);
        config.key(KeyCode::Char('R'));
        assert!(config.values.is_empty());
    }

    #[test]
    fn integer_editor_respects_bounds_and_cancels_an_invalid_draft() {
        let field = ProducerArgument {
            name: "limit".into(),
            description: String::new(),
            required: true,
            kind: ArgumentKind::Integer {
                min: Some(-2),
                max: Some(5),
            },
            value: Some(ArgumentValue::Integer(3)),
        };
        let mut config = Config::new("test".into(), "Test".into(), vec![field], BTreeMap::new());
        for key in [
            KeyCode::Enter,
            KeyCode::Delete,
            KeyCode::Char('9'),
            KeyCode::Enter,
        ] {
            config.key(key);
        }
        assert!(config.editing());
        assert!(config.error.is_some());
        assert!(config.values.is_empty());
        config.key(KeyCode::Esc);
        assert!(!config.editing());
        assert!(config.error.is_none());
        assert_eq!(
            config.value(&config.fields[0]),
            Some(&ArgumentValue::Integer(3))
        );
    }
}
