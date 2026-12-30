use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::Style,
    text::{Line, Text},
    widgets::{Clear, Paragraph, Wrap},
};

use super::{draw_panel, split_footer};
use crate::theme::Theme;

/// Draws a centered overlay and returns the area inside its frame.
pub fn panel(
    frame: &mut Frame,
    bounds: Rect,
    width: u16,
    height: u16,
    title: &'static str,
    background: Style,
    theme: &Theme,
) -> Rect {
    let [column] = Layout::horizontal([Constraint::Length(width.min(bounds.width))])
        .flex(Flex::Center)
        .areas(bounds);
    let [area] = Layout::vertical([Constraint::Length(height.min(bounds.height))])
        .flex(Flex::Center)
        .areas(column);
    frame.render_widget(Clear, area);
    frame.buffer_mut().set_style(area, background);
    draw_panel(frame, area, theme.panel(title))
}

pub fn confirmation(
    frame: &mut Frame,
    title: &'static str,
    text: Text<'static>,
    height: u16,
    theme: &Theme,
) {
    let inner = panel(
        frame,
        frame.area(),
        64,
        height,
        title,
        theme.background,
        theme,
    );
    let [message, buttons] = split_footer(inner, 1);
    frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), message);
    frame.render_widget(
        Paragraph::new(Line::styled("[y] OK    [n] No", theme.accent)).centered(),
        buttons,
    );
}
