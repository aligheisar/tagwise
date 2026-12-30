use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use tagwise_core::ArgumentValue;

const KEY_PREFIX: &str = "producer_template:";

#[derive(Serialize, Deserialize)]
pub struct TemplateStep {
    pub producer_id: String,
    pub arguments: BTreeMap<String, ArgumentValue>,
}

pub struct Template {
    pub name: String,
    pub steps: Vec<TemplateStep>,
    pub built_in: bool,
}

impl Template {
    pub(crate) fn load(conn: &Connection) -> Result<Vec<Self>> {
        let mut templates = [
            (
                "Normalize artist tags",
                &["split-artist-tags", "set-album-artist"][..],
            ),
            (
                "Clean remix titles and rename files",
                &["remove-remix-tag", "renamer"][..],
            ),
        ]
        .into_iter()
        .map(|(name, ids)| Self {
            name: name.into(),
            steps: ids
                .iter()
                .map(|id| TemplateStep {
                    producer_id: (*id).into(),
                    arguments: BTreeMap::new(),
                })
                .collect(),
            built_in: true,
        })
        .collect::<Vec<_>>();

        let mut query = conn.prepare(
            "SELECT key, value_json FROM settings WHERE substr(key, 1, ?1) = ?2
             ORDER BY key COLLATE NOCASE, key",
        )?;
        let mut rows = query.query(params![KEY_PREFIX.len(), KEY_PREFIX])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            templates.push(Self {
                name: key[KEY_PREFIX.len()..].into(),
                steps: serde_json::from_str(&row.get::<_, String>(1)?)?,
                built_in: false,
            });
        }
        Ok(templates)
    }

    pub(crate) fn save(conn: &Connection, name: &str, steps: &[TemplateStep]) -> Result<()> {
        let name = validate_name(name)?;
        ensure!(!steps.is_empty(), "Add a producer before saving a template");
        let inserted = conn.execute(
            "INSERT INTO settings (key, value_json) VALUES (?1, ?2) ON CONFLICT(key) DO NOTHING",
            params![format!("{KEY_PREFIX}{name}"), serde_json::to_string(steps)?],
        )?;
        ensure!(
            inserted == 1,
            "A custom template named {name:?} already exists"
        );
        Ok(())
    }

    pub(crate) fn rename(conn: &Connection, old_name: &str, name: &str) -> Result<()> {
        let name = validate_name(name)?;
        let updated = conn.execute(
            "UPDATE settings SET key = ?1 WHERE key = ?2",
            params![
                format!("{KEY_PREFIX}{name}"),
                format!("{KEY_PREFIX}{old_name}")
            ],
        );
        if let Err(rusqlite::Error::SqliteFailure(error, _)) = &updated
            && error.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY
        {
            anyhow::bail!("A custom template named {name:?} already exists");
        }
        ensure!(updated? == 1, "This custom template no longer exists");
        Ok(())
    }

    pub(crate) fn delete(conn: &Connection, name: &str) -> Result<()> {
        let deleted = conn.execute(
            "DELETE FROM settings WHERE key = ?1",
            [format!("{KEY_PREFIX}{name}")],
        )?;
        ensure!(deleted == 1, "This custom template no longer exists");
        Ok(())
    }
}

fn validate_name(name: &str) -> Result<&str> {
    let name = name.trim();
    ensure!(!name.is_empty(), "Enter a template name");
    ensure!(
        !name.chars().any(char::is_control),
        "Template names cannot contain control characters"
    );
    Ok(name)
}
