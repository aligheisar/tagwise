use crate::http::{self, MAX_BODY, invalid, read, run, send, transport};
use crate::{Capabilities, Control, Error, Model, Provider, Request, Response, Support, ToolCall};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::IpAddr;

pub struct Ollama {
    base: Url,
    client: Client,
}

impl Ollama {
    pub fn new(endpoint: &str) -> Result<Self, Error> {
        let mut base = Url::parse(endpoint).map_err(|error| Error::Config(error.to_string()))?;
        let loopback = match base.host() {
            Some(url_host) => {
                let host = url_host.to_string();
                host == "localhost"
                    || host
                        .trim_matches(['[', ']'])
                        .parse::<IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            }
            None => false,
        };
        if !loopback
            || base.scheme() != "http"
            || !base.username().is_empty()
            || base.password().is_some()
            || base.path() != "/"
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(Error::Config(
                "use a loopback HTTP address such as http://127.0.0.1:11434".into(),
            ));
        }
        if base.host_str() == Some("localhost") {
            base.set_host(Some("127.0.0.1"))
                .map_err(|error| Error::Config(error.to_string()))?;
        }
        let client = http::client()?;
        Ok(Self { base, client })
    }

    fn url(&self, path: &str) -> Url {
        self.base.join(path).expect("static endpoint path")
    }
}

fn local_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.to_ascii_lowercase().contains("cloud")
        && !name.contains("://")
}

fn remote(details: &Value) -> bool {
    ["remote_model", "remote_host", "remote_url"]
        .iter()
        .any(|key| {
            details
                .get(key)
                .is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
        })
}

impl Provider for Ollama {
    fn test(&self, control: &Control) -> Result<String, Error> {
        let data = run(control, read(self.client.get(self.url("api/version"))))?;
        data["version"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::Invalid("missing server version".into()))
    }

    fn models(&self, control: &Control) -> Result<Vec<Model>, Error> {
        let data = run(control, read(self.client.get(self.url("api/tags"))))?;
        let models = data["models"]
            .as_array()
            .ok_or_else(|| Error::Invalid("missing model list".into()))?;
        models
            .iter()
            .filter(|model| !remote(model) && model["name"].as_str().is_some_and(local_name))
            .cloned()
            .map(|model| serde_json::from_value(model).map_err(invalid))
            .collect()
    }

    fn capabilities(&self, model: &str, control: &Control) -> Result<Capabilities, Error> {
        if !local_name(model) || !self.models(control)?.iter().any(|item| item.name == model) {
            return Err(Error::Config(
                "select an installed local model by its full name".into(),
            ));
        }
        let data = run(
            control,
            read(
                self.client
                    .post(self.url("api/show"))
                    .json(&json!({"model": model})),
            ),
        )?;
        if remote(&data)
            || !data["details"]["format"]
                .as_str()
                .is_some_and(|format| !format.is_empty())
        {
            return Err(Error::Config(
                "cannot verify that this model is local".into(),
            ));
        }
        let messages = [crate::Message::new(
            crate::Role::User,
            "Return an object with ok set to true.",
        )];
        let shape =
            json!({"type":"object","required":["ok"],"properties":{"ok":{"type":"boolean"}}});
        let probe = self.complete(
            &Request {
                model,
                messages: &messages,
                tools: &[],
                schema: Some(&shape),
                stream: false,
                context_tokens: 2048,
                generation_tokens: 64,
            },
            control,
            &mut |_| {},
        );
        control.check()?;
        let schema = match probe {
            Ok(reply)
                if crate::structured::<Value>(&reply).is_ok_and(|value| value["ok"] == true) =>
            {
                Support::Yes
            }
            Ok(_) | Err(Error::Invalid(_)) => Support::No,
            Err(_) => Support::Unknown,
        };
        Ok(Capabilities {
            tools: match data["capabilities"].as_array() {
                Some(values) if values.iter().any(|value| value == "tools") => Support::Yes,
                Some(_) => Support::No,
                None => Support::Unknown,
            },
            schema,
            streaming: Support::Yes,
        })
    }

    fn complete(
        &self,
        request: &Request<'_>,
        control: &Control,
        text: &mut dyn FnMut(&str),
    ) -> Result<Response, Error> {
        request.check_budget()?;
        if !local_name(request.model) {
            return Err(Error::Config("select a local model".into()));
        }
        let mut body = json!({
            "model": request.model, "messages": request.messages, "stream": request.stream,
            "options": {"num_ctx": request.context_tokens, "num_predict": request.generation_tokens, "temperature": 0}
        });
        if !request.tools.is_empty() {
            body["tools"] = json!(request.tools);
        }
        if let Some(schema) = request.schema {
            body["format"] = schema.clone();
        }
        run(control, async {
            let mut http = send(self.client.post(self.url("api/chat")).json(&body)).await?;
            let mut bytes = Vec::new();
            let mut total = 0;
            let mut result = Response::default();
            let mut done = false;
            while let Some(chunk) = http.chunk().await.map_err(transport)? {
                total += chunk.len();
                if total > MAX_BODY {
                    return Err(Error::Limit);
                }
                bytes.extend_from_slice(&chunk);
                if request.stream {
                    let mut consumed = 0;
                    while let Some(index) = bytes[consumed..].iter().position(|byte| *byte == b'\n')
                    {
                        let end = consumed + index;
                        if end > consumed {
                            done |= append(&bytes[consumed..end], &mut result, text)?;
                        }
                        consumed = end + 1;
                    }
                    bytes.drain(..consumed);
                }
            }
            if !bytes.iter().all(u8::is_ascii_whitespace) {
                done |= append(&bytes, &mut result, text)?;
            }
            if !done {
                return Err(Error::Invalid("incomplete chat response".into()));
            }
            Ok(result)
        })
    }
}

#[derive(Deserialize)]
struct Packet {
    done: Option<bool>,
    done_reason: Option<String>,
    error: Option<String>,
    message: Option<PacketMessage>,
    prompt_eval_count: Option<usize>,
    eval_count: Option<usize>,
}

#[derive(Deserialize)]
struct PacketMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCall>>,
}

fn append(bytes: &[u8], result: &mut Response, text: &mut dyn FnMut(&str)) -> Result<bool, Error> {
    let packet: Packet = serde_json::from_slice(bytes).map_err(invalid)?;
    if packet.error.is_some() {
        return Err(Error::Invalid("server reported a generation error".into()));
    }
    if packet.done_reason.as_deref() == Some("length") {
        return Err(Error::Limit);
    }
    if let Some(message) = packet.message {
        if !message.content.is_empty() {
            text(&message.content);
            result.text.push_str(&message.content);
        }
        result.calls.extend(message.tool_calls.unwrap_or_default());
    }
    result.input_tokens = packet.prompt_eval_count.or(result.input_tokens);
    result.output_tokens = packet.eval_count.or(result.output_tokens);
    Ok(packet.done.unwrap_or(false))
}
