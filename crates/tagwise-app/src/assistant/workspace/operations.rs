use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tagwise_review::Tool;

use super::{Query, Workspace, page};
use crate::{AssistantPermission as Access, InitialReview, ReviewDecision, ScanMode};

pub(super) fn tools() -> Vec<Tool> {
    let text = json!({"type":"string"});
    let number = json!({"type":"integer","minimum":0});
    let boolean = json!({"type":"boolean"});
    let ids = json!({"type":"array","items":text});
    [
        ("queue_tag_mapping", "Merge or rename exact tag values across indexed tracks, or remove them if value is omitted. Scope to attachments if present.", json!({"library":text,"field":text,"ids":ids,"value":text}), &["field","ids"][..]),
        ("queue_copy_tags", "Copy values from another field into missing tags. Scope to attachments if present.", json!({"library":text,"field":text,"source_field":text}), &["field","source_field"][..]),
        ("prepare_review", "Generate the queued proposals now. Returns a batch ID and revision for further review in this turn.", json!({}), &[][..]),
        ("queue_template", "Queue the steps from a saved template to generate a review.", json!({"library":text,"name":text}), &["name"][..]),
        ("edit_proposal", "Replace a proposal's change using the operation shape shown by batch_detail. Supports tag and path changes.", json!({"library":text,"batch":text,"operation":text,"change":{"type":"object"}}), &["batch","operation","change"][..]),
        ("history_events", "Read execution events for a recorded batch.", json!({"library":text,"batch":text,"cursor":number}), &["batch"][..]),
        ("review_revisions", "List revisions for a batch.", json!({"batch":text,"cursor":number}), &["batch"][..]),
        ("scan_failures", "List failed indexed tracks eligible for repair or manual triage.", json!({"library":text,"cursor":number}), &[][..]),
        ("producer_templates", "List saved and built-in producer templates.", json!({"cursor":number}), &[][..]),
        ("review_decisions", "Accept or reject exact proposal IDs in a prepared batch.", json!({"library":text,"batch":text,"ids":ids,"decision":{"enum":["accept","reject"]}}), &["batch","ids","decision"][..]),
        ("restore_revision", "Switch a prepared batch to a saved review revision.", json!({"library":text,"batch":text,"revision":number}), &["batch","revision"][..]),
        ("remove_proposal", "Remove a manually added proposal from a prepared review.", json!({"library":text,"batch":text,"operation":text}), &["batch","operation"][..]),
        ("apply_review", "Apply accepted operations from a prepared batch only when explicitly requested. Pass its current revision from batch_detail.", json!({"library":text,"batch":text,"revision":number}), &["batch","revision"][..]),
        ("rollback", "Undo a recorded batch or one exact operation ID, only when explicitly requested.", json!({"library":text,"batch":text,"operation":text}), &["batch"][..]),
        ("register_library", "Register an existing absolute folder path as a library.", json!({"path":text}), &["path"][..]),
        ("select_library", "Select a registered library for future application sessions.", json!({"library":text}), &["library"][..]),
        ("remove_library", "Remove a library registration only when explicitly requested.", json!({"library":text}), &["library"][..]),
        ("scan_library", "Refresh the index of a registered library.", json!({"library":text}), &["library"][..]),
        ("repair_track", "Repair a supported indexed scan failure and keep its backup. Use an exact path from scan_failures.", json!({"library":text,"path":text}), &["library","path"][..]),
        ("configure_producer", "Change a producer's enabled state or saved argument defaults.", json!({"producer":text,"enabled":boolean,"arguments":{"type":"object"}}), &["producer"][..]),
        ("create_producer", "Create a custom producer starter project using a name and description.", json!({"name":text,"title":text,"value":text}), &["name","title","value"][..]),
        ("uninstall_producer", "Uninstall an installed custom producer only when explicitly requested.", json!({"producer":text}), &["producer"][..]),
        ("set_initial_review", "Change the default state of new proposals.", json!({"value":{"enum":["pending","accepted","rejected"]}}), &["value"][..]),
        ("rename_template", "Rename a saved producer template.", json!({"name":text,"value":text}), &["name","value"][..]),
        ("delete_template", "Delete a saved producer template only when explicitly requested.", json!({"name":text}), &["name"][..]),
        ("save_template", "Save installed producer IDs as a template using their current argument defaults.", json!({"name":text,"ids":ids}), &["name","ids"][..]),
    ].into_iter().map(|(name, description, properties, required)| Tool { name, description, properties, required }).collect()
}

pub(super) fn required_access(name: &str) -> Access {
    match name {
        "libraries" | "tracks" | "tag_summary" | "history" | "prepared_reviews"
        | "batch_detail" | "producers" | "search_recordings" | "review_revisions"
        | "scan_failures" | "producer_templates" | "history_events" => Access::Read,
        "queue_producer" | "queue_tags" | "review_decisions" | "restore_revision"
        | "remove_proposal" | "edit_proposal" | "prepare_review" | "queue_template"
        | "queue_tag_mapping" | "queue_copy_tags" => Access::Review,
        _ => Access::Full,
    }
}

