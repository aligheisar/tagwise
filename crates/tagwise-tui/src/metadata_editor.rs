use anyhow::{Result, ensure};
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span, Text};
use tagwise_core::{OperationKind, Tags};

use crate::{list, theme::Theme};

pub struct MetadataEditor {
    rows: Vec<(String, Option<String>)>,
    cursor: usize,
    input: Option<(bool, String)>,
    remove: bool,
}

impl MetadataEditor {
    pub fn new(kind: &OperationKind) -> Option<Self> {
        let (rows, remove) = match kind {
            OperationKind::UpdateTags { tags } => (
                tags.iter()
                    .flat_map(|(name, values)| {
                        if values.is_empty() {
                            vec![(name.clone(), None)]
                        } else {
                            values
                                .iter()
                                .map(|value| (name.clone(), Some(value.clone())))
                                .collect()
                        }
                    })
                    .collect(),
                false,
            ),
            OperationKind::RemoveTags { fields } => (
                fields.iter().map(|field| (field.clone(), None)).collect(),
                true,
            ),
            _ => return None,
        };
        Some(Self {
            rows,
            cursor: 0,
            input: None,
            remove,
        })
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.input.is_some() {
            "Enter Confirm text  ·  Delete Clear text  ·  Esc Cancel text"
        } else {
            "j/k Move  ·  g/G First/last  ·  f Edit field  ·  Enter Edit value  ·  n Add field  ·  + Add value  ·  Delete Remove row  ·  s Save  ·  Esc Cancel"
        }
    }

    pub fn key(&mut self, key: KeyCode) -> Result<Option<OperationKind>> {
        if let Some((field, input)) = &mut self.input {
            match key {
                KeyCode::Esc => self.input = None,
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Delete => input.clear(),
                KeyCode::Char(character) => input.push(character),
                KeyCode::Enter => {
                    let row = &mut self.rows[self.cursor];
                    if *field {
                        ensure!(!input.trim().is_empty(), "Enter a field name");
                        row.0 = input.trim().to_owned();
                    } else {
                        row.1 = Some(input.clone());
                    }
                    self.input = None;
                }
                _ => {}
            }
            return Ok(None);
        }
        if let Some(edge) = list::edge(key, self.rows.len()) {
            self.cursor = edge;
            return Ok(None);
        }
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.cursor = (self.cursor + 1).min(self.rows.len().saturating_sub(1))
            }
            KeyCode::Char('n') => {
                self.cursor = self.rows.len();
                self.rows.push((String::new(), None));
                self.input = Some((true, String::new()));
            }
            KeyCode::Char('+') if !self.remove && !self.rows.is_empty() => {
                let name = self.rows[self.cursor].0.clone();
                self.cursor += 1;
                self.rows.insert(self.cursor, (name, None));
                self.input = Some((false, String::new()));
            }
            KeyCode::Char('f') | KeyCode::Enter if !self.rows.is_empty() => {
                let (name, value) = &self.rows[self.cursor];
                let field = self.remove || key == KeyCode::Char('f');
                self.input = Some((
                    field,
                    if field {
                        name.clone()
                    } else {
                        value.clone().unwrap_or_default()
                    },
                ));
            }
            KeyCode::Delete if !self.rows.is_empty() => {
                self.rows.remove(self.cursor);
                self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
            }
            KeyCode::Char('s') => {
                ensure!(
                    !self.rows.is_empty()
                        && self.rows.iter().all(|(name, _)| !name.trim().is_empty()),
                    "Add a name for every field before saving"
                );
                let kind = if self.remove {
                    let mut fields: Vec<_> =
                        self.rows.iter().map(|(name, _)| name.clone()).collect();
                    fields.sort();
                    fields.dedup();
                    OperationKind::RemoveTags { fields }
                } else {
                    let mut tags = Tags::new();
                    for (name, value) in &self.rows {
                        tags.entry(name.clone())
                            .or_default()
                            .extend(value.iter().cloned());
                    }
                    OperationKind::UpdateTags { tags }
                };
                return Ok(Some(kind));
            }
            _ => {}
        }
        Ok(None)
    }

    pub fn typing(&self) -> bool {
        self.input.is_some()
    }

    pub fn view(&self, height: u16, theme: &Theme, message: Option<&str>) -> Text<'static> {
        let mut lines = vec![Line::styled(
            if self.remove {
                "Fields to remove"
            } else {
                "Tag fields and values"
            },
            theme.heading,
        )];
        if let Some(message) = message {
            lines.push(Line::styled(
                message.escape_debug().to_string(),
                theme.warning,
            ));
        }
        if let Some((field, input)) = &self.input {
            lines.push(Line::styled(
                format!(
                    "{}  {}▏",
                    if *field { "Field" } else { "Value" },
                    input.escape_debug()
                ),
                theme.accent,
            ));
        }
        let count = usize::from(height).saturating_sub(lines.len());
        let start = (self.cursor + 1).saturating_sub(count);
        for (index, (field, value)) in self.rows.iter().enumerate().skip(start).take(count) {
            let mut row = vec![Span::styled(field.escape_debug().to_string(), theme.folder)];
            if !self.remove {
                row.push(Span::raw(format!(
                    "  {}",
                    value.as_deref().unwrap_or("(clear field)").escape_debug()
                )));
            }
            lines.push(theme.list_row(0, index == self.cursor, row));
        }
        Text::from(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_one_value_without_replacing_the_rest_of_the_array() {
        let kind = OperationKind::UpdateTags {
            tags: [("artist".into(), vec!["First".into(), "Second".into()])].into(),
        };
        let mut editor = MetadataEditor::new(&kind).unwrap();
        for key in [
            KeyCode::Char('G'),
            KeyCode::Enter,
            KeyCode::Delete,
            KeyCode::Char('B'),
            KeyCode::Enter,
        ] {
            assert!(editor.key(key).unwrap().is_none());
        }
        assert_eq!(
            editor.key(KeyCode::Char('s')).unwrap(),
            Some(OperationKind::UpdateTags {
                tags: [("artist".into(), vec!["First".into(), "B".into()])].into(),
            })
        );
    }
}
