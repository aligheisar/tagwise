use anyhow::{Result, ensure};
use crossterm::event::KeyCode;
use ratatui::text::{Line, Span};
use tagwise_app::domain::{OperationKind, Tags};

use crate::{
    components::{Autocomplete, Edit, InputKind, TextInput, field_row},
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
    can_add_field: bool,
    can_rename_field: bool,
    allow_empty: bool,
    candidates: Vec<&'static str>,
    autocomplete: Autocomplete,
}

impl MetadataEditor {
    pub fn new(kind: &OperationKind) -> Option<Self> {
        let (mut rows, fields): (Vec<_>, _) = match kind {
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
        rows.sort_by(|left, right| left.0.cmp(&right.0));
        Some(Self {
            rows,
            cursor: 0,
            input: None,
            fields,
            inserting: false,
            can_add_field: true,
            can_rename_field: true,
            allow_empty: false,
            candidates: Vec::new(),
            autocomplete: Autocomplete::default(),
        })
    }

    pub fn for_track(tags: &Tags, path: &str) -> Self {
        let mut editor = Self::new(&OperationKind::UpdateTags { tags: tags.clone() })
            .unwrap()
            .with_target(path);
        editor.allow_empty = true;
        editor
    }

    pub fn restrict_fields(mut self, can_rename: bool) -> Self {
        self.can_add_field = false;
        self.can_rename_field = can_rename;
        self
    }

    pub fn inserting_value(&self) -> bool {
        self.inserting && self.typing_value()
    }

    pub fn select_row(&mut self, row: usize) {
        self.cursor = row.min(self.rows.len().saturating_sub(1));
    }

    pub fn with_target(mut self, target: &str) -> Self {
        self.candidates = tagwise_app::editable_fields(std::path::Path::new(target));
        self
    }

    fn suggestions(&self) -> Vec<&'static str> {
        let Some((true, input)) = &self.input else {
            return Vec::new();
        };
        let normalize = |text: &str| {
            text.chars()
                .filter(char::is_ascii_alphanumeric)
                .map(|ch| ch.to_ascii_lowercase())
                .collect::<String>()
        };
        let query = normalize(input.value());
        let mut matches: Vec<_> = self
            .candidates
            .iter()
            .copied()
            .filter(|name| normalize(name).contains(&query))
            .collect();
        matches.sort_by_key(|name| {
            let name = normalize(name);
            (name != query, !name.starts_with(&query))
        });
        matches
    }