impl Workspace<'_> {
    pub(super) fn authorize(&self, access: Access) -> Result<()> {
        ensure!(!self.cancel.cancelled(), "Assistant turn cancelled");
        ensure!(
            self.permission >= access && self.app.assistant_permission()? >= access,
            "This action requires {} access. Use /permission to change access.",
            access.label()
        );
        Ok(())
    }

    pub(super) fn run_operation(&mut self, name: &str, q: Query) -> Result<Value> {
        match name {
            "prepare_review" => {
                let (library, batch, count) = self
                    .finish(|_| {})?
                    .context("Queue proposals before preparing a review")?;
                if count > 0 {
                    self.prepared_review = Some((library, batch.clone()));
                }
                let revision = self.app.review_version(&batch)?.revision;
                return Ok(json!({"batch":batch,"revision":revision,"proposals":count}));
            }
            "create_producer" => {
                let name = q.name.context("name is required")?;
                let metadata = crate::ProducerMetadata {
                    id: name.clone(),
                    name,
                    title: q.title.context("title is required")?,
                    description: q.value.context("description is required")?,
                    version: "0.1.0".into(),
                    tags: Vec::new(),
                    arguments: Vec::new(),
                    impact: None,
                };
                self.app.manager.create_project(&metadata, None)?;
                self.registry = None;
                return Ok(json!({"created":metadata.id}));
            }
            "uninstall_producer" => {
                let id = q.producer.as_deref().context("producer is required")?;
                self.registry();
                self.registry.as_ref().unwrap().uninstall(id)?;
                self.registry = None;
                return Ok(json!({"uninstalled":id}));
            }
            "set_initial_review" => {
                let status = match q.value.as_deref() {
                    Some("pending") => InitialReview::Pending,
                    Some("accepted") => InitialReview::Accepted,
                    Some("rejected") => InitialReview::Rejected,
                    _ => bail!("Use pending, accepted, or rejected"),
                };
                self.app.save_initial_review(status)?;
                return Ok(json!({"updated":true}));
            }
            "register_library" => {
                let path = q.path.as_deref().context("path is required")?;
                ensure!(
                    Path::new(path).is_absolute(),
                    "Provide an absolute folder path"
                );
                let library = self.app.open_folder(Path::new(path))?;
                self.context.library = Some(library.id.clone());
                return Ok(json!({"id":library.id,"name":library.name}));
            }
            "producer_templates" => {
                return Ok(page(
                    &self.app.producer_templates()?,
                    q.cursor,
                    |template| json!({"name":template.name,"steps":template.steps,"built_in":template.built_in}),
                ));
            }
            "rename_template" => {
                self.app.rename_producer_template(
                    q.name.as_deref().context("name is required")?,
                    q.value.as_deref().context("value is required")?,
                )?;
                return Ok(json!({"renamed":true}));
            }
            "delete_template" => {
                self.app
                    .delete_producer_template(q.name.as_deref().context("name is required")?)?;
                return Ok(json!({"deleted":true}));
            }
            "save_template" => {
                ensure!(!q.ids.is_empty(), "Provide producer IDs");
                self.registry();
                let registry = self.registry.as_ref().unwrap();
                let steps = q
                    .ids
                    .into_iter()
                    .map(|id| {
                        ensure!(
                            registry.producers.contains_key(&id),
                            "Unknown producer {id}"
                        );
                        Ok(crate::TemplateStep {
                            arguments: registry.configuration(&self.app.conn, &id)?.arguments,
                            producer_id: id,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                crate::Template::save(
                    &self.app.conn,
                    q.name.as_deref().context("name is required")?,
                    &steps,
                )?;
                return Ok(json!({"saved":true}));
            }
            "configure_producer" => {
                let id = q.producer.as_deref().context("producer is required")?;
                self.registry();
                let registry = self.registry.as_ref().unwrap();
                let metadata = registry
                    .producers
                    .get(id)
                    .context("Unknown producer")?
                    .metadata();
                let mut settings = registry.configuration(&self.app.conn, id)?;
                for (name, value) in q.arguments {
                    let field = metadata
                        .arguments
                        .iter()
                        .find(|field| field.name == name)
                        .context("Unknown argument")?;
                    settings
                        .arguments
                        .insert(name, super::producer_argument(&field.kind, value)?);
                }
                if let Some(enabled) = q.enabled {
                    settings.enabled = enabled;
                }
                registry.configure(&mut self.app.conn, id, settings)?;
                return Ok(json!({"configured":true}));
            }
            _ => {}
        }
        let library = self.library(&q)?;
        match name {
            "queue_tag_mapping" | "queue_copy_tags" => self.queue_group_edits(name, library, q),
            "queue_template" => {
                ensure!(
                    self.pending.is_none(),
                    "Finish the existing queued work first"
                );
                ensure!(
                    !self
                        .context
                        .references
                        .iter()
                        .any(|item| matches!(item, super::AssistantReference::Track { .. })),
                    "Templates run on whole libraries"
                );
                let name = q.name.as_deref().context("name is required")?;
                let template = self
                    .app
                    .producer_templates()?
                    .into_iter()
                    .find(|item| item.name == name)
                    .context("Unknown template")?;
                self.registry();
                let steps = template
                    .steps
                    .into_iter()
                    .map(|step| {
                        Ok(crate::ProducerStep {
                            producer_id: step.producer_id,
                            arguments: step.arguments,
                            instance_id: crate::new_id(&self.app.conn)?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                self.pending = Some(super::Pending::Producers { library, steps });
                Ok(json!({"queued":true}))
            }
            "select_library" => {
                self.app.select_library(&library)?;
                self.context.library = Some(library.clone());
                Ok(json!({"selected":library}))
            }
            "remove_library" => Ok(json!({"removed":self.app.remove_library(&library)?})),
            "scan_library" => {
                let mut scan = self.app.scan(library.clone(), ScanMode::Refresh);
                while scan.running() {
                    if let Err(error) = self.authorize(Access::Full) {
                        scan.cancel_and_wait();
                        return Err(error);
                    }
                    std::thread::sleep(Duration::from_millis(25));
                    scan.update();
                }
                ensure!(
                    scan.succeeded(),
                    "{}",
                    scan.error().unwrap_or("Scan cancelled")
                );
                self.files.remove(&library);
                let progress = scan.progress();
                Ok(json!({"processed":progress.processed,"summary":progress.summary}))
            }
            "scan_failures" | "repair_track" => {
                let files = tagwise_database::overview_file_summaries(&self.app.conn, &library)?;
                let failures: Vec<_> = files
                    .iter()
                    .filter_map(|(file, _)| {
                        (!file.missing).then_some((file, file.scan_error.as_deref()?))
                    })
                    .collect();
                if name == "scan_failures" {
                    return Ok(page(&failures, q.cursor, |(file, error)| {
                        json!({"path":file.path,"error":error,
                        "repair":crate::ScanRepair::for_failure(&file.path,error).map(|repair| repair.label())})
                    }));
                }
                let path = q.path.as_deref().context("path is required")?;
                let (_, error) = failures
                    .iter()
                    .find(|(file, _)| file.path == path)
                    .context("No matching scan failure")?;
                let repair = crate::ScanRepair::for_failure(path, error)
                    .context("Manual repair required")?;
                let registered = tagwise_database::active_library(&self.app.conn, &library)?
                    .context("Unknown library")?;
                let backup = self
                    .app
                    .repair_scan_failure(&registered, path, error, repair)?;
                self.files.remove(&library);
                Ok(json!({"backup":backup,"repaired":path}))
            }
            _ => self.run_batch_operation(name, &library, q),
        }
    }

    fn queue_group_edits(&mut self, name: &str, library: String, q: Query) -> Result<Value> {
        let field =
            tagwise_metadata::canonical_field(q.field.as_deref().context("field is required")?)?;
        let attached: std::collections::HashSet<_> = self
            .context
            .references
            .iter()
            .filter_map(|item| match item {
                super::AssistantReference::Track { id } => Some(id.clone()),
                _ => None,
            })
            .collect();
        let tracks: Vec<_> = self
            .files(&library)?
            .iter()
            .filter(|file| attached.is_empty() || attached.contains(&file.id))
            .map(|file| crate::TagTrack {
                id: file.id.clone(),
                path: file.path.clone(),
                projected: file.metadata.tags.clone(),
                accepted: file.metadata.tags.clone(),
            })
            .collect();
        let edits = if name == "queue_copy_tags" {
            let source = tagwise_metadata::canonical_field(
                q.source_field
                    .as_deref()
                    .context("source_field is required")?,
            )?;
            let selected: Vec<_> = tracks
                .iter()
                .enumerate()
                .filter_map(|(index, track)| {
                    crate::tag_values(&track.projected, field)
                        .is_empty()
                        .then_some(index)
                })
                .collect();
            crate::copy_tag_values(&tracks, &selected, field, source)?
        } else {
            ensure!(
                !q.ids.is_empty(),
                "Provide exact tag values to replace or remove"
            );
            let affected = tracks
                .iter()
                .enumerate()
                .filter_map(|(index, track)| {
                    let matches: std::collections::BTreeSet<_> =
                        crate::tag_values(&track.projected, field)
                            .iter()
                            .filter(|value| q.ids.contains(value))
                            .map(String::as_str)
                            .collect();
                    (!matches.is_empty()).then_some((index, matches))
                })
                .collect();
            crate::plan_tag_edits(&tracks, field, affected, q.value.as_deref())?
        };
        if edits.is_empty() {
            return Ok(json!({"queued_edits":0}));
        }
        self.queue_tags(
            library,
            edits
                .into_iter()
                .map(|edit| super::TagEdit {
                    track: tracks[edit.track].id.clone(),
                    field: field.into(),
                    values: edit.after,
                })
                .collect(),
        )
    }

    fn run_batch_operation(&mut self, name: &str, library: &str, q: Query) -> Result<Value> {
        let id = q.batch.as_deref().context("batch is required")?;
        if matches!(name, "review_revisions" | "rollback" | "history_events") {
            let batch = self.app.batch(id)?.context("Unknown batch")?;
            ensure!(
                batch.library_id == library,
                "Batch belongs to a different library"
            );
            if name == "review_revisions" {
                return Ok(page(
                    &self.app.review_revisions(id)?,
                    q.cursor,
                    |revision| json!({"id": revision.id, "parent": revision.parent, "description": revision.description, "timestamp": revision.timestamp}),
                ));
            }
            if name == "history_events" {
                let detail = self.app.history_detail(id)?;
                return Ok(page(&detail.events, q.cursor, |event| {
                    json!({
                        "operation":event.operation_id, "event":event.event, "created_at":event.created_at,
                        "details": super::clipped(&event.details.to_string(), 500)
                    })
                }));
            }
            ensure!(
                crate::rollback_available(&batch, q.operation.as_deref()),
                "No matching applied operation can be rolled back"
            );
            let result = self
                .app
                .start_rollback(id.to_owned(), q.operation, |_, _| {})?
                .join()
                .map_err(|_| anyhow::anyhow!("Rollback worker stopped"))??;
            self.files.remove(library);
            return Ok(json!({"batch":result.id,"status":result.status}));
        }
        let mut review = self.app.review_batch(library, id)?;
        match name {
            "review_decisions" => {
                ensure!(!q.ids.is_empty(), "Provide proposal IDs");
                let indices = q
                    .ids
                    .iter()
                    .map(|id| {
                        review
                            .batch
                            .operations
                            .iter()
                            .position(|op| &op.id == id)
                            .context("Unknown proposal ID")
                    })
                    .collect::<Result<Vec<_>>>()?;
                let decision = match q.decision.as_deref() {
                    Some("accept") => ReviewDecision::Accept,
                    Some("reject") => ReviewDecision::Reject,
                    _ => bail!("Use accept or reject"),
                };
                let version = self.app.review_operations(
                    &mut review.batch,
                    review.version,
                    &indices,
                    decision,
                )?;
                Ok(json!({"revision":version.revision,"changed":indices.len()}))
            }
            "restore_revision" => {
                let revision = q.revision.context("revision is required")?;
                self.app
                    .activate_review(id, review.version, revision, true)?;
                Ok(json!({"revision":revision}))
            }
            "edit_proposal" => {
                let id = q.operation.as_deref().context("operation is required")?;
                let index = review
                    .batch
                    .operations
                    .iter()
                    .position(|op| op.id == id)
                    .context("Unknown proposal ID")?;
                let change = q.change.context("change is required")?;
                ensure!(
                    !matches!(
                        change,
                        tagwise_core::OperationKind::UpdateArtwork { .. }
                            | tagwise_core::OperationKind::RemoveArtwork {}
                    ),
                    "Use the metadata editor for artwork"
                );
                let revision = self
                    .app
                    .edit_proposal(
                        &mut review.batch,
                        review.version,
                        index,
                        change,
                        InitialReview::Pending,
                    )?
                    .revision;
                Ok(json!({"revision":revision}))
            }
            "remove_proposal" => {
                let op = q.operation.as_deref().context("operation is required")?;
                let index = review
                    .batch
                    .operations
                    .iter()
                    .position(|candidate| candidate.id == op)
                    .context("Unknown proposal ID")?;
                let version =
                    self.app
                        .remove_manual_proposal(&mut review.batch, review.version, index)?;
                Ok(json!({"revision":version.revision}))
            }
            "apply_review" => {
                ensure!(
                    Some(review.version.revision) == q.revision,
                    "Review revision changed. Inspect the batch again."
                );
                let applied = self
                    .app
                    .start_apply(review.batch, Some(review.version), |_| {})?
                    .join()
                    .map_err(|_| anyhow::anyhow!("Apply worker stopped"))??;
                self.files.remove(library);
                Ok(json!({"batch":id,"status":applied.status}))
            }
            _ => bail!("Unknown application action"),
        }
    }
}
