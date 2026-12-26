use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};

// Carry modified editing keys through the existing KeyCode handlers.
pub const DELETE_WORD: KeyCode = KeyCode::Char('\u{17}');
pub const PREVIOUS_WORD: KeyCode = KeyCode::Char('\u{02}');
pub const NEXT_WORD: KeyCode = KeyCode::Char('\u{06}');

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
        // Some terminals send Ctrl+H for Ctrl+Backspace.
        if key.code == DELETE_WORD
            || (key.modifiers == KeyModifiers::CONTROL
                && matches!(key.code, KeyCode::Backspace | KeyCode::Char('h' | 'w')))
        {
            self.clear();
            return typing.then_some(DELETE_WORD);
        }

        if typing && key.modifiers == KeyModifiers::CONTROL {
            let movement = match key.code {
                KeyCode::Left => Some(PREVIOUS_WORD),
                KeyCode::Right => Some(NEXT_WORD),
                _ => None,
            };
            if movement.is_some() {
                self.clear();
                return movement;
            }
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
    fn ctrl_arrows_move_between_words_while_typing() {
        use crate::components::{InputKind, TextInput};

        let mut shortcuts = Shortcuts::default();
        let mut input = TextInput::new("one  東京 three".into(), InputKind::Text);
        for code in [KeyCode::Left, KeyCode::Left, KeyCode::Left, KeyCode::Right] {
            let event = KeyEvent::new(code, KeyModifiers::CONTROL);
            assert_eq!(shortcuts.key(event, false, false, false), Some(code));
            input.key(shortcuts.key(event, true, false, false).unwrap());
        }
        input.key(KeyCode::Char('!'));
        assert_eq!(input.value(), "one  !東京 three");
    }

    #[test]
    fn word_delete_shortcuts_work_in_all_input_kinds() {
        use crate::components::{Edit, InputKind, TextInput};

        let mut shortcuts = Shortcuts::default();
        let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(
            shortcuts.key(backspace, true, false, false),
            Some(KeyCode::Backspace)
        );

        for code in [KeyCode::Backspace, KeyCode::Char('h'), KeyCode::Char('w')] {
            let event = KeyEvent::new(code, KeyModifiers::CONTROL);
            assert_eq!(shortcuts.key(event, false, false, false), None);
            let key = shortcuts.key(event, true, false, false).unwrap();
            for (start, kind, expected) in [
                ("Björk 東京  ", InputKind::Text, "Björk "),
                ("-1234", InputKind::Integer, ""),
                ("-1.25e+3", InputKind::Number, ""),
            ] {
                let mut input = TextInput::new(start.into(), kind);
                assert!(matches!(input.key(key), Edit::Pending));
                assert!(
                    matches!(input.key(KeyCode::Enter), Edit::Confirm(value) if value == expected)
                );
            }
        }
    }
}