    pub fn shortcuts(&self) -> &'static str {
        if matches!(self.input, Some((true, _))) {
            "↑↓/Ctrl+N/P Select field  ·  Tab Complete field  ·  Enter Confirm field  ·  Ctrl+Backspace/Ctrl+W Delete word  ·  Esc Cancel text"
        } else if self.input.is_some() {
            "Enter Confirm text  ·  Ctrl+Backspace/Ctrl+W Delete word  ·  Delete Clear text  ·  Esc Cancel text"
        } else if matches!(self.fields, Fields::Destination(_)) {
            "Enter Edit value  ·  u/R Undo/redo  ·  Esc Close"
        } else if !self.can_add_field && self.can_rename_field {
            "↑↓ j/k Move  ·  f Edit field  ·  Enter Edit value  ·  + Add value  ·  dd/Delete Remove row  ·  u/R Undo/redo  ·  Esc Close"
        } else if !self.can_add_field {
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  Enter Edit value  ·  + Add value  ·  dd/Delete Remove row  ·  u/R Undo/redo  ·  Esc Close"
        } else {
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  f Edit field  ·  Enter Edit value  ·  n Add field  ·  + Add value  ·  dd/Delete Remove row  ·  u/R Undo/redo  ·  Esc Close"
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
        let suggestions = self.suggestions();
        if let Some((true, input)) = &mut self.input {
            if self.autocomplete.navigate(key, suggestions.len(), true) {
                return Ok(None);
            }
            if matches!(key, KeyCode::Tab | KeyCode::Enter)
                && let Some(&name) = self.autocomplete.selected(&suggestions)
            {
                *input = TextInput::new(name.into(), InputKind::Text);
                if key == KeyCode::Tab {
                    self.autocomplete.reset();
                    return Ok(None);
                }
            }
        }
        self.autocomplete.reset();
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
                    let sort_fields = *field;
                    self.input = None;
                    self.inserting = false;
                    if sort_fields {
                        self.sort_fields();
                    }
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
            KeyCode::Char('n')
                if self.can_add_field && !matches!(self.fields, Fields::Destination(_)) =>
            {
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
                        || (self.can_rename_field
                            && !matches!(self.fields, Fields::Destination(_)))) =>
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
                ensure!(
                    self.allow_empty || self.rows.len() > 1,
                    "A proposal needs at least one row"
                );
                self.remove_row();
                return Ok(Some(self.operation()));
            }
            _ => {}
        }
        Ok(None)
    }

    fn sort_fields(&mut self) {
        let name = &self.rows[self.cursor].0;
        self.cursor = self
            .rows
            .iter()
            .enumerate()
            .filter(|(index, (field, _))| field < name || (field == name && *index < self.cursor))
            .count();
        self.rows.sort_by(|left, right| left.0.cmp(&right.0));
    }

    fn remove_row(&mut self) {
        self.rows.remove(self.cursor);
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }

    pub fn refreshed(&self, kind: &OperationKind) -> Option<Self> {
        let mut editor = Self::new(kind)?;
        editor.candidates.clone_from(&self.candidates);
        editor.can_add_field = self.can_add_field;
        editor.can_rename_field = self.can_rename_field;
        editor.allow_empty = self.allow_empty;
        editor.cursor = self
            .rows
            .get(self.cursor)
            .and_then(|selected| {
                editor
                    .rows
                    .iter()
                    .position(|row| row == selected)
                    .or_else(|| editor.rows.iter().position(|row| row.0 == selected.0))
            })
            .unwrap_or_else(|| self.cursor.min(editor.rows.len().saturating_sub(1)));
        Some(editor)
    }

    pub fn is_destination(&self) -> bool {
        matches!(self.fields, Fields::Destination(_))
    }

    pub fn operation(&self) -> OperationKind {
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

    pub fn typing_value(&self) -> bool {
        matches!(self.input, Some((false, _)))
    }

    pub fn typing(&self) -> bool {
        self.input.is_some()
    }

    pub fn lines(&self, depth: usize, height: usize, theme: &Theme) -> Vec<Line<'static>> {
        self.render_lines(depth, height, theme, false).0
    }

    pub fn inline_lines(&self, height: usize, theme: &Theme) -> Vec<Line<'static>> {
        self.render_lines(0, height, theme, true).0
    }

    pub fn lines_with_input(
        &self,
        height: usize,
        theme: &Theme,
    ) -> (Vec<Line<'static>>, Option<usize>) {
        self.render_lines(0, height, theme, false)
    }

    pub fn draw_input(
        &self,
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        theme: &Theme,
    ) {
        let Some((editing_field, input)) = &self.input else {
            return;
        };
        let Some((field, value)) = self.rows.get(self.cursor) else {
            return;
        };
        // The input widget adds one cell after its prefix.
        let prefix = if *editing_field {
            ">".to_owned()
        } else {
            format!("> {} ", crate::components::display_text(field))
        };
        let widget = input
            .field(theme)
            .prefix(Span::styled(prefix, theme.accent));
        let suffix = value
            .as_ref()
            .map(|value| format!("  {}", crate::components::display_text(value)));
        let widget = if *editing_field
            && let Some(suffix) = suffix
            && Line::raw(&suffix).width() <= usize::from(area.width / 2)
        {
            widget.suffix(Span::styled(suffix, theme.muted))
        } else {
            widget
        };
        frame.render_widget(ratatui::widgets::Clear, area);
        frame.render_widget(widget, area);
    }

    fn render_lines(
        &self,
        depth: usize,
        height: usize,
        theme: &Theme,
        inline: bool,
    ) -> (Vec<Line<'static>>, Option<usize>) {
        if height == 0 {
            return (Vec::new(), None);
        }
        if self.rows.is_empty() {
            return (
                vec![theme.list_row(
                    depth,
                    false,
                    [Span::styled("No fields · n Add field", theme.muted)],
                )],
                None,
            );
        }
        let suggestions = self.suggestions();
        let popup_height = suggestions.len().min(5).min(height.saturating_sub(1));
        let row_height = if inline { 1 } else { height };
        let mut lines = Vec::new();
        let mut active = 0;
        for (index, (field, value)) in list::visible(&self.rows, self.cursor, row_height) {
            let selected = index == self.cursor;
            if selected {
                active = lines.len();
            }
            let draft = self
                .input
                .as_ref()
                .filter(|_| selected)
                .map(|(editing_label, input)| (*editing_label, input));
            let value = (!matches!(self.fields, Fields::Names))
                .then(|| value.as_deref().unwrap_or("(clear field)"));
            lines.push(field_row(field, value, draft, depth, selected, theme));
        }
        let below = height.saturating_sub(active + 1);
        let above = below < popup_height && active > below;
        let available = if above { active } else { below };
        let popup = self.autocomplete.rows(
            &suggestions,
            popup_height.min(available),
            depth + 1,
            theme,
            |name| Span::raw(*name),
        );
        overlay_suggestions(&mut lines, active, above, popup);
        (lines, self.input.as_ref().map(|_| active))
    }
}

