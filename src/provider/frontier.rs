use crate::config::FrontierConfig;
use crate::provider::{
    AiProvider, CompletionRequest, CompletionResponse, Message, ProviderError, Role, TokenUsage,
    ToolCall, ToolDef,
};
use async_trait::async_trait;
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Map, Value};
use std::time::{Duration, Instant};

pub(crate) fn http_client(base_url: &str, timeout: Duration) -> Client {
    let mut builder = Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none());
    if let Ok(url) = reqwest::Url::parse(base_url) {
        let host = url.host_str().unwrap_or("");
        if host == "localhost" || host == "[::1]" || host == "::1" || host.starts_with("127.") {
            builder = builder.no_proxy();
        }
    }
    builder.build().unwrap_or_else(|_| Client::new())
}

fn network_error(provider: &str, error: reqwest::Error) -> ProviderError {
    if error.is_timeout() {
        ProviderError::Timeout
    } else {
        ProviderError::Http(format!(
            "{} request failed: {}",
            provider,
            error.without_url()
        ))
    }
}

pub(crate) async fn send_json(
    provider: &str,
    request: RequestBuilder,
) -> Result<Value, ProviderError> {
    let response = request
        .send()
        .await
        .map_err(|e| network_error(provider, e))?;
    let status = response.status();
    match status.as_u16() {
        401 | 403 => {
            return Err(ProviderError::Auth(format!(
                "{} rejected the credentials (HTTP {})",
                provider, status
            )))
        }
        429 => return Err(ProviderError::RateLimited),
        _ => {}
    }
    if !status.is_success() {
        return Err(ProviderError::Http(format!(
            "{} returned HTTP {}",
            provider, status
        )));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| network_error(provider, e))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| ProviderError::Parse(format!("Invalid {} JSON response: {}", provider, e)))
}

fn parse_error(message: impl Into<String>) -> ProviderError {
    ProviderError::Parse(message.into())
}

fn object_arguments(arguments: &Value) -> Value {
    match arguments {
        Value::String(s) => serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
        Value::Object(_) => arguments.clone(),
        _ => json!({}),
    }
}

fn count(value: &Value) -> u32 {
    value.as_u64().unwrap_or(0).min(u32::MAX as u64) as u32
}

fn usage(prompt: u32, completion: u32, total: &Value) -> TokenUsage {
    TokenUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: if total.is_u64() {
            count(total)
        } else {
            prompt.saturating_add(completion)
        },
    }
}

pub(crate) fn openai_request(req: &CompletionRequest, model: &str, openai: bool) -> Value {
    let messages: Vec<Value> = req
        .messages
        .iter()
        .map(|m| {
            let role = match m.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            let mut out = json!({"role": role, "content": m.content});
            if !m.tool_calls.is_empty() {
                out["tool_calls"] = Value::Array(
                    m.tool_calls
                        .iter()
                        .map(|c| {
                            let arguments = match &c.arguments {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            json!({
                                "id": c.id,
                                "type": "function",
                                "function": {"name": c.name, "arguments": arguments}
                            })
                        })
                        .collect(),
                );
            }
            if let Some(id) = &m.tool_call_id {
                out["tool_call_id"] = json!(id);
            }
            out
        })
        .collect();
    let mut body = json!({"model": model, "messages": messages, "stream": false});
    if !req.tools.is_empty() {
        body["tools"] = Value::Array(
            req.tools
                .iter()
                .map(|t: &ToolDef| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters
                        }
                    })
                })
                .collect(),
        );
    }
    if let Some(t) = req.temperature {
        body["temperature"] = json!(t);
    }
    if let Some(n) = req.max_tokens {
        body[if openai {
            "max_completion_tokens"
        } else {
            "max_tokens"
        }] = json!(n);
    }
    body
}

