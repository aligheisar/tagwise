use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
};

use anyhow::{Result, anyhow};
use tagwise_core::{
    ExecutionStatus, ExpectedFileState, Operation, OperationBatch, OperationKind, ReviewStatus,
    Tags,
};

pub type ReviewTags = HashMap<String, (ExpectedFileState, Tags)>;

pub struct TagTrack {
    pub id: String,
    pub path: String,
    pub projected: Tags,
    pub accepted: Tags,
}

pub struct TagEdit {
    pub track: usize,
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub depends_on_pending: bool,
    pub destination: Option<String>,
}

pub fn project_tag_tracks(
    track_paths: &HashMap<String, String>,
    tags: &ReviewTags,
    operations: &[Operation],
) -> Vec<TagTrack> {
    let mut tracks: Vec<_> = track_paths
        .iter()
        .filter_map(|(id, path)| {
            let (_, tags) = tags.get(id)?;
            Some(TagTrack {
                id: id.clone(),
                path: path.clone(),
                projected: tags.clone(),
                accepted: tags.clone(),
            })
        })
        .collect();
    tracks.sort_unstable_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));

    let indices: HashMap<_, _> = tracks
        .iter()
        .enumerate()
        .map(|(index, track)| (track.id.clone(), index))
        .collect();
    for op in operations {
        if op.review == ReviewStatus::Rejected
            || op.execution != ExecutionStatus::Pending
            || baseline_tags(tags, op).is_none()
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
                    .filter_map(|field| Some(tagwise_metadata::canonical_field(field).ok()?.into()))
                    .collect(),
            },
            _ => continue,
        };
        apply_tag_changes(&mut track.projected, &kind);
        if op.review == ReviewStatus::Accepted {
            apply_tag_changes(&mut track.accepted, &kind);
        }
    }
    tracks
}

