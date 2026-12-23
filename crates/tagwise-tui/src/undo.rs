use crossterm::event::KeyCode;

#[derive(Clone, Copy)]
pub enum Direction {
    Undo,
    Redo,
}

impl Direction {
    pub fn from_key(key: KeyCode) -> Option<Self> {
        match key {
            KeyCode::Char('u') => Some(Self::Undo),
            KeyCode::Char('R') => Some(Self::Redo),
            _ => None,
        }
    }
}

pub struct Undo<T> {
    past: Vec<(T, T)>,
    future: Vec<(T, T)>,
}

impl<T> Default for Undo<T> {
    fn default() -> Self {
        Self {
            past: Vec::new(),
            future: Vec::new(),
        }
    }
}

impl<T: PartialEq> Undo<T> {
    pub fn record(&mut self, before: T, after: T) {
        if before != after {
            self.past.push((before, after));
            self.future.clear();
        }
    }

    /// The expected current state and the state to restore.
    pub fn change(&self, direction: Direction) -> Option<(&T, &T)> {
        match direction {
            Direction::Undo => self.past.last().map(|(before, after)| (after, before)),
            Direction::Redo => self.future.last().map(|(before, after)| (before, after)),
        }
    }

    pub fn complete(&mut self, direction: Direction) {
        let (source, destination) = match direction {
            Direction::Undo => (&mut self.past, &mut self.future),
            Direction::Redo => (&mut self.future, &mut self.past),
        };
        if let Some(change) = source.pop() {
            destination.push(change);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_change_clears_redo() {
        let mut history = Undo::default();
        history.record(0, 1);
        assert_eq!(history.change(Direction::Undo), Some((&1, &0)));
        history.complete(Direction::Undo);
        history.record(0, 0);
        assert_eq!(history.change(Direction::Redo), Some((&0, &1)));
        history.record(0, 2);
        assert_eq!(history.change(Direction::Redo), None);
        assert_eq!(history.change(Direction::Undo), Some((&2, &0)));
    }
}
