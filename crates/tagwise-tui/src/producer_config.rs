use std::collections::BTreeMap;

use anyhow::{Context, Result};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Span, Text},
    widgets::Paragraph,
};
use tagwise_app::domain::{ArgumentKind, ArgumentValue, ProducerArgument};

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
    pub instruction_presets: Option<&'static [(&'static str, &'static str)]>,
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
            instruction_presets: None,
        }
    }

    pub fn focus_required(&mut self, name: &str) {
        if let Some(index) = self.fields.iter().position(|field| field.name == name) {
            self.cursor = index;
            crate::notifications::error(format!(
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
        if self.choices.is_some()
            && matches!(self.fields[self.cursor].kind, ArgumentKind::String { .. })
        {
            "↑↓ j/k or h/l Move  ·  Enter/Space Choose  ·  Esc Cancel edit"
        } else if self.choices.is_some() {
            "↑↓ j/k or h/l Move  ·  Home/gg and End/G First/last  ·  Space Toggle  ·  J/K Reorder selected  ·  Enter Confirm  ·  Esc Cancel edit"
        } else if self.editing() {
            "Enter Set value  ·  Ctrl+Backspace/Ctrl+W Delete word  ·  Delete Clear text  ·  Esc Cancel edit"
        } else {
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  Enter/Space Edit  ·  ←/→ h/l Cycle  ·  d Reset  ·  u/R Undo/redo  ·  PgUp/PgDn Scroll details  ·  Esc Back"
        }
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        if let Some(editor) = &mut self.choices {
            let choices = choices_for(&self.fields[self.cursor].kind);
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
        let key = if self.editing() {
            key
        } else {
            crate::shortcuts::horizontal_key(key)
        };
        if !self.editing()
            && let Some(direction) = Direction::from_key(key)
        {
            if let Some((_, values)) = self.undo.change(direction) {
                self.values = values.clone();
                self.undo.complete(direction);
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
            let choices = choices_for(&field.kind);
            let edit = if matches!(field.kind, ArgumentKind::MultiSelect { .. }) {
                match editor.key(key, choices) {
                    Edit::Confirm(values) => {
                        Edit::Confirm(ArgumentValue::MultiSelect(values.to_vec()))
                    }
                    Edit::Cancel => Edit::Cancel,
                    Edit::Pending => Edit::Pending,
                }
            } else {
                match editor.single_key(key, choices) {
                    Edit::Confirm(value) => Edit::Confirm(ArgumentValue::String(value)),
                    Edit::Cancel => Edit::Cancel,
                    Edit::Pending => Edit::Pending,
                }
            };
            match edit {
                Edit::Confirm(value) => {
                    self.set_choice(value);
                    self.choices = None;
                }
                Edit::Cancel => {
                    self.choices = None;
                }
                Edit::Pending => {}
            }
            return;
        }
        if let Some(input) = &mut self.input {
            match input.key(key) {
                Edit::Cancel => {
                    self.input = None;
                }
                Edit::Confirm(text) => {
                    let field = &self.fields[self.cursor];
                    match parse(field, text) {
                        Ok(value) => {
                            self.values.insert(field.name.clone(), value);
                            self.input = None;
                        }
                        Err(error) => crate::notifications::error(error),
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
                        if field.name == "preset"
                            && self.instruction_presets.is_some()
                            && matches!(key, KeyCode::Enter | KeyCode::Char(' '))
                        {
                            self.choices = Some(MultiSelect::single(choices, current));
                            return;
                        }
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
                        }
                        return;
                    }
                };
                self.set_choice(value);
            }
            _ => {}
        }
    }

    fn set_choice(&mut self, value: ArgumentValue) {
        let field = &self.fields[self.cursor];
        if field.name == "preset"
            && let (Some(presets), ArgumentValue::String(selected)) =
                (self.instruction_presets, &value)
            && let Some((_, instruction)) = presets.iter().find(|(name, _)| name == selected)
        {
            self.values.insert(
                "instruction".into(),
                ArgumentValue::String((*instruction).into()),
            );
        }
        self.values.insert(field.name.clone(), value);
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let [title, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        frame.render_widget(
            Paragraph::new(self.title.escape_debug().to_string()).style(theme.heading),
            title,
        );
        if let Some(editor) = &self.choices {
            editor.draw(
                frame,
                body,
                choices_for(&self.fields[self.cursor].kind),
                theme,
                |choice| crate::components::display_text(choice),
            );
        } else if self.fields.is_empty() {
            frame.render_widget(
                Paragraph::new("This producer has no arguments").style(theme.muted),
                body,
            );
        } else {
            let label_width = self
                .fields
                .iter()
                .map(|field| {
                    Line::raw(field.name.escape_debug().to_string()).width()
                        + usize::from(field.required)
                })
                .max()
                .unwrap_or_default()
                .saturating_add(4);
            let label_width = u16::try_from(label_width)
                .unwrap_or(u16::MAX)
                .min(body.width / 2);
            let extra_rows = if self.input.is_some()
                && self.instruction_presets.is_some()
                && self.fields[self.cursor].name == "instruction"
            {
                body.height.saturating_sub(1).min(2)
            } else {
                0
            };
            let mut y = body.y;
            for (index, field) in list::visible(
                &self.fields,
                self.cursor,
                usize::from(body.height - extra_rows),
            ) {
                let focused = index == self.cursor;
                let height = 1 + if focused { extra_rows } else { 0 };
                self.draw_field(
                    frame,
                    Rect { y, height, ..body },
                    label_width,
                    field,
                    focused,
                    theme,
                );
                y += height;
            }
        }
    }

    fn draw_field(
        &self,
        frame: &mut Frame,
        area: Rect,
        label_width: u16,
        field: &ProducerArgument,
        focused: bool,
        theme: &Theme,
    ) {
        let input = self.input.as_ref().filter(|_| focused);
        let default =
            input.is_none() && field.value.is_some() && !self.values.contains_key(&field.name);
        let [name, control, badge] = Layout::horizontal([
            Constraint::Length(label_width),
            Constraint::Min(0),
            Constraint::Length(if default && area.width >= label_width + 19 {
                10
            } else {
                0
            }),
        ])
        .areas(area);
        let required = if field.required { "*" } else { "" };
        let label = theme.list_row(
            0,
            focused,
            [theme.key_label(format!("{}{required}", field.name.escape_debug()))],
        );
        frame
            .buffer_mut()
            .set_style(area, theme.background.patch(label.style));
        frame.render_widget(Paragraph::new(label), name);
        if default {
            frame.render_widget(Paragraph::new(" [default]").style(theme.muted), badge);
        }

        let value = self.value(field);
        if let Some(input) = input {
            if control.height > 1 {
                frame.render_widget(input.text_area(theme), control);
            } else {
                frame.render_widget(input.field(theme), control);
            }
        } else {
            let display = value
                .map(display_value)
                .map(|value| crate::components::display_text(&value));
            let text = display.as_deref().unwrap_or("(unset)");
            match &field.kind {
                ArgumentKind::Boolean if let Some(ArgumentValue::Boolean(checked)) = value => {
                    frame.render_widget(
                        ratcn::CheckboxWidget::new(if *checked { "On" } else { "Off" }, *checked)
                            .style(theme.checkbox_style())
                            .focused(focused),
                        control,
                    );
                }
                ArgumentKind::String { choices: Some(_) }
                    if field.name != "preset" || self.instruction_presets.is_none() =>
                {
                    frame.render_widget(
                        ratcn::CycleWidget::new(text)
                            .markers("‹", "›")
                            .style(theme.cycle_style())
                            .focused(focused),
                        control,
                    );
                }
                ArgumentKind::MultiSelect { .. } | ArgumentKind::String { choices: Some(_) } => {
                    let palette = theme.ratcn();
                    let style = ratcn::SelectStyle {
                        trigger_background: palette.background,
                        focused_trigger_background: palette.secondary,
                        active_value_foreground: palette.secondary_foreground,
                        ..theme.select_style()
                    };
                    frame.render_widget(
                        ratcn::SelectWidget::new(display.as_deref())
                            .placeholder("(unset)")
                            .style(style)
                            .focused(focused),
                        control,
                    );
                }
                _ => frame.render_widget(
                    Paragraph::new(text).style(if display.is_some() {
                        theme.text
                    } else {
                        theme.muted
                    }),
                    control,
                ),
            }
        }
    }

    pub fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        let mut lines = vec![Line::styled(
            self.title.escape_debug().to_string(),
            theme.heading,
        )];
        let count = usize::from(height).saturating_sub(lines.len());
        if let Some(editor) = &self.choices {
            let field = &self.fields[self.cursor];
            let choices = choices_for(&field.kind);
            lines.extend(editor.view(choices, count, theme, |choice| {
                crate::components::display_text(choice)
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
                let mut row = match &field.kind {
                    kind if matches!(
                        kind,
                        ArgumentKind::String { choices: None }
                            | ArgumentKind::Integer { .. }
                            | ArgumentKind::Number
                            | ArgumentKind::MultiSelect { .. }
                    ) || (field.name == "preset" && self.instruction_presets.is_some()) =>
                    {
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
                                format!(
                                    "{label}: {}",
                                    crate::components::display_text(&display_value(value))
                                ),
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

fn choices_for(kind: &ArgumentKind) -> &[String] {
    match kind {
        ArgumentKind::MultiSelect { choices }
        | ArgumentKind::String {
            choices: Some(choices),
        } => choices,
        _ => unreachable!(),
    }
}

pub fn display_value(value: &ArgumentValue) -> String {
    match value {
        ArgumentValue::Boolean(value) => value.to_string(),
        ArgumentValue::Number(value) => value.to_string(),
        ArgumentValue::Integer(value) => value.to_string(),
        ArgumentValue::String(value) => value.clone(),
        ArgumentValue::MultiSelect(values) if values.is_empty() => "(none)".into(),
        ArgumentValue::MultiSelect(values) => values
            .iter()
            .map(|value| {
                if value.trim().is_empty() {
                    "(blank)"
                } else {
                    value.as_str()
                }
            })
            .collect::<Vec<_>>()
            .join(" · "),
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
    fn ai_preset_copies_editable_text_and_undo_restores_both_fields() {
        let preset = ProducerArgument {
            name: "preset".into(),
            description: String::new(),
            required: false,
            kind: ArgumentKind::String {
                choices: Some(vec!["Custom".into(), "Filename to title".into()]),
            },
            value: Some(ArgumentValue::String("Custom".into())),
        };
        let instruction = ProducerArgument {
            name: "instruction".into(),
            description: String::new(),
            required: true,
            kind: ArgumentKind::String { choices: None },
            value: None,
        };
        let mut config = Config::new(
            "ai".into(),
            "AI Instructions".into(),
            vec![preset, instruction],
            BTreeMap::new(),
        );
        config.instruction_presets = Some(&tagwise_app::AI_INSTRUCTION_PRESETS);
        config.key(KeyCode::Enter);
        config.key(KeyCode::Char('l'));
        config.key(KeyCode::Enter);
        assert!(display_value(&config.values["instruction"]).starts_with("Fill missing titles"));
        config.key(KeyCode::Char('u'));
        assert!(config.values.is_empty());
        config.key(KeyCode::Char('R'));
        config.key(KeyCode::Down);
        config.key(KeyCode::Enter);
        assert!(config.typing());
    }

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
        assert!(config.values.is_empty());
        config.key(KeyCode::Esc);
        assert!(!config.editing());
        assert_eq!(
            config.value(&config.fields[0]),
            Some(&ArgumentValue::Integer(3))
        );
    }
    #[test]
    fn multi_select_reorders_enabled_choices() {
        let choices = ["MusicBrainz", "iTunes", "Deezer"]
            .map(str::to_owned)
            .to_vec();
        let field = ProducerArgument {
            name: "sources".into(),
            description: String::new(),
            required: false,
            kind: ArgumentKind::MultiSelect {
                choices: choices.clone(),
            },
            value: Some(ArgumentValue::MultiSelect(choices)),
        };
        let mut config = Config::new("test".into(), "Test".into(), vec![field], BTreeMap::new());
        for key in [
            KeyCode::Enter,
            KeyCode::End,
            KeyCode::Char('K'),
            KeyCode::Char('K'),
        ] {
            config.key(key);
        }
        let theme = Theme::default();
        let rows = |config: &Config| {
            config
                .view(10, &theme)
                .lines
                .into_iter()
                .skip(1)
                .map(|line| line.to_string().trim().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(&config),
            ["> [x] Deezer", "[x] MusicBrainz", "[x] iTunes"]
        );
        config.key(KeyCode::Char('l'));
        config.key(KeyCode::Char(' '));
        assert_eq!(
            rows(&config),
            ["[x] Deezer", "[x] iTunes", "> [ ] MusicBrainz"]
        );
        config.key(KeyCode::Char(' '));
        assert_eq!(
            rows(&config),
            ["[x] Deezer", "[x] iTunes", "> [x] MusicBrainz"]
        );
        config.key(KeyCode::Char('h'));
        config.key(KeyCode::Char(' '));
        assert_eq!(
            rows(&config),
            ["[x] Deezer", "[x] MusicBrainz", "> [ ] iTunes"]
        );
        config.key(KeyCode::Enter);
        assert_eq!(
            config.values["sources"],
            ArgumentValue::MultiSelect(["Deezer", "MusicBrainz"].map(str::to_owned).into()),
        );
    }
    #[test]
    fn list_arguments_display_as_separated_values() {
        assert_eq!(
            display_value(&ArgumentValue::MultiSelect(vec![
                "MusicBrainz".into(),
                "iTunes".into()
            ])),
            "MusicBrainz · iTunes"
        );
        assert_eq!(
            display_value(&ArgumentValue::MultiSelect(vec![",".into(), ";".into()])),
            ", · ;"
        );
        assert_eq!(display_value(&ArgumentValue::MultiSelect(vec![])), "(none)");
    }
}
