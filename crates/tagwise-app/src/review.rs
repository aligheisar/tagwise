use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    thread::{self, JoinHandle},
};

use anyhow::{Result, anyhow, ensure};
use tagwise_core::{
    BatchNotice, BatchStatus, ExecutionStatus, ExpectedFileState, IndexedFile, Operation,
    OperationBatch, OperationKind, ReviewStatus, Tags,
};
use tagwise_database::{self as database, operation_store, review_store};
use tagwise_operations::{self as operations, ApplyEvent};

use crate::{
    App, HistoryEvent, InitialReview, MANUAL_REVIEW_PRODUCER, Revision, Scan, ScanMode, Version,
    new_id, timestamp,
};

pub struct ApplyOutcome {
    pub library_id: String,
    pub status: BatchStatus,
}

pub enum ReviewDecision {
    Accept,
    Reject,
    Toggle(InitialReview),
}

pub struct HistorySummary {
    pub batches: Vec<(String, String, String)>,
    pub tag_edit_batches: HashSet<String>,
    pub rollback_sources: BTreeMap<String, String>,
    pub outcomes: BTreeMap<String, Vec<(String, usize)>>,
    pub warning: Option<String>,
}

pub struct BatchDetail {
    pub batch: OperationBatch,
    pub events: Vec<HistoryEvent>,
    pub originals: BTreeMap<String, Operation>,
}

pub struct ReviewLibrary {
    pub root: Option<PathBuf>,
    pub missing_paths: HashSet<String>,
    pub files: Vec<IndexedFile>,
}

pub struct ReviewBatch {
    pub batch: OperationBatch,
    pub notices: Vec<BatchNotice>,
    pub version: Version,
    pub legacy_ai_proposals: HashSet<String>,
}

pub struct TagChange {
    pub file_id: String,
    pub path: String,
    pub expected: ExpectedFileState,
    pub field: String,
    pub values: Option<Vec<String>>,
    pub depends_on_pending: bool,
    pub destination: Option<String>,
}

pub struct StagedReview {
    pub batch: OperationBatch,
    pub version: Version,
    pub prepared_batches: Option<Vec<String>>,
}

impl App {
    pub fn history(&self, library: &str) -> HistorySummary {
        let mut warning = None;
        let batches =
            operation_store::recorded_batches(&self.conn, library).unwrap_or_else(|error| {
                warning = Some(error.to_string());
                Vec::new()
            });
        let rollback_sources = operation_store::rollback_sources(&self.conn, library)
            .unwrap_or_else(|error| {
                warning = Some(error.to_string());
                BTreeMap::new()
            });
        let outcomes =
            operation_store::batch_outcomes(&self.conn, library).unwrap_or_else(|error| {
                warning = Some(error.to_string());
                BTreeMap::new()
            });
        let tag_edit_batches = operation_store::tag_edit_batches(&self.conn, library)
            .unwrap_or_else(|error| {
                warning = Some(error.to_string());
                HashSet::new()
            });
        HistorySummary {
            tag_edit_batches,
            batches,
            rollback_sources,
            outcomes,
            warning,
        }
    }

    pub fn history_detail(&self, id: &str) -> Result<BatchDetail> {
        let batch = self
            .batch(id)?
            .ok_or_else(|| anyhow!("batch no longer exists"))?;
        Ok(BatchDetail {
            batch,
            events: operation_store::history(&self.conn, id)?,
            originals: operation_store::rollback_originals(&self.conn, id)?,
        })
    }

    pub fn batch(&self, id: &str) -> Result<Option<OperationBatch>> {
        Ok(operation_store::load(&self.conn, id)?)
    }

    pub fn prepared_batches(&self, library: &str) -> Result<Vec<String>> {
        Ok(operation_store::prepared_batches(&self.conn, library)?)
    }

    pub fn review_library(&self, library: &str) -> Result<ReviewLibrary> {
        Ok(ReviewLibrary {
            root: database::active_library(&self.conn, library)?
                .map(|library| PathBuf::from(library.root)),
            missing_paths: database::missing_file_paths(&self.conn, library)?,
            files: database::indexed_files_for_tags(&self.conn, library)?,
        })
    }

    pub fn review_batch(&self, library: &str, id: &str) -> Result<ReviewBatch> {
        let batch = self
            .batch(id)?
            .ok_or_else(|| anyhow!("batch no longer exists"))?;
        ensure!(
            batch.status == BatchStatus::Prepared && batch.library_id == library,
            "batch is no longer available for review"
        );
        self.review_snapshot(batch, self.review_version(id)?)
    }

