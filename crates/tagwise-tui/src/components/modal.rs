use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::Style,
    text::Text,
    widgets::{Clear, Paragraph, Wrap},
};

use super::draw_panel;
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
    let palette = theme.ratcn();
    let bounds = frame.area();
    ratcn::runtime::Ratcn::<(), ()>::new().render(frame, bounds, &(), &palette, |ctx| {
        let dialog = ratcn::Dialog::new()
            .title(title)
            .style(|theme| ratcn::DialogStyle {
                border_style: ratcn::BorderStyle::Single,
                ..ratcn::DialogStyle::from_theme(theme)
            })
            .outer_width(66)
            .outer_height(height.saturating_add(3))
            .content(height.saturating_sub(3), {
                let text = text.clone();
                move |ctx| {
                    ctx.paint_widget(Paragraph::new(text).wrap(Wrap { trim: true }), ctx.area());
                }
            })
            .action("accept", ratcn::Button::new("[y] OK"))
            .action("decline", ratcn::Button::new("[n] No").secondary());
        ctx.modal("confirmation", dialog, bounds);
    });
}
