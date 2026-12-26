use anyhow::{Result, ensure};
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span};
use tagwise_core::{OperationKind, Tags};

use crate::{
    components::{Edit, InputKind, TextInput},
    list,
    theme::Theme,
};

#[derive(Clone)]
enum Fields {
    Values,
    Names,
    Destination(OperationKind),
}

#[derive(Clone)]
pub struct MetadataEditor {
    rows: Vec<(String, Option<String>)>,
    cursor: usize,
    input: Option<(bool, TextInput)>,
    fields: Fields,
    inserting: bool,
}

impl MetadataEditor {
    pub fn new(kind: &OperationKind) -> Option<Self> {
        let (rows, fields) = match kind {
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
                Fields::Values,
            ),
            OperationKind::RemoveTags { fields } => (
                fields.iter().map(|field| (field.clone(), None)).collect(),
                Fields::Names,
            ),
            OperationKind::RenameFile { destination }
            | OperationKind::MoveFile { destination, .. }
            | OperationKind::RenameDirectory { destination }
            | OperationKind::MoveDirectory { destination } => (
                vec![("Destination".into(), Some(destination.clone()))],
                Fields::Destination(kind.clone()),
            ),
            _ => return None,
        };
        Some(Self {
            rows,
            cursor: 0,
            input: None,
            fields,
            inserting: false,
        })
    }

    pub fn shortcuts(&self) -> &'static str {
        if self.input.is_some() {
            "Enter Confirm text  ·  Ctrl+W Delete word  ·  Delete Clear text  ·  Esc Cancel text"
        } else if matches!(self.fields, Fields::Destination(_)) {
            "Enter Edit value  ·  u/R Undo/redo  ·  Esc Close"
        } else {
            "j/k Move  ·  gg/G First/last  ·  f Edit field  ·  Enter Edit value  ·  n Add field  ·  + Add value  ·  dd/Delete Remove row  ·  u/R Undo/redo  ·  Esc Close"
        }
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        let found = query.find(self.cursor, self.rows.len(), |index| {
            let (field, value) = &self.rows[index];
            query.matches(&[field, value.as_deref().unwrap_or_default()])
        });
        if let Some(index) = found {
            self.cursor = index;
        }
        found.is_some()
    }

    pub fn key(&mut self, key: KeyCode) -> Result<Option<OperationKind>> {
        if let Some((field, input)) = &mut self.input {
            match input.key(key) {
                Edit::Cancel => {
                    self.input = None;
                    if self.inserting {
                        self.remove_row();
                        self.inserting = false;
                    }
                }
                Edit::Confirm(text) => {
                    let row = &mut self.rows[self.cursor];
                    if *field {
                        ensure!(!text.trim().is_empty(), "Enter a field name");
                        row.0 = text.trim().to_owned();
                    } else {
                        row.1 = Some(text.to_owned());
                    }
                    self.input = None;
                    self.inserting = false;
                    return Ok(Some(self.operation()));
                }
                Edit::Pending => {}
            }
            return Ok(None);
        }
        if let Some(edge) = list::navigate(self.cursor, key, self.rows.len()) {
            self.cursor = edge;
            return Ok(None);
        }
        match key {
            KeyCode::Char('n') if !matches!(self.fields, Fields::Destination(_)) => {
                self.inserting = true;
                self.cursor = self.rows.len();
                self.rows.push((String::new(), None));
                self.input = Some((true, TextInput::new(String::new(), InputKind::Text)));
            }
            KeyCode::Char('+')
                if matches!(self.fields, Fields::Values) && !self.rows.is_empty() =>
            {
                self.inserting = true;
                let name = self.rows[self.cursor].0.clone();
                self.cursor += 1;
                self.rows.insert(self.cursor, (name, None));
                self.input = Some((false, TextInput::new(String::new(), InputKind::Text)));
            }
            KeyCode::Char('f') | KeyCode::Enter
                if !self.rows.is_empty()
                    && (key == KeyCode::Enter
                        || !matches!(self.fields, Fields::Destination(_))) =>
            {
                let (name, value) = &self.rows[self.cursor];
                let field = matches!(self.fields, Fields::Names) || key == KeyCode::Char('f');
                self.input = Some((
                    field,
                    TextInput::new(
                        if field {
                            name.clone()
                        } else {
                            value.clone().unwrap_or_default()
                        },
                        InputKind::Text,
                    ),
                ));
            }
            KeyCode::Delete
                if !self.rows.is_empty() && !matches!(self.fields, Fields::Destination(_)) =>
            {
                ensure!(self.rows.len() > 1, "A proposal needs at least one row");
                self.remove_row();
                return Ok(Some(self.operation()));
            }
            _ => {}
        }
        Ok(None)
    }

    fn remove_row(&mut self) {
        self.rows.remove(self.cursor);
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }

    pub fn refreshed(&self, kind: &OperationKind) -> Option<Self> {
        let mut editor = Self::new(kind)?;
        editor.cursor = self.cursor.min(editor.rows.len().saturating_sub(1));
        Some(editor)
    }

    pub fn is_destination(&self) -> bool {
        matches!(self.fields, Fields::Destination(_))
    }

    fn operation(&self) -> OperationKind {
        match &self.fields {
            Fields::Destination(kind) => {
                let mut kind = kind.clone();
                match &mut kind {
                    OperationKind::RenameFile { destination }
                    | OperationKind::MoveFile { destination, .. }
                    | OperationKind::RenameDirectory { destination }
                    | OperationKind::MoveDirectory { destination } => {
                        *destination = self.rows[0].1.clone().unwrap_or_default();
                    }
                    _ => unreachable!("destination editor requires a rename or move"),
                }
                kind
            }
            Fields::Names => {
                let mut fields: Vec<_> = self.rows.iter().map(|(name, _)| name.clone()).collect();
                fields.sort();
                fields.dedup();
                OperationKind::RemoveTags { fields }
            }
            Fields::Values => {
                let mut tags = Tags::new();
                for (name, value) in &self.rows {
                    tags.entry(name.clone())
                        .or_default()
                        .extend(value.iter().cloned());
                }
                OperationKind::UpdateTags { tags }
            }
        }
    }

    pub fn typing(&self) -> bool {
        self.input.is_some()
    }

    pub fn lines(&self, depth: usize, height: usize, theme: &Theme) -> Vec<Line<'static>> {
        if self.rows.is_empty() && height > 0 {
            return vec![theme.list_row(
                depth,
                false,
                [Span::styled("No fields · n Add field", theme.muted)],
            )];
        }
        list::visible(&self.rows, self.cursor, height)
            .map(|(index, (field, value))| {
                let draft = self.input.as_ref().filter(|_| index == self.cursor);
                let mut row = Vec::new();
                match draft {
                    Some((true, input)) => row.extend(input.spans(theme)),
                    _ => row.push(Span::styled(field.escape_debug().to_string(), theme.folder)),
                }
                if !matches!(self.fields, Fields::Names) {
                    row.push(Span::raw("  "));
                    match draft {
                        Some((false, input)) => row.extend(input.spans(theme)),
                        _ => row.push(Span::styled(
                            value
                                .as_deref()
                                .unwrap_or("(clear field)")
                                .escape_debug()
                                .to_string(),
                            theme.text,
                        )),
                    }
                }
                theme.list_row(depth, index == self.cursor, row)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_rename_destination_through_the_shared_value_row() {
        let kind = OperationKind::RenameFile {
            destination: "old.mp3".into(),
        };
        let mut editor = MetadataEditor::new(&kind).unwrap();
        for key in [
            KeyCode::Delete,
            KeyCode::Char('n'),
            KeyCode::Char('f'),
            KeyCode::Char('+'),
        ] {
            assert!(editor.key(key).unwrap().is_none());
        }
        let rows = editor.lines(0, 4, &Theme::default());
        assert_eq!(rows.len(), 1);
        assert!(rows[0].to_string().contains("Destination  old.mp3"));

        for key in [KeyCode::Enter, KeyCode::Delete, KeyCode::Char('x')] {
            assert!(editor.key(key).unwrap().is_none());
        }
        assert_eq!(
            editor.key(KeyCode::Enter).unwrap(),
            Some(OperationKind::RenameFile {
                destination: "x".into(),
            })
        );
    }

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
        ] {
            assert!(editor.key(key).unwrap().is_none());
        }
        let rows = editor.lines(1, 2, &Theme::default());
        assert_eq!(rows.len(), 2);
        assert!(rows[0].to_string().contains("artist  First"));
        assert!(rows[1].to_string().contains("artist  B▏"));
        assert_eq!(
            editor.key(KeyCode::Enter).unwrap(),
            Some(OperationKind::UpdateTags {
                tags: [("artist".into(), vec!["First".into(), "B".into()])].into(),
            })
        );
    }
}
