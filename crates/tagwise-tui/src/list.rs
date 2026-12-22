use crossterm::event::KeyCode;
pub fn edge(key: KeyCode, len: usize) -> Option<usize> {
    match key {
        KeyCode::Home | KeyCode::Char('g') => Some(0),
        KeyCode::End | KeyCode::Char('G') => Some(len.saturating_sub(1)),
        _ => None,
    }
}
