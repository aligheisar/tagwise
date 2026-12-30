use std::{
    sync::mpsc::{self, Receiver},
    thread::{self, JoinHandle},
};

use anyhow::{Result, ensure};
use tagwise_review::{self as assistant, Activity};

use crate::{AiConfig, App, Cancel, Model, Outcome, ProviderKind, ToolActivity, Turn, Version};

pub enum AssistantEvent {
    Text(String),
    Tool(ToolActivity),
    Done(Result<Outcome>),
}

pub struct ModelDiscovery {
    pub cancel: Cancel,
    pub worker: JoinHandle<Result<(String, Vec<Model>)>>,
}

impl App {
    pub fn ai_config(&self) -> Result<AiConfig> {
        assistant::load_config(&self.conn)
    }

    pub fn save_ai_config(&self, config: &AiConfig) -> Result<()> {
        assistant::save_config(&self.conn, config)
    }

    pub fn conversation(&self, batch: &str, turn: Option<i64>, limit: usize) -> Result<Vec<Turn>> {
        Ok(tagwise_database::review_store::conversation(
            &self.conn, batch, turn, limit,
        )?)
    }

    pub fn clear_conversation(&mut self, batch: &str, version: Version) -> Result<Version> {
        Ok(tagwise_database::review_store::clear_conversation(
            &mut self.conn,
            batch,
            version,
        )?)
    }

    pub fn start_assistant_turn(
        &self,
        batch: String,
        version: Version,
        instruction: String,
        focus: Option<String>,
    ) -> Result<(Cancel, Receiver<AssistantEvent>)> {
        ensure!(instruction.len() <= 4096, "Instruction is too long");
        let config = self.ai_config()?;
        let provider = config.build_provider()?;
        let cancel = Cancel::default();
        let control = config.control(cancel.clone());
        let database = self.worker_database()?;
        let (send, receive) = mpsc::sync_channel(64);
        thread::Builder::new()
            .name("tagwise-review-ai".into())
            .spawn(move || {
                let result = (|| {
                    let mut conn = tagwise_database::open(database)?;
                    let input = assistant::Input {
                        batch: &batch,
                        version,
                        instruction: &instruction,
                        focus: focus.as_deref(),
                    };
                    assistant::run_with_activity(
                        &mut conn,
                        provider.as_ref(),
                        &config,
                        input,
                        &control,
                        |event| match event {
                            Activity::Text(text) => {
                                let _ = send.try_send(AssistantEvent::Text(
                                    text.chars().take(4000).collect(),
                                ));
                            }
                            Activity::Tool(tool) => {
                                let _ = send.send(AssistantEvent::Tool(tool));
                            }
                        },
                    )
                })();
                let _ = send.send(AssistantEvent::Done(result));
            })?;
        Ok((cancel, receive))
    }
}

impl ModelDiscovery {
    pub fn start(config: &AiConfig) -> Result<Self> {
        let provider = config.build_provider()?;
        let kind = config.provider;
        let cancel = Cancel::default();
        let control = config.control(cancel.clone());
        let worker = thread::Builder::new()
            .name("tagwise-ai-check".into())
            .spawn(move || {
                let label = if kind == ProviderKind::Ollama {
                    format!("Ollama {}", provider.test(&control)?)
                } else {
                    kind.label().into()
                };
                Ok((label, provider.models(&control)?))
            })?;
        Ok(Self { cancel, worker })
    }
}

/// Changing the endpoint clears credentials saved for the previous address.
pub fn set_ai_endpoint(config: &mut AiConfig, endpoint: &str) {
    if config.endpoint != endpoint {
        config.endpoint = endpoint.into();
        config.api_key.clear();
    }
}
