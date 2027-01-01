use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};

use anyhow::{Result, ensure};
use rusqlite::Connection;
use tagwise_core::{ArgumentValue, BatchNotice};
use tagwise_database::{self as database, operation_store};
use tagwise_plugin_protocol::LibrarySnapshot;
use tagwise_producer_manager::{ProducerRun, Registry, estimate_folder_requests};

use crate::{
    AI_INSTRUCTIONS_ID, App, InitialReview, PluginDiagnostic, ProducerMetadata, ProducerStep,
    ProposalSummary, Template, TemplateStep, logging::timed, new_id, timestamp,
};

pub type OrderedProducers = (ProducerCatalog, Vec<String>);

#[derive(Default)]
pub struct ProducerCatalog(Registry);

impl ProducerCatalog {
    pub fn metadata(&self, id: &str) -> Option<&ProducerMetadata> {
        self.0.producers.get(id).map(|runner| runner.metadata())
    }

    pub fn diagnostics(&self) -> &[PluginDiagnostic] {
        &self.0.diagnostics
    }

    pub fn removable(&self, id: &str) -> bool {
        self.0.removable(id)
    }

    pub fn missing_required_argument(&self, step: &ProducerStep) -> Option<&str> {
        self.metadata(&step.producer_id)?
            .arguments
            .iter()
            .find(|field| {
                field.required
                    && match step.arguments.get(&field.name).or(field.value.as_ref()) {
                        None => true,
                        Some(ArgumentValue::String(value)) => value.trim().is_empty(),
                        Some(ArgumentValue::MultiSelect(values)) => values.is_empty(),
                        _ => false,
                    }
            })
            .map(|field| field.name.as_str())
    }
}

pub(crate) type ProducerRuns = Arc<Mutex<BTreeMap<String, Arc<ProducerRunHistory>>>>;

#[derive(Clone, Default)]
pub struct ProducerRunHistory {
    pub by_producer: BTreeMap<String, Arc<ProposalSummary>>,
    pub by_step: BTreeMap<String, Arc<ProposalSummary>>,
}

pub struct RunEstimate {
    pub tracks: usize,
    pub folders: usize,
    pub provider: &'static str,
    pub model: String,
    pub whole_directories: bool,
    pub estimated_requests: usize,
    pub max_requests: usize,
}

impl App {
    pub fn latest_producer_runs(&self, library: &str) -> Option<Arc<ProducerRunHistory>> {
        self.producer_runs.lock().unwrap().get(library).cloned()
    }

    pub fn start_saved_producer_runs(
        &self,
        library: String,
    ) -> std::io::Result<JoinHandle<Result<BTreeMap<String, ProposalSummary>>>> {
        self.start_background("tagwise-producer-history", move |app| {
            Ok(operation_store::latest_producer_runs(&app.conn, &library)?)
        })
    }

    pub fn start_producer_discovery(&self) -> std::io::Result<JoinHandle<Result<ProducerCatalog>>> {
        let database = self.worker_database()?;
        let manager = self.manager.clone();
        thread::Builder::new()
            .name("tagwise-producers".into())
            .spawn(move || {
                let conn = database::open(database)?;
                Ok(ProducerCatalog(manager.refresh_with_bundled(&conn)))
            })
    }

    pub fn start_ordered_producer_discovery(
        &self,
    ) -> std::io::Result<JoinHandle<Result<OrderedProducers>>> {
        self.start_background("tagwise-producers", |app| {
            let catalog = ProducerCatalog(app.manager.refresh_with_bundled(&app.conn));
            let ids = app.ordered_producer_ids(&catalog)?;
            Ok((catalog, ids))
        })
    }

    pub fn start_create_producer(
        &self,
        metadata: ProducerMetadata,
        sdk: Option<PathBuf>,
    ) -> std::io::Result<JoinHandle<Result<()>>> {
        let manager = self.manager.clone();
        thread::Builder::new()
            .name("tagwise-create-producer".into())
            .spawn(move || manager.create_project(&metadata, sdk.as_deref()))
    }

    pub fn uninstall_producer(&self, catalog: &ProducerCatalog, id: &str) -> Result<()> {
        catalog.0.uninstall(id)
    }

    pub fn ordered_producer_ids(&self, catalog: &ProducerCatalog) -> Result<Vec<String>> {
        catalog.0.ordered_ids(&self.conn)
    }

