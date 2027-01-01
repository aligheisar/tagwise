use crossterm::event::KeyCode;
pub fn edge(key: KeyCode, len: usize) -> Option<usize> {
    match key {
        KeyCode::Home => Some(0),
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

pub fn navigate_choices(cursor: usize, key: KeyCode, len: usize) -> Option<usize> {
    let key = match crate::shortcuts::horizontal_key(key) {
        KeyCode::Left => KeyCode::Up,
        KeyCode::Right => KeyCode::Down,
        key => key,
    };
    navigate(cursor, key, len)
}

pub fn visible<T>(items: &[T], cursor: usize, height: usize) -> impl Iterator<Item = (usize, &T)> {
    let start = (cursor + 1).saturating_sub(height);
    items.iter().enumerate().skip(start).take(height)
}

/// Holds the window steady on upward movement until the cursor reaches its midpoint.
#[derive(Default)]
pub struct Viewport {
    top: std::cell::Cell<usize>,
    cursor: std::cell::Cell<usize>,
}

impl Viewport {
    pub fn visible<'a, T>(
        &self,
        items: &'a [T],
        cursor: usize,
        height: usize,
    ) -> impl Iterator<Item = (usize, &'a T)> + use<'a, T> {
        let previous = self.cursor.replace(cursor);
        let mut top = self.top.get().min(items.len().saturating_sub(height));
        if cursor < previous {
            top = top.min(cursor.saturating_sub(height / 2));
        }
        top = top.min(cursor).max((cursor + 1).saturating_sub(height));
        self.top.set(top);
        items.iter().enumerate().skip(top).take(height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_up_from_bottom_reaches_midpoint_before_scrolling() {
        let viewport = Viewport::default();
        let items = [(); 20];
        let first = |cursor| viewport.visible(&items, cursor, 5).next().unwrap().0;
        assert_eq!(first(9), 5);
        assert_eq!(first(8), 5);
        assert_eq!(first(7), 5);
        assert_eq!(first(6), 4);
        assert_eq!(first(8), 4);
        assert_eq!(first(9), 5);
        assert_eq!(first(0), 0);
    }
}
