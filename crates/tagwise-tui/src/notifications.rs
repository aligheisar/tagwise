use std::{
    collections::VecDeque,
    fmt::Display,
    sync::Mutex,
    time::{Duration, Instant},
};

use ratatui::Frame;
use ratcn::{Toast, ToastEntry, ToasterWidget};

use crate::{components::display_text, theme::Theme};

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
        let entries = [ToastEntry::new(
            Toast::error("Error · F12 Dismiss")
                .with_description(display_text(message))
                .persistent(),
            Duration::ZERO,
        )];
        frame.render_widget(
            ToasterWidget::from_entries(&entries, Duration::ZERO)
                .style(ratcn::ToasterStyle {
                    border_style: ratcn::BorderStyle::Single,
                    ..ratcn::ToasterStyle::from_theme(&theme.ratcn())
                })
                .toast_width(72)
                .inset(0, 2),
            frame.area(),
        );
    }
}