pub(crate) fn parse_openai(
    value: &Value,
    fallback_model: &str,
) -> Result<CompletionResponse, ProviderError> {
    let choice = value["choices"]
        .as_array()
        .and_then(|c| c.first())
        .ok_or_else(|| parse_error("Completion response has no choices"))?;
    let message = choice
        .get("message")
        .filter(|m| m.is_object())
        .ok_or_else(|| parse_error("Completion response has no message"))?;
    let truncated = choice["finish_reason"]
        .as_str()
        .map(|r| matches!(r.to_ascii_lowercase().as_str(), "length" | "max_tokens" | "max_output_tokens"))
        .unwrap_or(false);
    let mut content = match &message["content"] {
        Value::String(s) => s.clone(),
        Value::Null => message["refusal"].as_str().unwrap_or("").to_string(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => {
            return Err(parse_error(
                "Completion message content has an invalid type",
            ))
        }
    };
    // Some local servers place a completed tool call in a separate reasoning
    // field. Recover only an explicit tool-call object, never reasoning prose.
    if content.trim().is_empty()
        && !truncated
        && message["tool_calls"].as_array().map(|c| c.is_empty()).unwrap_or(true)
        && choice["tool_calls"].is_null()
    {
        for field in ["reasoning_content", "reasoning"] {
            if let Some(reasoning) = message[field].as_str() {
                let candidate = reasoning.trim();
                if let Ok(v) = serde_json::from_str::<Value>(candidate) {
                    if v.get("tool_call").map(Value::is_object).unwrap_or(false) {
                        content = candidate.to_string();
                        break;
                    }
                }
            }
        }
    }

    let mut tool_calls = Vec::new();
    let legacy;
    let calls = if message["tool_calls"].as_array().map(|c| !c.is_empty()).unwrap_or(!message["tool_calls"].is_null()) {
        &message["tool_calls"]
    } else if !choice["tool_calls"].is_null() {
        &choice["tool_calls"]
    } else if message["function_call"].is_object() {
        legacy = Value::Array(vec![message["function_call"].clone()]);
        &legacy
    } else {
        &Value::Null
    };
    if !calls.is_null() {
        let calls = calls
            .as_array()
            .ok_or_else(|| parse_error("Tool calls must be an array"))?;
        for (index, call) in calls.iter().enumerate() {
            let function = if call["function"].is_object() {
                &call["function"]
            } else {
                call
            };
            let name = function["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| parse_error("Tool call is missing its function name"))?;
            let raw = if function.get("arguments").is_some() {
                &function["arguments"]
            } else {
                &call["arguments"]
            };
            let arguments = match raw {
                Value::String(s) if s.trim().is_empty() => json!({}),
                Value::String(s) => match serde_json::from_str(s) {
                    Ok(v) => v,
                    // Keep the truncation signal so callers can report or retry it.
                    Err(_) if truncated => Value::Null,
                    Err(e) => return Err(parse_error(format!("Invalid tool call arguments: {}", e))),
                },
                Value::Null => json!({}),
                other => other.clone(),
            };
            tool_calls.push(ToolCall {
                id: call["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{}", index + 1)),
                name: name.to_string(),
                arguments,
            });
        }
    }
    let u = &value["usage"];
    Ok(CompletionResponse {
        model: value["model"]
            .as_str()
            .unwrap_or(fallback_model)
            .to_string(),
        content,
        tool_calls,
        usage: usage(
            count(&u["prompt_tokens"]),
            count(&u["completion_tokens"]),
            &u["total_tokens"],
        ),
        latency_ms: 0,
        finish_reason: choice["finish_reason"].as_str().map(str::to_string),
    })
}

fn push_turn(turns: &mut Vec<Value>, role: &str, field: &str, parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if let Some(last) = turns.last_mut() {
        if last["role"] == role {
            if let Some(existing) = last[field].as_array_mut() {
                existing.extend(parts);
                return;
            }
        }
    }
    let mut turn = Map::new();
    turn.insert("role".to_string(), json!(role));
    turn.insert(field.to_string(), Value::Array(parts));
    turns.push(Value::Object(turn));
}

fn system_text(messages: &[Message]) -> String {
    messages
        .iter()
        .filter(|m| m.role == Role::System && !m.content.is_empty())
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn anthropic_request(req: &CompletionRequest) -> Value {
    let mut turns = Vec::new();
    for m in &req.messages {
        let mut parts = Vec::new();
        match m.role {
            Role::System => continue,
            Role::Tool => {
                parts.push(json!({
                    "type": "tool_result",
                    "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                    "content": m.content
                }));
                push_turn(&mut turns, "user", "content", parts);
                continue;
            }
            Role::User | Role::Assistant => {
                if !m.content.is_empty() {
                    parts.push(json!({"type": "text", "text": m.content}));
                }
                for c in &m.tool_calls {
                    parts.push(json!({
                        "type": "tool_use",
                        "id": c.id,
                        "name": c.name,
                        "input": object_arguments(&c.arguments)
                    }));
                }
            }
        }
        let role = if m.role == Role::Assistant {
            "assistant"
        } else {
            "user"
        };
        push_turn(&mut turns, role, "content", parts);
    }
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens.unwrap_or(2048),
        "messages": turns
    });
    let system = system_text(&req.messages);
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    if let Some(t) = req.temperature {
        body["temperature"] = json!(t.clamp(0.0, 1.0));
    }
    if !req.tools.is_empty() {
        body["tools"] = Value::Array(
            req.tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.parameters
                    })
                })
                .collect(),
        );
    }
    body
}

