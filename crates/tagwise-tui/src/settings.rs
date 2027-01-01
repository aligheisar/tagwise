mod ai;

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    text::{Line, Text},
    widgets::Paragraph,
};

use crate::{
    components::selectable_rows,
    theme::{Theme, ThemeChoice},
};
use serde::{Deserialize, Serialize};
use tagwise_app::App;
pub use tagwise_app::InitialReview;

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum HistoryLayout {
    #[default]
    Flat,
    Grouped,
    Tree,
}

impl HistoryLayout {
    fn label(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::Grouped => "Grouped",
            Self::Tree => "Tree",
        }
    }

    fn cycle(self, backwards: bool) -> Self {
        match (self, backwards) {
            (Self::Flat, false) | (Self::Tree, true) => Self::Grouped,
            (Self::Grouped, false) | (Self::Flat, true) => Self::Tree,
            (Self::Tree, false) | (Self::Grouped, true) => Self::Flat,
        }
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDiffLayout {
    #[serde(alias = "inline")]
    Overlay,
    #[default]
    Stacked,
}

fn review_label(review: InitialReview) -> &'static str {
    match review {
        InitialReview::Pending => "Pending",
        InitialReview::Rejected => "Reject",
        InitialReview::Accepted => "Accept",
    }
}

fn cycle_review(review: InitialReview, backwards: bool) -> InitialReview {
    match (review, backwards) {
        (InitialReview::Pending, false) | (InitialReview::Accepted, true) => {
            InitialReview::Rejected
        }
        (InitialReview::Rejected, false) | (InitialReview::Pending, true) => {
            InitialReview::Accepted
        }
        (InitialReview::Accepted, false) | (InitialReview::Rejected, true) => {
            InitialReview::Pending
        }
    }
}

const SETTINGS: [&str; 6] = [
    "Inspector",
    "History layout",
    "Review diff layout",
    "Theme",
    "Default batch item state",
    "AI",
];

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(default)]
pub struct Preferences {
    pub show_inspector: bool,
    pub history_layout: HistoryLayout,
    pub review_diff_layout: ReviewDiffLayout,
    pub initial_review: InitialReview,
    pub theme: ThemeChoice,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            show_inspector: true,
            history_layout: HistoryLayout::default(),
            review_diff_layout: ReviewDiffLayout::default(),
            initial_review: InitialReview::default(),
            theme: ThemeChoice::default(),
        }
    }
}

impl Preferences {
    pub fn load(app: &App) -> Result<Self> {
        Ok(app
            .load_presentation_preferences("tui_preferences")?
            .unwrap_or_default())
    }

    fn save(self, app: &App) -> Result<()> {
        app.save_presentation_preferences("tui_preferences", &self)
    }
}

pub struct Settings {
    current: Preferences,
    cursor: usize,
    undo: crate::undo::Undo<Preferences>,
    ai: Option<ai::AiSettings>,
    ai_changed: bool,
}

impl Settings {
    pub fn new(preferences: Preferences) -> Self {
        Self {
            current: preferences,
            cursor: 0,
            undo: crate::undo::Undo::default(),
            ai: None,
            ai_changed: false,
        }
    }

    pub fn typing(&self) -> bool {
        self.ai.as_ref().is_some_and(ai::AiSettings::typing)
    }

    pub fn searchable(&self) -> bool {
        self.ai.is_none()
    }