    pub fn new_producer_step(
        &self,
        catalog: &ProducerCatalog,
        producer_id: String,
    ) -> Result<ProducerStep> {
        Ok(ProducerStep {
            instance_id: new_id(&self.conn)?,
            arguments: catalog.0.configuration(&self.conn, &producer_id)?.arguments,
            producer_id,
        })
    }

    pub fn instantiate_template(
        &self,
        catalog: &ProducerCatalog,
        template: &Template,
    ) -> Result<Vec<ProducerStep>> {
        template
            .steps
            .iter()
            .map(|step| {
                ensure!(
                    catalog.metadata(&step.producer_id).is_some(),
                    "Producer {:?} is unavailable",
                    step.producer_id
                );
                Ok(ProducerStep {
                    instance_id: new_id(&self.conn)?,
                    producer_id: step.producer_id.clone(),
                    arguments: step.arguments.clone(),
                })
            })
            .collect()
    }

    pub fn producer_templates(&self) -> Result<Vec<Template>> {
        Template::load(&self.conn)
    }

    pub fn save_producer_template(
        &self,
        name: &str,
        catalog: &ProducerCatalog,
        steps: &[ProducerStep],
    ) -> Result<()> {
        let steps = steps
            .iter()
            .map(|step| {
                let mut arguments = step.arguments.clone();
                if let Some(metadata) = catalog.metadata(&step.producer_id) {
                    for field in &metadata.arguments {
                        if let Some(value) = &field.value {
                            arguments
                                .entry(field.name.clone())
                                .or_insert_with(|| value.clone());
                        }
                    }
                }
                TemplateStep {
                    producer_id: step.producer_id.clone(),
                    arguments,
                }
            })
            .collect::<Vec<_>>();
        Template::save(&self.conn, name, &steps)
    }

    pub fn rename_producer_template(&self, old: &str, name: &str) -> Result<()> {
        Template::rename(&self.conn, old, name)
    }

    pub fn delete_producer_template(&self, name: &str) -> Result<()> {
        Template::delete(&self.conn, name)
    }

    pub fn estimate_run(
        &self,
        library: &str,
        steps: &[ProducerStep],
    ) -> Result<Option<RunEstimate>> {
        let ai_steps = steps
            .iter()
            .filter(|step| step.producer_id == AI_INSTRUCTIONS_ID)
            .count();
        if ai_steps == 0 {
            return Ok(None);
        }
        let config = self.ai_config()?;
        let files = database::indexed_files_for_tags(&self.conn, library)?;
        let mut folders = BTreeMap::new();
        let mut tracks = 0;
        for file in files.iter().filter(|file| !file.missing) {
            tracks += 1;
            let path = Path::new(&file.path);
            *folders.entry(path.parent().unwrap_or(path)).or_insert(0) += 1;
        }
        let whole_directories = steps.iter().any(|step| {
            step.producer_id == AI_INSTRUCTIONS_ID
                && matches!(
                    step.arguments.get("whole_directories"),
                    Some(ArgumentValue::Boolean(true))
                )
        });
        ensure!(
            !whole_directories || steps.len() == 1,
            "Run AI Instructions with whole directories individually"
        );
        let folder_count = folders.len();
        let estimated_requests =
            estimate_folder_requests(folders.into_values(), ai_steps, config.max_calls);
        Ok(Some(RunEstimate {
            tracks,
            folders: folder_count,
            provider: config.provider.label(),
            model: config.model,
            whole_directories,
            estimated_requests,
            max_requests: if tracks == 0 {
                0
            } else {
                config.max_calls.saturating_mul(ai_steps)
            },
        }))
    }

    pub fn prepare_producer(
        &mut self,
        producer: &str,
        library: &str,
        batch: &str,
        report_diagnostic: impl FnMut(&PluginDiagnostic),
    ) -> Result<ProducerRun> {
        let registry = self.manager.refresh_with_bundled(&self.conn);
        registry.diagnostics.iter().for_each(report_diagnostic);
        let initial_review = self.initial_review()?;
        let mut run = timed("run producer and validate proposals", || {
            registry.run(&mut self.conn, producer, library, batch)
        })?;
        let time = timestamp(&self.conn)?;
        save_run(&mut self.conn, &mut run, &time, initial_review, &[producer])?;
        Ok(run)
    }