fn parse_anthropic(value: &Value, fallback: &str) -> Result<CompletionResponse, ProviderError> {
    let blocks = value["content"]
        .as_array()
        .ok_or_else(|| parse_error("Anthropic response has no content array"))?;
    let mut content = String::new();
    let mut tool_calls = Vec::new();
    for block in blocks {
        match block["type"].as_str() {
            Some("text") => content.push_str(
                block["text"]
                    .as_str()
                    .ok_or_else(|| parse_error("Anthropic text block has no text"))?,
            ),
            Some("tool_use") => tool_calls.push(ToolCall {
                id: block["id"]
                    .as_str()
                    .ok_or_else(|| parse_error("Anthropic tool use has no id"))?
                    .to_string(),
                name: block["name"]
                    .as_str()
                    .ok_or_else(|| parse_error("Anthropic tool use has no name"))?
                    .to_string(),
                arguments: block.get("input").cloned().unwrap_or_else(|| json!({})),
            }),
            _ => {}
        }
    }
    let u = &value["usage"];
    let prompt = count(&u["input_tokens"])
        .saturating_add(count(&u["cache_creation_input_tokens"]))
        .saturating_add(count(&u["cache_read_input_tokens"]));
    Ok(CompletionResponse {
        model: value["model"].as_str().unwrap_or(fallback).to_string(),
        content,
        tool_calls,
        usage: usage(prompt, count(&u["output_tokens"]), &Value::Null),
        latency_ms: 0,
        finish_reason: value["stop_reason"].as_str().map(str::to_string),
    })
}

fn gemini_request(req: &CompletionRequest) -> Value {
    let mut turns = Vec::new();
    let mut names = std::collections::HashMap::new();
    for m in &req.messages {
        for c in &m.tool_calls {
            names.insert(c.id.clone(), c.name.clone());
        }
        let mut parts = Vec::new();
        match m.role {
            Role::System => continue,
            Role::Tool => {
                let id = m.tool_call_id.clone().unwrap_or_default();
                let name = names.get(&id).cloned().unwrap_or_else(|| id.clone());
                let response = match serde_json::from_str::<Value>(&m.content) {
                    Ok(v) if v.is_object() => v,
                    _ => json!({"content": m.content}),
                };
                parts.push(json!({"functionResponse": {"name": name, "response": response}}));
                push_turn(&mut turns, "user", "parts", parts);
                continue;
            }
            Role::User | Role::Assistant => {
                if !m.content.is_empty() {
                    parts.push(json!({"text": m.content}));
                }
                for c in &m.tool_calls {
                    parts.push(json!({
                        "functionCall": {"name": c.name, "args": object_arguments(&c.arguments)}
                    }));
                }
            }
        }
        let role = if m.role == Role::Assistant {
            "model"
        } else {
            "user"
        };
        push_turn(&mut turns, role, "parts", parts);
    }
    let mut body = json!({"contents": turns});
    let system = system_text(&req.messages);
    if !system.is_empty() {
        body["systemInstruction"] = json!({"parts": [{"text": system}]});
    }
    let mut generation = Map::new();
    if let Some(t) = req.temperature {
        generation.insert("temperature".to_string(), json!(t));
    }
    if let Some(n) = req.max_tokens {
        generation.insert("maxOutputTokens".to_string(), json!(n));
    }
    if !generation.is_empty() {
        body["generationConfig"] = Value::Object(generation);
    }
    if !req.tools.is_empty() {
        let declarations: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parametersJsonSchema": t.parameters
                })
            })
            .collect();
        body["tools"] = json!([{"functionDeclarations": declarations}]);
    }
    body
}

