use std::collections::BTreeMap;

use anyhow::{Context, Result};
use crossterm::event::KeyCode;
use ratatui::text::Text;
use tagwise_core::{ArgumentKind, ArgumentValue, ProducerArgument};

pub struct Config {
    pub id: String,
    title: String,
    fields: Vec<ProducerArgument>,
    pub values: BTreeMap<String, ArgumentValue>,
    cursor: usize,
    input: Option<String>,
    choices: Option<(usize, Vec<String>)>,
    pub error: Option<String>,
}

impl Config {
    pub fn new(
        id: String,
        title: String,
        fields: Vec<ProducerArgument>,
        mut values: BTreeMap<String, ArgumentValue>,
    ) -> Self {
        values.retain(|name, _| fields.iter().any(|field| field.name == *name));
        Self {
            id,
            title,
            fields,
            values,
            cursor: 0,
            input: None,
            choices: None,
            error: None,
        }
    }

    pub fn editing(&self) -> bool {
        self.input.is_some() || self.choices.is_some()
    }

    fn value<'a>(&'a self, field: &'a ProducerArgument) -> Option<&'a ArgumentValue> {
        self.values.get(&field.name).or(field.value.as_ref())
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.choices.is_some() {
            "↑↓ j/k Move  ·  Space Toggle  ·  Enter Confirm  ·  Esc Cancel edit"
        } else if self.editing() {
            "Enter Set value  ·  Delete Clear text  ·  Esc Cancel edit"
        } else {
            "↑↓ j/k Move  ·  Enter/Space Edit  ·  ←/→ Cycle  ·  d Reset  ·  Esc Back"
        }
    }

    pub fn key(&mut self, key: KeyCode) {
        if let Some((cursor, values)) = &mut self.choices {
            let field = &self.fields[self.cursor];
            let ArgumentKind::MultiSelect { choices } = &field.kind else {
                unreachable!()
            };
            if let Some(position) = crate::list::edge(key, choices.len()) {
                *cursor = position;
                return;
            }
            match key {
                KeyCode::Up | KeyCode::Char('k') => *cursor = cursor.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    *cursor = (*cursor + 1).min(choices.len() - 1)
                }
                KeyCode::Char(' ') => {
                    let choice = &choices[*cursor];
                    if let Some(index) = values.iter().position(|value| value == choice) {
                        values.remove(index);
                    } else {
                        values.push(choice.clone());
                    }
                }
                KeyCode::Enter => {
                    self.values.insert(
                        field.name.clone(),
                        ArgumentValue::MultiSelect(values.clone()),
                    );
                    self.choices = None;
                }
                KeyCode::Esc => self.choices = None,
                _ => {}
            }
            return;
        }
        if let Some(input) = &mut self.input {
            match key {
                KeyCode::Esc => {
                    self.input = None;
                    self.error = None;
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Delete => input.clear(),
                KeyCode::Enter => {
                    let field = &self.fields[self.cursor];
                    match parse(field, input) {
                        Ok(value) => {
                            self.values.insert(field.name.clone(), value);
                            self.input = None;
                            self.error = None;
                        }
                        Err(error) => self.error = Some(error.to_string()),
                    }
                }
                KeyCode::Char(character)
                    if match self.fields[self.cursor].kind {
                        ArgumentKind::Integer { .. } => {
                            character.is_ascii_digit() || (character == '-' && input.is_empty())
                        }
                        ArgumentKind::Number => {
                            character.is_ascii_digit()
                                || matches!(character, '.' | '-' | '+' | 'e' | 'E')
                        }
                        _ => true,
                    } =>
                {
                    input.push(character)
                }
                _ => {}
            }
            return;
        }

        if let Some(position) = crate::list::edge(key, self.fields.len()) {
            self.cursor = position;
            return;
        }
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(self.fields.len().saturating_sub(1));
            }
            _ => {}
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
                        let position = choices.iter().position(|choice| {
                            matches!(current, Some(ArgumentValue::String(value)) if value == choice)
                        });
                        let index = if key == KeyCode::Left {
                            position
                                .unwrap_or(0)
                                .checked_sub(1)
                                .unwrap_or(choices.len() - 1)
                        } else {
                            position.map_or(0, |index| (index + 1) % choices.len())
                        };
                        ArgumentValue::String(choices[index].clone())
                    }
                    ArgumentKind::MultiSelect { .. } => {
                        if matches!(key, KeyCode::Enter | KeyCode::Char(' ')) {
                            let values = match current {
                                Some(ArgumentValue::MultiSelect(values)) => values.clone(),
                                _ => Vec::new(),
                            };
                            self.choices = Some((0, values));
                            self.error = None;
                        }
                        return;
                    }
                    _ => {
                        if matches!(key, KeyCode::Enter | KeyCode::Char(' ')) {
                            self.input = Some(current.map(display_value).unwrap_or_default());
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

    pub fn view(&self, height: u16) -> Text<'static> {
        let mut lines = vec![self.title.escape_debug().to_string()];
        if let Some(error) = &self.error {
            lines.push(error.escape_debug().to_string());
        }
        if let Some((cursor, values)) = &self.choices {
            let field = &self.fields[self.cursor];
            let ArgumentKind::MultiSelect { choices } = &field.kind else {
                unreachable!()
            };
            let count = usize::from(height).saturating_sub(lines.len()).max(1);
            let start = (cursor + 1).saturating_sub(count);
            for (index, choice) in choices.iter().enumerate().skip(start).take(count) {
                let marker = if index == *cursor { ">" } else { " " };
                let checked = if values.contains(choice) { "x" } else { " " };
                lines.push(format!("{marker} [{checked}] {}", choice.escape_debug()));
            }
            return Text::from(lines.join("\n"));
        }
        if let Some(input) = &self.input {
            let field = &self.fields[self.cursor];
            lines.push(format!("Editing {}", field.name.escape_debug()));
            lines.push(format!("> {}▏", input.escape_debug()));
            return Text::from(lines.join("\n"));
        }
        if self.fields.is_empty() {
            lines.push("This producer has no arguments".into());
        }
        let count = usize::from(height).saturating_sub(lines.len());
        let start = (self.cursor + 1).saturating_sub(count);
        for (index, field) in self.fields.iter().enumerate().skip(start).take(count) {
            let marker = if index == self.cursor { ">" } else { " " };
            let required = if field.required { "*" } else { "" };
            let value = self.value(field).map(display_value);
            let default = if field.value.is_some() && !self.values.contains_key(&field.name) {
                " [default]"
            } else {
                ""
            };
            let value = value.as_deref().unwrap_or("(unset)").escape_debug();
            lines.push(format!(
                "{marker} {}{required}: {value}{default}",
                field.name.escape_debug()
            ));
        }
        Text::from(lines.join("\n"))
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

fn display_value(value: &ArgumentValue) -> String {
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
