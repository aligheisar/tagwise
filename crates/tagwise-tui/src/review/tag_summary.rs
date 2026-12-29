use std::collections::{BTreeMap, BTreeSet};

use tagwise_core::ExecutionStatus;

use super::*;
use crate::{
    components::{Edit, InputKind, TextInput},
    list::{self, Viewport},
};

const COMMON_FIELDS: &[&str] = &["artist", "album", "album_artist", "genre", "date"];

struct Track {
    id: String,
    path: String,
    projected: Tags,
    accepted: Tags,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct GroupKey {
    value: Option<String>,
    album_artists: BTreeSet<String>,
}

impl GroupKey {
    fn label(&self) -> String {
        let value = self
            .value
            .as_ref()
            .map_or_else(|| "(Missing)".into(), |value| format!("{value:?}"));
        if self.album_artists.is_empty() {
            value
        } else {
            let artists = self
                .album_artists
                .iter()
                .map(|artist| artist.escape_debug().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            format!("{value}  ·  {artists}")
        }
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

struct Change {
    track: usize,
    before: Vec<String>,
    after: Vec<String>,
    depends_on_pending: bool,
    destination: Option<String>,
}

#[derive(Default)]
enum Mode {
    #[default]
    Groups,
    Tracks(usize),
    Destination(TextInput, Vec<usize>),
    Copy(usize),
    Preview {
        changes: Vec<Change>,
    },
}

pub(super) struct TagSummary {
    tracks: Vec<Track>,
    fields: Vec<&'static str>,
    field: usize,
    sort: Sort,
    groups: Vec<Group>,
    selected: BTreeSet<GroupKey>,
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
            cursor: 0,
            detail_cursor: 0,
            viewport: Viewport::default(),
            mode: Mode::default(),
            message: None,
        };
        summary.refresh(review);
        summary
    }

    pub(super) fn set_message(&mut self, message: Option<String>) {
        self.message = message;
    }

    fn refresh(&mut self, review: &Review) {
        let field = self.fields[self.field];
        let mut tracks: Vec<_> = review
            .track_paths
            .iter()
            .filter_map(|(id, path)| {
                let (_, tags) = review.tags.get(id)?;
                Some(Track {
                    id: id.clone(),
                    path: path.clone(),
                    projected: tags.clone(),
                    accepted: tags.clone(),
                })
            })
            .collect();
        tracks.sort_unstable_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
        if let Some(batch) = &review.batch {
            let indices: HashMap<_, _> = tracks
                .iter()
                .enumerate()
                .map(|(index, track)| (track.id.clone(), index))
                .collect();
            for op in &batch.operations {
                if op.review == ReviewStatus::Rejected
                    || op.execution != ExecutionStatus::Pending
                    || review.baseline(op).is_none()
                {
                    continue;
                }
                let Some(&index) = op.file_id.as_ref().and_then(|id| indices.get(id)) else {
                    continue;
                };
                let track = &mut tracks[index];
                let kind = match &op.kind {
                    OperationKind::UpdateTags { tags } => OperationKind::UpdateTags {
                        tags: tags
                            .iter()
                            .filter_map(|(field, values)| {
                                Some((
                                    tagwise_metadata::canonical_field(field).ok()?.into(),
                                    values.clone(),
                                ))
                            })
                            .collect(),
                    },
                    OperationKind::RemoveTags { fields } => OperationKind::RemoveTags {
                        fields: fields
                            .iter()
                            .filter_map(|field| {
                                Some(tagwise_metadata::canonical_field(field).ok()?.into())
                            })
                            .collect(),
                    },
                    _ => continue,
                };
                apply_tag_changes(&mut track.projected, &kind);
                if op.review == ReviewStatus::Accepted {
                    apply_tag_changes(&mut track.accepted, &kind);
                }
            }
        }
        let additional: BTreeSet<_> = tracks
            .iter()
            .flat_map(|track| track.projected.keys())
            .filter_map(|field| tagwise_metadata::canonical_field(field).ok())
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
        let (found, cursor) = match self.mode {
            Mode::Groups => (
                query.find(self.cursor, self.groups.len(), |index| {
                    query.matches(&[&self.groups[index].key.label()])
                }),
                &mut self.cursor,
            ),
            Mode::Tracks(index) => {
                let tracks = &self.groups[index].tracks;
                (
                    query.find(self.detail_cursor, tracks.len(), |index| {
                        query.matches(&[&self.tracks[tracks[index]].path])
                    }),
                    &mut self.detail_cursor,
                )
            }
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
        matches!(self.mode, Mode::Groups)
            .then_some("[/] Fields  ·  / Search  ·  Enter Tracks  ·  Space Select")
    }

    pub(super) fn shortcuts(&self) -> &'static str {
        match self.mode {
            Mode::Groups if self.artist_field() => {
                "[/] or ←→/Tab Field  ·  ↑↓ Move  ·  s Sort  ·  Enter Tracks  ·  Space Select  ·  r Rename/set  ·  m Merge  ·  D Find duplicates  ·  c Copy into missing  ·  o Organize group  ·  dd/Delete Remove value  ·  / Search  ·  u/R Undo/redo  ·  Esc Review"
            }
            Mode::Groups => {
                "[/] or ←→/Tab Field  ·  ↑↓ Move  ·  s Sort  ·  Enter Tracks  ·  Space Select  ·  r Rename/set  ·  m Merge  ·  D Find duplicates  ·  c Copy into missing  ·  dd/Delete Remove value  ·  / Search  ·  u/R Undo/redo  ·  Esc Review"
            }
            Mode::Tracks(_) => "↑↓ Move  ·  / Search  ·  Esc Groups",
            Mode::Copy(_) => "↑↓ Source field  ·  Enter Preview  ·  Esc Cancel",
            Mode::Destination(..) => "Enter Preview  ·  Esc Cancel",
            Mode::Preview { .. } => "↑↓ Navigate  ·  Enter Stage changes  ·  Esc Cancel",
        }
    }

    pub(super) fn key(&mut self, key: KeyCode, review: &mut Review, conn: &mut Connection) -> bool {
        self.message = None;
        self.mode = match std::mem::take(&mut self.mode) {
            Mode::Groups => {
                if matches!(key, KeyCode::Esc | KeyCode::Char('b' | 'T')) {
                    return false;
                }
                self.group_key(key, review, conn)
            }
            Mode::Tracks(index) => {
                if key == KeyCode::Esc {
                    Mode::Groups
                } else {
                    if let Some(cursor) =
                        list::navigate(self.detail_cursor, key, self.groups[index].tracks.len())
                    {
                        self.detail_cursor = cursor;
                    }
                    Mode::Tracks(index)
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
                            self.message = Some(error.to_string());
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
                        self.message = Some(error.to_string());
                        Mode::Destination(input, groups)
                    }
                },
            },
            Mode::Preview { changes } => {
                match key {
                    KeyCode::Esc => return self.back_to_groups(),
                    KeyCode::Enter => match self.stage(review, conn, &changes) {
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
                        Err(error) => self.message = Some(error.to_string()),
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
        let mut planned_paths = HashSet::new();
        let mut rename_paths = HashMap::new();
        let mut pending_renames = HashSet::new();
        let mut moved_files = HashSet::new();
        let mut moved_folders = Vec::new();
        for op in operations
            .iter()
            .filter(|op| op.review != ReviewStatus::Rejected)
        {
            match &op.kind {
                OperationKind::RenameFile { destination } => {
                    if op.review == ReviewStatus::Accepted {
                        rename_paths.insert(op.target.as_str(), destination.as_str());
                    } else {
                        pending_renames.insert(op.target.as_str());
                    }
                    planned_paths.insert(Path::new(destination));
                }
                OperationKind::MoveFile { destination, .. } => {
                    moved_files.insert(op.target.as_str());
                    planned_paths.insert(Path::new(destination));
                }
                OperationKind::MoveDirectory { destination }
                | OperationKind::RenameDirectory { destination } => {
                    moved_folders.push(Path::new(&op.target));
                    planned_paths.insert(Path::new(destination));
                }
                _ => {}
            }
        }
        let mut destinations = Vec::with_capacity(changes.len());
        for change in changes {
            let track = &self.tracks[change.track];
            let path = Path::new(&track.path);
            anyhow::ensure!(
                !moved_files.contains(track.path.as_str())
                    && !moved_folders.iter().any(|folder| path.starts_with(folder)),
                "Review the existing move for {} before adding another",
                track.path.escape_debug()
            );
            anyhow::ensure!(
                !pending_renames.contains(track.path.as_str()),
                "Accept or reject the pending rename for {} before adding a move",
                track.path.escape_debug()
            );
            let mut tags = track.projected.clone();
            tags.insert(self.fields[self.field].into(), change.after.clone());
            let album =
                tagwise_builtins::organization_tags(&tags).and_then(|(_, _, album, _)| album);
            let projected_path = Path::new(
                rename_paths
                    .get(track.path.as_str())
                    .copied()
                    .unwrap_or(&track.path),
            );
            let folder = tagwise_builtins::artist_folder(artist, album)
                .map_err(|error| anyhow!("{error}"))?;
            if projected_path.parent() == Some(folder.as_path()) {
                destinations.push(None);
                continue;
            }
            let name = projected_path
                .file_name()
                .ok_or_else(|| anyhow!("Missing track filename"))?;
            let destination = folder.join(name);
            anyhow::ensure!(
                !planned_paths
                    .iter()
                    .any(|planned| planned.starts_with(&destination)
                        || destination.starts_with(planned))
                    && !root.join(&destination).exists(),
                "Destination is occupied or already proposed: {}",
                destination.display()
            );
            destinations.push(Some(
                destination
                    .into_os_string()
                    .into_string()
                    .map_err(|_| anyhow!("Invalid destination"))?,
            ));
        }
        let mut paths = HashSet::new();
        let mut folders = HashSet::new();
        for destination in destinations.iter().flatten().map(Path::new) {
            anyhow::ensure!(
                paths.insert(destination)
                    && !folders.contains(destination)
                    && !destination
                        .ancestors()
                        .skip(1)
                        .any(|folder| paths.contains(folder)),
                "Multiple tracks conflict at {}",
                destination.display()
            );
            folders.extend(destination.ancestors().skip(1));
        }
        Ok(destinations)
    }

    fn group_key(&mut self, key: KeyCode, review: &mut Review, conn: &mut Connection) -> Mode {
        if let Some(cursor) = list::navigate(self.cursor, key, self.groups.len()) {
            self.cursor = cursor;
        } else if let Some(direction) = Direction::from_key(key) {
            match review.restore_review(conn, direction) {
                Ok(()) => self.refresh(review),
                Err(error) => self.message = Some(error.to_string()),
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
                    self.message = Some("Highlight the (Missing) group first".into());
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
                    self.detail_cursor = 0;
                    return Mode::Tracks(self.cursor);
                }
                KeyCode::Char(' ') if let Some(group) = self.groups.get(self.cursor) => {
                    if !self.selected.remove(&group.key) {
                        self.selected.insert(group.key.clone());
                    }
                }
                KeyCode::Char('o') if self.artist_field() => match self.organize_group(review) {
                    Ok(mode) => {
                        self.detail_cursor = 0;
                        return mode;
                    }
                    Err(error) => self.message = Some(error.to_string()),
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
                        Err(error) => self.message = Some(error.to_string()),
                    }
                }
                KeyCode::Char('r' | 'm') if let Some(group) = self.groups.get(self.cursor) => {
                    let groups = if key == KeyCode::Char('r') {
                        vec![self.cursor]
                    } else {
                        let indices = self.selected_groups();
                        if indices.len() < 2 {
                            self.message = Some("Select two or more groups with Space, then highlight the destination".into());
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
        let field = self.fields[self.field];
        let mut changes = Vec::new();
        for &index in &self.groups[self.cursor].tracks {
            let track = &self.tracks[index];
            let after: Vec<_> = values(&track.projected, source)
                .iter()
                .filter(|value| !value.trim().is_empty())
                .cloned()
                .collect();
            if after.is_empty() {
                continue;
            }
            anyhow::ensure!(
                tagwise_metadata::editable_fields(Path::new(&track.path)).contains(&field),
                "This field cannot be edited on {}",
                track.path.escape_debug()
            );
            let before = values(&track.projected, field);
            changes.push(Change {
                track: index,
                before: before.to_vec(),
                after,
                depends_on_pending: before != values(&track.accepted, field)
                    || values(&track.projected, source) != values(&track.accepted, source),
                destination: None,
            });
        }
        anyhow::ensure!(
            !changes.is_empty(),
            "None of these tracks have a value in {source}"
        );
        Ok(changes)
    }

    fn selected_groups(&self) -> Vec<usize> {
        self.groups
            .iter()
            .enumerate()
            .filter_map(|(index, row)| self.selected.contains(&row.key).then_some(index))
            .collect()
    }

    fn changes(&self, destination: Option<&str>, groups: &[usize]) -> Result<Vec<Change>> {
        anyhow::ensure!(
            destination.is_none_or(|value| !value.trim().is_empty() && !value.contains('\0')),
            "Enter a nonempty tag value"
        );
        let field = self.fields[self.field];
        let mut affected = BTreeMap::<usize, BTreeSet<&str>>::new();
        for index in groups {
            let group = &self.groups[*index];
            for &track in &group.tracks {
                let sources = affected.entry(track).or_default();
                sources.extend(group.key.value.as_deref());
            }
        }
        let mut changes = Vec::new();
        for (index, sources) in affected {
            let track = &self.tracks[index];
            let before = values(&track.projected, field);
            let mut after = Vec::new();
            if let Some(destination) = destination {
                let mut inserted = false;
                for value in before {
                    if sources.contains(value.as_str()) || value == destination {
                        if !inserted {
                            after.push(destination.to_owned());
                            inserted = true;
                        }
                    } else if !sources.is_empty() || !value.trim().is_empty() {
                        after.push(value.clone());
                    }
                }
                if !inserted {
                    after.push(destination.to_owned());
                }
            } else {
                after.extend(
                    before
                        .iter()
                        .filter(|value| !sources.contains(value.as_str()))
                        .cloned(),
                );
            }
            if before != after {
                anyhow::ensure!(
                    tagwise_metadata::editable_fields(Path::new(&track.path)).contains(&field),
                    "This field cannot be edited on {}",
                    track.path.escape_debug()
                );
                changes.push(Change {
                    track: index,
                    before: before.to_vec(),
                    after,
                    depends_on_pending: before != values(&track.accepted, field),
                    destination: None,
                });
            }
        }
        anyhow::ensure!(
            !changes.is_empty(),
            "{}",
            if destination.is_some() {
                "These tracks already have that value"
            } else {
                "Select a tag value to remove"
            }
        );
        Ok(changes)
    }

    fn stage(&self, review: &mut Review, conn: &mut Connection, changes: &[Change]) -> Result<()> {
        let existing = review.batch.as_ref();
        let mut new_batch = None;
        let batch = match existing {
            Some(batch) => batch,
            None => new_batch.insert(OperationBatch {
                id: conn.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?,
                library_id: review.library.clone(),
                status: tagwise_core::BatchStatus::Prepared,
                operations: Vec::new(),
            }),
        };
        let mut edits = Vec::with_capacity(changes.len());
        let field = self.fields[self.field];
        {
            let mut id_query = conn.prepare("SELECT lower(hex(randomblob(16)))")?;
            for change in changes {
                let track = &self.tracks[change.track];
                let (expected, _) = &review.tags[&track.id];
                let op = Operation {
                    id: id_query.query_row([], |row| row.get(0))?,
                    library_id: batch.library_id.clone(),
                    target: track.path.clone(),
                    file_id: Some(track.id.clone()),
                    producer_id: operation_store::MANUAL_REVIEW_PRODUCER.into(),
                    kind: OperationKind::UpdateTags {
                        tags: Tags::from([(field.into(), change.after.clone())]),
                    },
                    expected: expected.clone(),
                    review: if change.depends_on_pending {
                        ReviewStatus::Pending
                    } else {
                        review.initial_review.status()
                    },
                    execution: ExecutionStatus::Pending,
                    previous_tags: None,
                    backup_reference: None,
                    conflict: None,
                };
                if let Some(destination) = &change.destination {
                    let mut movement = Operation {
                        id: id_query.query_row([], |row| row.get(0))?,
                        kind: OperationKind::MoveFile {
                            destination: destination.clone(),
                            remove_empty_source_folders: false,
                        },
                        review: ReviewStatus::Accepted,
                        ..op.clone()
                    };
                    let root = review
                        .root
                        .as_deref()
                        .ok_or_else(|| anyhow!("No library folder"))?;
                    tagwise_operations::validate_indexed_attributes(
                        root,
                        &batch.library_id,
                        &movement,
                    )?;
                    movement.review = op.review.clone();
                    if change.before != change.after {
                        edits.push((batch.operations.len() + edits.len(), op));
                    }
                    edits.push((batch.operations.len() + edits.len(), movement));
                } else {
                    edits.push((batch.operations.len() + edits.len(), op));
                }
            }
        }
        if let Some(mut batch) = new_batch {
            batch
                .operations
                .extend(edits.iter().map(|(_, op)| op.clone()));
            let created_at: String =
                conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
                    row.get(0)
                })?;
            let mut batches = operation_store::prepared_batches(conn, &review.library)?;
            operation_store::prepare(conn, &batch, &created_at)?;
            batches.insert(0, batch.id.clone());
            review.batches = batches;
            review.batch = Some(batch);
        } else if let Some(batch) = existing {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            operation_store::set_manual_review_many(&tx, batch, &edits, true)?;
            tx.commit()?;
            review
                .batch
                .as_mut()
                .unwrap()
                .operations
                .extend(edits.iter().map(|(_, op)| op.clone()));
        }
        let batch = review.batch.as_ref().unwrap();
        review
            .undo
            .entry(batch.id.clone())
            .or_default()
            .record(Vec::new(), edits);
        review.refresh_rows();
        Ok(())
    }

    pub(super) fn view(&self, height: u16, theme: &Theme) -> Text<'static> {
        let field = self.fields[self.field].replace('_', " ");
        let mut lines = vec![Line::styled(
            format!("Tag Summary · {field}"),
            theme.heading,
        )];
        if let Some(message) = &self.message {
            lines.push(Line::styled(message.clone(), theme.accent));
        }
        let height = usize::from(height);
        match &self.mode {
            Mode::Groups => {
                lines.push(Line::styled(
                    format!(
                        "Field {}/{}  ·  {}  ·  {} groups  ·  {} selected",
                        self.field + 1,
                        self.fields.len(),
                        self.sort.label(),
                        self.groups.len(),
                        self.selected.len()
                    ),
                    theme.muted,
                ));
                if self.groups.is_empty() {
                    lines.push(Line::raw("No indexed tracks in this library"));
                }
                lines.extend(
                    self.viewport
                        .visible(
                            &self.groups,
                            self.cursor,
                            height.saturating_sub(lines.len()),
                        )
                        .map(|(index, group)| {
                            let mark = if self.selected.contains(&group.key) {
                                "[x]"
                            } else {
                                "[ ]"
                            };
                            row(
                                format!("{mark}  {:>5}  {}", group.tracks.len(), group.key.label()),
                                index == self.cursor,
                                theme,
                            )
                        }),
                );
            }
            Mode::Tracks(index) => {
                let group = &self.groups[*index];
                lines.push(Line::raw(format!(
                    "{}  ·  {} tracks",
                    group.key.label(),
                    group.tracks.len()
                )));
                lines.extend(
                    self.viewport
                        .visible(
                            &group.tracks,
                            self.detail_cursor,
                            height.saturating_sub(lines.len()),
                        )
                        .map(|(index, track)| {
                            row(
                                self.tracks[*track].path.escape_debug().to_string(),
                                index == self.detail_cursor,
                                theme,
                            )
                        }),
                );
            }
            Mode::Copy(cursor) => {
                lines.push(Line::raw("Copy from another field into missing tags"));
                let sources = self.copy_sources();
                lines.extend(
                    self.viewport
                        .visible(&sources, *cursor, height.saturating_sub(lines.len()))
                        .map(|(index, source)| {
                            row(source.replace('_', " "), index == *cursor, theme)
                        }),
                );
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
                let mut line = Line::raw("Value  ");
                line.spans.extend(input.spans(theme));
                lines.push(line);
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
                lines.extend(
                    self.viewport
                        .visible(
                            changes,
                            self.detail_cursor,
                            height.saturating_sub(lines.len()),
                        )
                        .map(|(index, change)| {
                            row(
                                format!(
                                    "{}  ·  {}",
                                    self.tracks[change.track].path.escape_debug(),
                                    change.destination.as_ref().map_or_else(
                                        || format!(
                                            "{} → {}",
                                            display_tag_values(&change.before),
                                            display_tag_values(&change.after)
                                        ),
                                        |destination| format!(
                                            "Move → {}",
                                            destination.escape_debug()
                                        ),
                                    ),
                                ),
                                index == self.detail_cursor,
                                theme,
                            )
                        }),
                );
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
            Mode::Tracks(group) => {
                let track = &self.tracks[self.groups[*group].tracks[self.detail_cursor]];
                let mut lines = vec![Line::styled(
                    track.path.escape_debug().to_string(),
                    theme.heading,
                )];
                for field in ["title", "artist", "album", "album_artist", "date"] {
                    lines.push(Line::raw(format!(
                        "{}  {}",
                        field.replace('_', " "),
                        display_tag_values(values(&track.projected, field))
                    )));
                }
                lines
            }
            Mode::Preview { changes } => {
                let change = &changes[self.detail_cursor];
                let mut lines = vec![
                    Line::styled(
                        self.tracks[change.track].path.escape_debug().to_string(),
                        theme.heading,
                    ),
                    Line::raw(format!("Before  {}", display_tag_values(&change.before))),
                    Line::raw(format!("After   {}", display_tag_values(&change.after))),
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

fn values<'a>(tags: &'a Tags, field: &str) -> &'a [String] {
    tags.get(field).map_or(&[], Vec::as_slice)
}

fn values_for_album_artist(tags: &Tags) -> BTreeSet<String> {
    values(tags, "album_artist")
        .iter()
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .collect()
}

fn row(label: String, focused: bool, theme: &Theme) -> Line<'static> {
    theme.list_row(0, focused, [Span::raw(label)])
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let stored = |conn: &Connection| operation_store::load(conn, "batch").unwrap().unwrap();
        let mut review = Review::open(&conn, "music".into(), InitialReview::Pending);
        for key in [KeyCode::Char('T'), KeyCode::Char('D')] {
            review.key(key, &mut conn);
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
            review.key(key, &mut conn);
        }
        let Mode::Preview { changes } = &review.tag_summary.as_ref().unwrap().mode else {
            panic!("expected preview copying artist into missing album artist");
        };
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].after, ["Discovery", "Guest"]);
        assert_eq!(changes[1].after, ["discovery", "Guest"]);
        assert!(changes[1].depends_on_pending);
        assert_eq!(stored(&conn), batch);
        for key in [
            KeyCode::Esc,
            KeyCode::Char('['),
            KeyCode::Char('['),
            KeyCode::Char('s'),
            KeyCode::Home,
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Char(' '),
            KeyCode::Down,
            KeyCode::Char(' '),
            KeyCode::Char('m'),
            KeyCode::Delete,
            KeyCode::Char('D'),
            KeyCode::Char('J'),
            KeyCode::Enter,
        ] {
            review.key(key, &mut conn);
        }
        let summary = review.tag_summary.as_ref().unwrap();
        let Mode::Preview { changes } = &summary.mode else {
            panic!("expected preview");
        };
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|change| change.after == ["DJ", "Guest"]));
        assert_eq!(summary.groups[0].tracks.len(), 1);
        assert_eq!(summary.tracks.len(), 3);
        assert_eq!(stored(&conn), batch);

        assert!(changes.iter().all(|change| change.destination.is_none()));
        review.key(KeyCode::Enter, &mut conn);
        let merged = stored(&conn);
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
        review.key(KeyCode::Char('o'), &mut conn);
        review.key(KeyCode::Enter, &mut conn);
        let staged = stored(&conn);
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
        review.key(KeyCode::Char('u'), &mut conn);
        assert_eq!(stored(&conn), merged);
        review.key(KeyCode::Char('R'), &mut conn);
        assert_eq!(stored(&conn), staged);
        let summary = review.tag_summary.as_mut().unwrap();
        summary.cursor = summary
            .groups
            .iter()
            .position(|group| group.key.value.as_deref() == Some("Guest"))
            .unwrap();
        review.key(KeyCode::Delete, &mut conn);
        let Mode::Preview { changes } = &review.tag_summary.as_ref().unwrap().mode else {
            panic!("expected deletion preview");
        };
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(|change| change.after == ["DJ"]));
        assert_eq!(stored(&conn), staged);
        review.key(KeyCode::Enter, &mut conn);
        let deleted = stored(&conn);
        assert_eq!(deleted.operations.len(), 8);
        assert!(deleted.operations[6..].iter().all(|op| op.kind
            == OperationKind::UpdateTags {
                tags: Tags::from([("artist".into(), vec!["DJ".into()])]),
            }));
        review.key(KeyCode::Char('u'), &mut conn);
        assert_eq!(stored(&conn), staged);

        review.key(KeyCode::Esc, &mut conn);
        review.cursor = review
            .rows
            .iter()
            .position(|(_, row)| *row == Row::Folder("DJ".into()))
            .unwrap();
        review.key(KeyCode::Char('a'), &mut conn);
        let mut accepted = stored(&conn);
        assert!(
            accepted.operations[2..]
                .iter()
                .all(|op| op.review == ReviewStatus::Accepted)
        );
        tagwise_operations::execute_prepared_batch(&mut conn, &mut accepted, "now").unwrap();
        assert!(music.join("DJ/one.mp3").is_file());
        assert!(music.join("DJ/two.mp3").is_file());
        assert!(music.join("untouched.mp3").is_file());

        let mut global = Review::open_tag_summary(&conn, "music".into(), InitialReview::Pending);
        assert!(global.batch.is_none());
        for key in [
            KeyCode::Char(']'),
            KeyCode::Char(']'),
            KeyCode::Char(']'),
            KeyCode::Char('r'),
            KeyCode::Char('X'),
            KeyCode::Enter,
        ] {
            global.key(key, &mut conn);
        }
        assert!(
            operation_store::prepared_batches(&conn, "music")
                .unwrap()
                .is_empty()
        );
        global.key(KeyCode::Enter, &mut conn);
        let created = global
            .batch
            .as_ref()
            .unwrap_or_else(|| panic!("{:?}", global.tag_summary.as_ref().unwrap().message))
            .clone();
        assert_eq!(created.operations.len(), 1);
        assert_eq!(
            operation_store::load(&conn, &created.id).unwrap(),
            Some(created.clone())
        );
        global.key(KeyCode::Char('u'), &mut conn);
        assert!(
            operation_store::load(&conn, &created.id)
                .unwrap()
                .unwrap()
                .operations
                .is_empty()
        );
        global.key(KeyCode::Char('R'), &mut conn);
        assert_eq!(
            operation_store::load(&conn, &created.id).unwrap(),
            Some(created)
        );
    }
}