    pub fn shortcuts(&self) -> &'static str {
        self.ai.as_ref().map_or(
            "↑↓ j/k Move  ·  Home/gg and End/G First/last  ·  Enter/Space or ←/→ h/l Change  ·  d Defaults  ·  u/R Undo/redo  ·  Esc Back",
            ai::AiSettings::shortcuts,
        )
    }

    pub fn update(&mut self) {
        if let Some(ai) = &mut self.ai {
            ai.update();
        }
    }

    pub fn take_ai_changed(&mut self) -> bool {
        std::mem::take(&mut self.ai_changed)
    }

    pub fn ai_key(&mut self, event: KeyEvent, app: &App) -> bool {
        let key = event.code;
        if let Some(ai) = &mut self.ai {
            let key = ai.navigation_key(event);
            if ai.close_requested(key) {
                self.ai = None;
            } else if key == KeyCode::Char('q') && !ai.typing() {
                return false;
            } else {
                self.ai_changed |= ai.key(key, app);
            }
            return true;
        }
        let key = crate::shortcuts::horizontal_key(key);
        let open = self.cursor == SETTINGS.len() - 1
            && matches!(key, KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right);
        if open {
            match ai::AiSettings::open(app) {
                Ok(ai) => {
                    self.cursor = SETTINGS.len() - 1;
                    self.ai = Some(ai);
                }
                Err(error) => crate::notifications::error(error),
            }
        }
        open
    }

    pub fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        let Some(index) = query.find(self.cursor, SETTINGS.len(), |index| {
            query.matches(&[SETTINGS[index]])
        }) else {
            return false;
        };
        self.cursor = index;
        true
    }

    pub fn key(&mut self, key: KeyCode, app: &App, preferences: &mut Preferences) {
        let key = crate::shortcuts::horizontal_key(key);
        if let Some(cursor) = crate::list::navigate(self.cursor, key, SETTINGS.len()) {
            self.cursor = cursor;
            return;
        }

        let direction = crate::undo::Direction::from_key(key);
        let mut next = self.current;
        match key {
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => {
                match self.cursor {
                    0 => next.show_inspector = !next.show_inspector,
                    1 => next.history_layout = next.history_layout.cycle(key == KeyCode::Left),
                    2 => {
                        next.review_diff_layout = match next.review_diff_layout {
                            ReviewDiffLayout::Overlay => ReviewDiffLayout::Stacked,
                            ReviewDiffLayout::Stacked => ReviewDiffLayout::Overlay,
                        };
                    }
                    3 => next.theme = next.theme.cycle(key == KeyCode::Left),
                    4 => {
                        next.initial_review =
                            cycle_review(next.initial_review, key == KeyCode::Left)
                    }
                    _ => return,
                }
            }
            KeyCode::Char('d') => next = Preferences::default(),
            KeyCode::Char('u' | 'R') => {
                let direction = direction.expect("undo or redo key");
                let Some((_, target)) = self.undo.change(direction) else {
                    return;
                };
                next = *target;
            }
            _ => return,
        }
        match next.save(app) {
            Ok(()) => {
                if let Some(direction) = direction {
                    self.undo.complete(direction);
                } else {
                    self.undo.record(self.current, next);
                }
                self.current = next;
                *preferences = next;
            }
            Err(error) => {
                crate::notifications::error(format!("Could not update preferences: {error}"))
            }
        }
    }

    pub fn draw_controls(&self, frame: &mut Frame, area: Rect, theme: &Theme) -> bool {
        if let Some(ai) = &self.ai {
            return ai.draw_controls(frame, area, theme);
        }
        if area.width < 48 || area.height < SETTINGS.len() as u16 {
            return false;
        }
        let palette = theme.ratcn();
        let values = self.values();
        let checkbox_style = theme.checkbox_style();
        let cycle_style = theme.cycle_style();
        let button_style = ratcn::ButtonStyle {
            foreground: palette.primary,
            background: palette.background,
            focused_foreground: palette.secondary_foreground,
            focused_background: palette.secondary,
            ..ratcn::ButtonStyle::from_theme(&palette, ratcn::ButtonVariant::Ghost)
        };
        for (index, label) in SETTINGS.into_iter().enumerate() {
            let row = Rect {
                y: area.y + index as u16,
                height: 1,
                ..area
            };
            let focused = index == self.cursor;
            let [label_area, control, _] = Layout::horizontal([
                Constraint::Length(27),
                Constraint::Length(20),
                Constraint::Min(0),
            ])
            .areas(row);
            let label = theme.list_row(0, focused, [theme.key_label(label)]);
            frame
                .buffer_mut()
                .set_style(row, theme.background.patch(label.style));
            frame.render_widget(Paragraph::new(label), label_area);
            match index {
                0 => frame.render_widget(
                    ratcn::CheckboxWidget::new(values[index], self.current.show_inspector)
                        .style(checkbox_style)
                        .focused(focused),
                    control,
                ),
                5 => frame.render_widget(
                    ratcn::ButtonWidget::new("Enter Configure")
                        .ghost()
                        .style(button_style)
                        .focused(focused),
                    control,
                ),
                _ => frame.render_widget(
                    ratcn::CycleWidget::new(values[index])
                        .markers("‹", "›")
                        .style(cycle_style)
                        .focused(focused),
                    control,
                ),
            }
        }
        let details = Rect {
            y: area.y + SETTINGS.len() as u16,
            height: area.height - SETTINGS.len() as u16,
            ..area
        };
        frame.render_widget(
            Paragraph::new(vec![Line::default(), self.description(theme)])
                .style(theme.text)
                .wrap(ratatui::widgets::Wrap { trim: false }),
            details,
        );
        true
    }

    fn values(&self) -> [&'static str; SETTINGS.len()] {
        let inspector = if self.current.show_inspector {
            "On"
        } else {
            "Off"
        };
        [
            inspector,
            self.current.history_layout.label(),
            match self.current.review_diff_layout {
                ReviewDiffLayout::Overlay => "Overlay",
                ReviewDiffLayout::Stacked => "Stacked",
            },
            self.current.theme.label(),
            review_label(self.current.initial_review),
            "›",
        ]
    }

    pub fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        if let Some(ai) = &self.ai {
            return ai.view(height, theme);
        }
        let rows = SETTINGS.into_iter().zip(self.values()).enumerate();
        let mut lines: Vec<_> =
            selectable_rows(rows, Some(self.cursor), 0, theme, |(label, value)| {
                theme.key_value(label, value)
            })
            .collect();
        lines.extend([Line::default(), self.description(theme)]);
        Text::from(lines)
    }

    fn description(&self, theme: &Theme) -> Line<'static> {
        Line::styled(
            match self.cursor {
                0 => "Show contextual details beside the workspace when space permits.",
                1 => "Grouped places rollbacks below their source. Tree also indents them.",
                2 => "Stack before and after values or highlight edits in place.",
                3 => "Use ←/→ or h/l to switch themes. Changes take effect immediately.",
                4 => "Choose the starting review state of new batch items.",
                _ => "Configure Ollama and choose a model.",
            },
            theme.muted,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_focused_preference_row_uses_the_selection_background() {
        use ratatui::{Terminal, backend::TestBackend};

        for choice in [
            ThemeChoice::Classic,
            ThemeChoice::RetroVinyl,
            ThemeChoice::Paper,
        ] {
            let theme = Theme::new(choice);
            let palette = theme.ratcn();
            let mut settings = Settings::new(Preferences::default());
            let mut terminal = Terminal::new(TestBackend::new(72, 10)).unwrap();
            for cursor in [0, 3, 5] {
                settings.cursor = cursor;
                terminal
                    .draw(|frame| assert!(settings.draw_controls(frame, frame.area(), &theme)))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                for index in 0..SETTINGS.len() {
                    let expected = if index == cursor {
                        palette.secondary
                    } else {
                        palette.background
                    };
                    for x in 0..buffer.area.width {
                        assert_eq!(
                            buffer[(x, index as u16)].bg,
                            expected,
                            "{choice:?} at column {x}, row {index}, cursor {cursor}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn ai_instructions_follows_all_initial_review_states() {
        use tagwise_core::{
            BatchStatus, ExecutionStatus, ExpectedFileState, Operation, OperationBatch,
            OperationKind, ReviewStatus,
        };

        let mut batch = OperationBatch {
            id: "batch".into(),
            library_id: "music".into(),
            status: BatchStatus::Prepared,
            operations: vec![Operation {
                id: "proposal".into(),
                library_id: "music".into(),
                target: "track.mp3".into(),
                file_id: Some("track".into()),
                producer_id: tagwise_producer_manager::AI_INSTRUCTIONS_ID.into(),
                kind: OperationKind::RemoveTags {
                    fields: vec!["comment".into()],
                },
                expected: ExpectedFileState {
                    size: 1,
                    modified_unix_nanos: 0,
                    content_hash: None,
                    scan_stamp: None,
                },
                review: ReviewStatus::Pending,
                execution: ExecutionStatus::Pending,
                previous_tags: None,
                backup_reference: None,
                conflict: None,
            }],
        };
        for (setting, expected) in [
            (InitialReview::Accepted, ReviewStatus::Accepted),
            (InitialReview::Rejected, ReviewStatus::Rejected),
            (InitialReview::Pending, ReviewStatus::Pending),
        ] {
            setting.initialize(&mut batch);
            assert_eq!(batch.operations[0].review, expected);
        }
    }

    #[test]
    fn history_layout_defaults_to_flat_for_existing_preferences_and_persists_changes() {
        let app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        app.save_presentation_preferences(
            "tui_preferences",
            &serde_json::json!({"show_inspector": false}),
        )
        .unwrap();
        let mut preferences = Preferences::load(&app).unwrap();
        assert_eq!(preferences.history_layout, HistoryLayout::Flat);
        assert_eq!(preferences.initial_review, InitialReview::Pending);
        let mut screen = Settings::new(preferences);
        screen.key(KeyCode::Down, &app, &mut preferences);
        screen.key(KeyCode::Char('h'), &app, &mut preferences);
        assert_eq!(preferences.history_layout, HistoryLayout::Tree);
        screen.key(KeyCode::Char('l'), &app, &mut preferences);
        assert_eq!(preferences.history_layout, HistoryLayout::Flat);
        assert!(!preferences.show_inspector);
        assert_eq!(Preferences::load(&app).unwrap(), preferences);
    }

    #[test]
    fn review_diff_layout_is_persisted_and_can_be_undone() {
        let app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        let mut preferences = Preferences::load(&app).unwrap();
        assert_eq!(preferences.review_diff_layout, ReviewDiffLayout::Stacked);
        let mut screen = Settings::new(preferences);
        screen.key(KeyCode::Down, &app, &mut preferences);
        screen.key(KeyCode::Down, &app, &mut preferences);
        screen.key(KeyCode::Enter, &app, &mut preferences);
        assert_eq!(preferences.review_diff_layout, ReviewDiffLayout::Overlay);
        assert_eq!(Preferences::load(&app).unwrap(), preferences);

        screen.key(KeyCode::Char('u'), &app, &mut preferences);
        assert_eq!(preferences.review_diff_layout, ReviewDiffLayout::Stacked);
        assert_eq!(Preferences::load(&app).unwrap(), preferences);
    }

    #[test]
    fn default_batch_item_state_cycles_and_persists() {
        let app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        let mut preferences = Preferences::load(&app).unwrap();
        let mut screen = Settings::new(preferences);
        screen.key(KeyCode::End, &app, &mut preferences);
        screen.key(KeyCode::Up, &app, &mut preferences);

        for (key, expected) in [
            (KeyCode::Right, InitialReview::Rejected),
            (KeyCode::Right, InitialReview::Accepted),
            (KeyCode::Right, InitialReview::Pending),
            (KeyCode::Left, InitialReview::Accepted),
        ] {
            screen.key(key, &app, &mut preferences);
            assert_eq!(preferences.initial_review, expected);
            assert_eq!(Preferences::load(&app).unwrap(), preferences);
        }
    }

    #[test]
    fn theme_cycles_in_both_directions_and_persists() {
        let app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        let mut preferences: Preferences =
            serde_json::from_str(r#"{"show_inspector":false}"#).unwrap();
        assert_eq!(preferences.theme, ThemeChoice::Classic);
        let mut screen = Settings::new(preferences);
        screen.key(KeyCode::End, &app, &mut preferences);
        screen.key(KeyCode::Up, &app, &mut preferences);
        screen.key(KeyCode::Up, &app, &mut preferences);

        for (key, expected) in [
            (KeyCode::Right, ThemeChoice::Midnight),
            (KeyCode::Right, ThemeChoice::Forest),
            (KeyCode::Right, ThemeChoice::Paper),
            (KeyCode::Right, ThemeChoice::RetroVinyl),
            (KeyCode::Right, ThemeChoice::Classic),
            (KeyCode::Left, ThemeChoice::RetroVinyl),
            (KeyCode::Left, ThemeChoice::Paper),
            (KeyCode::Char('u'), ThemeChoice::RetroVinyl),
        ] {
            screen.key(key, &app, &mut preferences);
            assert_eq!(preferences.theme, expected);
            assert!(!preferences.show_inspector);
            assert_eq!(Preferences::load(&app).unwrap(), preferences);
        }
    }

    #[test]
    fn changes_take_effect_immediately_and_defaults_can_be_restored() {
        let app = crate::test_app(tagwise_database::open_in_memory().unwrap());
        let mut preferences = Preferences::load(&app).unwrap();
        assert_eq!(preferences, Preferences::default());
        let mut screen = Settings::new(preferences);
        screen.key(KeyCode::Enter, &app, &mut preferences);

        assert!(!preferences.show_inspector);
        assert_eq!(Preferences::load(&app).unwrap(), preferences);
        let modified = preferences;
        screen.key(KeyCode::Char('d'), &app, &mut preferences);
        assert_eq!(Preferences::load(&app).unwrap(), Preferences::default());
        screen.key(KeyCode::Char('u'), &app, &mut preferences);
        assert_eq!(preferences, modified);
        assert_eq!(Preferences::load(&app).unwrap(), modified);
        screen.key(KeyCode::Char('R'), &app, &mut preferences);
        assert_eq!(preferences, Preferences::default());
    }
}