    pub fn archived_review(&self, id: &str) -> Result<ReviewBatch> {
        let version = self.review_version(id)?;
        self.review_snapshot(self.review_at(id, version.revision)?, version)
    }

    fn review_snapshot(&self, batch: OperationBatch, version: Version) -> Result<ReviewBatch> {
        let notices = operation_store::notices(&self.conn, &batch.id)?;
        let legacy_ai_proposals = review_store::legacy_ai_proposals(&self.conn, &batch.id)?;
        Ok(ReviewBatch {
            batch,
            notices,
            version,
            legacy_ai_proposals,
        })
    }

    pub fn review_version(&self, id: &str) -> Result<Version> {
        Ok(review_store::version(&self.conn, id)?)
    }

    pub fn review_revisions(&self, id: &str) -> Result<Vec<Revision>> {
        Ok(review_store::revisions(&self.conn, id)?)
    }

    pub fn review_at(&self, id: &str, revision: i64) -> Result<OperationBatch> {
        Ok(review_store::at(&self.conn, id, revision)?)
    }

    pub fn activate_review(
        &mut self,
        id: &str,
        version: Version,
        revision: i64,
        preserve_turn: bool,
    ) -> Result<OperationBatch> {
        Ok(review_store::activate(
            &mut self.conn,
            id,
            version,
            revision,
            preserve_turn,
        )?)
    }

    fn commit_review(
        &mut self,
        batch: &mut OperationBatch,
        version: Version,
        after: OperationBatch,
        summary: &str,
    ) -> Result<Version> {
        let version = review_store::commit(&mut self.conn, batch, version, &after, summary, None)?;
        *batch = after;
        Ok(version)
    }

    pub fn review_operations(
        &mut self,
        batch: &mut OperationBatch,
        version: Version,
        indices: &[usize],
        decision: ReviewDecision,
    ) -> Result<Version> {
        let status = match decision {
            ReviewDecision::Accept => ReviewStatus::Accepted,
            ReviewDecision::Reject => ReviewStatus::Rejected,
            ReviewDecision::Toggle(initial) => {
                if indices.iter().all(|index| {
                    batch
                        .operations
                        .get(*index)
                        .is_some_and(|op| op.review == ReviewStatus::Accepted)
                }) {
                    if initial == InitialReview::Pending {
                        ReviewStatus::Pending
                    } else {
                        ReviewStatus::Rejected
                    }
                } else {
                    ReviewStatus::Accepted
                }
            }
        };
        let mut after = batch.clone();
        for &index in indices {
            operation_at(&mut after, index)?.review.clone_from(&status);
        }
        self.commit_review(batch, version, after, "Review decisions")
    }

    pub fn edit_proposal(
        &mut self,
        batch: &mut OperationBatch,
        version: Version,
        index: usize,
        kind: OperationKind,
        initial_review: InitialReview,
    ) -> Result<Version> {
        let mut after = batch.clone();
        let operation = operation_at(&mut after, index)?;
        operation.kind = kind;
        if initial_review == InitialReview::Pending {
            operation.review = ReviewStatus::Pending;
        }
        self.commit_review(batch, version, after, "Edit proposal")
    }

    pub fn remove_manual_proposal(
        &mut self,
        batch: &mut OperationBatch,
        version: Version,
        index: usize,
    ) -> Result<Version> {
        let mut after = batch.clone();
        let operation = operation_at(&mut after, index)?;
        ensure!(
            operation_store::is_review_producer(&operation.producer_id),
            "proposal cannot be removed"
        );
        after.operations.remove(index);
        self.commit_review(batch, version, after, "Remove text proposal")
    }

    pub fn add_manual_proposal(
        &mut self,
        batch: &mut OperationBatch,
        version: Version,
        source: usize,
        kind: OperationKind,
        initial_review: InitialReview,
    ) -> Result<(usize, Version)> {
        let mut after = batch.clone();
        let operation = operation_at(&mut after, source)?.clone();
        let index = after.operations.len();
        after.operations.push(Operation {
            id: new_id(&self.conn)?,
            producer_id: MANUAL_REVIEW_PRODUCER.into(),
            kind,
            review: initial_review.status(),
            ..operation
        });
        let version = self.commit_review(batch, version, after, "Add text proposal")?;
        Ok((index, version))
    }

