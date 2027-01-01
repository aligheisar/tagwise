use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders},
};
use serde::{Deserialize, Serialize};

const CLASSIC_TREE_FOLDER: Color = Color::Rgb(41, 118, 194);

pub struct Theme {
    pub background: Style,
    pub assistant_surface: Style,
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
    marked: Color,
    focused_mark: Color,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    Midnight,
    Forest,
    Paper,
    RetroVinyl,
    #[default]
    #[serde(other)]
    Classic,
}

impl ThemeChoice {
    pub fn label(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::Midnight => "Midnight",
            Self::Forest => "Forest",
            Self::Paper => "Paper",
            Self::RetroVinyl => "Retro Vinyl",
        }
    }

    pub fn cycle(self, backwards: bool) -> Self {
        match (self, backwards) {
            (Self::Classic, false) | (Self::Forest, true) => Self::Midnight,
            (Self::Midnight, false) | (Self::Paper, true) => Self::Forest,
            (Self::Forest, false) | (Self::RetroVinyl, true) => Self::Paper,
            (Self::Paper, false) | (Self::Classic, true) => Self::RetroVinyl,
            (Self::RetroVinyl, false) | (Self::Midnight, true) => Self::Classic,
        }
    }

    fn palette(self) -> Palette {
        match self {
            Self::Classic => Palette {
                background: Color::Reset,
                assistant_background: rgb(0x182027),
                text: Color::Reset,
                muted: Color::Gray,
                accent: Color::LightCyan,
                heading: Color::LightMagenta,
                folder: Color::LightBlue,
                success: Color::LightGreen,
                warning: Color::LightYellow,
                danger: Color::LightRed,
                search: rgb(0x1c2c2c),
                border: Color::Blue,
                selection: rgb(0x1e3049),
                marked: rgb(0x254235),
                focused_mark: rgb(0x355846),
                selected_text: Color::White,
            },
            Self::Midnight => Palette {
                background: rgb(0x111827),
                assistant_background: rgb(0x1b2437),
                text: rgb(0xe5edf9),
                muted: rgb(0xa0aec4),
                accent: rgb(0x80dfff),
                heading: rgb(0xc4b5fd),
                folder: rgb(0x91b8ff),
                success: rgb(0x86efac),
                warning: rgb(0xfacc79),
                danger: rgb(0xfda4af),
                search: rgb(0x253c50),
                border: rgb(0x6c89bd),
                selection: rgb(0x283756),
                marked: rgb(0x27484a),
                focused_mark: rgb(0x365e60),
                selected_text: rgb(0xffffff),
            },
            Self::Forest => Palette {
                background: rgb(0x14231d),
                assistant_background: rgb(0x203329),
                text: rgb(0xe5f0e2),
                muted: rgb(0xa5bba9),
                accent: rgb(0x8ce6b5),
                heading: rgb(0xdef39a),
                folder: rgb(0x9adcc8),
                success: rgb(0xa9e677),
                warning: rgb(0xffd28a),
                danger: rgb(0xffa9a0),
                search: rgb(0x324539),
                border: rgb(0x729c7f),
                selection: rgb(0x304c3e),
                marked: rgb(0x3e4b29),
                focused_mark: rgb(0x515f35),
                selected_text: rgb(0xffffff),
            },
            Self::Paper => Palette {
                background: rgb(0xfaf4e8),
                assistant_background: rgb(0xf1e8d7),
                text: rgb(0x332820),
                muted: rgb(0x6b594b),
                accent: rgb(0x075d65),
                heading: rgb(0x783859),
                folder: rgb(0x244e80),
                success: rgb(0x316331),
                warning: rgb(0x795000),
                danger: rgb(0x9a2c31),
                search: rgb(0xeaddae),
                border: rgb(0x8b7060),
                selection: rgb(0xe6dccb),
                marked: rgb(0xcbdcc3),
                focused_mark: rgb(0xb5cba9),
                selected_text: rgb(0x282018),
            },
            Self::RetroVinyl => Palette {
                background: rgb(0x192f28),
                assistant_background: rgb(0x263e34),
                text: rgb(0xf6e2b9),
                muted: rgb(0xc8b48d),
                accent: rgb(0xffa06b),
                heading: rgb(0xffd18a),
                folder: rgb(0xe8cda2),
                success: rgb(0xb7d396),
                warning: rgb(0xffbd58),
                danger: rgb(0xff9d91),
                search: rgb(0x514020),
                border: rgb(0x9b8052),
                selection: rgb(0x592c25),
                marked: rgb(0x385843),
                focused_mark: rgb(0x496e54),
                selected_text: rgb(0xffedcd),
            },
        }
    }
}

struct Palette {
    background: Color,
    assistant_background: Color,
    text: Color,
    muted: Color,
    accent: Color,
    heading: Color,
    folder: Color,
    success: Color,
    warning: Color,
    danger: Color,
    search: Color,
    border: Color,
    selection: Color,
    marked: Color,
    focused_mark: Color,
    selected_text: Color,
}

fn rgb(hex: u32) -> Color {
    let [_, red, green, blue] = hex.to_be_bytes();
    Color::Rgb(red, green, blue)
}

