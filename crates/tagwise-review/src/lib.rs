//! Shared review commands and the local review assistant.
mod assistant;
mod validation;

pub use assistant::{
    Activity, Assistant, Input, Outcome, Question, Tool, ToolActivity, run, run_with_activity,
    run_with_policy, run_workspace,
};
pub use validation::validate_draft;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use tagwise_llm::{Config, SETTINGS_KEY};

pub fn load_config(conn: &Connection) -> Result<Config> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value_json FROM settings WHERE key=?1",
            [SETTINGS_KEY],
            |row| row.get(0),
        )
        .optional()?;
    Ok(value
        .map(|value| serde_json::from_str(&value))
        .transpose()?
        .unwrap_or_default())
}

pub fn save_config(conn: &Connection, config: &Config) -> Result<()> {
    config.validate()?;
    config.build_provider()?;
    #[cfg(unix)]
    if !config.api_key.is_empty()
        && let Some(path) = conn
            .path()
            .filter(|path| !path.is_empty() && *path != ":memory:")
    {
        use std::{fs, io::ErrorKind, os::unix::fs::PermissionsExt};

        // Existing databases and sidecars may predate credential storage.
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        for suffix in ["-wal", "-shm", "-journal"] {
            match fs::set_permissions(format!("{path}{suffix}"), fs::Permissions::from_mode(0o600))
            {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    conn.execute(
        "INSERT INTO settings(key,value_json) VALUES (?1,?2)
         ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json",
        params![SETTINGS_KEY, serde_json::to_string(config)?],
    )?;
    Ok(())
}
