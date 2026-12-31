//! Storage- and UI-independent domain contracts.
//!
//! IDs are opaque nonempty strings assigned by the application. Paths are
//! serialized as UTF-8 strings; filesystem containment and collisions must be
//! checked by the operation engine. Call `validate` on untrusted input after
//! deserialization, before persisting or executing it.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Stable opaque identifier, scoped by the entity type in which it appears.
pub type Id = String;
/// Metadata fields preserve all values and serialize in sorted key order.
pub type Tags = BTreeMap<String, Vec<String>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    pub id: Id,
    pub name: String,
    pub root: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexedFile {
    pub id: Id,
    pub library_id: Id,
    pub path: String,
    pub missing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_error: Option<String>,
    pub state: ExpectedFileState,
    pub metadata: MetadataSnapshot,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetadataSnapshot {
    pub tags: Tags,
    pub artwork: Vec<Artwork>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artwork {
    pub mime_type: String,
    pub description: Option<String>,
    pub data: Vec<u8>,
}
/// Time is signed nanoseconds since the Unix epoch; hash is an algorithm-prefixed digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedFileState {
    pub size: u64,
    pub modified_unix_nanos: i64,
    pub content_hash: Option<String>,
    /// In-memory identity for a scan whose full digest is deferred.
    #[serde(skip)]
    pub scan_stamp: Option<std::sync::Arc<String>>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Producer {
    pub id: Id,
    pub name: String,
    pub title: String,
    pub description: String,
    pub version: String,
    pub api_version: String,
    pub tags: Vec<String>,
    pub arguments: Vec<ProducerArgument>,
    pub enabled: bool,
    pub order: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerArgument {
    pub name: String,
    pub description: String,
    pub required: bool,
    pub kind: ArgumentKind,
    pub value: Option<ArgumentValue>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArgumentKind {
    Boolean,
    Number,
    Integer { min: Option<i64>, max: Option<i64> },
    String { choices: Option<Vec<String>> },
    MultiSelect { choices: Vec<String> },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ArgumentValue {
    Boolean(bool),
    Number(serde_json::Number),
    Integer(i64),
    String(String),
    MultiSelect(Vec<String>),
}
impl Producer {
    /// Validate producer identity and all argument definitions and values.
    pub fn validate(&self) -> Result<(), &'static str> {
        if [
            &self.id,
            &self.name,
            &self.title,
            &self.version,
            &self.api_version,
        ]
        .iter()
        .any(|s| s.trim().is_empty())
        {
            return Err("producer identity is empty");
        }
        let mut names = std::collections::HashSet::new();
        for argument in &self.arguments {
            argument.validate()?;
            if !names.insert(&argument.name) {
                return Err("duplicate argument name");
            }
        }
        Ok(())
    }
}
impl ProducerArgument {
    /// Reject mismatched values, invalid ranges, and values outside constraints.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.name.trim().is_empty() {
            return Err("argument name is empty");
        }
        if let ArgumentKind::Integer {
            min: Some(a),
            max: Some(b),
        } = &self.kind
            && a > b
        {
            return Err("invalid integer range");
        }
        if let ArgumentKind::String { choices: Some(c) } | ArgumentKind::MultiSelect { choices: c } =
            &self.kind
            && (c.is_empty()
                || c.iter().any(|s| s.trim().is_empty())
                || c.iter().collect::<std::collections::HashSet<_>>().len() != c.len())
        {
            return Err("invalid choices");
        }
        match (&self.kind, &self.value) {
            (_, None) if self.required => Err("required argument is missing"),
            (_, None) => Ok(()),
            (ArgumentKind::Number, Some(ArgumentValue::Number(_))) => Ok(()),
            (ArgumentKind::Boolean, Some(ArgumentValue::Boolean(_))) => Ok(()),
            (ArgumentKind::Integer { min, max }, Some(ArgumentValue::Integer(v)))
                if min.is_none_or(|m| *v >= m) && max.is_none_or(|m| *v <= m) =>
            {
                Ok(())
            }
            (ArgumentKind::String { choices }, Some(ArgumentValue::String(v)))
                if choices.as_ref().is_none_or(|c| c.contains(v)) =>
            {
                Ok(())
            }
            (ArgumentKind::MultiSelect { choices }, Some(ArgumentValue::MultiSelect(values)))
                if values.iter().all(|value| choices.contains(value))
                    && values
                        .iter()
                        .collect::<std::collections::HashSet<_>>()
                        .len()
                        == values.len() =>
            {
                Ok(())
            }
            _ => Err("argument value does not match its constraints"),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum OperationKind {
    /// An empty value list clears that field as part of the same edit.
    UpdateTags {
        tags: Tags,
    },
    RemoveTags {
        fields: Vec<String>,
    },
    RenameFile {
        destination: String,
    },
    MoveFile {
        destination: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        remove_empty_source_folders: bool,
    },
    RenameDirectory {
        destination: String,
    },
    MoveDirectory {
        destination: String,
    },
    UpdateArtwork {
        artwork: Artwork,
    },
    RemoveArtwork {},
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    Pending,
    Accepted,
    Rejected,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Pending,
    Applying,
    Uncertain,
    Applied,
    Failed,
    Conflict,
    Reverted,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conflict {
    pub reason: String,
    pub expected: ExpectedFileState,
    pub actual: Option<ExpectedFileState>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub id: Id,
    pub library_id: Id,
    pub target: String,
    pub file_id: Option<Id>,
    pub producer_id: Id,
    pub kind: OperationKind,
    pub expected: ExpectedFileState,
    pub review: ReviewStatus,
    pub execution: ExecutionStatus,
    pub previous_tags: Option<Tags>,
    pub backup_reference: Option<String>,
    pub conflict: Option<Conflict>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalSummary {
    pub total: usize,
    pub changes: BTreeMap<String, usize>,
}

impl ProposalSummary {
    pub fn from_operations(operations: &[Operation]) -> Self {
        let mut changes = BTreeMap::new();
        let mut count = |label| *changes.entry(label).or_insert(0) += 1;
        for operation in operations {
            match &operation.kind {
                OperationKind::UpdateTags { tags } => {
                    for (field, values) in tags {
                        let action = if values.is_empty() { "Clear" } else { "Update" };
                        count(format!("{action} {field} tag"));
                    }
                }
                OperationKind::RemoveTags { fields } => {
                    for field in fields {
                        count(format!("Clear {field} tag"));
                    }
                }
                OperationKind::RenameFile { .. } => count("Rename file".into()),
                OperationKind::MoveFile {
                    remove_empty_source_folders,
                    ..
                } => {
                    count("Move file".into());
                    if *remove_empty_source_folders {
                        count("Move with empty source folder cleanup".into());
                    }
                }
                OperationKind::RenameDirectory { .. } => count("Rename directory".into()),
                OperationKind::MoveDirectory { .. } => count("Move directory".into()),
                OperationKind::UpdateArtwork { .. } => count("Update artwork".into()),
                OperationKind::RemoveArtwork { .. } => count("Remove artwork".into()),
            }
        }
        Self {
            total: operations.len(),
            changes,
        }
    }
}

impl Operation {
    /// Validate structural invariants; filesystem safety requires separate checks.
    pub fn validate(&self) -> Result<(), &'static str> {
        if [&self.id, &self.library_id, &self.target, &self.producer_id]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err("operation identifier or target is empty");
        }
        if self.file_id.as_ref().is_some_and(|s| s.trim().is_empty())
            || self
                .backup_reference
                .as_ref()
                .is_some_and(|s| s.trim().is_empty())
        {
            return Err("empty optional reference");
        }
        if let Some(conflict) = &self.conflict {
            if conflict.reason.trim().is_empty()
                || conflict.expected != self.expected
                || self.execution != ExecutionStatus::Conflict
            {
                return Err("inconsistent conflict");
            }
        } else if self.execution == ExecutionStatus::Conflict {
            return Err("missing conflict details");
        }
        match &self.kind {
            OperationKind::UpdateTags { tags }
                if tags.is_empty() || tags.keys().any(|key| key.trim().is_empty()) =>
            {
                Err("invalid tag updates")
            }
            OperationKind::RemoveTags { fields }
                if fields.is_empty() || fields.iter().any(|s| s.trim().is_empty()) =>
            {
                Err("invalid tag removals")
            }
            OperationKind::RenameFile { destination }
            | OperationKind::MoveFile { destination, .. }
            | OperationKind::RenameDirectory { destination }
            | OperationKind::MoveDirectory { destination }
                if destination.trim().is_empty() || destination == &self.target =>
            {
                Err("invalid destination")
            }
            OperationKind::UpdateArtwork { artwork }
                if artwork.mime_type.trim().is_empty() || artwork.data.is_empty() =>
            {
                Err("invalid artwork")
            }
            _ => Ok(()),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchStatus {
    Prepared,
    Applying,
    Applied,
    PartiallyApplied,
    Failed,
    Reverted,
    PartiallyReverted,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationBatch {
    pub id: Id,
    pub library_id: Id,
    pub status: BatchStatus,
    pub operations: Vec<Operation>,
}
impl OperationBatch {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.id.trim().is_empty() || self.library_id.trim().is_empty() {
            return Err("batch identifier is empty");
        }
        let mut ids = std::collections::HashSet::new();
        for op in &self.operations {
            op.validate()?;
            if op.library_id != self.library_id || !ids.insert(&op.id) {
                return Err("inconsistent batch operation");
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementNotice {
    pub source: String,
    pub destination: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalEvidence {
    pub operation_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BatchNotice {
    Message(String),
    Placement(PlacementNotice),
    Evidence(ProposalEvidence),
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn argument_constraints() {
        let mut a = ProducerArgument {
            name: "count".into(),
            description: String::new(),
            required: true,
            kind: ArgumentKind::Integer {
                min: Some(1),
                max: Some(3),
            },
            value: Some(ArgumentValue::Integer(2)),
        };
        assert!(a.validate().is_ok());
        a.value = Some(ArgumentValue::Integer(4));
        assert!(a.validate().is_err());
        a.value = None;
        assert!(a.validate().is_err());
    }
    #[test]
    fn operation_json_round_trip_and_validation() {
        let op = Operation {
            id: "o".into(),
            library_id: "l".into(),
            target: "a.mp3".into(),
            file_id: Some("f".into()),
            producer_id: "p".into(),
            kind: OperationKind::RemoveTags {
                fields: vec!["artist".into()],
            },
            expected: ExpectedFileState {
                size: 5,
                modified_unix_nanos: 0,
                content_hash: None,
                scan_stamp: None,
            },
            review: ReviewStatus::Pending,
            execution: ExecutionStatus::Pending,
            previous_tags: None,
            backup_reference: None,
            conflict: None,
        };
        let json = serde_json::to_string(&op).unwrap();
        let decoded: Operation = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, op);
        assert!(decoded.validate().is_ok());
        assert!(serde_json::from_str::<OperationKind>(r#"{"type":"unknown"}"#).is_err());
    }
}