fn parse_gemini(value: &Value, fallback: &str) -> Result<CompletionResponse, ProviderError> {
    let candidate = value["candidates"]
        .as_array()
        .and_then(|c| c.first())
        .ok_or_else(|| {
            let reason = value["promptFeedback"]["blockReason"]
                .as_str()
                .unwrap_or("no candidates");
            parse_error(format!("Gemini response has no completion: {}", reason))
        })?;
    let mut content = String::new();
    let mut tool_calls = Vec::new();
    if let Some(parts) = candidate["content"]["parts"].as_array() {
        for part in parts {
            if part["thought"].as_bool() == Some(true) {
                continue;
            }
            if let Some(text) = part["text"].as_str() {
                content.push_str(text);
            }
            if let Some(call) = part.get("functionCall") {
                let name = call["name"]
                    .as_str()
                    .ok_or_else(|| parse_error("Gemini function call has no name"))?;
                tool_calls.push(ToolCall {
                    id: call["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_{}", tool_calls.len() + 1)),
                    name: name.to_string(),
                    arguments: call.get("args").cloned().unwrap_or_else(|| json!({})),
                });
            }
        }
    } else {
        return Err(parse_error(format!(
            "Gemini candidate has no content (finish reason: {})",
            candidate["finishReason"].as_str().unwrap_or("unknown")
        )));
    }
    let u = &value["usageMetadata"];
    let prompt = count(&u["promptTokenCount"]);
    let completion =
        count(&u["candidatesTokenCount"]).saturating_add(count(&u["thoughtsTokenCount"]));
    Ok(CompletionResponse {
        model: value["modelVersion"]
            .as_str()
            .unwrap_or(fallback)
            .to_string(),
        content,
        tool_calls,
        usage: usage(prompt, completion, &u["totalTokenCount"]),
        latency_ms: 0,
        finish_reason: candidate["finishReason"].as_str().map(str::to_string),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    OpenAI,
    Anthropic,
    Xai,
    Gemini,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::OpenAI => "openai",
            Kind::Anthropic => "anthropic",
            Kind::Xai => "xai",
            Kind::Gemini => "gemini",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Kind::OpenAI => "OpenAI",
            Kind::Anthropic => "Anthropic",
            Kind::Xai => "xAI",
            Kind::Gemini => "Gemini",
        }
    }
}

struct Adapter {
    kind: Kind,
    client: Client,
    api_key: String,
    base_url: String,
}

