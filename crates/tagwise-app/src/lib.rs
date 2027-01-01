//! Shared Tagwise workflows for terminal, desktop, and other frontends.
//!
//! The application owns the database connection and producer installation paths.
//! Long-running operations use background jobs with their own connections.
//! Poll a [Scan] for cached and refreshed [LibraryIndex] snapshots. Producer runs,
//! apply, and rollback expose worker handles and progress callbacks for the
//! frontend to integrate with its event loop. Carry a [Version] from the loaded
//! [ReviewBatch] through review changes and apply to guard against stale edits.

mod assistant;
mod library;
mod logging;
mod producers;
mod review;
mod settings;
mod tags;
mod templates;
mod triage;

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use rusqlite::{Connection, OptionalExtension};
pub use tagwise_plugin_protocol::{ProducerChange, ProducerImpact};
use tagwise_producer_manager::ProducerManager;
pub use tagwise_producer_manager::{ProducerRun, ProposalSummary};

pub use assistant::{
    AssistantContext, AssistantEvent, AssistantPermission, AssistantReference, ModelDiscovery,
    WorkspaceReply, set_ai_endpoint,
};
pub use library::{
    FolderState, LibraryIndex, Scan, ScanMode, ScanProgress, ScanRepair, folder_completions,
    folder_state, folder_status, resolve_folder_input,
};
pub use producers::{OrderedProducers, ProducerCatalog, ProducerRunHistory, RunEstimate};
pub use review::{
    ApplyOutcome, BatchDetail, HistorySummary, ReviewBatch, ReviewDecision, ReviewLibrary,
    StagedReview, TagChange, has_accepted_operations, rollback_available,
};
pub use settings::InitialReview;
pub use tags::{
    ReviewTags, TagEdit, TagTrack, apply_tag_changes, baseline_tags, copy_tag_values,
    effective_proposals, plan_tag_edits, plan_tag_moves, project_tag_tracks, renamer_title_inputs,
    tag_values,
};
pub use tagwise_operations::rollback_selection;
pub use templates::{Template, TemplateStep};
pub use triage::{
    BatchReport as TriageBatchReport, BatchWorker as TriageBatchWorker, TriageFailure, TriageGroup,
    TriageState,
};

pub use tagwise_builtins::catalog::{ID as ONLINE_TAGS_ID, TITLE as ONLINE_TAGS_TITLE};
pub use tagwise_builtins::organization_tags;
pub use tagwise_core as domain;
pub use tagwise_database::{
    RegisteredLibrary,
    operation_store::{
        AI_REVIEW_PRODUCER, HistoryEvent, MANUAL_REVIEW_PRODUCER, is_review_producer,
    },
    review_store::{Revision, Turn, Version},
};
pub use tagwise_llm::{Cancel, Config as AiConfig, Model, ProviderKind};
pub use tagwise_metadata::{canonical_field, editable_fields};
pub use tagwise_operations::ApplyEvent;
pub use tagwise_producer_manager::{
    AI_INSTRUCTION_PRESETS, AI_INSTRUCTIONS_ID, PluginDiagnostic, ProducerMetadata, ProducerStep,
    ProposalControl, ProposalProgress,
};
pub use tagwise_review::{Outcome, Question, ToolActivity};

pub struct App {
    conn: Connection,
    database: PathBuf,
    manager: ProducerManager,
    producer_runs: producers::ProducerRuns,
}

impl App {
    /// Open the same application data and producers across frontends.
    pub fn open() -> Result<Self> {
        use std::{env, fs};

        let home = env::var_os("HOME")
            .or_else(|| env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let location = |override_key, xdg_key, fallback: &str| -> Result<PathBuf> {
            if let Some(path) = env::var_os(override_key) {
                return Ok(path.into());
            }
            env::var_os(xdg_key)
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(fallback)))
                .map(|path| path.join("tagwise"))
                .ok_or_else(|| anyhow!("set {override_key} to a TagWise directory"))
        };
        let config = location("TAGWISE_CONFIG_DIR", "XDG_CONFIG_HOME", ".config")?;
        let data = location("TAGWISE_DATA_DIR", "XDG_DATA_HOME", ".local/share")?;
        fs::create_dir_all(&data)?;
        let executable = env::current_exe()?;
        let bin = executable.parent().expect("executable has a parent");
        let mut built_in = vec![bin.join("plugins"), bin.join("../share/tagwise/plugins")];
        if let Some(paths) = env::var_os("TAGWISE_BUILTIN_PLUGIN_DIRS") {
            built_in.extend(env::split_paths(&paths));
        }
        let manager = ProducerManager {
            installed: env::var_os("TAGWISE_PLUGIN_DIR")
                .map_or_else(|| config.join("plugins"), PathBuf::from),
            built_in,
            builds: data.join("plugin-builds"),
            cargo: "cargo".into(),
        };
        let database = data.join("tagwise.sqlite3");
        let conn = tagwise_database::open(&database)?;
        Ok(Self {
            conn,
            database,
            manager,
            producer_runs: Default::default(),
        })
    }

    /// Open an isolated workspace with the standard database and directory names.
    pub fn open_at(config: &Path, data: &Path) -> Result<Self> {
        std::fs::create_dir_all(data)?;
        Ok(Self::with_connection(
            tagwise_database::open(data.join("tagwise.sqlite3"))?,
            config,
            data,
        ))
    }

    /// Use an existing connection with producer directories under the supplied paths.
    /// Background workflows require a connection to an on-disk database.
    pub fn with_connection(conn: Connection, config: &Path, data: &Path) -> Self {
        Self {
            database: conn.path().unwrap_or_default().into(),
            conn,
            producer_runs: Default::default(),
            manager: ProducerManager {
                installed: config.join("plugins"),
                built_in: Vec::new(),
                builds: data.join("plugin-builds"),
                cargo: "cargo".into(),
            },
        }
    }

    fn worker_database(&self) -> std::io::Result<PathBuf> {
        if self.database.as_os_str().is_empty() {
            return Err(std::io::Error::other(
                "This operation requires an on-disk database",
            ));
        }
        Ok(self.database.clone())
    }

    /// Run a background task with a separate connection to this workspace.
    pub fn start_background<T: Send + 'static>(
        &self,
        name: &str,
        task: impl FnOnce(&Self) -> Result<T> + Send + 'static,
    ) -> std::io::Result<std::thread::JoinHandle<Result<T>>> {
        self.start_mutable_background(name, move |app| task(&app))
    }

    fn start_mutable_background<T: Send + 'static>(
        &self,
        name: &str,
        task: impl FnOnce(Self) -> Result<T> + Send + 'static,
    ) -> std::io::Result<std::thread::JoinHandle<Result<T>>> {
        let database = self.worker_database()?;
        let manager = self.manager.clone();
        let producer_runs = self.producer_runs.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let conn = tagwise_database::open(&database)?;
                task(Self {
                    conn,
                    database,
                    manager,
                    producer_runs,
                })
            })
    }

    pub fn load_presentation_preferences<T: serde::de::DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM settings WHERE key=?1",
                [key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(json.as_deref().map(serde_json::from_str).transpose()?)
    }

    pub fn save_presentation_preferences(
        &self,
        key: &str,
        preferences: &impl serde::Serialize,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key,value_json) VALUES (?1,?2)
             ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json",
            rusqlite::params![key, serde_json::to_string(preferences)?],
        )?;
        Ok(())
    }
}

fn new_id(conn: &Connection) -> rusqlite::Result<String> {
    conn.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))
}

fn timestamp(conn: &Connection) -> rusqlite::Result<String> {
    conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |row| {
        row.get(0)
    })
}
