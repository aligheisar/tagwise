use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

pub struct Tree<T> {
    nodes: Vec<Node<T>>,
    folders: HashMap<String, usize>,
    roots: Vec<usize>,
}

enum Node<T> {
    Folder { path: String, children: Vec<usize> },
    File(T),
}

pub enum Entry<'a, T> {
    Folder(&'a str),
    File(&'a T),
}

impl<T> Default for Tree<T> {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            folders: HashMap::new(),
            roots: Vec::new(),
        }
    }
}

impl<T> Tree<T> {
    pub fn push(&mut self, path: &str, file: T) {
        let directory = Path::new(path)
            .parent()
            .and_then(Path::to_str)
            .unwrap_or_default();
        let parent = self.folder(directory);
        let index = self.nodes.len();
        self.nodes.push(Node::File(file));
        self.attach(parent, index);
    }

    fn folder(&mut self, path: &str) -> Option<usize> {
        if path.is_empty() {
            return None;
        }
        if let Some(&index) = self.folders.get(path) {
            return Some(index);
        }
        let parent = self.folder(
            Path::new(path)
                .parent()
                .and_then(Path::to_str)
                .unwrap_or_default(),
        );
        let index = self.nodes.len();
        self.nodes.push(Node::Folder {
            path: path.into(),
            children: Vec::new(),
        });
        self.folders.insert(path.into(), index);
        self.attach(parent, index);
        Some(index)
    }

    fn attach(&mut self, parent: Option<usize>, child: usize) {
        if let Some(parent) = parent {
            let Node::Folder { children, .. } = &mut self.nodes[parent] else {
                unreachable!()
            };
            children.push(child);
        } else {
            self.roots.push(child);
        }
    }

    pub fn files_in(&self, path: &str) -> impl Iterator<Item = &T> {
        let mut stack: Vec<_> = self.folders.get(path).copied().into_iter().collect();
        std::iter::from_fn(move || {
            while let Some(index) = stack.pop() {
                match &self.nodes[index] {
                    Node::Folder { children, .. } => stack.extend(children.iter().rev().copied()),
                    Node::File(file) => return Some(file),
                }
            }
            None
        })
    }

    pub fn visit<'a>(
        &'a self,
        collapsed: &HashSet<String>,
        mut visit: impl FnMut(usize, Entry<'a, T>),
    ) {
        let mut stack: Vec<_> = self.roots.iter().rev().map(|&index| (index, 0)).collect();
        while let Some((index, depth)) = stack.pop() {
            match &self.nodes[index] {
                Node::Folder { path, children } => {
                    visit(depth, Entry::Folder(path));
                    if !collapsed.contains(path) {
                        stack.extend(children.iter().rev().map(|&child| (child, depth + 1)));
                    }
                }
                Node::File(file) => visit(depth, Entry::File(file)),
            }
        }
    }
}

pub fn navigation_key(key: crossterm::event::KeyCode) -> crossterm::event::KeyCode {
    use crossterm::event::KeyCode;
    match key {
        KeyCode::Char('h') => KeyCode::Left,
        KeyCode::Char('l') => KeyCode::Right,
        key => key,
    }
}

pub fn name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}

pub fn branch(collapsed: bool) -> char {
    if collapsed { '▸' } else { '▾' }
}

pub fn update_branch(
    key: crossterm::event::KeyCode,
    path: &str,
    collapsed: &mut HashSet<String>,
) -> bool {
    use crossterm::event::KeyCode;
    match key {
        KeyCode::Left | KeyCode::Char('-') => collapsed.insert(path.to_owned()),
        KeyCode::Right | KeyCode::Char('+') => collapsed.remove(path),
        _ => false,
    }
}

pub fn parent<T>(rows: &[(usize, T)], cursor: usize) -> Option<usize> {
    let (depth, _) = rows.get(cursor)?;
    rows[..cursor]
        .iter()
        .rposition(|(parent, _)| parent < depth)
}

pub fn branch_level<T>(
    rows: &[(usize, T)],
    collapse: bool,
    is_collapsed: impl Fn(&T) -> Option<bool>,
) -> Option<usize> {
    let depths = rows
        .iter()
        .filter_map(|(depth, row)| (is_collapsed(row) == Some(!collapse)).then_some(*depth));
    if collapse { depths.max() } else { depths.min() }
}

pub fn level_cursor<T>(rows: &[(usize, T)], cursor: usize, depth: usize) -> usize {
    if rows[cursor].0 <= depth {
        return cursor;
    }
    rows[..cursor]
        .iter()
        .rposition(|(level, _)| *level == depth)
        .unwrap_or(cursor)
}

pub fn branch_label(collapsed: bool, theme: &crate::theme::Theme) -> ratatui::text::Span<'static> {
    ratatui::text::Span::styled(format!("{} ", branch(collapsed)), theme.text)
}

pub fn folder_label(
    label: &str,
    collapsed: bool,
    suffix: &str,
    theme: &crate::theme::Theme,
) -> Vec<ratatui::text::Span<'static>> {
    use ratatui::text::Span;

    vec![
        branch_label(collapsed, theme),
        Span::styled(label.escape_debug().to_string(), theme.tree_folder()),
        Span::styled(suffix.to_owned(), theme.muted),
    ]
}

/// Visit the ancestors of a row in the fully expanded tree, nearest first.
pub fn ancestors<T>(rows: &[(usize, T)], index: usize) -> impl Iterator<Item = &T> {
    let mut depth = rows[index].0;
    rows[..index].iter().rev().filter_map(move |(level, row)| {
        if *level < depth {
            depth = *level;
            Some(row)
        } else {
            None
        }
    })
}

/// Keep matching rows and their ancestors in display order.
pub fn filter<T>(rows: Vec<(usize, T)>, matches: impl Fn(&T) -> bool) -> Vec<(usize, T)> {
    let mut keep = vec![false; rows.len()];
    let mut pending_depth = None;
    for (index, (depth, row)) in rows.iter().enumerate().rev() {
        if matches(row) || pending_depth.is_some_and(|child| *depth < child) {
            keep[index] = true;
            pending_depth = Some(*depth);
        }
    }
    rows.into_iter()
        .zip(keep)
        .filter_map(|(row, keep)| keep.then_some(row))
        .collect()
}

/// Toggle a single track or a folder's complete set of tracks.
pub fn toggle_tracks<'a>(
    selection: &mut HashSet<String>,
    ids: impl Iterator<Item = &'a String>,
) -> bool {
    let ids: Vec<_> = ids.collect();
    let selected = !ids.is_empty() && ids.iter().any(|id| !selection.contains(*id));
    if selected {
        selection.extend(ids.into_iter().cloned());
    } else {
        for id in ids {
            selection.remove(id);
        }
    }
    selected
}
