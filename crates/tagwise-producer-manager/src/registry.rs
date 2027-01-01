use std::{
    collections::{BTreeMap, HashMap},
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use rusqlite::{Connection, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tagwise_operations::ProposalPreflight;
use tagwise_plugin_protocol::{Arguments, LibrarySnapshot, OperationKind, ProposalTarget, VERSION};

use crate::{Backend, ProducerRun, ProducerRunner, ProposalSummary};

use anyhow::{Context, Result, anyhow};

#[derive(Clone)]
pub struct ProducerManager {
    pub installed: PathBuf,
    pub built_in: Vec<PathBuf>,
    pub builds: PathBuf,
    /// Cargo executable, normally resolved through PATH.
    pub cargo: OsString,
}

#[derive(Default)]
pub struct Registry {
    pub producers: BTreeMap<String, ProducerRunner>,
    pub diagnostics: Vec<PluginDiagnostic>,
    removable: BTreeMap<String, PathBuf>,
}

pub struct PluginDiagnostic {
    pub path: PathBuf,
    pub message: String,
}

#[derive(Debug)]
pub struct ProducerConfig {
    pub enabled: bool,
    pub arguments: Arguments,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProducerStep {
    pub instance_id: String,
    pub producer_id: String,
    pub arguments: Arguments,
}

impl Registry {
    pub fn ordered_ids(&self, conn: &Connection) -> Result<Vec<String>> {
        Ok(stored_order(conn)?
            .into_iter()
            .filter(|id| self.producers.contains_key(id))
            .collect())
    }

    /// Save a permutation of the available producers, preserving unavailable entries.
    pub fn save_order(&self, conn: &mut Connection, ids: &[String]) -> Result<()> {
        let unique: std::collections::BTreeSet<_> = ids.iter().collect();
        if !unique.into_iter().eq(self.producers.keys()) || ids.len() != self.producers.len() {
            return Err(anyhow!("order must include each available producer once"));
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut order = stored_order(&tx)?;
        let mut reordered = ids.iter();
        for id in &mut order {
            if self.producers.contains_key(id) {
                *id = reordered.next().expect("available producer count").clone();
            }
        }
        if reordered.next().is_some() {
            return Err(anyhow!(
                "producer registry changed; reopen producer selection"
            ));
        }
        tx.execute("DELETE FROM producer_order", [])?;
        {
            let mut insert =
                tx.prepare("INSERT INTO producer_order (producer_id, position) VALUES (?1, ?2)")?;
            for (position, id) in order.iter().enumerate() {
                insert.execute(params![id, position])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn configuration(&self, conn: &Connection, id: &str) -> Result<ProducerConfig> {
        self.get(id)?;
        let enabled =
            conn.query_row("SELECT enabled FROM producers WHERE id = ?1", [id], |row| {
                row.get(0)
            })?;
        let mut statement =
            conn.prepare("SELECT name, value_json FROM producer_arguments WHERE producer_id = ?1")?;
        let mut rows = statement.query([id])?;
        let mut arguments = Arguments::new();
        while let Some(row) = rows.next()? {
            let value: String = row.get(1)?;
            arguments.insert(row.get(0)?, serde_json::from_str(&value)?);
        }
        Ok(ProducerConfig { enabled, arguments })
    }

    pub fn configure(&self, conn: &mut Connection, id: &str, config: ProducerConfig) -> Result<()> {
        self.get(id)?
            .metadata()
            .resolve_arguments(config.arguments.clone())?;
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE producers SET enabled = ?2 WHERE id = ?1",
            params![id, config.enabled],
        )?;
        tx.execute(
            "DELETE FROM producer_arguments WHERE producer_id = ?1",
            [id],
        )?;
        for (name, value) in config.arguments {
            tx.execute(
                "INSERT INTO producer_arguments (producer_id, name, value_json) VALUES (?1, ?2, ?3)",
                params![id, name, serde_json::to_string(&value)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_argument(
        &self,
        conn: &Connection,
        id: &str,
        name: &str,
        value: Option<&tagwise_plugin_protocol::ArgumentValue>,
    ) -> Result<()> {
        let mut field = self
            .get(id)?
            .metadata()
            .arguments
            .iter()
            .find(|field| field.name == name)
            .cloned()
            .ok_or_else(|| anyhow!("unknown producer argument {name:?}"))?;
        if let Some(value) = value {
            field.value = Some(value.clone());
            field.validate().map_err(anyhow::Error::msg)?;
            conn.execute(
                "INSERT INTO producer_arguments (producer_id, name, value_json) VALUES (?1, ?2, ?3)
                 ON CONFLICT(producer_id, name) DO UPDATE SET value_json=excluded.value_json",
                params![id, name, serde_json::to_string(value)?],
            )?;
        } else {
            conn.execute(
                "DELETE FROM producer_arguments WHERE producer_id=?1 AND name=?2",
                params![id, name],
            )?;
        }
        Ok(())
    }

    pub fn set_enabled(&self, conn: &Connection, id: &str, enabled: bool) -> Result<()> {
        self.get(id)?;
        conn.execute(
            "UPDATE producers SET enabled = ?2 WHERE id = ?1",
            params![id, enabled],
        )?;
        Ok(())
    }

    pub fn run(
        &self,
        conn: &mut Connection,
        id: &str,
        library: &str,
        batch: &str,
    ) -> Result<ProducerRun> {
        let config = self.configuration(conn, id)?;
        if !config.enabled {
            return Err(anyhow!(format!("producer {id:?} is disabled")));
        }
        Ok(self.get(id)?.run(conn, library, batch, config.arguments)?)
    }

    /// Preview file metadata and path proposals in caller-supplied producer order.
    pub fn preview_ordered(
        &self,
        conn: &mut Connection,
        ids: &[String],
        library_id: &str,
    ) -> Result<LibrarySnapshot> {
        Ok(self
            .project_ordered(
                conn,
                ids,
                library_id,
                None,
                ProposalPreflight::VerifyContent,
            )?
            .0)
    }

    pub fn run_ordered(
        &self,
        conn: &mut Connection,
        ids: &[String],
        library_id: &str,
        batch_id: &str,
    ) -> Result<ProducerRun> {
        if let [id] = ids {
            return self.run(conn, id, library_id, batch_id);
        }
        let (_, run) = self.project_ordered(
            conn,
            ids,
            library_id,
            Some(batch_id),
            ProposalPreflight::VerifyContent,
        )?;
        Ok(run)
    }

    /// Prepare an interactive review. File proposals use the indexed hash as
    /// their baseline and get full content verification when accepted.
    pub fn run_for_review(
        &self,
        conn: &mut Connection,
        ids: &[String],
        library_id: &str,
        batch_id: &str,
    ) -> Result<ProducerRun> {
        let preflight = ProposalPreflight::CheckFileAttributes;
        if let [id] = ids {
            let config = self.configuration(conn, id)?;
            if !config.enabled {
                return Err(anyhow!("producer {id:?} is disabled"));
            }
            return Ok(self.get(id)?.run_with_preflight(
                conn,
                library_id,
                batch_id,
                config.arguments,
                preflight,
                crate::RunOptions::default(),
            )?);
        }
        Ok(self
            .project_ordered(conn, ids, library_id, Some(batch_id), preflight)?
            .1)
    }

    pub fn run_steps_for_review(
        &self,
        conn: &mut Connection,
        steps: &[ProducerStep],
        library_id: &str,
        batch_id: &str,
    ) -> Result<ProducerRun> {
        self.run_steps_cancellable(conn, steps, library_id, batch_id, None)
    }

    pub fn run_steps_cancellable(
        &self,
        conn: &mut Connection,
        steps: &[ProducerStep],
        library_id: &str,
        batch_id: &str,
        cancel: Option<&tagwise_llm::Cancel>,
    ) -> Result<ProducerRun> {
        self.run_steps_with_options(
            conn,
            steps,
            library_id,
            batch_id,
            crate::RunOptions {
                cancel,
                ..Default::default()
            },
        )
    }

    pub fn run_steps_with_progress(
        &self,
        conn: &mut Connection,
        steps: &[ProducerStep],
        library_id: &str,
        batch_id: &str,
        control: &crate::ProposalControl,
        progress: impl Fn(crate::ProposalProgress),
    ) -> Result<ProducerRun> {
        self.run_steps_with_options(
            conn,
            steps,
            library_id,
            batch_id,
            crate::RunOptions {
                cancel: Some(&control.interrupt),
                control: Some(control),
                progress: Some(&progress),
            },
        )
    }

    fn run_steps_with_options(
        &self,
        conn: &mut Connection,
        steps: &[ProducerStep],
        library_id: &str,
        batch_id: &str,
        options: crate::RunOptions<'_>,
    ) -> Result<ProducerRun> {
        let preflight = ProposalPreflight::CheckFileAttributes;
        if let [step] = steps {
            let run = self
                .get(&step.producer_id)?
                .run_with_preflight(
                    conn,
                    library_id,
                    batch_id,
                    step.arguments.clone(),
                    preflight,
                    options,
                )
                .map_err(|error| match error {
                    crate::Error::Cancelled if options.finishing() => {
                        anyhow!("Stopped before any proposals were ready")
                    }
                    error => error.into(),
                })?;
            options.emit(crate::ProposalProgress::StepCompleted);
            return Ok(run);
        }
        let producers = steps
            .iter()
            .map(|step| {
                let producer = self.get(&step.producer_id)?;
                let args = producer
                    .metadata()
                    .resolve_arguments(step.arguments.clone())?;
                Ok((producer, args))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(self
            .project(
                conn,
                producers,
                library_id,
                Some(batch_id),
                preflight,
                options,
            )?
            .1)
    }

    pub fn enabled_ids(&self, conn: &Connection) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for id in self.ordered_ids(conn)? {
            if self.configuration(conn, &id)?.enabled {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    fn project_ordered(
        &self,
        conn: &mut Connection,
        ids: &[String],
        library_id: &str,
        batch_id: Option<&str>,
        preflight: ProposalPreflight,
    ) -> Result<(LibrarySnapshot, ProducerRun)> {
        let producers = ids
            .iter()
            .map(|id| {
                let config = self.configuration(conn, id)?;
                if !config.enabled {
                    return Err(anyhow!("producer {id:?} is disabled"));
                }
                let producer = self.get(id)?;
                let args = producer.metadata().resolve_arguments(config.arguments)?;
                Ok((producer, args))
            })
            .collect::<Result<Vec<_>>>()?;
        self.project(
            conn,
            producers,
            library_id,
            batch_id,
            preflight,
            crate::RunOptions::default(),
        )
    }

    fn project(
        &self,
        conn: &mut Connection,
        producers: Vec<(&ProducerRunner, Arguments)>,
        library_id: &str,
        batch_id: Option<&str>,
        preflight: ProposalPreflight,
        options: crate::RunOptions<'_>,
    ) -> Result<(LibrarySnapshot, ProducerRun)> {
        let library = tagwise_database::LibraryService::new(conn)
            .get(library_id)?
            .ok_or_else(|| anyhow!("library is not registered"))?;
        let files = tagwise_database::indexed_files_for_tags(conn, library_id)?;
        let indexed: HashMap<_, _> = files.iter().map(|file| (file.id.as_str(), file)).collect();
        let originals: HashMap<_, _> = files
            .iter()
            .filter(|file| !file.missing)
            .map(|file| (file.path.as_str(), &file.state))
            .collect();
        let root = library.root.clone();
        let mut projection = crate::snapshot(library, &files);
        let positions: HashMap<_, _> = projection
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| (file.id.clone(), index))
            .collect();
        let mut occupied: std::collections::HashSet<_> = projection
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect();
        let mut run = ProducerRun {
            batch: tagwise_core::OperationBatch {
                id: batch_id.unwrap_or_default().into(),
                library_id: library_id.into(),
                status: tagwise_core::BatchStatus::Prepared,
                operations: Vec::new(),
            },
            diagnostics: Vec::new(),
            stderr: String::new(),
            evidence: Vec::new(),
            summaries: Vec::new(),
        };
        for (producer, args) in producers {
            if options.finishing() {
                break;
            }
            anyhow::ensure!(!options.interrupted(), "Proposal generation cancelled");
            let metadata = producer.metadata();
            anyhow::ensure!(
                metadata.id != crate::ai::ID
                    || !matches!(
                        args.get("whole_directories"),
                        Some(tagwise_core::ArgumentValue::Boolean(true))
                    ),
                "Run AI Instructions with whole directories individually using X"
            );
            options.report(format!("Running {}", metadata.title));
            let (mut output, stderr, reasons) =
                match producer.request(conn.path(), projection.clone(), args, options) {
                    Ok(result) => result,
                    Err(crate::Error::Cancelled) if options.finishing() => break,
                    Err(error) => return Err(anyhow!("{}: {error}", metadata.title)),
                };
            options.report(format!(
                "Validating {} proposals from {}",
                output.proposals.len(),
                metadata.title
            ));
            producer.filter_organizer_conflicts(&root, &mut output, |id| {
                positions
                    .get(id)
                    .map(|&index| projection.files[index].path.as_str())
            });
            run.diagnostics.extend(output.diagnostics);
            if !stderr.is_empty() {
                use std::fmt::Write as _;
                let _ = writeln!(run.stderr, "{}: {stderr}", metadata.title);
            }
            let mut input_tags = HashMap::new();
            let mut validations = Vec::new();
            for (proposal_index, proposal) in output.proposals.into_iter().enumerate() {
                let ProposalTarget::File { id } = proposal.target else {
                    return Err(anyhow!(
                        "{}: run directory proposals individually with X",
                        metadata.title
                    ));
                };
                let index = *positions.get(&id).ok_or_else(|| {
                    anyhow!("proposal references file {id:?} outside the snapshot")
                })?;
                let mut kind = proposal.kind;
                let mut seen = std::collections::HashSet::new();
                let mut canonicalize = |field: &str| -> anyhow::Result<String> {
                    let canonical = tagwise_metadata::canonical_field(field)
                        .map_err(|error| anyhow!("{}: {error}", metadata.title))?;
                    if !seen.insert(canonical) {
                        return Err(anyhow!("{}: duplicate field {canonical}", metadata.title));
                    }
                    Ok(canonical.to_owned())
                };
                match &mut kind {
                    OperationKind::UpdateTags { tags } => {
                        *tags = std::mem::take(tags)
                            .into_iter()
                            .map(|(field, values)| Ok((canonicalize(&field)?, values)))
                            .collect::<anyhow::Result<_>>()?;
                    }
                    OperationKind::RemoveTags { fields } => {
                        for field in fields {
                            *field = canonicalize(field)?;
                        }
                    }
                    OperationKind::UpdateArtwork { .. } | OperationKind::RemoveArtwork {} => {
                        return Err(anyhow!(
                            "{}: artwork changes are no longer supported",
                            metadata.title
                        ));
                    }
                    _ => {}
                }
                let visible_tags = input_tags
                    .entry(index)
                    .or_insert_with(|| projection.files[index].tags.clone());
                let unchanged = match &kind {
                    OperationKind::UpdateTags { tags } => {
                        !tags.is_empty()
                            && tags.iter().all(|(field, values)| {
                                visible_tags
                                    .get(field)
                                    .map_or(values.is_empty(), |current| current == values)
                            })
                    }
                    OperationKind::RemoveTags { fields } => {
                        !fields.is_empty()
                            && fields.iter().all(|field| !visible_tags.contains_key(field))
                    }
                    _ => false,
                };
                if unchanged {
                    continue;
                }
                let mut vacated = None;
                if let OperationKind::RenameFile { destination }
                | OperationKind::MoveFile { destination, .. } = &kind
                {
                    let source = &projection.files[index].path;
                    if source == destination {
                        continue;
                    }
                    if matches!(kind, OperationKind::RenameFile { .. })
                        && Path::new(source).parent() != Path::new(destination).parent()
                    {
                        return Err(anyhow!("rename must remain in the same directory"));
                    }
                    if occupied.contains(destination) {
                        return Err(anyhow!(
                            "projected destination {destination:?} already exists"
                        ));
                    }
                    vacated = originals.get(destination.as_str()).copied();
                    // Use the indexed source during review, independently of prior decisions.
                    kind = if Path::new(&indexed[id.as_str()].path).parent()
                        == Path::new(destination).parent()
                        && Path::new(source).parent() == Path::new(destination).parent()
                    {
                        OperationKind::RenameFile {
                            destination: destination.clone(),
                        }
                    } else {
                        OperationKind::MoveFile {
                            destination: destination.clone(),
                            remove_empty_source_folders: matches!(
                                kind,
                                OperationKind::MoveFile {
                                    remove_empty_source_folders: true,
                                    ..
                                }
                            ),
                        }
                    };
                }
                if let Some(batch_id) = batch_id {
                    let operation_id = format!(
                        "{batch_id}:{}",
                        run.batch.operations.len() + validations.len()
                    );
                    if let Some(reason) = reasons.get(proposal_index) {
                        run.evidence.push(tagwise_core::ProposalEvidence {
                            operation_id: operation_id.clone(),
                            reason: reason.clone(),
                        });
                    }
                    validations.push((indexed[id.as_str()], operation_id, kind.clone(), vacated));
                }
                let file = &mut projection.files[index];
                match kind {
                    OperationKind::UpdateTags { tags } => {
                        for (field, values) in tags {
                            if values.is_empty() {
                                file.tags.remove(&field);
                            } else {
                                file.tags.insert(field, values);
                            }
                        }
                    }
                    OperationKind::RemoveTags { fields } => {
                        for field in fields {
                            file.tags.remove(&field);
                        }
                    }
                    OperationKind::RenameFile { destination }
                    | OperationKind::MoveFile { destination, .. } => {
                        occupied.remove(&file.path);
                        occupied.insert(destination.clone());
                        file.path = destination;
                    }
                    OperationKind::UpdateArtwork { .. } | OperationKind::RemoveArtwork {} => {}
                    _ => return Err(anyhow!("directory operations require a directory target")),
                }
            }
            let start = run.batch.operations.len();
            run.batch.operations.extend(
                tagwise_operations::validate_file_proposals(
                    conn,
                    library_id,
                    &metadata.id,
                    preflight,
                    validations,
                )
                .map_err(|(_, error)| anyhow!("{}: {error}", metadata.title))?,
            );
            if batch_id.is_some() {
                run.summaries.push(ProposalSummary::from_operations(
                    &run.batch.operations[start..],
                ));
            }
            options.emit(crate::ProposalProgress::StepCompleted);
        }
        if batch_id.is_some() {
            run.batch.validate().map_err(anyhow::Error::msg)?;
        }
        Ok((projection, run))
    }

    pub fn removable(&self, id: &str) -> bool {
        self.removable.contains_key(id)
    }

    pub fn uninstall(&self, id: &str) -> Result<()> {
        let source = self
            .removable
            .get(id)
            .ok_or_else(|| anyhow!("Built-in producers cannot be removed"))?;
        let parent = source
            .parent()
            .ok_or_else(|| anyhow!("producer has no parent directory"))?;
        let removed = tempfile::tempdir_in(parent)?;
        fs::rename(source, removed.path().join("producer"))?;
        Ok(())
    }

    fn get(&self, id: &str) -> Result<&ProducerRunner> {
        self.producers
            .get(id)
            .ok_or_else(|| anyhow!("producer {id:?} is unavailable"))
    }
}

fn stored_order(conn: &Connection) -> Result<Vec<String>> {
    let mut statement = conn.prepare(
        "SELECT p.id FROM producers p LEFT JOIN producer_order o ON o.producer_id=p.id
         ORDER BY o.position IS NULL, o.position, p.id",
    )?;
    Ok(statement
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

impl ProducerManager {
    pub fn refresh(&self, conn: &Connection) -> Registry {
        self.refresh_registry(conn, false)
    }

    pub fn refresh_with_bundled(&self, conn: &Connection) -> Registry {
        self.refresh_registry(conn, !self.built_in.iter().any(|root| root.is_dir()))
    }

    fn refresh_registry(&self, conn: &Connection, bundled: bool) -> Registry {
        let started = std::time::Instant::now();
        let mut registry = Registry::default();
        for (root, removable) in std::iter::once((&self.installed, true))
            .chain(self.built_in.iter().map(|root| (root, false)))
        {
            match discover(root) {
                Ok(projects) => {
                    use rayon::prelude::*;

                    for batch in projects.chunks(4) {
                        let loaded: Vec<_> = batch
                            .par_iter()
                            .map(|project| {
                                let mut producer = self.load(project)?;
                                if producer.metadata.impact.is_some() {
                                    return Ok(producer);
                                }
                                let path = project.join(crate::scaffold::INSPECTOR_FILE);
                                match fs::read(&path) {
                                    Ok(bytes) => {
                                        producer.metadata.impact =
                                            Some(serde_json::from_slice(&bytes).with_context(
                                                || format!("Invalid {}", path.display()),
                                            )?);
                                        producer.metadata.validate()?;
                                    }
                                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                                    Err(error) => {
                                        return Err(error).with_context(|| {
                                            format!("Reading {}", path.display())
                                        });
                                    }
                                }
                                Ok(producer)
                            })
                            .collect();
                        for (project, loaded) in batch.iter().zip(loaded) {
                            let result = loaded.and_then(|producer| {
                                register(
                                    conn,
                                    &mut registry,
                                    producer,
                                    removable.then(|| project.clone()),
                                )
                            });
                            if let Err(error) = result {
                                registry.diagnostics.push(PluginDiagnostic {
                                    path: project.clone(),
                                    message: error.to_string(),
                                });
                            }
                        }
                    }
                }
                Err(error) => registry.diagnostics.push(PluginDiagnostic {
                    path: root.clone(),
                    message: error.to_string(),
                }),
            }
        }
        if bundled {
            if let Err(error) = register_ai(conn, &mut registry) {
                registry.diagnostics.push(PluginDiagnostic {
                    path: PathBuf::from(crate::ai::ID),
                    message: error.to_string(),
                });
            }
            use tagwise_builtins::Builtin::*;
            for builtin in [
                SplitArtistTags,
                CombineArtistTags,
                SetAlbumArtist,
                RemixTag,
                RemoveRemixTag,
                Renamer,
                OrganizeByArtist,
                OnlineTags,
            ] {
                let producer = ProducerRunner::builtin(builtin);
                let id = producer.metadata().id.clone();
                if !registry.producers.contains_key(&id)
                    && let Err(error) = register(conn, &mut registry, producer, None)
                {
                    registry.diagnostics.push(PluginDiagnostic {
                        path: PathBuf::from(id),
                        message: error.to_string(),
                    });
                }
            }
        }
        tracing::info!(target: "tagwise::producer", diagnostics = registry.diagnostics.len(), duration_ms = started.elapsed().as_secs_f64() * 1000.0, "producer discovery finished");
        registry
    }

    fn load(&self, project: &Path) -> Result<ProducerRunner> {
        let manifest = project.canonicalize()?.join("Cargo.toml");
        let project = manifest.parent().unwrap();
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let compiler = checked(Command::new(rustc).current_dir(project).arg("-vV"), "rustc")?;
        let host = std::str::from_utf8(&compiler.stdout)?
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .ok_or_else(|| anyhow!("rustc did not report its host target"))?;
        let target = std::env::var("CARGO_BUILD_TARGET").unwrap_or_else(|_| host.to_owned());

        let mut cargo = Command::new(&self.cargo);
        let metadata: CargoMetadata = serde_json::from_slice(
            &checked(
                cargo
                    .current_dir(project)
                    .args([
                        "metadata",
                        "--format-version",
                        "1",
                        "--filter-platform",
                        &target,
                        "--manifest-path",
                    ])
                    .arg(&manifest),
                "cargo metadata",
            )?
            .stdout,
        )?;
        let package = metadata
            .packages
            .iter()
            .find(|package| package.manifest_path == manifest)
            .ok_or_else(|| anyhow!("Cargo.toml must define a producer package"))?;
        let mut binaries = package
            .targets
            .iter()
            .filter(|target| target.kind.iter().any(|kind| kind == "bin"));
        let binary = binaries
            .next()
            .ok_or_else(|| anyhow!("plugin must define a binary target"))?;
        let binary = if let Some(default) = &package.default_run {
            default
        } else if binaries.next().is_some() {
            return Err(anyhow!(
                "plugins with multiple binaries must set package.default-run"
            ));
        } else {
            &binary.name
        };

        fs::create_dir_all(&self.builds)?;
        let builds = self.builds.canonicalize()?;
        let key = fingerprint(&metadata, &manifest, &compiler.stdout, &target, &builds)?;
        let artifact = builds.join(format!("{key}{}", std::env::consts::EXE_SUFFIX));
        if artifact.is_file() {
            return Ok(ProducerRunner::load(&artifact)?);
        }
        let target_dir = tempfile::tempdir_in(&builds)?;
        let output = checked(
            Command::new(&self.cargo)
                .current_dir(project)
                .args([
                    "build",
                    "--locked",
                    "--message-format=json-render-diagnostics",
                    "--target",
                    &target,
                    "--bin",
                    binary,
                    "--target-dir",
                ])
                .arg(target_dir.path())
                .arg("--manifest-path")
                .arg(&manifest),
            "cargo build",
        )?;
        let executable = cargo_messages(&output.stdout)
            .find_map(|message| {
                (message["reason"] == "compiler-artifact"
                    && message["package_id"] == package.id
                    && message["target"]["name"] == binary.as_str())
                .then(|| message["executable"].as_str().map(PathBuf::from))
                .flatten()
            })
            .ok_or_else(|| anyhow!("Cargo did not report a producer executable"))?;
        let mut temporary = tempfile::Builder::new()
            .suffix(std::env::consts::EXE_SUFFIX)
            .tempfile_in(&builds)?;
        let mut compiled = fs::File::open(&executable)?;
        io::copy(&mut compiled, &mut temporary)?;
        temporary
            .as_file()
            .set_permissions(compiled.metadata()?.permissions())?;
        temporary.flush()?;
        // Close the writable descriptor before describing the executable.
        let temporary = temporary.into_temp_path();
        let mut producer = ProducerRunner::load(&temporary)?;
        if fingerprint(&metadata, &manifest, &compiler.stdout, &target, &builds)? != key {
            return Err(anyhow!(
                "plugin source changed during compilation; refresh to retry"
            ));
        }
        temporary.persist(&artifact)?;
        if let Backend::Process { executable, .. } = &mut producer.backend {
            *executable = artifact;
        }
        Ok(producer)
    }
}

#[derive(Deserialize)]
struct CargoMetadata {
    workspace_root: PathBuf,
    packages: Vec<CargoPackage>,
}

#[derive(Deserialize)]
struct CargoPackage {
    id: String,
    manifest_path: PathBuf,
    source: Option<String>,
    default_run: Option<String>,
    targets: Vec<CargoTarget>,
}

#[derive(Deserialize)]
struct CargoTarget {
    name: String,
    kind: Vec<String>,
}

fn register_ai(conn: &Connection, registry: &mut Registry) -> Result<()> {
    use rusqlite::OptionalExtension;
    use tagwise_sdk::Producer;
    let value: Option<String> = conn
        .query_row(
            "SELECT value_json FROM settings WHERE key=?1",
            [tagwise_llm::SETTINGS_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let Some(value) = value else {
        return Ok(());
    };
    let config: tagwise_llm::Config = serde_json::from_str(&value)?;
    if config.enabled && !registry.producers.contains_key(crate::ai::ID) {
        config.validate()?;
        let provider = config.build_provider()?;
        let instructions = crate::ai::Instructions { config, provider };
        register(
            conn,
            registry,
            ProducerRunner {
                metadata: instructions.metadata(),
                backend: crate::Backend::Ai(instructions),
            },
            None,
        )?;
    }
    Ok(())
}

fn register(
    conn: &Connection,
    registry: &mut Registry,
    producer: ProducerRunner,
    source: Option<PathBuf>,
) -> Result<()> {
    let metadata = producer.metadata();
    if registry.producers.contains_key(&metadata.id) {
        return Err(anyhow!("duplicate producer ID {:?}", metadata.id));
    }
    conn.execute(
        "INSERT INTO producers (id, name, version) VALUES (?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, version = excluded.version",
        params![metadata.id, metadata.name, metadata.version],
    )?;
    if let Some(source) = source {
        registry.removable.insert(metadata.id.clone(), source);
    }
    registry.producers.insert(metadata.id.clone(), producer);
    Ok(())
}

fn discover(root: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut projects = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_name().as_encoded_bytes().starts_with(b".")
            && path.join("Cargo.toml").is_file()
        {
            projects.push(path);
        }
    }
    projects.sort();
    Ok(projects)
}

fn visit_files(root: &Path, visitor: &mut impl FnMut(&Path) -> io::Result<()>) -> io::Result<()> {
    let mut entries = fs::read_dir(root)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if matches!(
            entry.file_name().to_str(),
            Some(".git" | "target" | "node_modules")
        ) {
            continue;
        }
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            visit_files(&path, visitor)?;
        } else if kind.is_file() {
            visitor(&path)?;
        } else if kind.is_symlink() {
            return Err(io::Error::other(format!(
                "unsupported source symlink {}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn fingerprint(
    metadata: &CargoMetadata,
    manifest: &Path,
    compiler: &[u8],
    target: &str,
    builds: &Path,
) -> io::Result<String> {
    let mut hash = Sha256::new();
    for field in [
        b"tagwise-plugin-build-v1".as_slice(),
        compiler,
        target.as_bytes(),
        env!("CARGO_PKG_VERSION").as_bytes(),
        &VERSION.to_le_bytes(),
    ] {
        hash_field(&mut hash, field);
    }
    hash_field(&mut hash, manifest.as_os_str().as_encoded_bytes());
    for key in [
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
    ] {
        hash_field(
            &mut hash,
            std::env::var_os(key)
                .as_deref()
                .unwrap_or(OsStr::new(""))
                .as_encoded_bytes(),
        );
    }
    let mut file = |path: &Path| -> io::Result<()> {
        hash_field(&mut hash, path.as_os_str().as_encoded_bytes());
        let mut file = fs::File::open(path)?;
        hash.update(file.metadata()?.len().to_le_bytes());
        io::copy(&mut file, &mut hash)?;
        Ok(())
    };
    file(&metadata.workspace_root.join("Cargo.toml"))?;
    file(&metadata.workspace_root.join("Cargo.lock"))?;
    let mut manifests: Vec<_> = metadata
        .packages
        .iter()
        .filter(|package| package.source.is_none())
        .map(|package| &package.manifest_path)
        .collect();
    manifests.sort();
    for manifest in manifests {
        let root = manifest.parent().unwrap();
        if builds.starts_with(root) {
            return Err(io::Error::other(
                "build directory must be outside plugin and local dependency packages",
            ));
        }
        for directory in root.ancestors() {
            for name in [".cargo/config.toml", ".cargo/config"] {
                let config = directory.join(name);
                if config.is_file() {
                    file(&config)?;
                }
            }
        }
        visit_files(root, &mut file)?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn cargo_messages(stdout: &[u8]) -> impl Iterator<Item = serde_json::Value> + '_ {
    stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
}

pub(crate) fn checked(command: &mut Command, label: &str) -> Result<Output> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| anyhow!("could not start {label}: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = command_failure_detail(&output.stdout, &stderr);
        return Err(anyhow!("{label} failed ({}):\n{detail}", output.status,));
    }
    Ok(output)
}

fn command_failure_detail(stdout: &[u8], stderr: &str) -> String {
    let mut detail = String::new();
    for message in cargo_messages(stdout) {
        let diagnostic = &message["message"];
        if message["reason"] == "compiler-message"
            && diagnostic["level"] == "error"
            && let Some(rendered) = diagnostic["rendered"].as_str()
        {
            detail.push_str(rendered.trim_end());
            detail.push_str("\n\n");
        }
    }
    detail.push_str(stderr.trim());
    detail.trim_end().to_owned()
}

fn hash_field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiler_error_precedes_cargo_build_progress() {
        let stdout = br#"{"reason":"compiler-message","message":{"level":"warning","rendered":"warning: unused import"}}
{"reason":"compiler-message","message":{"level":"error","rendered":"error[E0063]: missing field `impact`\n  --> src/main.rs:10:9\n"}}"#;
        let detail = command_failure_detail(stdout, "Compiling example v0.1.0");
        assert!(detail.starts_with("error[E0063]: missing field `impact`\n  --> src/main.rs:10:9"));
        assert!(detail.ends_with("Compiling example v0.1.0"));
    }

    #[test]
    fn fingerprint_tracks_toolchain_target_and_lockfile() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let manifest = root.join("Cargo.toml");
        fs::write(&manifest, "[package]").unwrap();
        fs::write(root.join("Cargo.lock"), "first").unwrap();
        let metadata = CargoMetadata {
            workspace_root: root.into(),
            packages: vec![],
        };
        let calculate = |compiler: &[u8], target| {
            fingerprint(&metadata, &manifest, compiler, target, Path::new("unused")).unwrap()
        };
        let original = calculate(b"compiler", "host");
        assert_eq!(original, calculate(b"compiler", "host"));
        assert_ne!(original, calculate(b"new compiler", "host"));
        assert_ne!(original, calculate(b"compiler", "other-target"));
        fs::write(root.join("Cargo.lock"), "second").unwrap();
        assert_ne!(original, calculate(b"compiler", "host"));
    }
}
