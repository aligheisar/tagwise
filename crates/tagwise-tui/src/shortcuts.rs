use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};

pub const WORKSPACE_ASSISTANT: KeyCode = KeyCode::F(8);

// Carry modified editing keys through the existing KeyCode handlers.
pub const DELETE_WORD: KeyCode = KeyCode::Char('\u{17}');
pub const PREVIOUS_WORD: KeyCode = KeyCode::Char('\u{02}');
pub const REPLACE_PRODUCER: KeyCode = KeyCode::Char('\u{03}');

pub const NEXT_WORD: KeyCode = KeyCode::Char('\u{06}');

pub fn horizontal_key(key: KeyCode) -> KeyCode {
    match key {
        KeyCode::Char('h') => KeyCode::Left,
        KeyCode::Char('l') => KeyCode::Right,
        key => key,
    }
}

pub fn half_page_direction(key: KeyEvent) -> Option<bool> {
    match (key.modifiers, key.code) {
        (KeyModifiers::CONTROL, KeyCode::Char('d')) => Some(true),
        (KeyModifiers::CONTROL, KeyCode::Char('u')) => Some(false),
        _ => None,
    }
}

pub fn half_page_rows(height: u16) -> u16 {
    (height / 2).max(1)
}

pub fn word_editing_key(key: KeyEvent) -> Option<KeyCode> {
    match (key.modifiers, key.code) {
        (_, DELETE_WORD) => Some(DELETE_WORD),
        (KeyModifiers::CONTROL, KeyCode::Backspace | KeyCode::Char('h' | 'w')) => Some(DELETE_WORD),
        (KeyModifiers::CONTROL, KeyCode::Left) => Some(PREVIOUS_WORD),
        (KeyModifiers::CONTROL, KeyCode::Right) => Some(NEXT_WORD),
        _ => None,
    }
}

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
        replace_producer: bool,
    ) -> Option<KeyCode> {
        if half_page_direction(key).is_some() {
            self.clear();
            return None;
        }

        if let Some(edit) = word_editing_key(key)
            && (typing || edit == DELETE_WORD)
        {
            self.clear();
            return typing.then_some(edit);
        }

        let prefix = !typing
            && !working
            && key.modifiers.is_empty()
            && (key.code == KeyCode::Char('g')
                || (remove && key.code == KeyCode::Char('d'))
                || (replace_producer && key.code == KeyCode::Char('c')));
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
            return Some(match key.code {
                KeyCode::Char('g') => KeyCode::Home,
                KeyCode::Char('d') => KeyCode::Delete,
                _ => REPLACE_PRODUCER,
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
    fn half_page_shortcuts_do_not_reach_plain_key_handlers() {
        let mut shortcuts = Shortcuts::default();
        for (character, down) in [('d', true), ('u', false)] {
            let code = KeyCode::Char(character);
            let modified = KeyEvent::new(code, KeyModifiers::CONTROL);
            let plain = KeyEvent::new(code, KeyModifiers::NONE);
            assert_eq!(half_page_direction(modified), Some(down));
            assert_eq!(half_page_direction(plain), None);
            for typing in [true, false] {
                assert_eq!(shortcuts.key(modified, typing, false, false, false), None);
                assert_eq!(
                    shortcuts.key(plain, typing, false, false, false),
                    Some(code)
                );
            }
        }
        assert_eq!(half_page_rows(11), 5);
        assert_eq!(half_page_rows(1), 1);
    }

    #[test]
    fn resolves_only_consecutive_prefixes_outside_text_inputs() {
        let mut shortcuts = Shortcuts::default();
        let event = |character| KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
        assert_eq!(shortcuts.key(event('g'), false, true, false, false), None);
        assert_eq!(
            shortcuts.key(event('j'), false, true, false, false),
            Some(KeyCode::Char('j'))
        );
        assert_eq!(shortcuts.key(event('g'), false, true, false, false), None);
        assert_eq!(
            shortcuts.key(event('g'), false, true, false, false),
            Some(KeyCode::Home)
        );
        assert_eq!(shortcuts.key(event('d'), false, true, false, false), None);
        let mut repeat = event('d');
        repeat.kind = KeyEventKind::Repeat;
        assert_eq!(shortcuts.key(repeat, false, true, false, false), None);
        assert_eq!(
            shortcuts.key(event('d'), false, true, false, false),
            Some(KeyCode::Delete)
        );
        assert_eq!(
            shortcuts.key(event('d'), false, false, false, false),
            Some(KeyCode::Char('d'))
        );
        for character in ['g', 'd'] {
            assert_eq!(
                shortcuts.key(event(character), true, false, false, false),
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
            assert_eq!(shortcuts.key(event, false, false, false, false), Some(code));
            input.key(shortcuts.key(event, true, false, false, false).unwrap());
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
            shortcuts.key(backspace, true, false, false, false),
            Some(KeyCode::Backspace)
        );

        for code in [KeyCode::Backspace, KeyCode::Char('h'), KeyCode::Char('w')] {
            let event = KeyEvent::new(code, KeyModifiers::CONTROL);
            assert_eq!(shortcuts.key(event, false, false, false, false), None);
            let key = shortcuts.key(event, true, false, false, false).unwrap();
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
