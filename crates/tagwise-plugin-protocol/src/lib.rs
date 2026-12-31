//! Versioned wire types shared by the host and the SDK.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, HashSet};
use std::io::{self, Read};

pub use tagwise_core::{
    ArgumentKind, ArgumentValue, Artwork, OperationKind, PlacementNotice, ProducerArgument, Tags,
};

pub const VERSION: u32 = 1;
pub const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_STDERR_BYTES: usize = 64 * 1024;
pub const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "unsupported plugin protocol version {found}; expected {VERSION}. Install a compatible producer or rebuild it with a compatible TagWise SDK"
    )]
    Version { found: u32 },
    #[error("invalid plugin JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{stream} exceeds the {limit}-byte plugin protocol limit")]
    Limit { stream: &'static str, limit: usize },
    #[error("plugin I/O: {0}")]
    Io(#[from] io::Error),
    #[error("invalid producer metadata: {0}")]
    Metadata(String),
    #[error("invalid producer argument {name:?}: {reason}")]
    Argument { name: String, reason: &'static str },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message<T> {
    pub protocol_version: u32,
    pub payload: T,
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    #[derive(Deserialize)]
    struct Header {
        protocol_version: u32,
    }
    let header: Header = serde_json::from_slice(bytes)?;
    if header.protocol_version != VERSION {
        return Err(Error::Version {
            found: header.protocol_version,
        });
    }
    Ok(serde_json::from_slice::<Message<T>>(bytes)?.payload)
}

pub fn encode<T: Serialize>(payload: &T) -> Result<Vec<u8>, Error> {
    Ok(serde_json::to_vec(&Message {
        protocol_version: VERSION,
        payload,
    })?)
}

pub fn read_bounded(
    reader: impl Read,
    stream: &'static str,
    limit: usize,
) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    check_size(&bytes, stream, limit)?;
    Ok(bytes)
}

pub fn check_size(bytes: &[u8], stream: &'static str, limit: usize) -> Result<(), Error> {
    if bytes.len() > limit {
        return Err(Error::Limit { stream, limit });
    }
    Ok(())
}

pub type Arguments = BTreeMap<String, ArgumentValue>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerMetadata {
    pub id: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub version: String,
    pub tags: Vec<String>,
    /// The optional value in each definition is its default.
    pub arguments: Vec<ProducerArgument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact: Option<ProducerImpact>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerImpact {
    #[serde(default)]
    pub uses: Vec<String>,
    #[serde(default)]
    pub changes: Vec<ProducerChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerChange {
    pub description: String,
    /// Name of a Boolean argument that must be true for this change to be possible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_by: Option<String>,
}

impl ProducerChange {
    pub fn new(description: impl Into<String>) -> Self {
        Self {
            description: description.into(),
            enabled_by: None,
        }
    }

    pub fn when_enabled(description: impl Into<String>, argument: impl Into<String>) -> Self {
        Self {
            description: description.into(),
            enabled_by: Some(argument.into()),
        }
    }
}

impl ProducerMetadata {
    pub fn validate(&self) -> Result<(), Error> {
        if [&self.id, &self.name, &self.title, &self.version]
            .iter()
            .any(|value| value.trim().is_empty())
        {
            return Err(Error::Metadata("producer identity is empty".into()));
        }
        let mut names = HashSet::new();
        for definition in &self.arguments {
            if !names.insert(&definition.name) {
                return Err(Error::Metadata(format!(
                    "duplicate argument {:?}",
                    definition.name
                )));
            }
            let mut default = definition.clone();
            default.required = false;
            validate_argument(&default)?;
        }
        for change in self.impact.iter().flat_map(|impact| &impact.changes) {
            if let Some(name) = &change.enabled_by
                && !self.arguments.iter().any(|argument| {
                    argument.name == *name && matches!(argument.kind, ArgumentKind::Boolean)
                })
            {
                return Err(Error::Metadata(format!(
                    "change requires unknown Boolean argument {name:?}"
                )));
            }
        }
        Ok(())
    }

    pub fn resolve_arguments(&self, mut values: Arguments) -> Result<Arguments, Error> {
        self.validate()?;
        let mut resolved = Arguments::new();
        for definition in &self.arguments {
            let mut argument = definition.clone();
            argument.value = values.remove(&argument.name).or(argument.value);
            validate_argument(&argument)?;
            if let Some(value) = argument.value {
                resolved.insert(argument.name, value);
            }
        }
        if let Some(name) = values.into_keys().next() {
            return Err(Error::Argument {
                name,
                reason: "unknown argument",
            });
        }
        Ok(resolved)
    }
}

fn validate_argument(argument: &ProducerArgument) -> Result<(), Error> {
    argument.validate().map_err(|reason| Error::Argument {
        name: argument.name.clone(),
        reason,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibrarySnapshot {
    pub id: String,
    pub name: String,
    pub files: Vec<FileSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileSnapshot {
    pub id: String,
    pub path: String,
    pub tags: Tags,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProposalTarget {
    File { id: String },
    Directory { path: String },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub target: ProposalTarget,
    pub kind: OperationKind,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    pub severity: Severity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<PlacementNotice>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducerOutput {
    pub proposals: Vec<Proposal>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Describe {},
    Run {
        library: LibrarySnapshot,
        arguments: Arguments,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    Metadata { metadata: ProducerMetadata },
    Output { output: ProducerOutput },
    Error { message: String },
}
