use std::{env, fs, path::PathBuf};

use anyhow::{Result, anyhow};
use rusqlite::Connection;
use tagwise_producer_manager::ProducerManager;

pub struct Plugins {
    pub(crate) manager: ProducerManager,
    pub(crate) conn: Connection,
    pub(crate) database: PathBuf,
}

impl Plugins {
    pub fn open() -> Result<Self> {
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
        Ok(Self {
            manager,
            conn: tagwise_database::open(&database)?,
            database,
        })
    }

    pub fn prepare(&mut self, id: &str, library: &str, batch: &str) -> Result<()> {
        let registry = self.manager.refresh_with_bundled(&self.conn);
        for diagnostic in &registry.diagnostics {
            eprintln!("{}: {}", diagnostic.path.display(), diagnostic.message);
        }
        let initial_review = crate::settings::Preferences::load(&self.conn)?.initial_review;
        let mut run = crate::logging::timed("run producer and validate proposals", || {
            registry.run(&mut self.conn, id, library, batch)
        })?;
        let timestamp: String =
            self.conn
                .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
                    row.get(0)
                })?;
        let notices = producer_notices(&run);
        initial_review.initialize(&mut run.batch);
        crate::logging::timed("save operation batch", || {
            tagwise_database::operation_store::prepare_with_notices(
                &mut self.conn,
                &run.batch,
                &timestamp,
                &notices,
            )
        })?;
        if !run.stderr.is_empty() {
            eprintln!("{}", run.stderr);
        }
        for diagnostic in run.diagnostics {
            eprintln!("{diagnostic:?}");
        }
        println!(
            "Prepared batch {batch} with {} proposed operations",
            run.batch.operations.len()
        );
        Ok(())
    }

    pub fn preview(&mut self, library: &str, ids: &[String]) -> Result<()> {
        let registry = self.manager.refresh_with_bundled(&self.conn);
        for diagnostic in &registry.diagnostics {
            eprintln!("{}: {}", diagnostic.path.display(), diagnostic.message);
        }
        let projection = crate::logging::timed("preview producer changes", || {
            registry.preview_ordered(&mut self.conn, ids, library)
        })?;
        println!("{}", serde_json::to_string_pretty(&projection)?);
        Ok(())
    }
}

pub(crate) fn producer_notices(
    run: &tagwise_producer_manager::ProducerRun,
) -> Vec<tagwise_core::BatchNotice> {
    use tagwise_core::BatchNotice;
    run.diagnostics
        .iter()
        .map(|diagnostic| match &diagnostic.placement {
            Some(placement) => BatchNotice::Placement(placement.clone()),
            None => BatchNotice::Message(diagnostic.message.clone()),
        })
        .chain(run.evidence.iter().cloned().map(BatchNotice::Evidence))
        .chain((!run.stderr.is_empty()).then(|| BatchNotice::Message(run.stderr.clone())))
        .collect()
}
