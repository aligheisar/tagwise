use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};

// Use a control character to carry Ctrl+W through the existing KeyCode handlers.
pub const DELETE_WORD: KeyCode = KeyCode::Char('\u{17}');

#[derive(Default)]
pub struct Shortcuts {
    pending: Option<(KeyCode, Instant)>,
}

impl Shortcuts {
    pub fn clear(&mut self) {
        self.pending = None;
    }

    pub fn key(
        &mut self,
        key: KeyEvent,
        typing: bool,
        remove: bool,
        working: bool,
    ) -> Option<KeyCode> {
        if key.code == DELETE_WORD
            || (key.code == KeyCode::Char('w') && key.modifiers == KeyModifiers::CONTROL)
        {
            self.clear();
            return typing.then_some(DELETE_WORD);
        }

        let prefix = !typing
            && !working
            && key.modifiers.is_empty()
            && (key.code == KeyCode::Char('g') || (remove && key.code == KeyCode::Char('d')));
        if !prefix {
            self.clear();
            return Some(key.code);
        }
        if key.kind == KeyEventKind::Repeat {
            return None;
        }
        if self.pending.take().is_some_and(|(previous, time)| {
            previous == key.code && time.elapsed() < Duration::from_secs(1)
        }) {
            return Some(if key.code == KeyCode::Char('g') {
                KeyCode::Home
            } else {
                KeyCode::Delete
            });
        }
        self.pending = Some((key.code, Instant::now()));
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_consecutive_prefixes_outside_text_inputs() {
        let mut shortcuts = Shortcuts::default();
        let event = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
        assert_eq!(shortcuts.key(event('g'), false, true, false), None);
        assert_eq!(
            shortcuts.key(event('j'), false, true, false),
            Some(KeyCode::Char('j'))
        );
        assert_eq!(shortcuts.key(event('g'), false, true, false), None);
        assert_eq!(
            shortcuts.key(event('g'), false, true, false),
            Some(KeyCode::Home)
        );
        assert_eq!(shortcuts.key(event('d'), false, true, false), None);
        let mut repeat = event('d');
        repeat.kind = KeyEventKind::Repeat;
        assert_eq!(shortcuts.key(repeat, false, true, false), None);
        assert_eq!(
            shortcuts.key(event('d'), false, true, false),
            Some(KeyCode::Delete)
        );
        assert_eq!(
            shortcuts.key(event('d'), false, false, false),
            Some(KeyCode::Char('d'))
        );
        for character in ['g', 'd'] {
            assert_eq!(
                shortcuts.key(event(character), true, false, false),
                Some(KeyCode::Char(character))
            );
        }
    }

    #[test]
    fn ctrl_w_deletes_a_word_in_text_and_numeric_inputs() {
        use crate::components::{Edit, InputKind, TextInput};

        let mut shortcuts = Shortcuts::default();
        let ctrl_w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(shortcuts.key(ctrl_w, false, false, false), None);
        let key = shortcuts.key(ctrl_w, true, false, false).unwrap();
        for (start, kind, expected) in [
            ("Björk 東京  ", InputKind::Text, "Björk "),
            ("-1234", InputKind::Integer, ""),
        ] {
            let mut input = TextInput::new(start.into(), kind);
            assert!(matches!(input.key(key), Edit::Pending));
            assert!(matches!(input.key(KeyCode::Enter), Edit::Confirm(value) if value == expected));
        }
    }
}