impl Default for Theme {
    fn default() -> Self {
        Self::new(ThemeChoice::default())
    }
}

impl Theme {
    pub fn ratcn(&self) -> ratcn::Theme {
        let mut theme = ratcn::Theme::default_dark();
        theme.foreground = self.text.fg.unwrap_or(Color::Reset);
        theme.muted_foreground = self.muted.fg.unwrap_or(Color::Gray);
        theme.background = self.background.bg.unwrap_or(Color::Reset);
        theme.surface = self.assistant_surface.bg.unwrap_or(Color::Black);
        theme.field = theme.background;
        theme.primary = self.accent.fg.unwrap_or(Color::Cyan);
        theme.primary_foreground = if theme.background == Color::Reset {
            Color::Black
        } else {
            theme.background
        };
        theme.secondary = self.selection.bg.unwrap_or(theme.surface);
        theme.secondary_foreground = self.selection.fg.unwrap_or(theme.foreground);
        theme.accent = self.folder.fg.unwrap_or(theme.primary);
        theme.destructive = self.danger.fg.unwrap_or(Color::Red);
        theme.warning = self.warning.fg.unwrap_or(Color::Yellow);
        theme.border = self.border.fg.unwrap_or(Color::Reset);
        theme.ring = theme.primary;
        theme.cursor = theme.primary;
        theme
    }

    pub fn checkbox_style(&self) -> ratcn::CheckboxStyle {
        let palette = self.ratcn();
        ratcn::CheckboxStyle {
            focused_background: palette.secondary,
            focused_foreground: palette.secondary_foreground,
            ..ratcn::CheckboxStyle::from_theme(&palette)
        }
    }

    pub fn cycle_style(&self) -> ratcn::CycleStyle {
        let palette = self.ratcn();
        ratcn::CycleStyle {
            background: palette.background,
            focused_background: palette.secondary,
            focused_foreground: palette.secondary_foreground,
            ..ratcn::CycleStyle::from_theme(&palette)
        }
    }

    pub fn select_style(&self) -> ratcn::SelectStyle {
        let palette = self.ratcn();
        ratcn::SelectStyle {
            border_style: ratcn::BorderStyle::Single,
            focused_option_foreground: palette.secondary_foreground,
            focused_option_background: palette.secondary,
            selected_focused_foreground: palette.secondary_foreground,
            selected_focused_background: palette.secondary,
            ..ratcn::SelectStyle::from_theme(&palette)
        }
    }

    pub fn new(choice: ThemeChoice) -> Self {
        let palette = choice.palette();
        let bold = |color| Style::new().fg(color).add_modifier(Modifier::BOLD);
        let text = Style::new().fg(palette.text);
        Self {
            background: text.bg(palette.background),
            assistant_surface: Style::new()
                .fg(if palette.text == Color::Reset {
                    Color::Gray
                } else {
                    palette.text
                })
                .bg(palette.assistant_background),
            text,
            muted: Style::new().fg(palette.muted),
            accent: bold(palette.accent),
            heading: bold(palette.heading),
            folder: bold(palette.folder),
            file: Style::new(),
            success: Style::new().fg(palette.success),
            warning: Style::new().fg(palette.warning),
            rollback: bold(palette.heading),
            danger: Style::new().fg(palette.danger),
            search_match: Style::new().bg(palette.search),
            border: Style::new().fg(palette.border),
            selection: bold(palette.selected_text).bg(palette.selection),
            marked: palette.marked,
            focused_mark: palette.focused_mark,
        }
    }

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

    pub fn tree_folder(&self) -> Style {
        if self.text.fg == Some(Color::Reset) {
            self.accent.fg(CLASSIC_TREE_FOLDER)
        } else {
            self.accent
        }
    }

    pub fn tree_row(
        &self,
        depth: usize,
        selected: bool,
        matched: bool,
        content: impl IntoIterator<Item = Span<'static>>,
    ) -> Line<'static> {
        let mut row = self.list_row(depth, selected, content);
        if matched {
            if selected {
                row.style = row.style.add_modifier(Modifier::UNDERLINED);
            } else {
                row.style = row.style.patch(self.search_match);
            }
        }
        let foreground = if matched || selected {
            self.selection.fg
        } else {
            self.text.fg.filter(|color| *color == Color::Reset)
        };
        if let Some(foreground) = foreground {
            for span in &mut row.spans {
                let color = if span.style.fg == Some(CLASSIC_TREE_FOLDER) {
                    if selected || matched {
                        Color::Rgb(155, 203, 255)
                    } else {
                        CLASSIC_TREE_FOLDER
                    }
                } else {
                    foreground
                };
                span.style = span.style.fg(color);
            }
        }
        row
    }

    pub fn mark_row(&self, mut row: Line<'static>, marked: bool, focused: bool) -> Line<'static> {
        if marked {
            let foreground = self.selection.fg.unwrap_or(Color::Reset);
            row.style = row
                .style
                .bg(if focused {
                    self.focused_mark
                } else {
                    self.marked
                })
                .fg(foreground);
            for span in &mut row.spans {
                if span.style.fg == Some(Color::Reset) {
                    span.style = span.style.fg(foreground);
                }
            }
        }
        row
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
