use super::*;
use std::path::Path;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum GroupBy {
    TagChange,
    Album,
    Artist,
    Directory,
    Kind,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AttentionItem {
    id: String,
    reason: String,
}

fn proposed<'a>(op: &'a Operation, field: &str) -> Option<&'a [String]> {
    match &op.kind {
        OperationKind::UpdateTags { tags } => tags.get(field).map(Vec::as_slice),
        OperationKind::RemoveTags { fields } if fields.iter().any(|name| name == field) => {
            Some(&[])
        }
        _ => None,
    }
}

fn display_values(values: &[String]) -> Value {
    json!({
        "values": values.iter().take(4).map(|value| clip(value, 96)).collect::<Vec<_>>(),
        "truncated": values.len() > 4 || values.iter().any(|value| value.chars().count() > 96)
    })
}

fn case_only(old: &[String], new: &[String]) -> bool {
    old != new
        && old.len() == new.len()
        && old
            .iter()
            .zip(new)
            .all(|(a, b)| a.to_lowercase() == b.to_lowercase())
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Group<'a> {
    Tag(&'a str, Option<&'a [String]>, &'a [String]),
    Value(Option<&'a [String]>),
    Label(&'a str),
}

impl Draft {
    pub(super) fn matches_transition(&self, op: &Operation, field: &str, filter: &Filter) -> bool {
        let Some(new) = proposed(op, field) else {
            return false;
        };
        if filter
            .proposed_values
            .as_ref()
            .is_some_and(|values| values != new)
        {
            return false;
        }
        if filter.original_values.is_none() && filter.case_only.is_none() {
            return true;
        }
        self.original(op).is_some_and(|tags| {
            let old = tags.get(field).map_or(&[][..], Vec::as_slice);
            filter
                .original_values
                .as_ref()
                .is_none_or(|values| values == old)
                && filter
                    .case_only
                    .is_none_or(|expected| expected == case_only(old, new))
        })
    }

    pub(super) fn group_changes(
        &self,
        filter: &Filter,
        by: GroupBy,
        cursor: Option<usize>,
        control: &Control,
    ) -> Result<Value> {
        let indices = self.filter(filter)?;
        let field = filter
            .field
            .as_deref()
            .map(tagwise_metadata::canonical_field)
            .transpose()?;
        let mut groups = BTreeMap::<Group<'_>, (usize, HashSet<&str>, Vec<&Operation>)>::new();
        for index in indices {
            control.check()?;
            let op = &self.batch.operations[index];
            let mut add = |group| {
                let (count, files, examples) = groups.entry(group).or_default();
                *count += 1;
                if let Some(id) = op.file_id.as_deref() {
                    files.insert(id);
                }
                if examples.len() < 2 {
                    examples.push(op);
                }
            };
            match by {
                GroupBy::TagChange => {
                    let original = self.original(op);
                    let mut add_field = |name| {
                        if field.is_none_or(|selected| selected == name)
                            && let Some(new) = proposed(op, name)
                        {
                            add(Group::Tag(
                                name,
                                original.map(|tags| tags.get(name).map_or(&[][..], Vec::as_slice)),
                                new,
                            ));
                        }
                    };
                    match &op.kind {
                        OperationKind::UpdateTags { tags } => {
                            tags.keys().for_each(|name| add_field(name.as_str()))
                        }
                        OperationKind::RemoveTags { fields } => {
                            fields.iter().for_each(|name| add_field(name.as_str()))
                        }
                        _ => {}
                    }
                }
                GroupBy::Album | GroupBy::Artist => {
                    let name = if matches!(by, GroupBy::Album) {
                        "album"
                    } else {
                        "artist"
                    };
                    add(Group::Value(
                        self.original(op)
                            .map(|tags| tags.get(name).map_or(&[][..], Vec::as_slice)),
                    ));
                }
                GroupBy::Directory => add(Group::Label(
                    Path::new(&op.target)
                        .parent()
                        .and_then(Path::to_str)
                        .unwrap_or_default(),
                )),
                GroupBy::Kind => add(Group::Label(kind_name(&op.kind))),
            }
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        // Directory operations may have no file ID, so proposal count breaks ties.
        groups.sort_by(|a, b| {
            b.1.1
                .len()
                .cmp(&a.1.1.len())
                .then_with(|| b.1.0.cmp(&a.1.0))
        });
        page_with_size(groups.len(), cursor, DETAIL_PAGE, |i| {
            let (group, (count, files, examples)) = &groups[i];
            let key = match group {
                Group::Tag(field, original, new) => {
                    json!({"field":field,"original":original.map(display_values),"proposed":display_values(new),"case_only":original.map(|old|case_only(old,new))})
                }
                Group::Value(values) => json!(values.map(display_values)),
                Group::Label(label) => json!(clip(label, 120)),
            };
            json!({"group":key,"count":count,"files":files.len(),"examples":examples.iter().map(|op|brief(op)).collect::<Vec<_>>()})
        })
    }

    pub(super) fn preview_moves(
        &self,
        filter: &Filter,
        cursor: Option<usize>,
        conn: &Connection,
        control: &Control,
    ) -> Result<Value> {
        let indices: Vec<_> = self
            .filter(filter)?
            .into_iter()
            .filter(|&i| destination(&self.batch.operations[i].kind).is_some())
            .collect();
        let mut candidate = self.batch.clone();
        for &i in &indices {
            if candidate.operations[i].review != ReviewStatus::Rejected {
                candidate.operations[i].review = ReviewStatus::Accepted;
            }
        }
        // Force validation of existing accepted moves too.
        let mut baseline = self.batch.clone();
        for &i in &indices {
            if candidate.operations[i].review == ReviewStatus::Accepted {
                baseline.operations[i].review = ReviewStatus::Pending;
            }
        }
        let validation = crate::validate_draft(conn, &baseline, &candidate, control);
        control.check()?;
        let mut folders = BTreeMap::<&Path, HashSet<&Path>>::new();
        for &i in &indices {
            control.check()?;
            let op = &self.batch.operations[i];
            if op.review == ReviewStatus::Rejected {
                continue;
            }
            let source = Path::new(&op.target);
            let dest = Path::new(destination(&op.kind).unwrap());
            let (source, dest) = if op.file_id.is_some() {
                (
                    source.parent().unwrap_or(source),
                    dest.parent().unwrap_or(dest),
                )
            } else {
                (source, dest)
            };
            folders.entry(source).or_default().insert(dest);
        }
        let split_count = folders
            .values()
            .filter(|destinations| destinations.len() > 1)
            .count();
        let split_examples: Vec<_> = folders.iter().filter(|(_, paths)| paths.len() > 1).take(3)
            .map(|(from, paths)| {
                let mut paths: Vec<_> = paths.iter().collect();
                paths.sort_unstable();
                json!({"source_folder":clip(&from.to_string_lossy(),100),
                    "destination_folders":paths.iter().take(3).map(|path| clip(&path.to_string_lossy(),100)).collect::<Vec<_>>(),
                    "destination_count":paths.len()})
            }).collect();
        let mut rows = Vec::new();
        for &i in indices.iter().skip(cursor.unwrap_or(0)).take(DETAIL_PAGE) {
            let op = &self.batch.operations[i];
            let dest = destination(&op.kind).unwrap();
            let source = Path::new(&op.target);
            let mut files = 0;
            let mut examples = BTreeMap::new();
            for file in self.files.values().filter(|file| !file.missing) {
                control.check()?;
                if let Ok(relative) = Path::new(&file.path).strip_prefix(source) {
                    if op.file_id.is_some() && !relative.as_os_str().is_empty() {
                        continue;
                    }
                    files += 1;
                    examples.insert(
                        &file.path,
                        if relative.as_os_str().is_empty() {
                            dest.into()
                        } else {
                            Path::new(dest).join(relative)
                        },
                    );
                    if examples.len() > 3 {
                        examples.pop_last();
                    }
                }
            }
            rows.push(json!({"proposal":brief(op),"indexed_tracks":files,"paths":examples.into_iter().map(|(from,to)|json!({"from":clip(from,120),"to":clip(&to.to_string_lossy(),120)})).collect::<Vec<_>>()}));
        }
        let start = cursor.unwrap_or(0);
        let mut result = page_with_size(indices.len(), cursor, DETAIL_PAGE, |i| {
            rows[i - start].clone()
        })?;
        result["split_source_folders"] = json!(split_count);
        result["split_examples"] = json!(split_examples);
        result["valid"] = json!(validation.is_ok());
        result["issue"] = json!(
            validation
                .err()
                .map(|error| clip(&format!("{error:#}"), 220))
        );
        result["validation_scope"] =
            json!("Matching pending and accepted moves, plus other accepted operations");
        Ok(result)
    }

    pub(super) fn revision_changes(
        &self,
        conn: &Connection,
        revision: i64,
        cursor: Option<usize>,
        control: &Control,
    ) -> Result<Value> {
        let revisions = review_store::revisions(conn, &self.batch.id)?;
        let entry = revisions
            .iter()
            .find(|entry| entry.id == revision)
            .ok_or_else(|| anyhow::anyhow!("unknown revision"))?;
        let after = review_store::at(conn, &self.batch.id, revision)?;
        let before = entry
            .parent
            .map(|parent| review_store::at(conn, &self.batch.id, parent))
            .transpose()?;
        let mut old: HashMap<_, _> = before
            .iter()
            .flat_map(|batch| &batch.operations)
            .map(|op| (&op.id, op))
            .collect();
        let mut changes = Vec::new();
        for op in &after.operations {
            control.check()?;
            let previous = old.remove(&op.id);
            if previous != Some(op) {
                changes.push((previous, Some(op)));
            }
        }
        let mut removed: Vec<_> = old.into_values().collect();
        removed.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        changes.extend(removed.into_iter().map(|op| (Some(op), None)));
        let mut groups = BTreeMap::new();
        for (old, new) in &changes {
            control.check()?;
            let kind = kind_name(&new.or(*old).unwrap().kind);
            let decision = match (old, new) {
                (None, Some(op)) => format!("added {:?}", op.review),
                (Some(_), None) => "removed".into(),
                (Some(old), Some(new)) if old.review != new.review => {
                    format!("{:?} → {:?}", old.review, new.review)
                }
                _ => "edited".into(),
            };
            *groups.entry(format!("{kind}: {decision}")).or_insert(0) += 1;
        }
        let snapshot = |op: &Operation| {
            let tags = match &op.kind {
                OperationKind::UpdateTags { tags } => compact_revision_tags(tags),
                OperationKind::RemoveTags { fields } => {
                    json!({"clear":fields.iter().take(8).collect::<Vec<_>>()})
                }
                _ => Value::Null,
            };
            json!({"proposal":brief(op),"tag_edit":tags})
        };
        let mut result = page_with_size(changes.len(), cursor, DETAIL_PAGE, |i| {
            let (before, after) = changes[i];
            let original = after
                .or(before)
                .and_then(|op| self.original(op))
                .map(compact_revision_tags);
            json!({"before":before.map(snapshot),"after":after.map(snapshot),"original_tags":original})
        })?;
        result["grouped_counts"] = json!(groups.iter().take(8).collect::<BTreeMap<_, _>>());
        result["group_count"] = json!(groups.len());
        result["pending_total"] = json!(
            after
                .operations
                .iter()
                .filter(|op| op.review == ReviewStatus::Pending)
                .count()
        );
        result["revision"] = json!({"id":entry.id,"parent":entry.parent,"source":entry.source,"description":clip(&entry.description,160)});
        Ok(result)
    }

    pub(super) fn queue_attention(&mut self, items: Vec<AttentionItem>) -> Result<Value> {
        ensure!(
            (1..=8).contains(&items.len()),
            "queue one to eight proposals"
        );
        let mut seen = HashSet::new();
        for item in &items {
            self.index(&item.id)?;
            ensure!(seen.insert(&item.id), "duplicate attention proposal");
            ensure!(
                !item.reason.trim().is_empty() && item.reason.chars().count() <= 160,
                "provide a short reason"
            );
        }
        self.attention = items
            .into_iter()
            .map(|item| (item.id, item.reason))
            .collect();
        Ok(json!({"queued":self.attention.len()}))
    }
}

fn compact_revision_tags(tags: &Tags) -> Value {
    json!(
        tags.iter()
            .take(5)
            .map(|(name, values)| (name, display_values(values)))
            .collect::<BTreeMap<_, _>>()
    )
}
