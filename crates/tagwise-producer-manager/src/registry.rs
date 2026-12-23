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

use crate::{Backend, ProducerRun, ProducerRunner};

use anyhow::{Result, anyhow};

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
            )?);
        }
        Ok(self
            .project_ordered(conn, ids, library_id, Some(batch_id), preflight)?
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
        let library = tagwise_database::LibraryService::new(conn)
            .get(library_id)?
            .ok_or_else(|| anyhow!("library is not registered"))?;
        let files = tagwise_database::indexed_files_for_tags(conn, library_id)?;
        let indexed: HashMap<_, _> = files.iter().map(|file| (file.id.as_str(), file)).collect();
        let root = library.root.clone();
        let originals: HashMap<_, _> = files
            .iter()
            .filter(|file| !file.missing)
            .map(|file| (file.path.as_str(), &file.state))
            .collect();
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
        };
        for (producer, args) in producers {
            let metadata = producer.metadata();
            let (output, stderr) = producer
                .request(projection.clone(), args, &root)
                .map_err(|error| anyhow!("{}: {error}", metadata.title))?;
            run.diagnostics.extend(output.diagnostics);
            if !stderr.is_empty() {
                use std::fmt::Write as _;
                let _ = writeln!(run.stderr, "{}: {stderr}", metadata.title);
            }
            let mut input_tags = HashMap::new();
            let mut validations = Vec::new();
            for proposal in output.proposals {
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
                | OperationKind::MoveFile { destination } = &kind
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
                        }
                    };
                }
                if let Some(batch_id) = batch_id {
                    let operation_id = format!(
                        "{batch_id}:{}",
                        run.batch.operations.len() + validations.len()
                    );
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
                    | OperationKind::MoveFile { destination } => {
                        occupied.remove(&file.path);
                        occupied.insert(destination.clone());
                        file.path = destination;
                    }
                    OperationKind::UpdateArtwork { .. } | OperationKind::RemoveArtwork {} => {}
                    _ => return Err(anyhow!("directory operations require a directory target")),
                }
            }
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
        self.refresh_with_legacy(conn, None)
    }

    pub fn refresh_with_bundled(&self, conn: &Connection, legacy: Option<&Path>) -> Registry {
        self.refresh_registry(
            conn,
            legacy,
            !self.built_in.iter().any(|root| root.is_dir()),
        )
    }

    pub fn refresh_with_legacy(&self, conn: &Connection, legacy: Option<&Path>) -> Registry {
        self.refresh_registry(conn, legacy, false)
    }

    fn refresh_registry(
        &self,
        conn: &Connection,
        legacy: Option<&Path>,
        bundled: bool,
    ) -> Registry {
        let started = std::time::Instant::now();
        let mut registry = Registry::default();
        for (root, removable) in std::iter::once((&self.installed, true))
            .chain(self.built_in.iter().map(|root| (root, false)))
        {
            match discover(root) {
                Ok(projects) => {
                    use rayon::prelude::*;

                    for batch in projects.chunks(4) {
                        let loaded: Vec<_> =
                            batch.par_iter().map(|project| self.load(project)).collect();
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
            use tagwise_builtins::Builtin::*;
            for builtin in [
                SplitArtistTags,
                CombineArtistTags,
                SetAlbumArtist,
                RemixTag,
                RemoveRemixTag,
                Renamer,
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
        if let Some(root) = legacy {
            match discover_legacy(root) {
                Ok(modules) => {
                    for module in modules {
                        let result = ProducerRunner::legacy(&module)
                            .map_err(anyhow::Error::from)
                            .and_then(|producer| {
                                register(conn, &mut registry, producer, Some(module.clone()))
                            });
                        if let Err(error) = result {
                            registry.diagnostics.push(PluginDiagnostic {
                                path: module,
                                message: error.to_string(),
                            });
                        }
                    }
                }
                Err(error) => registry.diagnostics.push(PluginDiagnostic {
                    path: root.into(),
                    message: error.to_string(),
                }),
            }
        }
        tracing::info!(target: "tagwise::producer", diagnostics = registry.diagnostics.len(), duration_ms = started.elapsed().as_secs_f64() * 1000.0, "producer discovery finished");
        registry
    }

    /// Install a standalone Cargo project from a local directory.
    pub fn install(&self, source: &Path) -> Result<()> {
        let source = source.canonicalize()?;
        if !source.join("Cargo.toml").is_file() {
            return Err(anyhow!("select a directory containing Cargo.toml"));
        }
        let name = source
            .file_name()
            .ok_or_else(|| anyhow!("plugin directory has no name"))?;
        fs::create_dir_all(&self.installed)?;
        let installed = self.installed.canonicalize()?;
        if installed.starts_with(&source) {
            return Err(anyhow!("plugin source contains the installation directory"));
        }
        let destination = installed.join(name);
        if destination.exists() {
            return Err(anyhow!("{} already exists", destination.display()));
        }
        let staging = tempfile::tempdir_in(&installed)?;
        let project = staging.path().join("project");
        fs::create_dir(&project)?;
        visit_files(&source, &mut |path| {
            let output = project.join(path.strip_prefix(&source).expect("path under source"));
            fs::create_dir_all(output.parent().expect("file has a parent"))?;
            fs::copy(path, output)?;
            Ok(())
        })?;
        fs::rename(project, destination)?;
        Ok(())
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

fn discover_legacy(root: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file()
            && matches!(
                path.extension().and_then(OsStr::to_str),
                Some("js" | "mjs" | "ts")
            )
        {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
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

fn checked(command: &mut Command, label: &str) -> Result<Output> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| anyhow!("could not start {label}: {error}"))?;
    if !output.status.success() {
        let mut detail = String::from_utf8_lossy(&output.stderr).into_owned();
        for message in cargo_messages(&output.stdout) {
            if let Some(rendered) = message["message"]["rendered"].as_str() {
                detail.push_str(rendered);
            }
        }
        return Err(anyhow!(format!(
            "{label} failed ({}): {}",
            output.status,
            detail.trim()
        )));
    }
    Ok(output)
}

fn hash_field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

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
