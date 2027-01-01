use std::collections::{BTreeMap, BTreeSet};

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    widgets::Paragraph,
};
use tagwise_app::{
    TagChange, TagEdit as Change, TagTrack as Track, copy_tag_values, plan_tag_edits,
    plan_tag_moves, project_tag_tracks, tag_values as values,
};

use super::*;
use crate::{
    components::{Edit, InputKind, TextInput, display_text, selectable_rows},
    list::{self, Viewport},
};

const COMMON_FIELDS: &[&str] = &["artist", "album", "album_artist", "genre", "date"];

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct GroupKey {
    value: Option<String>,
    album_artists: BTreeSet<String>,
}

impl GroupKey {
    fn label(&self) -> String {
        let mut label = self.value_label();
        if let Some(artists) = self.artist_suffix() {
            label.push_str(&artists);
        }
        label
    }

    fn value_label(&self) -> String {
        self.value
            .as_ref()
            .map_or_else(|| "(Missing)".into(), |value| display_text(value))
    }

    fn artist_suffix(&self) -> Option<String> {
        if self.album_artists.is_empty() {
            return None;
        }
        let artists = self
            .album_artists
            .iter()
            .map(|artist| display_text(artist))
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(" · {artists}"))
    }
}

struct Group {
    key: GroupKey,
    tracks: Vec<usize>,
}

#[derive(Default)]
enum Sort {
    #[default]
    Most,
    Fewest,
    Name,
}

impl Sort {
    fn next(&self) -> Self {
        match self {
            Self::Most => Self::Fewest,
            Self::Fewest => Self::Name,
            Self::Name => Self::Most,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Most => "Most tracks",
            Self::Fewest => "Fewest tracks",
            Self::Name => "Name",
        }
    }
}

#[derive(Default)]
enum Mode {
    #[default]
    Groups,
    Tracks(Box<TrackTree>),
    Destination(TextInput, Vec<usize>),
    Copy(usize),
    Preview {
        changes: Vec<Change>,
    },
}

#[derive(PartialEq, Eq)]
enum TrackRow {
    Folder(String),
    File(usize),
}

struct TrackTree {
    group: usize,
    tree: Tree<usize>,
    collapsed: HashSet<String>,
    rows: Vec<(usize, TrackRow)>,
    cursor: usize,
}

impl TrackTree {
    fn new(group: usize, tracks: &[Track], indices: &[usize]) -> Self {
        let mut tree = Tree::default();
        for &index in indices {
            tree.push(&tracks[index].path, index);
        }
        let collapsed = HashSet::new();
        let rows = Self::rows(&tree, &collapsed);
        Self {
            group,
            tree,
            collapsed,
            rows,
            cursor: 0,
        }
    }

    fn rows(tree: &Tree<usize>, collapsed: &HashSet<String>) -> Vec<(usize, TrackRow)> {
        let mut rows = Vec::new();
        tree.visit(collapsed, |depth, entry| {
            let row = match entry {
                Entry::Folder(path) => TrackRow::Folder(path.into()),
                Entry::File(index) => TrackRow::File(*index),
            };
            rows.push((depth, row));
        });
        rows
    }

    fn key(&mut self, key: KeyCode) {
        let key = crate::shortcuts::horizontal_key(key);
        if let Some(cursor) = list::navigate(self.cursor, key, self.rows.len()) {
            self.cursor = cursor;
        } else if let TrackRow::Folder(path) = &self.rows[self.cursor].1
            && tree::update_branch(key, path, &mut self.collapsed)
        {
            self.rows = Self::rows(&self.tree, &self.collapsed);
        } else if key == KeyCode::Left
            && let Some(parent) = tree::parent(&self.rows, self.cursor)
        {
            self.cursor = parent;
        }
    }

    fn find(&mut self, query: &crate::components::SearchQuery, tracks: &[Track]) -> bool {
        let rows = Self::rows(&self.tree, &HashSet::new());
        let focused = &self.rows[self.cursor].1;
        let cursor = rows
            .iter()
            .position(|(_, row)| row == focused)
            .unwrap_or_default();
        let Some(found) = query.find(cursor, rows.len(), |index| match rows[index].1 {
            TrackRow::File(track) => query.matches(&[&tracks[track].path]),
            TrackRow::Folder(_) => false,
        }) else {
            return false;
        };
        for ancestor in tree::ancestors(&rows, found) {
            if let TrackRow::Folder(path) = ancestor {
                self.collapsed.remove(path);
            }
        }
        self.rows = Self::rows(&self.tree, &self.collapsed);
        self.cursor = self
            .rows
            .iter()
            .position(|(_, row)| row == &rows[found].1)
            .unwrap_or_default();
        true
    }
}

pub(super) struct TagSummary {
    tracks: Vec<Track>,
    fields: Vec<&'static str>,
    field: usize,
    sort: Sort,
    groups: Vec<Group>,
    selected: BTreeSet<GroupKey>,
    selected_tracks: HashSet<String>,
    cursor: usize,
    detail_cursor: usize,
    viewport: Viewport,
    mode: Mode,
    message: Option<String>,
}

