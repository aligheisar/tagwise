use std::{
    fs,
    path::PathBuf,
    thread::{self, JoinHandle},
};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Deserialize)]
struct CacheEntry {
    root: PathBuf,
    #[serde(rename = "items")]
    _items: Vec<serde::de::IgnoredAny>,
}

pub struct Import(Option<JoinHandle<Result<String>>>);

impl Import {
    pub fn start(database: PathBuf) -> Result<Self> {
        Ok(Self(Some(thread::Builder::new().name("tagwise-import".into()).spawn(move || {
            let directory = crate::logging::cache_dir().context("cache directory unavailable")?.join("libraries");
            if !directory.exists() {
                return Ok("No Bun library snapshots found".into());
            }
            let mut conn = tagwise_database::open(database)?;
            let mut imported = 0;
            let mut failures = Vec::new();
            for entry in fs::read_dir(directory)? {
                let entry = entry?;
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") || !entry.file_type()?.is_file() {
                    continue;
                }
                let result = (|| -> Result<()> {
                    let cache: CacheEntry = serde_json::from_reader(fs::File::open(&path)?)?;
                    if !cache.root.is_absolute() {
                        anyhow::bail!("cached library root must be absolute");
                    }
                    let library = tagwise_database::LibraryService::new(&mut conn).register_folder(&cache.root)?;
                    tagwise_database::synchronize(&mut conn, &library.id, &tagwise_metadata::LoftyMetadata, |_| {})?;
                    Ok(())
                })();
                match result {
                    Ok(()) => imported += 1,
                    Err(error) => {
                        tracing::warn!(snapshot = %path.display(), %error, "Bun library import failed");
                        failures.push(format!("{}: {error}", path.display()));
                    }
                }
            }
            Ok(if let Some(error) = failures.first() {
                format!("Imported {imported} libraries · {} failed · {error}", failures.len())
            } else {
                format!("Imported {imported} Bun libraries")
            })
        })?)))
    }

    pub fn update(&mut self) -> Option<Result<String>> {
        if !self.0.as_ref()?.is_finished() {
            return None;
        }
        Some(
            self.0
                .take()?
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Import worker stopped unexpectedly"))),
        )
    }
}