    pub fn preview_producers(
        &mut self,
        library: &str,
        ids: &[String],
        report_diagnostic: impl FnMut(&PluginDiagnostic),
    ) -> Result<LibrarySnapshot> {
        let registry = self.manager.refresh_with_bundled(&self.conn);
        registry.diagnostics.iter().for_each(report_diagnostic);
        timed("preview producer changes", || {
            registry.preview_ordered(&mut self.conn, ids, library)
        })
    }

    pub fn start_batch_generation(
        &self,
        library: String,
        catalog: Arc<ProducerCatalog>,
        steps: Vec<ProducerStep>,
        initial_review: InitialReview,
        control: impl Into<crate::ProposalControl>,
        progress: impl Fn(crate::ProposalProgress) + Send + 'static,
    ) -> std::io::Result<JoinHandle<Result<String>>> {
        let control = control.into();
        self.start_mutable_background("tagwise-proposals", move |mut app| {
            let (batch, _) = app.generate_proposals(
                &library,
                &catalog.0,
                steps,
                initial_review,
                &control,
                progress,
            )?;
            Ok(batch)
        })
    }

    pub(crate) fn generate_proposals(
        &mut self,
        library: &str,
        registry: &Registry,
        steps: Vec<ProducerStep>,
        initial_review: InitialReview,
        control: &crate::ProposalControl,
        progress: impl Fn(crate::ProposalProgress),
    ) -> Result<(String, usize)> {
        timed("generate operations", || {
            let batch = new_id(&self.conn)?;
            let time = timestamp(&self.conn)?;
            let mut run = timed("run producers and preflight proposals", || {
                registry.run_steps_with_progress(
                    &mut self.conn,
                    &steps,
                    library,
                    &batch,
                    control,
                    &progress,
                )
            })?;
            ensure!(!control.cancelled(), "Proposal generation cancelled");
            let count = run.batch.operations.len();
            if control.finishing() {
                ensure!(count > 0, "Stopped before any proposals were ready");
                run.diagnostics.push(tagwise_plugin_protocol::Diagnostic {
                    severity: tagwise_plugin_protocol::Severity::Info,
                    message: "Generation stopped early. This batch contains the proposals gathered so far.".into(),
                    placement: None,
                });
            }
            progress(crate::ProposalProgress::Message(format!(
                "Saving {count} proposals for review"
            )));
            let completed_steps = if control.finishing() {
                run.summaries.len()
            } else {
                steps.len()
            };
            let producer_ids: Vec<_> = steps
                .iter()
                .take(completed_steps)
                .map(|step| step.producer_id.as_str())
                .collect();
            save_run(
                &mut self.conn,
                &mut run,
                &time,
                initial_review,
                &producer_ids,
            )?;
            let mut histories = self.producer_runs.lock().unwrap();
            let history = Arc::make_mut(histories.entry(library.into()).or_default());
            for (step, summary) in steps.into_iter().zip(run.summaries) {
                let summary = Arc::new(summary);
                history
                    .by_producer
                    .insert(step.producer_id, summary.clone());
                history.by_step.insert(step.instance_id, summary);
            }
            progress(crate::ProposalProgress::Saved);
            Ok((batch, count))
        })
    }
}

fn save_run(
    conn: &mut Connection,
    run: &mut ProducerRun,
    time: &str,
    initial_review: InitialReview,
    producer_ids: &[&str],
) -> Result<()> {
    let notices = run
        .diagnostics
        .iter()
        .map(|diagnostic| match &diagnostic.placement {
            Some(placement) => BatchNotice::Placement(placement.clone()),
            None => BatchNotice::Message(diagnostic.message.clone()),
        })
        .chain(run.evidence.iter().cloned().map(BatchNotice::Evidence))
        .chain((!run.stderr.is_empty()).then(|| BatchNotice::Message(run.stderr.clone())))
        .collect::<Vec<_>>();
    ensure!(
        producer_ids.len() == run.summaries.len(),
        "Producer run summaries do not match the pipeline"
    );
    let summaries: Vec<_> = producer_ids.iter().copied().zip(&run.summaries).collect();
    initial_review.initialize(&mut run.batch);
    timed("save operation batch", || {
        Ok(operation_store::prepare_producer_run(
            conn, &run.batch, time, &notices, &summaries,
        )?)
    })
}