impl TagSummary {
    pub(super) fn new(review: &Review) -> Self {
        let mut summary = Self {
            tracks: Vec::new(),
            fields: COMMON_FIELDS.to_vec(),
            field: 0,
            sort: Sort::default(),
            groups: Vec::new(),
            selected: BTreeSet::new(),
            selected_tracks: HashSet::new(),
            cursor: 0,
            detail_cursor: 0,
            viewport: Viewport::default(),
            mode: Mode::default(),
            message: None,
        };
        summary.refresh(review);
        summary
    }

    pub(super) fn take_assistant_references(&mut self) -> Vec<tagwise_app::AssistantReference> {
        let mut selected = std::mem::take(&mut self.selected_tracks);
        if matches!(self.mode, Mode::Groups) {
            let selected_groups = std::mem::take(&mut self.selected);
            for group in self
                .groups
                .iter()
                .filter(|group| selected_groups.contains(&group.key))
            {
                selected.extend(
                    group
                        .tracks
                        .iter()
                        .map(|&index| self.tracks[index].id.clone()),
                );
            }
        }
        self.tracks
            .iter()
            .filter(|track| selected.contains(&track.id))
            .map(|track| tagwise_app::AssistantReference::Track {
                id: track.id.clone(),
            })
            .collect()
    }

    fn refresh(&mut self, review: &Review) {
        let field = self.fields[self.field];
        let operations = review
            .batch
            .as_ref()
            .map_or(&[][..], |batch| batch.operations.as_slice());
        let tracks = project_tag_tracks(&review.track_paths, &review.tags, operations);
        let additional: BTreeSet<_> = tracks
            .iter()
            .flat_map(|track| track.projected.keys())
            .filter_map(|field| tagwise_app::canonical_field(field).ok())
            .filter(|field| !COMMON_FIELDS.contains(field))
            .collect();
        self.fields = COMMON_FIELDS.iter().copied().chain(additional).collect();
        self.field = self
            .fields
            .iter()
            .position(|name| *name == field)
            .unwrap_or_default();
        self.tracks = tracks;
        self.selected.clear();
        self.regroup();
    }

    fn regroup(&mut self) {
        let field = self.fields[self.field];
        let mut groups = BTreeMap::<GroupKey, Vec<usize>>::new();
        for (index, track) in self.tracks.iter().enumerate() {
            let values: BTreeSet<_> = values(&track.projected, field)
                .iter()
                .filter(|value| !value.trim().is_empty())
                .cloned()
                .map(Some)
                .collect();
            let album_artists = if field == "album" {
                values_for_album_artist(&track.projected)
            } else {
                BTreeSet::new()
            };
            for value in if values.is_empty() {
                BTreeSet::from([None])
            } else {
                values
            } {
                let key = GroupKey {
                    album_artists: if value.is_some() {
                        album_artists.clone()
                    } else {
                        BTreeSet::new()
                    },
                    value,
                };
                groups.entry(key).or_default().push(index);
            }
        }
        self.groups = groups
            .into_iter()
            .map(|(key, tracks)| Group { key, tracks })
            .collect();
        self.sort_groups();
        self.cursor = 0;
    }

    fn sort_groups(&mut self) {
        self.groups.sort_by(|a, b| {
            let order = match self.sort {
                Sort::Most => b.tracks.len().cmp(&a.tracks.len()),
                Sort::Fewest => a.tracks.len().cmp(&b.tracks.len()),
                Sort::Name => std::cmp::Ordering::Equal,
            };
            order
                .then_with(|| a.key.value.is_none().cmp(&b.key.value.is_none()))
                .then_with(|| a.key.cmp(&b.key))
        });
    }

    pub(super) fn can_remove_group(&self) -> bool {
        matches!(self.mode, Mode::Groups) && !self.groups.is_empty()
    }

    pub(super) fn searchable(&self) -> bool {
        matches!(self.mode, Mode::Groups | Mode::Tracks(_))
    }

    pub(super) fn find(&mut self, query: &crate::components::SearchQuery) -> bool {
        let (found, cursor) = match &mut self.mode {
            Mode::Groups => (
                query.find(self.cursor, self.groups.len(), |index| {
                    query.matches(&[&self.groups[index].key.label()])
                }),
                &mut self.cursor,
            ),
            Mode::Tracks(tree) => return tree.find(query, &self.tracks),
            _ => return false,
        };
        if let Some(found) = found {
            *cursor = found;
        }
        found.is_some()
    }

    pub(super) fn typing(&self) -> bool {
        matches!(self.mode, Mode::Destination(..))
    }

