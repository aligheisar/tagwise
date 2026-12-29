use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};
use tagwise_core::{Operation, OperationBatch, OperationKind, ReviewStatus};
use tagwise_llm::Control;

pub(crate) fn destination(kind: &OperationKind) -> Option<&str> {
    match kind {
        OperationKind::MoveFile { destination, .. }
        | OperationKind::RenameFile { destination }
        | OperationKind::MoveDirectory { destination }
        | OperationKind::RenameDirectory { destination } => Some(destination),
        _ => None,
    }
}

pub(crate) fn field(target: &str, name: &str) -> Result<&'static str> {
    let canonical = tagwise_metadata::canonical_field(name)?;
    ensure!(
        tagwise_metadata::editable_fields(Path::new(target)).contains(&canonical),
        "field {canonical} cannot be edited for this file format"
    );
    Ok(canonical)
}

pub(crate) fn validate_values(values: &[String]) -> Result<()> {
    ensure!(
        values.len() <= 32
            && values.iter().all(|value| value.len() <= 4096)
            && tagwise_metadata::valid_tag_values(values),
        "invalid tag values"
    );
    Ok(())
}

pub fn validate_draft(
    conn: &Connection,
    before: &OperationBatch,
    after: &OperationBatch,
    control: &Control,
) -> Result<()> {
    after.validate().map_err(anyhow::Error::msg)?;
    let originals: HashMap<_, _> = before.operations.iter().map(|op| (&op.id, op)).collect();
    let moves_changed = after
        .operations
        .iter()
        .any(|op| destination(&op.kind).is_some() && originals.get(&op.id).copied() != Some(op));
    let indexed: HashMap<_, _> = if moves_changed {
        tagwise_database::indexed_file_summaries(conn, &before.library_id)?
            .into_iter()
            .map(|(file, _)| (Path::new(&file.path).to_path_buf(), file.missing))
            .collect()
    } else {
        HashMap::new()
    };
    let mut occupied = BTreeMap::<&Path, &Operation>::new();
    let mut vacated = HashMap::<&Path, &Operation>::new();
    let mut seen_files = HashMap::<&str, &Path>::new();
    let directories: Vec<_> = after
        .operations
        .iter()
        .filter(|op| {
            op.file_id.is_none()
                && op.review == ReviewStatus::Accepted
                && destination(&op.kind).is_some()
        })
        .collect();
    let mut verified = HashSet::new();
    for op in &after.operations {
        control.check()?;
        let original = originals.get(&op.id).copied();
        let kind_changed = original.is_none_or(|old| old.kind != op.kind);
        let newly_accepted = op.review == ReviewStatus::Accepted
            && original.is_none_or(|old| old.review != op.review);
        if kind_changed || newly_accepted {
            match &op.kind {
                OperationKind::UpdateTags { tags } => {
                    for (name, values) in tags {
                        ensure!(field(&op.target, name)? == name, "noncanonical field");
                        validate_values(values)?;
                    }
                }
                OperationKind::RemoveTags { fields } => {
                    for name in fields {
                        field(&op.target, name)?;
                    }
                }
                _ => {}
            }
        }
        let dest = destination(&op.kind).map(Path::new);
        let source_key = op.file_id.as_deref().unwrap_or(&op.id);
        let source = seen_files
            .get(source_key)
            .copied()
            .unwrap_or(Path::new(&op.target));
        let vacancy = dest.and_then(|dest| vacated.get(dest)).copied();
        let validate_move = dest.is_some() && moves_changed && op.review == ReviewStatus::Accepted;
        if kind_changed || newly_accepted || validate_move {
            if let Some(dest) = dest {
                ensure!(
                    !dest
                        .ancestors()
                        .any(|ancestor| occupied.contains_key(ancestor))
                        && !occupied
                            .range(dest..)
                            .next()
                            .is_some_and(|(path, _)| path.starts_with(dest)),
                    "destination already selected by an earlier operation"
                );
                ensure!(
                    !indexed
                        .get(dest)
                        .is_some_and(|missing| !missing || op.file_id.is_none())
                        || vacancy.is_some(),
                    "destination is occupied in the file index"
                );
                if op.file_id.is_none() {
                    let path = dest;
                    ensure!(
                        !indexed.keys().any(|value| value.starts_with(path)),
                        "directory destination overlaps the file index"
                    );
                }
            }
            let key = (op.file_id.as_deref(), op.target.as_str(), dest);
            if verified.insert(key) {
                tagwise_operations::validate_batch_review(
                    conn,
                    op,
                    vacancy
                        .as_slice()
                        .first()
                        .map_or(&[], |op| std::slice::from_ref(*op)),
                )
                .with_context(|| format!("proposal {}", op.id))?;
            }
        }
        if op.review != ReviewStatus::Accepted {
            continue;
        }
        if moves_changed || kind_changed || newly_accepted {
            for directory in &directories {
                if op.id == directory.id {
                    continue;
                }
                let folder_dest = destination(&directory.kind).unwrap();
                let overlaps = [Some(source), dest].into_iter().flatten().any(|path| {
                    [directory.target.as_str(), folder_dest]
                        .into_iter()
                        .any(|folder| {
                            path.starts_with(folder) || Path::new(folder).starts_with(path)
                        })
                });
                ensure!(
                    !overlaps,
                    "review contains an overlapping directory operation"
                );
            }
        }
        if let Some(dest) = dest {
            occupied.remove(source);
            occupied.insert(dest, op);
            if source == Path::new(&op.target) && op.file_id.is_some() {
                vacated.insert(source, op);
            }
            vacated.remove(dest);
            seen_files.insert(source_key, dest);
        }
    }
    Ok(())
}