    /// Stage one tag-summary action as a new batch or a single review revision.
    pub fn stage_tag_changes(
        &mut self,
        library: &str,
        existing: Option<(&OperationBatch, Version)>,
        changes: Vec<TagChange>,
        initial_review: InitialReview,
    ) -> Result<StagedReview> {
        ensure!(!changes.is_empty(), "No tag changes to stage");
        let mut batch = match existing {
            Some((batch, _)) => {
                ensure!(
                    batch.library_id == library,
                    "batch belongs to another library"
                );
                batch.clone()
            }
            None => OperationBatch {
                id: new_id(&self.conn)?,
                library_id: library.into(),
                status: BatchStatus::Prepared,
                operations: Vec::new(),
            },
        };
        {
            let root = database::active_library(&self.conn, library)?
                .map(|library| PathBuf::from(library.root));
            let deferred = changes
                .iter()
                .filter(|change| change.expected.content_hash.is_none())
                .map(|change| {
                    (
                        change.file_id.as_str(),
                        change.path.as_str(),
                        &change.expected,
                    )
                })
                .collect::<Vec<_>>();
            let mut hashes = database::materialize_content_hashes(&self.conn, library, &deferred)
                .map_err(|(_, error)| error)?
                .into_iter();
            let mut ids = self.conn.prepare("SELECT lower(hex(randomblob(16)))")?;
            for change in changes {
                let mut expected = change.expected;
                if expected.content_hash.is_none() {
                    expected.content_hash = Some(hashes.next().unwrap().digest);
                    expected.scan_stamp = None;
                }
                let op = Operation {
                    id: ids.query_row([], |row| row.get(0))?,
                    library_id: library.into(),
                    target: change.path,
                    file_id: Some(change.file_id),
                    producer_id: MANUAL_REVIEW_PRODUCER.into(),
                    kind: OperationKind::UpdateTags {
                        tags: change.values.as_ref().map_or_else(Tags::new, |values| {
                            Tags::from([(change.field, values.clone())])
                        }),
                    },
                    expected,
                    review: if change.depends_on_pending {
                        ReviewStatus::Pending
                    } else {
                        initial_review.status()
                    },
                    execution: ExecutionStatus::Pending,
                    previous_tags: None,
                    backup_reference: None,
                    conflict: None,
                };
                if let Some(destination) = change.destination {
                    let mut movement = Operation {
                        id: ids.query_row([], |row| row.get(0))?,
                        kind: OperationKind::MoveFile {
                            destination,
                            remove_empty_source_folders: false,
                        },
                        review: ReviewStatus::Accepted,
                        ..op.clone()
                    };
                    let root = root
                        .as_deref()
                        .ok_or_else(|| anyhow!("No library folder"))?;
                    operations::validate_indexed_attributes(root, library, &movement)?;
                    movement.review = op.review.clone();
                    if change.values.is_some() {
                        batch.operations.push(op);
                    }
                    batch.operations.push(movement);
                } else {
                    ensure!(change.values.is_some(), "No tag values to stage");
                    batch.operations.push(op);
                }
            }
        }
        let (version, prepared_batches) = if let Some((before, version)) = existing {
            (
                review_store::commit(
                    &mut self.conn,
                    before,
                    version,
                    &batch,
                    "Tag summary changes",
                    None,
                )?,
                None,
            )
        } else {
            let mut batches = self.prepared_batches(library)?;
            let created_at = timestamp(&self.conn)?;
            operation_store::prepare_manual(&mut self.conn, &batch, &created_at)?;
            batches.insert(0, batch.id.clone());
            (self.review_version(&batch.id)?, Some(batches))
        };
        Ok(StagedReview {
            batch,
            version,
            prepared_batches,
        })
    }