impl Adapter {
    fn new(kind: Kind, key: Option<&crate::config::SecretString>) -> Self {
        let (default, env) = match kind {
            Kind::OpenAI => ("https://api.openai.com/v1", "OPENAI_BASE_URL"),
            Kind::Anthropic => ("https://api.anthropic.com/v1", "ANTHROPIC_BASE_URL"),
            Kind::Xai => ("https://api.x.ai/v1", "XAI_BASE_URL"),
            Kind::Gemini => (
                "https://generativelanguage.googleapis.com/v1beta",
                "GEMINI_BASE_URL",
            ),
        };
        let base_url = std::env::var(env)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default.to_string());
        let mut adapter = Self {
            kind,
            client: Client::new(),
            api_key: key.map(|s| s.expose().to_string()).unwrap_or_default(),
            base_url: String::new(),
        };
        adapter.set_base_url(&base_url);
        adapter
    }

    fn set_base_url(&mut self, base_url: &str) {
        self.base_url = base_url.trim_end_matches('/').to_string();
        self.client = http_client(&self.base_url, Duration::from_secs(120));
    }

    fn authorize(&self, request: RequestBuilder) -> Result<RequestBuilder, ProviderError> {
        if self.api_key.trim().is_empty() {
            return Err(ProviderError::Auth(format!(
                "{} API Key missing",
                self.kind.label()
            )));
        }
        Ok(match self.kind {
            Kind::OpenAI | Kind::Xai => request.bearer_auth(&self.api_key),
            Kind::Anthropic => request
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", "2023-06-01"),
            Kind::Gemini => request.header("x-goog-api-key", &self.api_key),
        })
    }

    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, ProviderError> {
        if self.api_key.trim().is_empty() {
            return Err(ProviderError::Auth(format!(
                "{} API Key missing",
                self.kind.label()
            )));
        }
        let start = Instant::now();
        let (url, body) = match self.kind {
            Kind::OpenAI => (
                format!("{}/chat/completions", self.base_url),
                openai_request(req, &req.model, true),
            ),
            Kind::Xai => (
                format!("{}/chat/completions", self.base_url),
                openai_request(req, &req.model, false),
            ),
            Kind::Anthropic => (
                format!("{}/messages", self.base_url),
                anthropic_request(req),
            ),
            Kind::Gemini => {
                let model = req.model.strip_prefix("models/").unwrap_or(&req.model);
                if model.is_empty()
                    || !model
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                {
                    return Err(ProviderError::Other(
                        "Invalid Gemini model name".to_string(),
                    ));
                }
                (
                    format!("{}/models/{}:generateContent", self.base_url, model),
                    gemini_request(req),
                )
            }
        };
        let request = self.authorize(self.client.post(url))?.json(&body);
        let value = send_json(self.kind.label(), request).await?;
        let mut response = match self.kind {
            Kind::OpenAI | Kind::Xai => parse_openai(&value, &req.model)?,
            Kind::Anthropic => parse_anthropic(&value, &req.model)?,
            Kind::Gemini => parse_gemini(&value, &req.model)?,
        };
        response.latency_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        Ok(response)
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let mut models = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            let mut request =
                self.authorize(self.client.get(format!("{}/models", self.base_url)))?;
            if let Some(c) = &cursor {
                let key = if self.kind == Kind::Gemini {
                    "pageToken"
                } else {
                    "after_id"
                };
                request = request.query(&[(key, c.as_str())]);
            }
            let value = send_json(self.kind.label(), request).await?;
            let (array, field) = if self.kind == Kind::Gemini {
                ("models", "name")
            } else {
                ("data", "id")
            };
            let items = value[array].as_array().ok_or_else(|| {
                parse_error(format!(
                    "{} model list is missing '{}'",
                    self.kind.label(),
                    array
                ))
            })?;
            for item in items {
                let id = item[field]
                    .as_str()
                    .ok_or_else(|| parse_error("Model entry is missing its identifier"))?;
                let id = if self.kind == Kind::Gemini {
                    id.strip_prefix("models/").unwrap_or(id)
                } else {
                    id
                };
                models.push(id.to_string());
            }
            let next = match self.kind {
                Kind::Gemini => value["nextPageToken"].as_str(),
                Kind::Anthropic if value["has_more"].as_bool() == Some(true) => {
                    Some(value["last_id"].as_str().ok_or_else(|| {
                        parse_error("Anthropic model list is missing its pagination cursor")
                    })?)
                }
                _ => None,
            }
            .filter(|s| !s.is_empty())
            .map(str::to_string);
            match next {
                Some(n) => {
                    if !seen.insert(n.clone()) {
                        return Err(parse_error("Model list repeated a pagination cursor"));
                    }
                    cursor = Some(n);
                }
                None => break,
            }
        }
        Ok(models)
    }
}

