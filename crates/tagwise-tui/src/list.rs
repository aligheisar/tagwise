use crossterm::event::KeyCode;
pub fn edge(key: KeyCode, len: usize) -> Option<usize> {
    match key {
        KeyCode::Home | KeyCode::Char('g') => Some(0),
        KeyCode::End | KeyCode::Char('G') => Some(len.saturating_sub(1)),
        _ => None,
    }
}

pub fn navigate(cursor: usize, key: KeyCode, len: usize) -> Option<usize> {
    let last = len.saturating_sub(1);
    edge(key, len).or_else(|| match key {
        KeyCode::Up | KeyCode::Char('k') => Some(cursor.saturating_sub(1)),
        KeyCode::Down | KeyCode::Char('j') => Some(cursor.saturating_add(1).min(last)),
        _ => None,
    })
}

pub fn visible<T>(items: &[T], cursor: usize, height: usize) -> impl Iterator<Item = (usize, &T)> {
    let start = (cursor + 1).saturating_sub(height);
    items.iter().enumerate().skip(start).take(height)
}
