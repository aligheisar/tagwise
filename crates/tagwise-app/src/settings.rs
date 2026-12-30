use anyhow::Result;
use serde::{Deserialize, Serialize};
use tagwise_core::{OperationBatch, ReviewStatus};

pub(crate) fn read_limit(name: &str, default: usize, maximum: usize) -> Result<usize> {
    let Some(value) = std::env::var_os(name) else {
        return Ok(default);
    };
    value
        .to_str()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=maximum).contains(value))
        .ok_or_else(|| anyhow::anyhow!("{name} must be an integer between 1 and {maximum}"))
}

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum InitialReview {
    #[default]
    Pending,
    Rejected,
    Accepted,
}

impl InitialReview {
    pub fn status(self) -> ReviewStatus {
        match self {
            Self::Pending => ReviewStatus::Pending,
            Self::Rejected => ReviewStatus::Rejected,
            Self::Accepted => ReviewStatus::Accepted,
        }
    }

    pub fn initialize(self, batch: &mut OperationBatch) {
        for operation in &mut batch.operations {
            operation.review = self.status();
        }
    }
}

/// Stored alongside existing terminal preferences for compatibility.
const PREFERENCES: &str = "tui_preferences";

impl crate::App {
    pub fn initial_review(&self) -> Result<InitialReview> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct ReviewPreferences {
            initial_review: InitialReview,
        }

        Ok(self
            .load_presentation_preferences::<ReviewPreferences>(PREFERENCES)?
            .unwrap_or_default()
            .initial_review)
    }

    pub fn save_initial_review(&self, initial_review: InitialReview) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value_json) VALUES (?1, json_object('initial_review', json(?2)))
             ON CONFLICT(key) DO UPDATE SET value_json = json_set(value_json, '$.initial_review', json(?2))",
            rusqlite::params![PREFERENCES, serde_json::to_string(&initial_review)?],
        )?;
        Ok(())
    }
}