pub fn plan_tag_moves(
    root: &Path,
    operations: &[Operation],
    artist: &str,
    field: &str,
    tracks: &[TagTrack],
    changes: &[TagEdit],
) -> Result<Vec<Option<String>>> {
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
        let track = selected_track(tracks, change.track)?;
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
        tags.insert(field.into(), change.after.clone());
        let album = tagwise_builtins::organization_tags(&tags).and_then(|(_, _, album, _)| album);
        let projected_path = Path::new(
            rename_paths
                .get(track.path.as_str())
                .copied()
                .unwrap_or(&track.path),
        );
        let folder =
            tagwise_builtins::artist_folder(artist, album).map_err(|error| anyhow!("{error}"))?;
        if projected_path.parent() == Some(folder.as_path()) {
            destinations.push(None);
            continue;
        }
        let name = projected_path
            .file_name()
            .ok_or_else(|| anyhow!("Missing track filename"))?;
        let destination = folder.join(name);
        anyhow::ensure!(
            !planned_paths.iter().any(
                |planned| planned.starts_with(&destination) || destination.starts_with(planned)
            ) && !root.join(&destination).exists(),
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

pub fn copy_tag_values(
    tracks: &[TagTrack],
    selected: &[usize],
    field: &str,
    source: &str,
) -> Result<Vec<TagEdit>> {
    let mut changes = Vec::new();
    for &index in selected {
        let track = selected_track(tracks, index)?;
        let after: Vec<_> = tag_values(&track.projected, source)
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
        let before = tag_values(&track.projected, field);
        changes.push(TagEdit {
            track: index,
            before: before.to_vec(),
            after,
            depends_on_pending: before != tag_values(&track.accepted, field)
                || tag_values(&track.projected, source) != tag_values(&track.accepted, source),
            destination: None,
        });
    }
    anyhow::ensure!(
        !changes.is_empty(),
        "None of these tracks have a value in {source}"
    );
    Ok(changes)
}

pub fn plan_tag_edits(
    tracks: &[TagTrack],
    field: &str,
    affected: BTreeMap<usize, BTreeSet<&str>>,
    destination: Option<&str>,
) -> Result<Vec<TagEdit>> {
    anyhow::ensure!(
        destination.is_none_or(|value| !value.trim().is_empty() && !value.contains('\0')),
        "Enter a nonempty tag value"
    );
    let mut changes = Vec::new();
    for (index, sources) in affected {
        let track = selected_track(tracks, index)?;
        let before = tag_values(&track.projected, field);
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
            changes.push(TagEdit {
                track: index,
                before: before.to_vec(),
                after,
                depends_on_pending: before != tag_values(&track.accepted, field),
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

fn selected_track(tracks: &[TagTrack], index: usize) -> Result<&TagTrack> {
    tracks.get(index).ok_or_else(|| anyhow!("Unknown track"))
}

pub fn tag_values<'a>(tags: &'a Tags, field: &str) -> &'a [String] {
    tags.get(field).map_or(&[], Vec::as_slice)
}

pub fn apply_tag_changes(tags: &mut Tags, kind: &OperationKind) {
    match kind {
        OperationKind::UpdateTags { tags: updates } => tags.extend(updates.clone()),
        OperationKind::RemoveTags { fields } => {
            tags.extend(fields.iter().map(|field| (field.clone(), Vec::new())));
        }
        _ => {}
    }
}

pub fn baseline_tags<'a>(tags: &'a ReviewTags, op: &Operation) -> Option<&'a Tags> {
    tags.get(op.file_id.as_ref()?)
        .filter(|(state, _)| state == &op.expected)
        .map(|(_, tags)| tags)
}

pub fn renamer_title_inputs(operations: &[Operation]) -> HashMap<usize, usize> {
    let mut latest_title = HashMap::new();
    let mut inputs = HashMap::new();
    for (index, operation) in operations.iter().enumerate() {
        let Some(file_id) = operation.file_id.as_deref() else {
            continue;
        };
        match &operation.kind {
            OperationKind::UpdateTags { tags }
                if tags.get("title").is_some_and(|values| !values.is_empty()) =>
            {
                latest_title.insert(file_id, index);
            }
            OperationKind::UpdateTags { tags } if tags.contains_key("title") => {
                latest_title.remove(file_id);
            }
            OperationKind::RemoveTags { fields } if fields.iter().any(|field| field == "title") => {
                latest_title.remove(file_id);
            }
            OperationKind::RenameFile { .. } | OperationKind::MoveFile { .. }
                if operation.producer_id == "renamer" =>
            {
                if let Some(&title) = latest_title.get(file_id) {
                    inputs.insert(index, title);
                }
            }
            _ => {}
        }
    }
    inputs
}

pub fn effective_proposals(
    batch: &OperationBatch,
    indices: &[usize],
    tags: &ReviewTags,
    title_inputs: &HashMap<usize, usize>,
) -> HashSet<usize> {
    let mut effects: HashSet<_> = indices
        .iter()
        .copied()
        .filter(|&index| batch.operations[index].review == ReviewStatus::Rejected)
        .collect();
    // Keep both the accepted outcome and proposals that could still affect it visible.
    let mut accepted_values = HashMap::new();
    for accepted_only in [true, false] {
        let mut last_writer = HashMap::new();
        for &index in indices {
            let op = &batch.operations[index];
            if op.review == ReviewStatus::Rejected
                || (accepted_only && op.review != ReviewStatus::Accepted)
            {
                continue;
            }
            match &op.kind {
                OperationKind::UpdateTags { tags } => {
                    for (field, values) in tags {
                        last_writer.insert(field.as_str(), (index, values.as_slice()));
                    }
                }
                OperationKind::RemoveTags { fields } => {
                    for field in fields {
                        last_writer.insert(field.as_str(), (index, &[]));
                    }
                }
                _ => {
                    if title_inputs.contains_key(&index)
                        && op.review == ReviewStatus::Pending
                        && matches!(op.kind, OperationKind::RenameFile { .. })
                        && last_writer
                            .get("title")
                            .map(|&(_, values)| values)
                            .or_else(|| {
                                baseline_tags(tags, op)
                                    .map(|tags| tags.get("title").map_or(&[][..], Vec::as_slice))
                            })
                            .is_some_and(|values| {
                                values.first().is_none_or(|title| {
                                    tagwise_builtins::rename_from_title(&op.target, title).is_none()
                                })
                            })
                    {
                        continue;
                    }
                    effects.insert(index);
                    if let Some(&input) = title_inputs.get(&index)
                        && batch.operations[input].review != ReviewStatus::Rejected
                    {
                        effects.insert(input);
                    }
                }
            }
        }
        for (field, (index, values)) in last_writer {
            let baseline = baseline_tags(tags, &batch.operations[index]);
            let changes_baseline = baseline
                .is_none_or(|tags| tags.get(field).map_or(&[][..], Vec::as_slice) != values);
            if accepted_only {
                accepted_values.insert(field, values);
            }
            let changes_accepted = accepted_values
                .get(field)
                .is_some_and(|&accepted| accepted != values);
            if changes_baseline || changes_accepted {
                effects.insert(index);
            }
        }
    }
    effects
}
