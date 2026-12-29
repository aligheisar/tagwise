//! Bounded interface for local and hosted inference.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

mod http;
mod ollama;
mod openai;
pub use ollama::Ollama;
pub use openai::OpenAi;

pub const SETTINGS_KEY: &str = "local_ai";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    #[default]
    Ollama,
    OpenAi,
}

impl ProviderKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama",
            Self::OpenAi => "OpenAI-compatible",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub enabled: bool,
    pub provider: ProviderKind,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    pub endpoint: String,
    pub model: String,
    pub context_tokens: usize,
    pub generation_tokens: usize,
    pub timeout_seconds: u64,
    pub max_calls: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: ProviderKind::default(),
            api_key: String::new(),
            endpoint: "http://127.0.0.1:11434".into(),
            model: String::new(),
            context_tokens: 8192,
            generation_tokens: 768,
            timeout_seconds: 180,
            max_calls: 16,
        }
    }
}

impl Config {
    pub fn build_provider(&self) -> Result<Arc<dyn Provider>, Error> {
        match self.provider {
            ProviderKind::Ollama => Ok(Arc::new(Ollama::new(&self.endpoint)?)),
            ProviderKind::OpenAi => Ok(Arc::new(OpenAi::new(&self.endpoint, &self.api_key)?)),
        }
    }

    pub fn set_provider(&mut self, provider: ProviderKind) {
        if self.provider != provider {
            self.provider = provider;
            self.endpoint = match provider {
                ProviderKind::Ollama => Self::default().endpoint,
                ProviderKind::OpenAi => "https://api.openai.com/v1".into(),
            };
            self.model.clear();
            self.api_key.clear();
        }
    }

    pub fn validate(&self) -> Result<(), Error> {
        if !(2048..=65536).contains(&self.context_tokens)
            || !(64..=8192).contains(&self.generation_tokens)
            || self.generation_tokens >= self.context_tokens / 2
            || !(5..=1800).contains(&self.timeout_seconds)
            || !(2..=128).contains(&self.max_calls)
        {
            return Err(Error::Config("limits are out of range".into()));
        }
        Ok(())
    }

    pub fn control(&self, cancel: Cancel) -> Control {
        Control {
            cancel,
            deadline: Instant::now() + Duration::from_secs(self.timeout_seconds),
        }
    }
}

#[derive(Clone, Default, Debug)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Clone)]
pub struct Control {
    pub cancel: Cancel,
    pub deadline: Instant,
}

impl Control {
    pub fn check(&self) -> Result<(), Error> {
        if self.cancel.cancelled() {
            Err(Error::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(Error::Timeout)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("AI configuration: {0}")]
    Config(String),
    #[error("AI request cancelled")]
    Cancelled,
    #[error("AI request timed out")]
    Timeout,
    #[error("AI context or output limit exceeded")]
    Limit,
    #[error("AI model does not support {0}")]
    Unsupported(&'static str),
    #[error("AI connection: {0}")]
    Transport(String),
    #[error("Invalid AI response: {0}")]
    Invalid(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Support {
    #[default]
    Unknown,
    No,
    Yes,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Capabilities {
    pub tools: Support,
    pub schema: Support,
    pub streaming: Support,
}

#[derive(Debug, Deserialize)]
pub struct Model {
    pub name: String,
    pub size: Option<u64>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
}

impl Message {
    pub fn new(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            content: text.into(),
            tool_name: None,
            tool_calls: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ToolCall {
    pub function: FunctionCall,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: Value,
}

pub struct Request<'a> {
    pub model: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [Value],
    pub schema: Option<&'a Value>,
    pub stream: bool,
    pub context_tokens: usize,
    pub generation_tokens: usize,
}

impl Request<'_> {
    pub fn check_budget(&self) -> Result<(), Error> {
        let bytes = serde_json::to_vec(&(self.messages, self.tools, self.schema))
            .map_err(|error| Error::Invalid(error.to_string()))?
            .len();
        let budget = self
            .context_tokens
            .saturating_sub(self.generation_tokens + 256);
        // Keep a byte ceiling in addition to the provider's context window.
        if bytes > budget.saturating_mul(2).min(128 * 1024) {
            return Err(Error::Limit);
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct Response {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub input_tokens: Option<usize>,
    pub output_tokens: Option<usize>,
}

pub trait Provider: Send + Sync {
    fn test(&self, control: &Control) -> Result<String, Error>;
    fn models(&self, control: &Control) -> Result<Vec<Model>, Error>;
    fn capabilities(&self, model: &str, control: &Control) -> Result<Capabilities, Error>;
    fn complete(
        &self,
        request: &Request<'_>,
        control: &Control,
        text: &mut dyn FnMut(&str),
    ) -> Result<Response, Error>;
}

pub fn structured<T: serde::de::DeserializeOwned>(response: &Response) -> Result<T, Error> {
    if !response.calls.is_empty() {
        return Err(Error::Invalid("unexpected tool call".into()));
    }
    serde_json::from_str(&response.text).map_err(|error| Error::Invalid(error.to_string()))
}
