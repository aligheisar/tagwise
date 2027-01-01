//! Discovery, compilation, and execution of local Rust producers.
mod ai;
mod process;
pub const AI_INSTRUCTIONS_ID: &str = ai::ID;
mod registry;
mod scaffold;
pub use tagwise_plugin_protocol::ProducerMetadata;

pub use registry::{PluginDiagnostic, ProducerConfig, ProducerManager, ProducerStep, Registry};

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use rusqlite::Connection;
pub use tagwise_core::ProposalSummary;
use tagwise_core::{BatchStatus, OperationBatch};
use tagwise_operations::ProposalPreflight;
use tagwise_plugin_protocol::{
    Arguments, DEFAULT_TIMEOUT, Diagnostic, FileSnapshot, LibrarySnapshot, ProducerOutput,
    ProposalTarget, Request, Response,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Protocol(#[from] tagwise_plugin_protocol::Error),
    #[error("producer process I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("Proposal generation cancelled")]
    Cancelled,
    #[error("producer exceeded its {0:?} timeout")]
    Timeout(Duration),
    #[error("producer exited with {status}: {stderr}")]
    Exit {
        status: std::process::ExitStatus,
        stderr: String,
    },
    #[error("producer reported: {0}")]
    Producer(String),
    #[error("producer returned {0} for the wrong request")]
    UnexpectedResponse(&'static str),
    #[error("could not load producer library snapshot: {0}")]
    Database(#[from] tagwise_database::DatabaseError),
    #[error("invalid producer proposal: {0}")]
    Proposal(String),
    #[error("invalid producer proposal {index}: {source}")]
    Operation {
        index: usize,
        source: tagwise_operations::ExecuteError,
    },
}

pub use ai::{PRESETS as AI_INSTRUCTION_PRESETS, estimate_folder_requests};

type ProducerResponse = (ProducerOutput, String, Vec<String>);

pub struct ProducerRun {
    pub batch: OperationBatch,
    pub diagnostics: Vec<Diagnostic>,
    pub stderr: String,
    pub evidence: Vec<tagwise_core::ProposalEvidence>,
    /// Validated proposals from each producer, in execution order.
    pub summaries: Vec<ProposalSummary>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProposalProgress {
    Message(String),
    TracksChecked { completed: usize, total: usize },
    StepCompleted,
    Saved,
}

#[derive(Clone, Default)]
pub struct ProposalControl {
    interrupt: tagwise_llm::Cancel,
    partial: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl From<tagwise_llm::Cancel> for ProposalControl {
    fn from(interrupt: tagwise_llm::Cancel) -> Self {
        Self {
            interrupt,
            ..Self::default()
        }
    }
}

impl ProposalControl {
    pub fn cancel(&self) {
        self.partial
            .store(false, std::sync::atomic::Ordering::Release);
        self.interrupt.cancel();
    }

    pub fn finish(&self) {
        if !self.interrupt.cancelled() {
            self.partial
                .store(true, std::sync::atomic::Ordering::Release);
            self.interrupt.cancel();
        }
    }

    pub fn finishing(&self) -> bool {
        self.partial.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn cancelled(&self) -> bool {
        self.interrupt.cancelled() && !self.finishing()
    }
}

#[derive(Clone, Copy, Default)]
struct RunOptions<'a> {
    cancel: Option<&'a tagwise_llm::Cancel>,
    control: Option<&'a ProposalControl>,
    progress: Option<&'a dyn Fn(ProposalProgress)>,
}

impl RunOptions<'_> {
    fn finishing(self) -> bool {
        self.control.is_some_and(ProposalControl::finishing)
    }

    fn interrupted(self) -> bool {
        self.cancel.is_some_and(tagwise_llm::Cancel::cancelled)
    }

    fn report(self, message: impl Into<String>) {
        self.emit(ProposalProgress::Message(message.into()));
    }

    fn emit(self, event: ProposalProgress) {
        if let Some(progress) = self.progress {
            progress(event);
        }
    }
}

enum Backend {
    Process {
        executable: std::path::PathBuf,
        timeout: Duration,
    },
    Builtin(tagwise_builtins::Builtin),
    Ai(ai::Instructions),
}

pub struct ProducerRunner {
    backend: Backend,
    metadata: ProducerMetadata,
}

pub type ExecutableProducer = ProducerRunner;

impl ProducerRunner {
    fn builtin(builtin: tagwise_builtins::Builtin) -> Self {
        use tagwise_sdk::Producer;
        Self {
            backend: Backend::Builtin(builtin),
            metadata: builtin.metadata(),
        }
    }

    pub fn load(executable: &Path) -> Result<Self, Error> {
        Self::load_with_timeout(executable, DEFAULT_TIMEOUT)
    }

    pub fn load_with_timeout(executable: &Path, timeout: Duration) -> Result<Self, Error> {
        Self::describe(executable, timeout)
    }

    fn describe(path: &Path, timeout: Duration) -> Result<Self, Error> {
        let executable = path.canonicalize()?;
        let (response, _) = process::exchange(
            &mut Command::new(&executable),
            timeout,
            &Request::Describe {},
            || false,
        )?;
        let Response::Metadata { metadata } = response else {
            return Err(Error::UnexpectedResponse("output"));
        };
        metadata.validate()?;
        Ok(Self {
            backend: Backend::Process {
                executable,
                timeout,
            },
            metadata,
        })
    }

    pub fn metadata(&self) -> &ProducerMetadata {
        &self.metadata
    }

    fn request(
        &self,
        database_path: Option<&str>,
        library: LibrarySnapshot,
        arguments: Arguments,
        options: RunOptions<'_>,
    ) -> Result<ProducerResponse, Error> {
        let (executable, timeout) = match &self.backend {
            Backend::Process {
                executable,
                timeout,
            } => (executable, *timeout),
            Backend::Ai(producer) => {
                return producer
                    .run_cancellable(
                        library,
                        arguments,
                        options.cancel.cloned().unwrap_or_default(),
                        || options.finishing(),
                        |message| options.report(message),
                    )
                    .map(|result| (result.output, String::new(), result.reasons))
                    .map_err(|error| {
                        if matches!(
                            error.downcast_ref::<tagwise_llm::Error>(),
                            Some(tagwise_llm::Error::Cancelled)
                        ) {
                            Error::Cancelled
                        } else {
                            Error::Producer(format!("{error:#}"))
                        }
                    });
            }
            Backend::Builtin(tagwise_builtins::Builtin::OnlineTags) => {
                let arguments = self.metadata.resolve_arguments(arguments)?;
                let cancel = options.cancel;
                let control = options.control;
                let cache_path = database_path
                    .filter(|path| !path.is_empty())
                    .map(|path| Path::new(path).with_extension("catalog-cache.sqlite3"));
                return tagwise_builtins::catalog::run(
                    library,
                    &arguments,
                    cache_path.as_deref(),
                    || cancel.is_some_and(tagwise_llm::Cancel::cancelled),
                    || control.is_some_and(ProposalControl::finishing),
                    |event| match event {
                        tagwise_builtins::catalog::LookupProgress::Message(message) => {
                            options.report(message)
                        }
                        tagwise_builtins::catalog::LookupProgress::TracksChecked {
                            completed,
                            total,
                        } => {
                            options.emit(ProposalProgress::TracksChecked { completed, total });
                        }
                    },
                )
                .map(|output| (output, String::new(), Vec::new()))
                .map_err(|error| Error::Producer(error.to_string()));
            }
            Backend::Builtin(builtin) => {
                use tagwise_sdk::Producer;
                let started = std::time::Instant::now();
                let result = builtin.run(library, arguments);
                tracing::info!(target: "tagwise::producer", producer = %self.metadata.id, duration_ms = started.elapsed().as_secs_f64() * 1000.0, success = result.is_ok(), "built-in producer finished");
                return result
                    .map(|output| (output, String::new(), Vec::new()))
                    .map_err(Error::Producer);
            }
        };
        let request = Request::Run { library, arguments };
        let mut command = Command::new(executable);
        let started = std::time::Instant::now();
        let result = process::exchange(&mut command, timeout, &request, || options.interrupted());
        tracing::info!(target: "tagwise::producer", producer = %self.metadata.id, duration_ms = started.elapsed().as_secs_f64() * 1000.0, success = result.is_ok(), "producer process finished");
        let (response, stderr) = result?;
        match response {
            Response::Output { output } => Ok((output, stderr, Vec::new())),
            _ => Err(Error::UnexpectedResponse("metadata")),
        }
    }

    fn filter_organizer_conflicts<'a>(
        &self,
        root: &str,
        output: &mut ProducerOutput,
        source_for: impl Fn(&str) -> Option<&'a str>,
    ) {
        if !matches!(
            self.backend,
            Backend::Builtin(tagwise_builtins::Builtin::OrganizeByArtist)
        ) {
            return;
        }
        output.proposals.retain(|proposal| {
            let tagwise_core::OperationKind::MoveFile { destination, .. } = &proposal.kind else {
                return true;
            };
            let mut paths = Path::new(destination)
                .ancestors()
                .filter(|path| !path.as_os_str().is_empty());
            let path_conflict = |path: &Path, destination: bool| match std::fs::symlink_metadata(
                Path::new(root).join(path),
            ) {
                Ok(metadata) => destination || !metadata.is_dir(),
                Err(error) => error.kind() != std::io::ErrorKind::NotFound,
            };
            let reason = if paths.next().is_some_and(|path| path_conflict(path, true)) {
                Some("destination already exists or is inaccessible")
            } else if paths.any(|path| path_conflict(path, false)) {
                Some("destination parent is unavailable")
            } else {
                None
            };
            if let Some(reason) = reason {
                let source = match &proposal.target {
                    ProposalTarget::File { id } => source_for(id).unwrap_or_default(),
                    ProposalTarget::Directory { path } => path,
                };
                output.diagnostics.push(Diagnostic {
                    severity: tagwise_plugin_protocol::Severity::Warning,
                    message: format!("Blocked {source} → {destination} · {reason}"),
                    placement: Some(tagwise_plugin_protocol::PlacementNotice {
                        source: source.into(),
                        destination: Some(destination.clone()),
                        reason: reason.into(),
                    }),
                });
            }
            reason.is_none()
        });
    }

    /// Build a pending batch in memory. The caller supplies a unique batch ID
    /// and controls review and persistence through the normal operation flow.
    pub fn run(
        &self,
        conn: &mut Connection,
        library_id: &str,
        batch_id: &str,
        arguments: Arguments,
    ) -> Result<ProducerRun, Error> {
        self.run_with_preflight(
            conn,
            library_id,
            batch_id,
            arguments,
            ProposalPreflight::VerifyContent,
            RunOptions::default(),
        )
    }

    fn run_with_preflight(
        &self,
        conn: &mut Connection,
        library_id: &str,
        batch_id: &str,
        arguments: Arguments,
        preflight: ProposalPreflight,
        options: RunOptions<'_>,
    ) -> Result<ProducerRun, Error> {
        if options.interrupted() {
            return Err(Error::Cancelled);
        }
        if batch_id.trim().is_empty() {
            return Err(Error::Proposal("batch ID is empty".into()));
        }
        let arguments = self.metadata.resolve_arguments(arguments)?;
        let library = tagwise_database::LibraryService::new(conn)
            .get(library_id)?
            .ok_or_else(|| Error::Proposal("library is not registered".into()))?;
        let files = tagwise_database::indexed_files_for_tags(conn, library_id)?;
        let files: HashMap<_, _> = files
            .iter()
            .filter(|file| !file.missing)
            .map(|file| (file.id.as_str(), file))
            .collect();
        let directories: HashSet<_> = files
            .values()
            .flat_map(|file| Path::new(&file.path).ancestors().skip(1))
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
        let root = library.root.clone();
        let snapshot = snapshot(library, files.values().copied());
        options.report(format!("Running {}", self.metadata.title));
        let (mut output, stderr, reasons) =
            self.request(conn.path(), snapshot, arguments, options)?;
        options.report(format!("Validating {} proposals", output.proposals.len()));
        self.filter_organizer_conflicts(&root, &mut output, |id| {
            files.get(id).map(|file| file.path.as_str())
        });
        let operations = if output
            .proposals
            .iter()
            .all(|proposal| matches!(proposal.target, ProposalTarget::File { .. }))
        {
            let proposals = output
                .proposals
                .into_iter()
                .enumerate()
                .map(|(index, proposal)| {
                    let ProposalTarget::File { id } = proposal.target else {
                        unreachable!()
                    };
                    let file = files.get(id.as_str()).ok_or_else(|| {
                        Error::Proposal(format!(
                            "proposal {index} references file {id:?} outside the snapshot"
                        ))
                    })?;
                    Ok((*file, format!("{batch_id}:{index}"), proposal.kind, None))
                })
                .collect::<Result<Vec<_>, Error>>()?;
            tagwise_operations::validate_file_proposals(
                conn,
                library_id,
                &self.metadata.id,
                preflight,
                proposals,
            )
            .map_err(|(index, source)| Error::Operation { index, source })?
        } else {
            let mut operations = Vec::with_capacity(output.proposals.len());
            for (index, proposal) in output.proposals.into_iter().enumerate() {
                let operation_id = format!("{batch_id}:{index}");
                let result = match proposal.target {
                    ProposalTarget::File { id } => {
                        let file = files.get(id.as_str()).ok_or_else(|| {
                            Error::Proposal(format!(
                                "proposal {index} references file {id:?} outside the snapshot"
                            ))
                        })?;
                        tagwise_operations::validate_indexed_proposal(
                            conn,
                            file,
                            &operation_id,
                            &self.metadata.id,
                            proposal.kind,
                        )
                    }
                    ProposalTarget::Directory { path } => {
                        if !directories.contains(Path::new(&path)) {
                            return Err(Error::Proposal(format!(
                                "proposal {index} references directory {path:?} outside the snapshot"
                            )));
                        }
                        tagwise_operations::propose_directory(
                            conn,
                            library_id,
                            &path,
                            &operation_id,
                            &self.metadata.id,
                            proposal.kind,
                        )
                    }
                };
                operations.push(result.map_err(|source| Error::Operation { index, source })?);
            }
            operations
        };
        let batch = OperationBatch {
            id: batch_id.into(),
            library_id: library_id.into(),
            status: BatchStatus::Prepared,
            operations,
        };
        batch
            .validate()
            .map_err(|error| Error::Proposal(error.into()))?;
        let evidence = batch
            .operations
            .iter()
            .zip(reasons)
            .map(|(op, reason)| tagwise_core::ProposalEvidence {
                operation_id: op.id.clone(),
                reason,
            })
            .collect();
        Ok(ProducerRun {
            summaries: vec![ProposalSummary::from_operations(&batch.operations)],
            batch,
            evidence,
            diagnostics: output.diagnostics,
            stderr,
        })
    }
}

fn snapshot<'a>(
    library: tagwise_database::RegisteredLibrary,
    files: impl IntoIterator<Item = &'a tagwise_core::IndexedFile>,
) -> LibrarySnapshot {
    let mut files: Vec<_> = files
        .into_iter()
        .filter(|file| !file.missing)
        .map(|file| FileSnapshot {
            id: file.id.clone(),
            path: file.path.clone(),
            tags: file.metadata.tags.clone(),
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    LibrarySnapshot {
        id: library.id,
        name: library.name,
        files,
    }
}
