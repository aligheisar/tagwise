use crate::{
    Capabilities, Control, Error, Message, Model, Provider, Request, Response, Role, Support, http,
};
use reqwest::{Client, Url, header::HeaderValue};
use serde::Deserialize;
use serde_json::json;
use std::net::IpAddr;

pub struct OpenAi {
    base: Url,
    client: Client,
    authorization: Option<HeaderValue>,
}

impl OpenAi {
    pub fn new(endpoint: &str, api_key: &str) -> Result<Self, Error> {
        let mut base =
            Url::parse(endpoint).map_err(|_| Error::Config("invalid API base URL".into()))?;
        let local = base.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        if !(base.scheme() == "https" || base.scheme() == "http" && local)
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(Error::Config("use an HTTPS API base URL or a loopback HTTP address, with credentials entered separately".into()));
        }
        if base.scheme() == "http" && base.host_str() == Some("localhost") {
            base.set_host(Some("127.0.0.1"))
                .map_err(|_| Error::Config("invalid local API address".into()))?;
        }
        if !base.path().ends_with('/') {
            base.path_segments_mut()
                .map_err(|_| Error::Config("invalid API path".into()))?
                .push("");
        }
        let authorization = if api_key.is_empty() {
            None
        } else {
            if api_key.bytes().any(|byte| !byte.is_ascii_graphic()) {
                return Err(Error::Config("invalid API key characters".into()));
            }
            let mut value = HeaderValue::from_str(&format!("Bearer {api_key}"))
                .map_err(|_| Error::Config("invalid API key characters".into()))?;
            value.set_sensitive(true);
            Some(value)
        };
        Ok(Self {
            base,
            client: http::client()?,
            authorization,
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut request = self
            .client
            .request(method, self.base.join(path).expect("static endpoint path"));
        if let Some(value) = &self.authorization {
            request = request.header(reqwest::header::AUTHORIZATION, value.clone());
        }
        request
    }
}

#[derive(Deserialize)]
struct Catalog {
    data: Vec<ModelEntry>,
}
#[derive(Deserialize)]
struct ModelEntry {
    id: String,
}

#[derive(Deserialize)]
struct Completion {
    choices: Vec<Choice>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Choice {
    finish_reason: Option<String>,
    message: ChoiceMessage,
}

#[derive(Deserialize)]
struct ChoiceMessage {
    content: Option<String>,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: Option<usize>,
    completion_tokens: Option<usize>,
}

impl Provider for OpenAi {
    fn test(&self, control: &Control) -> Result<String, Error> {
        self.models(control)?;
        Ok("OpenAI-compatible API".into())
    }

    fn models(&self, control: &Control) -> Result<Vec<Model>, Error> {
        let data = http::run(
            control,
            http::read(self.request(reqwest::Method::GET, "models")),
        )?;
        let models: Catalog = serde_json::from_value(data)
            .map_err(|_| Error::Invalid("invalid model list".into()))?;
        Ok(models
            .data
            .into_iter()
            .map(|model| Model {
                name: model.id,
                size: None,
            })
            .collect())
    }

    fn capabilities(&self, model: &str, control: &Control) -> Result<Capabilities, Error> {
        control.check()?;
        if model.trim().is_empty() || model.len() > 256 || model.chars().any(char::is_control) {
            return Err(Error::Config("select a chat model".into()));
        }
        // The review assistant can use its structured action envelope with compatible APIs.
        Ok(Capabilities {
            tools: Support::No,
            schema: Support::Unknown,
            streaming: Support::No,
        })
    }

    fn complete(
        &self,
        request: &Request<'_>,
        control: &Control,
        text: &mut dyn FnMut(&str),
    ) -> Result<Response, Error> {
        self.capabilities(request.model, control)?;
        request.check_budget()?;
        if !request.tools.is_empty() {
            return Err(Error::Unsupported("native tool calls"));
        }
        let mut messages = request.messages.to_vec();
        if let Some(schema) = request.schema {
            let rule = format!("Return a JSON object matching this schema: {schema}");
            if let Some(first) = messages
                .first_mut()
                .filter(|message| matches!(message.role, Role::System))
            {
                first.content.push('\n');
                first.content.push_str(&rule);
            } else {
                messages.insert(0, Message::new(Role::System, rule));
            }
        }
        let mut body = json!({"model":request.model,"messages":messages,"stream":false});
        let token_limit = if self.base.host_str() == Some("api.openai.com") {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body[token_limit] = json!(request.generation_tokens);
        if request.schema.is_some() {
            body["response_format"] = json!({"type":"json_object"});
        }
        let data = http::run(
            control,
            http::read(
                self.request(reqwest::Method::POST, "chat/completions")
                    .json(&body),
            ),
        )?;
        let response: Completion = serde_json::from_value(data)
            .map_err(|_| Error::Invalid("invalid chat completion".into()))?;
        let choice = response
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| Error::Invalid("empty chat completion".into()))?;
        if choice.finish_reason.as_deref() == Some("length") {
            return Err(Error::Limit);
        }
        if choice.finish_reason.as_deref() != Some("stop") {
            return Err(Error::Invalid(
                "chat completion did not finish normally".into(),
            ));
        }
        let content = choice
            .message
            .content
            .ok_or_else(|| Error::Invalid("missing chat response text".into()))?;
        text(&content);
        Ok(Response {
            text: content,
            input_tokens: response
                .usage
                .as_ref()
                .and_then(|usage| usage.prompt_tokens),
            output_tokens: response.usage.and_then(|usage| usage.completion_tokens),
            ..Response::default()
        })
    }
}