    pub fn start_apply(
        &self,
        batch: OperationBatch,
        reviewed: Option<Version>,
        progress: impl FnMut(ApplyEvent<'_>) + Send + 'static,
    ) -> std::io::Result<JoinHandle<Result<ApplyOutcome>>> {
        self.start_apply_worker(reviewed, progress, move |_, _| Ok(batch))
    }

    pub fn start_tag_edit(
        &self,
        file: IndexedFile,
        tags: Tags,
        progress: impl FnMut(ApplyEvent<'_>) + Send + 'static,
    ) -> std::io::Result<JoinHandle<Result<ApplyOutcome>>> {
        self.start_apply_worker(None, progress, move |conn, created_at| {
            ensure!(
                !file.missing && file.scan_error.is_none(),
                "Track is unavailable"
            );
            let operation_id = new_id(conn)?;
            let mut operation = operations::validate_indexed_proposal(
                conn,
                &file,
                &operation_id,
                operation_store::TAG_EDIT_PRODUCER,
                OperationKind::UpdateTags { tags },
            )?;
            operation.review = ReviewStatus::Accepted;
            let batch = OperationBatch {
                id: new_id(conn)?,
                library_id: file.library_id,
                status: BatchStatus::Prepared,
                operations: vec![operation],
            };
            operation_store::prepare(conn, &batch, created_at)?;
            Ok(batch)
        })
    }

    fn start_apply_worker(
        &self,
        reviewed: Option<Version>,
        progress: impl FnMut(ApplyEvent<'_>) + Send + 'static,
        prepare: impl FnOnce(&mut rusqlite::Connection, &str) -> Result<OperationBatch> + Send + 'static,
    ) -> std::io::Result<JoinHandle<Result<ApplyOutcome>>> {
        let database = self.worker_database()?;
        thread::Builder::new()
            .name("tagwise-apply".into())
            .spawn(move || {
                crate::logging::timed("apply operations", || {
                    let mut conn = database::open(database)?;
                    let timestamp = timestamp(&conn)?;
                    let batch_size =
                        crate::settings::read_limit("TAGWISE_TAG_WRITE_BATCH_SIZE", 128, 4096)?;
                    let concurrency =
                        crate::settings::read_limit("TAGWISE_TAG_WRITE_CONCURRENCY", 8, 256)?;
                    let mut batch = prepare(&mut conn, &timestamp)?;
                    ensure!(
                        has_accepted_operations(&batch),
                        "Accept at least one operation before applying"
                    );
                    tracing::info!(batch = %batch.id, batch_size, concurrency, "apply started");
                    operations::execute_reviewed_batch(
                        &mut conn,
                        &mut batch,
                        &timestamp,
                        batch_size,
                        concurrency,
                        reviewed,
                        progress,
                    )?;
                    tracing::info!(batch = %batch.id, status = ?batch.status, "apply finished");
                    Ok(ApplyOutcome {
                        library_id: batch.library_id,
                        status: batch.status,
                    })
                })
            })
    }

    pub fn refresh_after_apply(&self, outcome: &ApplyOutcome) -> Option<Scan> {
        matches!(
            outcome.status,
            BatchStatus::Applied | BatchStatus::PartiallyApplied
        )
        .then(|| self.scan(outcome.library_id.clone(), ScanMode::AfterApply))
    }

    pub fn start_rollback(
        &self,
        batch_id: String,
        operation: Option<String>,
        progress: impl FnMut(usize, usize) + Send + 'static,
    ) -> std::io::Result<JoinHandle<Result<OperationBatch>>> {
        self.start_rollback_worker(move |conn, id, timestamp| {
            Ok(operations::rollback_batch_with_progress(
                conn,
                &batch_id,
                operation.as_deref(),
                id,
                timestamp,
                progress,
            )?)
        })
    }

    pub fn start_selected_rollback(
        &self,
        batch_id: String,
        selected: Option<HashSet<String>>,
        progress: impl FnMut(usize, usize) + Send + 'static,
    ) -> std::io::Result<JoinHandle<Result<OperationBatch>>> {
        self.start_rollback_worker(move |conn, id, timestamp| {
            Ok(operations::rollback_selected_with_progress(
                conn,
                &batch_id,
                selected.as_ref(),
                id,
                timestamp,
                progress,
            )?)
        })
    }

    fn start_rollback_worker(
        &self,
        rollback: impl FnOnce(&mut rusqlite::Connection, &str, &str) -> Result<OperationBatch>
        + Send
        + 'static,
    ) -> std::io::Result<JoinHandle<Result<OperationBatch>>> {
        let database = self.worker_database()?;
        thread::Builder::new()
            .name("tagwise-rollback".into())
            .spawn(move || {
                let mut conn = database::open(database)?;
                let id = new_id(&conn)?;
                let timestamp = timestamp(&conn)?;
                rollback(&mut conn, &id, &timestamp)
            })
    }
}

fn operation_at(batch: &mut OperationBatch, index: usize) -> Result<&mut Operation> {
    batch
        .operations
        .get_mut(index)
        .ok_or_else(|| anyhow!("unknown operation"))
}

pub fn has_accepted_operations(batch: &OperationBatch) -> bool {
    batch
        .operations
        .iter()
        .any(|op| op.review == ReviewStatus::Accepted)
}

pub fn rollback_available(batch: &OperationBatch, operation: Option<&str>) -> bool {
    batch.status != BatchStatus::Applying
        && batch.operations.iter().any(|op| {
            op.execution == ExecutionStatus::Applied && operation.is_none_or(|id| id == op.id)
        })
}
