use std::{
    collections::VecDeque,
    fmt::Display,
    sync::Mutex,
    time::{Duration, Instant},
};

use ratatui::{
    Frame,
    layout::Rect,
    widgets::{Clear, Paragraph, Wrap},
};

use crate::theme::Theme;

static ERRORS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

pub fn error(message: impl Display) {
    ERRORS.lock().unwrap().push_back(message.to_string());
}

pub fn report<T, E: Display>(result: Result<T, E>) {
    if let Err(message) = result {
        error(message);
    }
}

#[derive(Default)]
pub struct Notifications {
    active: Option<(String, Instant)>,
}

impl Notifications {
    pub fn dismiss(&mut self) -> bool {
        self.active.take().is_some()
    }

    pub fn update(&mut self, now: Instant) {
        if self.active.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.dismiss();
        }
        if self.active.is_none()
            && let Some(message) = ERRORS.lock().unwrap().pop_front()
        {
            self.active = Some((message, now + Duration::from_secs(10)));
        }
    }

    pub fn draw(&self, frame: &mut Frame, theme: &Theme) {
        let Some((message, _)) = &self.active else {
            return;
        };
        let area = frame.area();
        if area.width < 3 || area.height < 3 {
            return;
        }
        let width = area.width.min(72);
        let paragraph = Paragraph::new(message.escape_debug().to_string())
            .style(theme.assistant_surface)
            .wrap(Wrap { trim: true })
            .block(
                theme
                    .panel(" Error · F12 Dismiss ")
                    .border_style(theme.danger),
            );
        let height = paragraph
            .line_count(width - 2)
            .min(usize::from(area.height)) as u16;
        let footer = area.height.saturating_sub(height).min(2);
        let popup = Rect::new(
            area.right() - width,
            area.bottom() - height - footer,
            width,
            height,
        );
        frame.render_widget(Clear, popup);
        frame.render_widget(paragraph, popup);
    }
}