macro_rules! frontier_provider {
    ($name:ident, $kind:ident, $key:ident) => {
        pub struct $name {
            adapter: Adapter,
        }

        impl $name {
            pub fn new(config: &FrontierConfig) -> Self {
                Self {
                    adapter: Adapter::new(Kind::$kind, config.$key.as_ref()),
                }
            }

            /// Overrides the API base URL, including its version prefix (for example /v1).
            pub fn with_base_url(mut self, base_url: impl AsRef<str>) -> Self {
                self.adapter.set_base_url(base_url.as_ref());
                self
            }
        }

        #[async_trait]
        impl AiProvider for $name {
            fn name(&self) -> &str {
                self.adapter.kind.name()
            }

            async fn complete(
                &self,
                req: &CompletionRequest,
            ) -> Result<CompletionResponse, ProviderError> {
                self.adapter.complete(req).await
            }

            async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
                self.adapter.list_models().await
            }
        }
    };
}

frontier_provider!(OpenAIProvider, OpenAI, openai_key);
frontier_provider!(AnthropicProvider, Anthropic, anthropic_key);
frontier_provider!(XaiProvider, Xai, xai_key);
frontier_provider!(GeminiProvider, Gemini, gemini_key);

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    #[derive(Debug)]
    struct Captured {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: Value,
    }

    struct MockServer {
        url: String,
        handle: std::thread::JoinHandle<Vec<Captured>>,
    }

    impl MockServer {
        fn start(responses: Vec<(u16, String)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let handle = std::thread::spawn(move || {
                let mut captured = Vec::new();
                for (status, body) in responses {
                    let deadline = Instant::now() + Duration::from_secs(10);
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((s, _)) => break s,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                if Instant::now() > deadline {
                                    panic!("Timed out waiting for a test HTTP request");
                                }
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(e) => panic!("Mock server accept failed: {}", e),
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    reader.read_line(&mut first).unwrap();
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let mut headers = HashMap::new();
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if line == "\r\n" || line.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }
                    let len = headers
                        .get("content-length")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    let mut data = vec![0; len];
                    reader.read_exact(&mut data).unwrap();
                    let parsed = if data.is_empty() {
                        Value::Null
                    } else {
                        serde_json::from_slice(&data).unwrap()
                    };
                    captured.push(Captured {
                        method,
                        path,
                        headers,
                        body: parsed,
                    });
                    write!(
                        stream,
                        "HTTP/1.1 {} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        status,
                        body.len(),
                        body
                    )
                    .unwrap();
                    stream.flush().unwrap();
                }
                captured
            });
            Self { url, handle }
        }

        fn json(status: u16, body: Value) -> Self {
            Self::start(vec![(status, body.to_string())])
        }

        fn finish(self) -> Vec<Captured> {
            self.handle.join().unwrap()
        }
    }

    fn setup_mock_config() -> FrontierConfig {
        FrontierConfig {
            openai_key: Some(crate::config::SecretString::new("test-openai")),
            anthropic_key: Some(crate::config::SecretString::new("test-anthropic")),
            xai_key: Some(crate::config::SecretString::new("test-xai")),
            gemini_key: Some(crate::config::SecretString::new("test-gemini")),
            default_provider: "openai".to_string(),
        }
    }

    fn setup_mock_empty_keys() -> FrontierConfig {
        FrontierConfig {
            openai_key: Some(crate::config::SecretString::new("")),
            anthropic_key: Some(crate::config::SecretString::new("")),
            xai_key: Some(crate::config::SecretString::new("")),
            gemini_key: Some(crate::config::SecretString::new("")),
            default_provider: "openai".to_string(),
        }
    }

    fn request() -> CompletionRequest {
        CompletionRequest {
            model: "test-model".to_string(),
            messages: vec![
                Message::system("System instructions"),
                Message::user("Hello"),
            ],
            tools: vec![ToolDef {
                name: "read_file".to_string(),
                description: "Read a file".to_string(),
                parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            }],
            temperature: Some(0.2),
            max_tokens: Some(100),
        }
    }

    fn completion(kind: &str, text: &str) -> Value {
        match kind {
            "anthropic" => json!({
                "model": "test-model",
                "content": [
                    {"type": "text", "text": text},
                    {"type": "tool_use", "id": "call_1", "name": "read_file", "input": {"path": "a.rs"}}
                ],
                "usage": {"input_tokens": 3, "output_tokens": 4}
            }),
            "gemini" => json!({
                "modelVersion": "test-model",
                "candidates": [{"content": {"role": "model", "parts": [
                    {"text": text},
                    {"functionCall": {"name": "read_file", "args": {"path": "a.rs"}}}
                ]}}],
                "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 4, "totalTokenCount": 7}
            }),
            _ => json!({
                "model": "test-model",
                "choices": [{"message": {
                    "role": "assistant",
                    "content": text,
                    "tool_calls": [{"id": "call_1", "type": "function",
                        "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}}]
                }}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7}
            }),
        }
    }

    fn provider(kind: &str, config: &FrontierConfig, url: &str) -> Box<dyn AiProvider> {
        match kind {
            "openai" => Box::new(OpenAIProvider::new(config).with_base_url(url)),
            "anthropic" => Box::new(AnthropicProvider::new(config).with_base_url(url)),
            "xai" => Box::new(XaiProvider::new(config).with_base_url(url)),
            "gemini" => Box::new(GeminiProvider::new(config).with_base_url(url)),
            _ => panic!("unknown provider"),
        }
    }

    async fn check_success(kind: &str, label: &str) {
        let text = format!("Response from {}", label);
        let server = MockServer::json(200, completion(kind, &text));
        let p = provider(kind, &setup_mock_config(), &server.url);
        let response = p.complete(&request()).await.unwrap();
        assert_eq!(response.content, text);
        assert_eq!(response.model, "test-model");
        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].name, "read_file");
        assert_eq!(response.tool_calls[0].arguments, json!({"path": "a.rs"}));
        assert_eq!(response.usage.total_tokens, 7);
        let captured = server.finish();
        let c = &captured[0];
        assert_eq!(c.method, "POST");
        match kind {
            "anthropic" => {
                assert_eq!(c.path, "/v1/messages");
                assert_eq!(c.headers["x-api-key"], "test-anthropic");
                assert_eq!(c.headers["anthropic-version"], "2023-06-01");
                assert_eq!(c.body["system"], "System instructions");
                assert_eq!(c.body["messages"][0]["role"], "user");
                assert_eq!(c.body["tools"][0]["name"], "read_file");
            }
            "gemini" => {
                assert_eq!(c.path, "/v1/models/test-model:generateContent");
                assert_eq!(c.headers["x-goog-api-key"], "test-gemini");
                assert_eq!(
                    c.body["systemInstruction"]["parts"][0]["text"],
                    "System instructions"
                );
                assert_eq!(c.body["generationConfig"]["maxOutputTokens"], 100);
            }
            _ => {
                assert_eq!(c.path, "/v1/chat/completions");
                assert_eq!(c.headers["authorization"], format!("Bearer test-{}", kind));
                assert_eq!(c.body["messages"][1]["content"], "Hello");
                assert_eq!(c.body["tools"][0]["function"]["name"], "read_file");
            }
        }
    }

    async fn check_auth(kind: &str, label: &str) {
        let p = provider(kind, &setup_mock_empty_keys(), "http://127.0.0.1:1/v1");
        match p.complete(&request()).await.unwrap_err() {
            ProviderError::Auth(msg) => {
                assert!(msg.contains(&format!("{} API Key missing", label)))
            }
            e => panic!("Expected Auth error, got {:?}", e),
        }
    }

    async fn check_models(kind: &str, model: &str) {
        let body = if kind == "gemini" {
            json!({"models": [{"name": format!("models/{}", model)}]})
        } else {
            json!({"data": [{"id": model}]})
        };
        let server = MockServer::json(200, body);
        let p = provider(kind, &setup_mock_config(), &server.url);
        let models = p.list_models().await.unwrap();
        assert!(models.contains(&model.to_string()));
        let captured = server.finish();
        assert_eq!(captured[0].method, "GET");
        assert_eq!(captured[0].path, "/v1/models");
    }

    #[tokio::test]
    async fn test_openai_provider_success() {
        check_success("openai", "OpenAI").await;
    }
    #[tokio::test]
    async fn test_openai_provider_auth_failure() {
        check_auth("openai", "OpenAI").await;
    }
    #[tokio::test]
    async fn test_openai_list_models() {
        check_models("openai", "gpt-4o").await;
    }
    #[tokio::test]
    async fn test_anthropic_provider_success() {
        check_success("anthropic", "Anthropic").await;
    }
    #[tokio::test]
    async fn test_anthropic_provider_auth_failure() {
        check_auth("anthropic", "Anthropic").await;
    }
    #[tokio::test]
    async fn test_anthropic_list_models() {
        check_models("anthropic", "claude-3-opus").await;
    }
    #[tokio::test]
    async fn test_xai_provider_success() {
        check_success("xai", "xAI").await;
    }
    #[tokio::test]
    async fn test_xai_provider_auth_failure() {
        check_auth("xai", "xAI").await;
    }
    #[tokio::test]
    async fn test_xai_list_models() {
        check_models("xai", "grok-test-model").await;
    }
    #[tokio::test]
    async fn test_gemini_provider_success() {
        check_success("gemini", "Gemini").await;
    }
    #[tokio::test]
    async fn test_gemini_provider_auth_failure() {
        check_auth("gemini", "Gemini").await;
    }
    #[tokio::test]
    async fn test_gemini_list_models() {
        check_models("gemini", "gemini-2.5-pro").await;
    }

    #[tokio::test]
    async fn test_frontier_http_errors_and_invalid_json() {
        for kind in ["openai", "anthropic", "xai", "gemini"] {
            for status in [401, 429, 500, 200] {
                let server = MockServer::start(vec![(status, "not json".to_string())]);
                let p = provider(kind, &setup_mock_config(), &server.url);
                let error = p.complete(&request()).await.unwrap_err();
                match (status, error) {
                    (401, ProviderError::Auth(_))
                    | (429, ProviderError::RateLimited)
                    | (500, ProviderError::Http(_))
                    | (200, ProviderError::Parse(_)) => {}
                    (_, e) => panic!("Unexpected {} error for HTTP {}: {:?}", kind, status, e),
                }
                server.finish();
            }
        }
    }

    #[test]
    fn test_tool_results_are_translated_for_each_provider() {
        let mut req = request();
        req.messages.push(Message::assistant(
            "",
            vec![ToolCall {
                id: "call_1".to_string(),
                name: "read_file".to_string(),
                arguments: json!({"path": "a.rs"}),
            }],
        ));
        req.messages.push(Message::tool(
            Role::Tool,
            "file contents",
            Some("call_1".to_string()),
        ));
        let openai = openai_request(&req, &req.model, true);
        assert_eq!(
            openai["messages"][2]["tool_calls"][0]["function"]["name"],
            "read_file"
        );
        assert_eq!(openai["messages"][3]["tool_call_id"], "call_1");
        let anthropic = anthropic_request(&req);
        assert_eq!(anthropic["messages"][1]["content"][0]["type"], "tool_use");
        assert_eq!(
            anthropic["messages"][2]["content"][0]["tool_use_id"],
            "call_1"
        );
        let gemini = gemini_request(&req);
        assert_eq!(
            gemini["contents"][2]["parts"][0]["functionResponse"]["name"],
            "read_file"
        );
    }
}