    pub(super) fn footer_shortcuts(&self) -> Option<&'static str> {
        match self.mode {
            Mode::Groups => {
                Some("[/] Fields  ·  / Search  ·  Enter Tracks  ·  Space Select  ·  F3 Attach")
            }
            Mode::Tracks(_) => Some(self.shortcuts()),
            _ => None,
        }
    }

    pub(super) fn shortcuts(&self) -> &'static str {
        match self.mode {
            Mode::Groups if self.artist_field() => {
                "[/] or ←→/Tab Field  ·  ↑↓ Move  ·  s Sort  ·  Enter Tracks  ·  Space Select  ·  r Rename/set  ·  m Merge  ·  D Find duplicates  ·  c Copy into missing  ·  o Organize group  ·  dd/Delete Remove value  ·  / Search  ·  u/R Undo/redo  ·  Esc Review"
            }
            Mode::Groups => {
                "[/] or ←→/Tab Field  ·  ↑↓ Move  ·  s Sort  ·  Enter Tracks  ·  Space Select  ·  r Rename/set  ·  m Merge  ·  D Find duplicates  ·  c Copy into missing  ·  dd/Delete Remove value  ·  / Search  ·  u/R Undo/redo  ·  Esc Review"
            }
            Mode::Tracks(_) => {
                "↑↓ Move  ·  ←→ Collapse/expand  ·  Space Select track/folder  ·  F3 Attach  ·  PgUp/PgDn Details  ·  / Search  ·  Esc Groups"
            }
            Mode::Copy(_) => "↑↓ Source field  ·  Enter Preview  ·  Esc Cancel",
            Mode::Destination(..) => "Enter Preview  ·  Esc Cancel",
            Mode::Preview { .. } => "↑↓ Navigate  ·  Enter Stage changes  ·  Esc Cancel",
        }
    }

    pub(super) fn key(&mut self, key: KeyCode, review: &mut Review, app: &mut App) -> bool {
        self.message = None;
        self.mode = match std::mem::take(&mut self.mode) {
            Mode::Groups => {
                if key == KeyCode::Esc {
                    return false;
                }
                self.group_key(key, review, app)
            }
            Mode::Tracks(mut tree) => {
                if key == KeyCode::Esc {
                    Mode::Groups
                } else {
                    if key == KeyCode::Char(' ') {
                        let selected = match tree.rows.get(tree.cursor) {
                            Some((_, TrackRow::File(track))) => tree::toggle_tracks(
                                &mut self.selected_tracks,
                                std::iter::once(&self.tracks[*track].id),
                            ),
                            Some((_, TrackRow::Folder(path))) => tree::toggle_tracks(
                                &mut self.selected_tracks,
                                tree.tree
                                    .files_in(path)
                                    .map(|&track| &self.tracks[track].id),
                            ),
                            None => false,
                        };
                        if selected {
                            tree.key(KeyCode::Down);
                        }
                    } else {
                        tree.key(key);
                    }
                    Mode::Tracks(tree)
                }
            }
            Mode::Copy(cursor) => {
                let sources = self.copy_sources();
                match key {
                    KeyCode::Esc => Mode::Groups,
                    KeyCode::Enter => match self.copy_changes(sources[cursor]) {
                        Ok(changes) => {
                            self.detail_cursor = 0;
                            Mode::Preview { changes }
                        }
                        Err(error) => {
                            crate::notifications::error(error);
                            Mode::Copy(cursor)
                        }
                    },
                    _ => Mode::Copy(list::navigate(cursor, key, sources.len()).unwrap_or(cursor)),
                }
            }
            Mode::Destination(mut input, groups) => match input.key(key) {
                Edit::Cancel => Mode::Groups,
                Edit::Pending => Mode::Destination(input, groups),
                Edit::Confirm(value) => match self.changes(Some(value), &groups) {
                    Ok(changes) => {
                        self.detail_cursor = 0;
                        Mode::Preview { changes }
                    }
                    Err(error) => {
                        crate::notifications::error(error);
                        Mode::Destination(input, groups)
                    }
                },
            },
            Mode::Preview { changes } => {
                match key {
                    KeyCode::Esc => return self.back_to_groups(),
                    KeyCode::Enter => match self.stage(review, app, &changes) {
                        Ok(()) => {
                            let tags = changes
                                .iter()
                                .filter(|change| change.before != change.after)
                                .count();
                            let moves = changes
                                .iter()
                                .filter(|change| change.destination.is_some())
                                .count();
                            self.refresh(review);
                            self.message =
                                Some(format!("Staged {tags} tag edits and {moves} moves"));
                            return self.back_to_groups();
                        }
                        Err(error) => crate::notifications::error(error),
                    },
                    _ => {
                        if let Some(cursor) = list::navigate(self.detail_cursor, key, changes.len())
                        {
                            self.detail_cursor = cursor;
                        }
                    }
                }
                Mode::Preview { changes }
            }
        };
        true
    }

    fn back_to_groups(&mut self) -> bool {
        self.mode = Mode::Groups;
        true
    }

    fn artist_field(&self) -> bool {
        matches!(self.fields[self.field], "artist" | "album_artist")
    }

    fn organize_group(&self, review: &Review) -> Result<Mode> {
        let group = self
            .groups
            .get(self.cursor)
            .ok_or_else(|| anyhow!("Select an artist group"))?;
        let value = group
            .key
            .value
            .clone()
            .ok_or_else(|| anyhow!("Set an artist value first"))?;
        let field = self.fields[self.field];
        let mut changes: Vec<_> = group
            .tracks
            .iter()
            .map(|&index| {
                let track = &self.tracks[index];
                let current = values(&track.projected, field);
                Change {
                    track: index,
                    before: current.to_vec(),
                    after: current.to_vec(),
                    depends_on_pending: current != values(&track.accepted, field),
                    destination: None,
                }
            })
            .collect();
        let destinations = self.plan_moves(review, &value, &changes)?;
        for (change, destination) in changes.iter_mut().zip(destinations) {
            change.destination = destination;
        }
        changes.retain(|change| change.destination.is_some());
        anyhow::ensure!(
            !changes.is_empty(),
            "These tracks are already in the destination folders"
        );
        Ok(Mode::Preview { changes })
    }

    fn plan_moves(
        &self,
        review: &Review,
        artist: &str,
        changes: &[Change],
    ) -> Result<Vec<Option<String>>> {
        let operations = review
            .batch
            .as_ref()
            .map_or(&[][..], |batch| batch.operations.as_slice());
        let root = review
            .root
            .as_deref()
            .ok_or_else(|| anyhow!("No library folder"))?;
        plan_tag_moves(
            root,
            operations,
            artist,
            self.fields[self.field],
            &self.tracks,
            changes,
        )
    }

    fn group_key(&mut self, key: KeyCode, review: &mut Review, app: &mut App) -> Mode {
        if let Some(cursor) = list::navigate(self.cursor, key, self.groups.len()) {
            self.cursor = cursor;
        } else if let Some(direction) = Direction::from_key(key) {
            match review.restore_review(app, direction) {
                Ok(()) => self.refresh(review),
                Err(error) => crate::notifications::error(error),
            }
        } else {
            match key {
                KeyCode::Left
                | KeyCode::BackTab
                | KeyCode::Right
                | KeyCode::Tab
                | KeyCode::Char('[' | ']') => {
                    let step =
                        if matches!(key, KeyCode::Left | KeyCode::BackTab | KeyCode::Char('[')) {
                            self.fields.len() - 1
                        } else {
                            1
                        };
                    self.field = (self.field + step) % self.fields.len();
                    self.selected.clear();
                    self.regroup();
                }
                KeyCode::Char('D') => self.select_duplicates(),
                KeyCode::Char('c') => {
                    if self
                        .groups
                        .get(self.cursor)
                        .is_some_and(|group| group.key.value.is_none())
                    {
                        return Mode::Copy(0);
                    }
                    crate::notifications::error("Highlight the (Missing) group first");
                }
                KeyCode::Char('s') => {
                    let focused = self.groups.get(self.cursor).map(|row| row.key.clone());
                    self.sort = self.sort.next();
                    self.sort_groups();
                    self.cursor = self
                        .groups
                        .iter()
                        .position(|row| Some(&row.key) == focused.as_ref())
                        .unwrap_or_default();
                }
                KeyCode::Enter if self.cursor < self.groups.len() => {
                    return Mode::Tracks(Box::new(TrackTree::new(
                        self.cursor,
                        &self.tracks,
                        &self.groups[self.cursor].tracks,
                    )));
                }
                KeyCode::Char(' ') if let Some(group) = self.groups.get(self.cursor) => {
                    if !self.selected.remove(&group.key) {
                        self.selected.insert(group.key.clone());
                        self.cursor = list::navigate(self.cursor, KeyCode::Down, self.groups.len())
                            .unwrap_or(self.cursor);
                    }
                }
                KeyCode::Char('o') if self.artist_field() => match self.organize_group(review) {
                    Ok(mode) => {
                        self.detail_cursor = 0;
                        return mode;
                    }
                    Err(error) => crate::notifications::error(error),
                },
                KeyCode::Delete => {
                    let groups = if self.selected.is_empty() {
                        self.groups
                            .get(self.cursor)
                            .map(|_| self.cursor)
                            .into_iter()
                            .collect()
                    } else {
                        self.selected_groups()
                    };
                    match self.changes(None, &groups) {
                        Ok(changes) => {
                            self.detail_cursor = 0;
                            return Mode::Preview { changes };
                        }
                        Err(error) => crate::notifications::error(error),
                    }
                }
                KeyCode::Char('r' | 'm') if let Some(group) = self.groups.get(self.cursor) => {
                    let groups = if key == KeyCode::Char('r') {
                        vec![self.cursor]
                    } else {
                        let indices = self.selected_groups();
                        if indices.len() < 2 {
                            crate::notifications::error(
                                "Select two or more groups with Space, then highlight the destination",
                            );
                            return Mode::Groups;
                        }
                        indices
                    };
                    let value = group.key.value.clone().unwrap_or_default();
                    return Mode::Destination(TextInput::new(value, InputKind::Text), groups);
                }
                _ => {}
            }
        }
        Mode::Groups
    }

    fn select_duplicates(&mut self) {
        let mut sets = BTreeMap::<_, Vec<usize>>::new();
        for (index, group) in self.groups.iter().enumerate() {
            if let Some(value) = &group.key.value {
                let normalized: String = value
                    .chars()
                    .filter(|ch| ch.is_alphanumeric())
                    .flat_map(char::to_lowercase)
                    .collect();
                if !normalized.is_empty() {
                    sets.entry((normalized, &group.key.album_artists))
                        .or_default()
                        .push(index);
                }
            }
        }
        let current = self.selected_groups();
        let mut candidates: Vec<_> = sets
            .into_values()
            .filter(|indices| indices.len() > 1)
            .collect();
        candidates.sort_unstable_by_key(|indices| indices[0]);
        if candidates.is_empty() {
            self.message = Some("No case, spacing, or punctuation variants found".into());
            return;
        }
        let next = candidates
            .iter()
            .position(|indices| *indices == current)
            .map_or(0, |index| (index + 1) % candidates.len());
        let indices = &candidates[next];
        self.selected = indices
            .iter()
            .map(|&index| self.groups[index].key.clone())
            .collect();
        self.cursor = indices
            .iter()
            .copied()
            .max_by_key(|&index| (self.groups[index].tracks.len(), std::cmp::Reverse(index)))
            .unwrap_or_default();
        self.message = Some(format!(
            "Duplicate suggestion {}/{} · {} values selected · m Merge",
            next + 1,
            candidates.len(),
            indices.len()
        ));
    }

    fn copy_sources(&self) -> Vec<&'static str> {
        self.fields
            .iter()
            .copied()
            .filter(|field| *field != self.fields[self.field])
            .collect()
    }

    fn copy_changes(&self, source: &str) -> Result<Vec<Change>> {
        copy_tag_values(
            &self.tracks,
            &self.groups[self.cursor].tracks,
            self.fields[self.field],
            source,
        )
    }

    fn selected_groups(&self) -> Vec<usize> {
        self.groups
            .iter()
            .enumerate()
            .filter_map(|(index, row)| self.selected.contains(&row.key).then_some(index))
            .collect()
    }

    fn changes(&self, destination: Option<&str>, groups: &[usize]) -> Result<Vec<Change>> {
        let mut affected = BTreeMap::<usize, BTreeSet<&str>>::new();
        for index in groups {
            let group = &self.groups[*index];
            for &track in &group.tracks {
                let sources = affected.entry(track).or_default();
                sources.extend(group.key.value.as_deref());
            }
        }
        plan_tag_edits(&self.tracks, self.fields[self.field], affected, destination)
    }

    fn stage(&self, review: &mut Review, app: &mut App, changes: &[Change]) -> Result<()> {
        let existing = review
            .batch
            .as_ref()
            .map(|batch| {
                Ok::<_, anyhow::Error>((
                    batch,
                    review
                        .version
                        .ok_or_else(|| anyhow!("review is unavailable"))?,
                ))
            })
            .transpose()?;
        let changes = changes
            .iter()
            .map(|change| {
                let track = &self.tracks[change.track];
                let (expected, _) = &review.tags[&track.id];
                TagChange {
                    file_id: track.id.clone(),
                    path: track.path.clone(),
                    expected: expected.clone(),
                    field: self.fields[self.field].into(),
                    values: (change.destination.is_none() || change.before != change.after)
                        .then(|| change.after.clone()),
                    depends_on_pending: change.depends_on_pending,
                    destination: change.destination.clone(),
                }
            })
            .collect();
        let staged =
            app.stage_tag_changes(&review.library, existing, changes, review.initial_review)?;
        review.batch = Some(staged.batch);
        review.version = Some(staged.version);
        if let Some(batches) = staged.prepared_batches {
            review.batches = batches;
            review.refresh_version(app)?;
        }
        review.refresh_rows();
        Ok(())
    }

    fn heading(&self, theme: &Theme) -> Vec<Line<'static>> {
        let field = self.fields[self.field].replace('_', " ");
        let mut lines = vec![Line::styled(
            format!("Tag Summary · {field}"),
            theme.heading,
        )];
        if let Some(message) = &self.message {
            lines.push(Line::styled(message.clone(), theme.accent));
        }
        lines
    }

    fn group_status(&self, theme: &Theme) -> Line<'static> {
        Line::from(vec![
            Span::styled(
                format!("Field {}/{}  ·  ", self.field + 1, self.fields.len()),
                theme.muted,
            ),
            theme.key_label(self.sort.label()),
            Span::styled("  ·  ", theme.muted),
            Span::styled(format!("{} groups", self.groups.len()), theme.folder),
            Span::styled("  ·  ", theme.muted),
            Span::styled(
                format!("{} selected", self.selected.len()),
                if self.selected.is_empty() {
                    theme.muted
                } else {
                    theme.success
                },
            ),
        ])
    }

    fn group_row(&self, index: usize, group: &Group, theme: &Theme) -> Line<'static> {
        let focused = index == self.cursor;
        let marked = self.selected.contains(&group.key);
        let mut content = vec![
            theme.key_label(format!("{:>5}  ", group.tracks.len())),
            if group.key.value.is_none() {
                Span::styled(group.key.value_label(), theme.warning)
            } else {
                Span::raw(group.key.value_label())
            },
        ];
        if let Some(artists) = group.key.artist_suffix() {
            content.push(Span::styled(artists, theme.muted));
        }
        if focused || marked {
            content
                .iter_mut()
                .for_each(|span| span.style = Default::default());
        }
        let row = theme.list_row(0, focused, content);
        theme.mark_row(row, marked, focused)
    }

    pub(super) fn draw_input(&self, frame: &mut Frame, area: Rect, theme: &Theme) -> bool {
        let Mode::Destination(input, groups) = &self.mode else {
            return false;
        };
        let mut heading = self.heading(theme);
        let action = if groups.len() > 1 {
            "Merge"
        } else {
            "Set value"
        };
        heading.push(Line::raw(format!(
            "{action} · {} selected group(s)",
            groups.len()
        )));
        let [notice, field] = Layout::vertical([
            Constraint::Length((heading.len() as u16).min(area.height.saturating_sub(1))),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(heading).style(theme.text), notice);
        frame.render_widget(input.widget(Span::raw("Value  "), theme), field);
        true
    }

    pub(super) fn draw_groups(&self, frame: &mut Frame, area: Rect, theme: &Theme) -> bool {
        use ratatui::widgets::Row;

        if !matches!(self.mode, Mode::Groups) || self.groups.is_empty() || area.height < 6 {
            return false;
        }
        let mut heading = self.heading(theme);
        heading.push(self.group_status(theme));
        let [status, rows] =
            Layout::vertical([Constraint::Length(heading.len() as u16), Constraint::Min(2)])
                .areas(area);
        frame.render_widget(Paragraph::new(heading).style(theme.text), status);
        let rows_to_draw =
            self.viewport
                .visible(&self.groups, self.cursor, usize::from(rows.height - 1));
        let table = ratcn::TableWidget::new(
            rows_to_draw.map(|(index, group)| {
                let line = self.group_row(index, group, theme);
                let mut spans = line.spans.into_iter();
                let marker = Line::from_iter(spans.by_ref().take(1));
                let count = Line::from_iter(spans.by_ref().take(1));
                let label = Line::from_iter(spans);
                Row::new([marker, count, label]).style(line.style)
            }),
            [
                Constraint::Length(2),
                Constraint::Length(7),
                Constraint::Min(1),
            ],
        )
        .header(Row::new(["", " Tracks", "Value"]))
        .themed(&theme.ratcn())
        .into_inner()
        .column_spacing(0);
        frame.render_widget(table, rows);
        true
    }

    pub(super) fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        let mut lines = self.heading(theme);
        let height = usize::from(height);
        match &self.mode {
            Mode::Groups => {
                lines.push(self.group_status(theme));
                if self.groups.is_empty() {
                    lines.push(Line::raw("No indexed tracks in this library"));
                }
                for (index, group) in self.viewport.visible(
                    &self.groups,
                    self.cursor,
                    height.saturating_sub(lines.len()),
                ) {
                    lines.push(self.group_row(index, group, theme));
                }
            }
            Mode::Tracks(track_tree) => {
                let group = &self.groups[track_tree.group];
                lines.push(Line::from(vec![
                    Span::styled(group.key.label(), theme.folder),
                    Span::styled("  ·  ", theme.muted),
                    theme.key_label(format!("{} tracks", group.tracks.len())),
                ]));
                for (index, (depth, row)) in self.viewport.visible(
                    &track_tree.rows,
                    track_tree.cursor,
                    height.saturating_sub(lines.len()),
                ) {
                    let content = match row {
                        TrackRow::Folder(path) => tree::folder_label(
                            tree::name(path),
                            track_tree.collapsed.contains(path),
                            "/",
                            theme,
                        ),
                        TrackRow::File(track) => vec![Span::styled(
                            format!("  {}", tree::name(&self.tracks[*track].path).escape_debug()),
                            theme.file,
                        )],
                    };
                    let marked = !self.selected_tracks.is_empty()
                        && match row {
                            TrackRow::File(track) => {
                                self.selected_tracks.contains(&self.tracks[*track].id)
                            }
                            TrackRow::Folder(path) => {
                                track_tree.tree.files_in(path).all(|&track| {
                                    self.selected_tracks.contains(&self.tracks[track].id)
                                })
                            }
                        };
                    let line = theme.tree_row(*depth, index == track_tree.cursor, false, content);
                    lines.push(theme.mark_row(line, marked, index == track_tree.cursor));
                }
            }
            Mode::Copy(cursor) => {
                lines.push(Line::raw("Copy from another field into missing tags"));
                let sources = self.copy_sources();
                lines.extend(selectable_rows(
                    self.viewport
                        .visible(&sources, *cursor, height.saturating_sub(lines.len())),
                    Some(*cursor),
                    0,
                    theme,
                    |source| [Span::raw(source.replace('_', " "))],
                ));
            }
            Mode::Destination(input, groups) => {
                let action = if groups.len() > 1 {
                    "Merge"
                } else {
                    "Set value"
                };
                lines.push(Line::raw(format!(
                    "{action} · {} selected group(s)",
                    groups.len()
                )));
                lines.push(input.line(Span::raw("Value  "), theme));
            }
            Mode::Preview { changes } => {
                lines.push(Line::raw(format!(
                    "Preview · {} track edits",
                    changes.len()
                )));
                if changes.iter().any(|change| change.depends_on_pending) {
                    lines.push(Line::styled(
                        "Edits based on pending proposals will be staged as pending.",
                        theme.warning,
                    ));
                }
                lines.extend(selectable_rows(
                    self.viewport.visible(
                        changes,
                        self.detail_cursor,
                        height.saturating_sub(lines.len()),
                    ),
                    Some(self.detail_cursor),
                    0,
                    theme,
                    |change| {
                        [Span::raw(format!(
                            "{}  ·  {}",
                            self.tracks[change.track].path.escape_debug(),
                            change.destination.as_ref().map_or_else(
                                || format!(
                                    "{} → {}",
                                    display_tag_values(&change.before),
                                    display_tag_values(&change.after)
                                ),
                                |destination| format!("Move → {}", destination.escape_debug()),
                            ),
                        ))]
                    },
                ));
            }
        }
        lines.truncate(height);
        Text::from(lines)
    }

    pub(super) fn details(&self, theme: &Theme) -> Vec<Line<'static>> {
        match &self.mode {
            Mode::Groups | Mode::Destination(..) | Mode::Copy(_) => vec![
                Line::styled("Library tracks", theme.heading),
                Line::raw("Counts include indexed tracks and pending or accepted tag proposals."),
                Line::raw("Bulk edits are added to the current review batch."),
            ],
            Mode::Tracks(tree) => {
                let track = match &tree.rows[tree.cursor].1 {
                    TrackRow::Folder(path) => {
                        return vec![Line::raw(format!("{}/", path.escape_debug()))];
                    }
                    TrackRow::File(index) => &self.tracks[*index],
                };
                let mut lines = vec![Line::raw(track.path.escape_debug().to_string())];
                lines.extend(crate::components::inspector_tags(&track.projected, theme));
                lines
            }
            Mode::Preview { changes } => {
                let change = &changes[self.detail_cursor];
                let mut lines = vec![
                    Line::styled(
                        self.tracks[change.track].path.escape_debug().to_string(),
                        theme.heading,
                    ),
                    Line::from(vec![
                        Span::styled("Before  ", theme.warning),
                        Span::raw(display_tag_values(&change.before)),
                    ]),
                    Line::from(vec![
                        Span::styled("After   ", theme.success),
                        Span::raw(display_tag_values(&change.after)),
                    ]),
                ];
                if let Some(destination) = &change.destination {
                    lines.push(Line::raw(format!(
                        "Move to  {}",
                        destination.escape_debug()
                    )));
                }
                lines
            }
        }
    }
}