pub fn overlay_suggestions(
    lines: &mut Vec<Line<'static>>,
    active: usize,
    above: bool,
    popup: Vec<Line<'static>>,
) {
    let start = if above {
        active - popup.len()
    } else {
        active + 1
    };
    for (index, suggestion) in (start..).zip(popup) {
        if let Some(row) = lines.get_mut(index) {
            *row = suggestion;
        } else {
            lines.push(suggestion);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undoing_a_value_keeps_the_added_field_in_place() {
        let kind = OperationKind::UpdateTags {
            tags: Tags::from([("title".into(), vec!["Track".into()])]),
        };
        let mut editor = MetadataEditor::new(&kind).unwrap();
        for key in [
            KeyCode::Char('n'),
            KeyCode::Char('b'),
            KeyCode::Char('p'),
            KeyCode::Char('m'),
            KeyCode::Enter,
        ] {
            editor.key(key).unwrap();
        }
        let before = editor.operation();
        editor.rows[0].1 = Some("128".into());
        let after = editor.operation();

        let undone = editor.refreshed(&before).unwrap();
        assert_eq!(undone.rows[0], ("bpm".into(), None));
        assert_eq!(undone.rows[1].0, "title");
        assert_eq!(undone.cursor, 0);

        let redone = undone.refreshed(&after).unwrap();
        assert_eq!(redone.rows, editor.rows);
        assert_eq!(redone.cursor, 0);
    }

    #[test]
    fn autocomplete_overlays_rows_below_the_field_being_edited() {
        let tags = Tags::from([
            ("artist".into(), vec!["Example Artist".into()]),
            ("title".into(), vec!["Example Track".into()]),
        ]);
        let mut editor = MetadataEditor::new(&OperationKind::UpdateTags { tags })
            .unwrap()
            .with_target("track.mp3");
        editor.key(KeyCode::Char('f')).unwrap();

        let lines = editor.lines(0, 10, &Theme::default());
        assert!(lines[0].to_string().contains("Example Artist"));
        assert!(lines[1].to_string().contains("artist"));
        assert!(
            !lines
                .iter()
                .any(|line| line.to_string().contains("Example Track"))
        );
        assert_ne!(lines[0].style.bg, lines[1].style.bg);

        let short_lines = editor.lines(0, 2, &Theme::default());
        assert_eq!(short_lines.len(), 2);
        assert!(short_lines[0].to_string().contains("Example Artist"));
        assert!(short_lines[1].to_string().contains("artist"));
    }

    #[test]
    fn completes_format_specific_fields_in_tag_proposals() {
        let kind = OperationKind::UpdateTags {
            tags: Tags::from([("title".into(), vec!["Track".into()])]),
        };
        let mut editor = MetadataEditor::new(&kind)
            .unwrap()
            .with_target("track.FLAC");
        editor.key(KeyCode::Char('n')).unwrap();
        assert!(editor.suggestions().contains(&"bpm"));
        assert!(!editor.suggestions().contains(&"synchronized_lyrics"));
        for ch in "r128".chars() {
            editor.key(KeyCode::Char(ch)).unwrap();
        }
        assert_eq!(editor.suggestions(), ["r128_album_gain", "r128_track_gain"]);
        editor.key(KeyCode::Down).unwrap();
        let Some(OperationKind::UpdateTags { tags }) = editor.key(KeyCode::Enter).unwrap() else {
            panic!("expected an updated tag proposal");
        };
        assert!(tags.contains_key("r128_track_gain"));

        editor.key(KeyCode::Char('n')).unwrap();
        for ch in "originalrelease".chars() {
            editor.key(KeyCode::Char(ch)).unwrap();
        }
        let Some(OperationKind::UpdateTags { tags }) = editor.key(KeyCode::Enter).unwrap() else {
            panic!("expected an updated tag proposal");
        };
        assert!(tags.contains_key("original_release_date"));
    }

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

        use ratatui::{Terminal, backend::TestBackend, widgets::Paragraph};
        let theme = Theme::default();
        let mut terminal = Terminal::new(TestBackend::new(40, 1)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(Paragraph::new(rows), frame.area()))
            .unwrap();
        let value_column = "> Destination  ".len() as u16;
        assert_eq!(terminal.backend().buffer()[(value_column, 0)].symbol(), "o");

        assert!(editor.key(KeyCode::Enter).unwrap().is_none());
        terminal
            .draw(|frame| editor.draw_input(frame, frame.area(), &theme))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(value_column, 0)].symbol(), "o");

        for key in [KeyCode::Delete, KeyCode::Char('x')] {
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
