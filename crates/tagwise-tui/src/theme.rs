use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders},
};

pub struct Theme {
    pub text: Style,
    pub muted: Style,
    pub accent: Style,
    pub heading: Style,
    pub folder: Style,
    pub file: Style,
    pub success: Style,
    pub warning: Style,
    pub rollback: Style,
    pub danger: Style,
    pub search_match: Style,
    border: Style,
    selection: Style,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            text: Style::new().fg(Color::Reset),
            muted: Style::new().fg(Color::Gray),
            accent: Style::new()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
            heading: Style::new()
                .fg(Color::LightMagenta)
                .add_modifier(Modifier::BOLD),
            folder: Style::new()
                .fg(Color::LightBlue)
                .add_modifier(Modifier::BOLD),
            file: Style::new(),
            success: Style::new().fg(Color::LightGreen),
            warning: Style::new().fg(Color::LightYellow),
            rollback: Style::new()
                .fg(Color::LightMagenta)
                .add_modifier(Modifier::BOLD),
            danger: Style::new().fg(Color::LightRed),
            search_match: Style::new().bg(Color::Rgb(28, 44, 44)),
            border: Style::new().fg(Color::Blue),
            selection: Style::new()
                .bg(Color::Rgb(30, 48, 73))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        }
    }
}

impl Theme {
    pub fn panel(&self, title: &'static str) -> Block<'static> {
        Block::default()
            .title(Span::styled(title, self.heading))
            .borders(Borders::ALL)
            .border_style(self.border)
    }

    pub fn key_value<'a>(
        &self,
        label: impl std::fmt::Display,
        value: impl Into<std::borrow::Cow<'a, str>>,
    ) -> [Span<'a>; 2] {
        [self.key_label(format!("{label}  ")), Span::raw(value)]
    }

    pub fn key_label<'a>(&self, label: impl Into<std::borrow::Cow<'a, str>>) -> Span<'a> {
        Span::styled(label, self.accent.remove_modifier(Modifier::BOLD))
    }

    pub fn list_row(
        &self,
        depth: usize,
        selected: bool,
        content: impl IntoIterator<Item = Span<'static>>,
    ) -> Line<'static> {
        let marker = if selected { ">" } else { " " };
        let marker_style = if selected { self.accent } else { self.muted };
        let spans = std::iter::once(Span::styled(
            format!("{marker} {}", "  ".repeat(depth)),
            marker_style,
        ))
        .chain(content)
        .collect::<Vec<_>>();
        let row = Line::from(spans);
        if selected {
            row.style(self.selection)
        } else {
            row
        }
    }
}