fn values_for_album_artist(tags: &Tags) -> BTreeSet<String> {
    values(tags, "album_artist")
        .iter()
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tagwise_database::{indexed_files_for_tags, operation_store};

    #[test]
    fn track_search_expands_only_the_matching_branch() {
        let tracks: Vec<_> = ["Artist/Album/one.mp3", "Other/two.mp3", "loose.mp3"]
            .map(|path| Track {
                id: path.into(),
                path: path.into(),
                projected: Tags::default(),
                accepted: Tags::default(),
            })
            .into();
        let mut tree = TrackTree::new(0, &tracks, &[0, 1, 2]);
        assert!(matches!(tree.rows[2], (2, TrackRow::File(0))));
        tree.key(KeyCode::Left);
        tree.key(KeyCode::Down);
        tree.key(KeyCode::Left);
        assert_eq!(tree.rows.len(), 3);

        let mut search = crate::components::Search::new();
        for ch in "Album/one".chars() {
            search.key(KeyCode::Char(ch), |_| false);
        }
        assert!(search.key(KeyCode::Enter, |query| tree.find(query, &tracks)));
        assert!(matches!(tree.rows[tree.cursor], (2, TrackRow::File(0))));
        assert!(tree.collapsed.contains("Other"));
        tree.key(KeyCode::Left);
        assert!(
            matches!(&tree.rows[tree.cursor], (1, TrackRow::Folder(path)) if path == "Artist/Album")
        );
    }

    #[test]
    fn merge_previews_and_persists_multiple_tracks_as_one_undo_action() {
        let root = tempfile::tempdir().unwrap();
        let music = root.path().join("Music");
        std::fs::create_dir(&music).unwrap();
        let audio = include_bytes!("../../../tagwise-metadata/tests/fixtures/silence.mp3");
        for name in ["one.mp3", "two.mp3", "untouched.mp3"] {
            std::fs::write(music.join(name), audio).unwrap();
        }
        let mut conn = tagwise_database::open(root.path().join("tagwise.sqlite3")).unwrap();
        tagwise_database::LibraryService::new(&mut conn)
            .register("music", "Music", &music, "now")
            .unwrap();
        conn.execute(
            "INSERT INTO producers(id,name,version) VALUES ('test','Test','1')",
            [],
        )
        .unwrap();
        tagwise_database::synchronize(&mut conn, "music", &tagwise_metadata::LoftyMetadata, |_| {})
            .unwrap();
        let mut operations = Vec::new();
        for file in indexed_files_for_tags(&conn, "music").unwrap() {
            let artist = match file.path.as_str() {
                "one.mp3" => "Discovery",
                "two.mp3" => "discovery",
                _ => continue,
            };
            let mut op = tagwise_operations::propose_indexed_file(
                &conn,
                "music",
                &file.id,
                &file.path,
                "test",
                OperationKind::UpdateTags {
                    tags: Tags::from([("artist".into(), vec![artist.into(), "Guest".into()])]),
                },
            )
            .unwrap();
            if artist == "Discovery" {
                op.review = ReviewStatus::Accepted;
            }
            operations.push(op);
        }
        let batch = OperationBatch {
            id: "batch".into(),
            library_id: "music".into(),
            status: tagwise_core::BatchStatus::Prepared,
            operations,
        };
        operation_store::prepare(&mut conn, &batch, "now").unwrap();
        let mut app = crate::test_app(conn);
        let stored = |app: &App| app.batch("batch").unwrap().unwrap();
        let mut review = Review::open(&app, "music".into(), InitialReview::Pending);
        for key in [KeyCode::Char('T'), KeyCode::Char('D')] {
            review.key(key, &mut app);
        }
        let summary = review.tag_summary.as_ref().unwrap();
        assert_eq!(summary.selected.len(), 2);
        assert!(summary.selected.iter().all(|group| {
            group
                .value
                .as_ref()
                .unwrap()
                .eq_ignore_ascii_case("discovery")
        }));
        for key in [
            KeyCode::Char(']'),
            KeyCode::Char(']'),
            KeyCode::Char('c'),
            KeyCode::Enter,
        ] {
            review.key(key, &mut app);
        }
        let Mode::Preview { changes } = &review.tag_summary.as_ref().unwrap().mode else {
            panic!("expected preview copying artist into missing album artist");
        };
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].after, ["Discovery", "Guest"]);
        assert_eq!(changes[1].after, ["discovery", "Guest"]);
        assert!(changes[1].depends_on_pending);
        assert_eq!(stored(&app), batch);
        for key in [
            KeyCode::Esc,
            KeyCode::Char('['),
            KeyCode::Char('['),
            KeyCode::Char('s'),
            KeyCode::Home,
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Char(' '),
            KeyCode::Char(' '),
            KeyCode::Char('m'),
            KeyCode::Delete,
            KeyCode::Char('D'),
            KeyCode::Char('J'),
            KeyCode::Enter,
        ] {
            review.key(key, &mut app);
        }
        let summary = review.tag_summary.as_ref().unwrap();
        let Mode::Preview { changes } = &summary.mode else {
            panic!("expected preview");
        };
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|change| change.after == ["DJ", "Guest"]));
        assert_eq!(summary.groups[0].tracks.len(), 1);
        assert_eq!(summary.tracks.len(), 3);
        assert_eq!(stored(&app), batch);

        assert!(changes.iter().all(|change| change.destination.is_none()));
        review.key(KeyCode::Enter, &mut app);
        let merged = stored(&app);
        assert_eq!(merged.operations.len(), 4);
        assert!(merged.operations[2..].iter().all(|op| op.kind
            == OperationKind::UpdateTags {
                tags: Tags::from([("artist".into(), vec!["DJ".into(), "Guest".into()])]),
            }));

        let summary = review.tag_summary.as_mut().unwrap();
        summary.cursor = summary
            .groups
            .iter()
            .position(|group| group.key.value.as_deref() == Some("DJ"))
            .unwrap();
        review.key(KeyCode::Char('o'), &mut app);
        review.key(KeyCode::Enter, &mut app);
        let staged = stored(&app);
        assert_eq!(staged.operations.len(), 6);
        for op in &staged.operations[4..] {
            assert_eq!(op.review, ReviewStatus::Pending);
            assert_eq!(
                op.kind,
                OperationKind::MoveFile {
                    destination: format!("DJ/{}", op.target),
                    remove_empty_source_folders: false,
                }
            );
        }
        assert!(
            review
                .rows
                .iter()
                .any(|(_, row)| *row == Row::Folder("DJ".into()))
        );
        assert!(music.join("one.mp3").is_file());
        assert!(!music.join("DJ/one.mp3").exists());
        review.key(KeyCode::Char('u'), &mut app);
        assert_eq!(stored(&app), merged);
        review.key(KeyCode::Char('R'), &mut app);
        assert_eq!(stored(&app), staged);
        let summary = review.tag_summary.as_mut().unwrap();
        summary.cursor = summary
            .groups
            .iter()
            .position(|group| group.key.value.as_deref() == Some("Guest"))
            .unwrap();
        review.key(KeyCode::Delete, &mut app);
        let Mode::Preview { changes } = &review.tag_summary.as_ref().unwrap().mode else {
            panic!("expected deletion preview");
        };
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|change| change.after == ["DJ"]));
        assert_eq!(stored(&app), staged);
        review.key(KeyCode::Enter, &mut app);
        let deleted = stored(&app);
        assert_eq!(deleted.operations.len(), 8);
        assert!(deleted.operations[6..].iter().all(|op| op.kind
            == OperationKind::UpdateTags {
                tags: Tags::from([("artist".into(), vec!["DJ".into()])]),
            }));
        review.key(KeyCode::Char('u'), &mut app);
        assert_eq!(stored(&app), staged);

        review.key(KeyCode::Esc, &mut app);
        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| *row == Row::Folder("DJ".into()))
            .unwrap();
        review.key(KeyCode::Char('a'), &mut app);
        let mut accepted = stored(&app);
        assert!(
            accepted.operations[2..]
                .iter()
                .all(|op| op.review == ReviewStatus::Accepted)
        );
        let mut conn = tagwise_database::open(root.path().join("tagwise.sqlite3")).unwrap();
        tagwise_operations::execute_prepared_batch(&mut conn, &mut accepted, "now").unwrap();
        assert!(music.join("DJ/one.mp3").is_file());
        assert!(music.join("DJ/two.mp3").is_file());
        assert!(music.join("untouched.mp3").is_file());

        let mut global = Review::open_tag_summary(&app, "music".into(), InitialReview::Pending);
        assert!(global.batch.is_none());
        for key in [
            KeyCode::Char(']'),
            KeyCode::Char(']'),
            KeyCode::Char(']'),
            KeyCode::Char('r'),
            KeyCode::Char('X'),
            KeyCode::Enter,
        ] {
            global.key(key, &mut app);
        }
        assert!(app.prepared_batches("music").unwrap().is_empty());
        global.key(KeyCode::Enter, &mut app);
        let created = global
            .batch
            .as_ref()
            .unwrap_or_else(|| panic!("{:?}", global.tag_summary.as_ref().unwrap().message))
            .clone();
        assert_eq!(created.operations.len(), 1);
        assert_eq!(app.batch(&created.id).unwrap(), Some(created.clone()));
        global.key(KeyCode::Char('u'), &mut app);
        assert!(
            app.batch(&created.id)
                .unwrap()
                .unwrap()
                .operations
                .is_empty()
        );
        global.key(KeyCode::Char('R'), &mut app);
        assert_eq!(app.batch(&created.id).unwrap(), Some(created));
    }
}
