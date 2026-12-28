use crate::config::LocalModelConfig;
use async_trait::async_trait;
use reqwest::Client;
use std::time::{Duration, Instant};

use super::frontier::{http_client, openai_request, parse_openai, send_json};
use super::{AiProvider, CompletionRequest, CompletionResponse, ProviderError};

/// A provider adapter for local AI endpoints like Ollama or LM Studio,
/// adhering to the OpenAI API specification (/v1/chat/completions).
pub struct LocalOpenAiProvider {
    client: Client,
    base_url: String,
    model: String,
}

impl LocalOpenAiProvider {
    /// Creates a new provider instance.
    pub fn new(config: &LocalModelConfig) -> Self {
        Self {
            client: http_client(
                &config.base_url,
                Duration::from_secs(config.timeout_secs.max(1)),
            ),
            base_url: config.base_url.clone(),
            model: config.model.clone(),
        }
    }

    /// Accepts either a server root or a base URL already ending in /v1.
    fn get_endpoint(&self, path: &str) -> String {
        let base = self.base_url.trim_end_matches('/');
        let path = path.trim_start_matches('/');
        if base.ends_with("/v1") {
            let suffix = path.strip_prefix("v1/").unwrap_or(path);
            format!("{}/{}", base, suffix)
        } else {
            format!("{}/{}", base, path)
        }
    }
}

#[async_trait]
impl AiProvider for LocalOpenAiProvider {
    fn name(&self) -> &str {
        "local_openai"
    }

    /// Lists models by calling the /v1/models endpoint.
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let url = self.get_endpoint("v1/models");
        let value = send_json("Local provider", self.client.get(&url)).await?;
        let data = value["data"].as_array().ok_or_else(|| {
            ProviderError::Parse("Local model list is missing 'data'".to_string())
        })?;
        data.iter()
            .map(|item| {
                item["id"].as_str().map(str::to_string).ok_or_else(|| {
                    ProviderError::Parse("Local model entry is missing its id".to_string())
                })
            })
            .collect()
    }

    /// Sends a completion request to the local AI endpoint.
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, ProviderError> {
        let start = Instant::now();
        let url = self.get_endpoint("v1/chat/completions");
        // The configured local model remains authoritative, as in earlier phases.
        let body = openai_request(req, &self.model, false);
        let value = send_json("Local provider", self.client.post(&url).json(&body)).await?;
        let mut response = parse_openai(&value, &self.model)?;
        response.latency_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{Message, Role, ToolDef};
    use serde_json::{json, Value};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn setup_mock_provider(base_url: &str) -> LocalOpenAiProvider {
        LocalOpenAiProvider::new(&LocalModelConfig {
            base_url: base_url.to_string(),
            model: "test-model".to_string(),
            timeout_secs: 10,
        })
    }

    fn serve(status: u16, response: Value) -> (String, std::thread::JoinHandle<(String, Value)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "Timed out waiting for local test request"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{}", e),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut len = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        len = v.trim().parse().unwrap();
                    }
                }
            }
            let mut data = vec![0; len];
            reader.read_exact(&mut data).unwrap();
            let body = if data.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&data).unwrap()
            };
            let response = response.to_string();
            write!(
                stream,
                "HTTP/1.1 {} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                status,
                response.len(),
                response
            )
            .unwrap();
            (first.trim().to_string(), body)
        });
        (url, handle)
    }

    #[tokio::test]
    async fn test_provider_name() {
        let provider = setup_mock_provider("http://localhost:1234");
        assert_eq!(provider.name(), "local_openai");
        assert_eq!(
            provider.get_endpoint("v1/models"),
            "http://localhost:1234/v1/models"
        );
        let provider = setup_mock_provider("http://localhost:1234/v1/");
        assert_eq!(
            provider.get_endpoint("v1/chat/completions"),
            "http://localhost:1234/v1/chat/completions"
        );
    }

    #[tokio::test]
    async fn test_list_models_structure() {
        let (url, server) = serve(200, json!({"data": [{"id": "test-model"}]}));
        let provider = setup_mock_provider(&url);
        assert_eq!(provider.list_models().await.unwrap(), vec!["test-model"]);
        assert_eq!(server.join().unwrap().0, "GET /v1/models HTTP/1.1");
    }

    #[tokio::test]
    async fn test_complete_request_serialization() {
        let (url, server) = serve(
            200,
            json!({"choices": [{"message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{"id": "c1", "type": "function",
                    "function": {"name": "calculator", "arguments": "{\"input\":2}"}}]
            }}]}),
        );
        let provider = setup_mock_provider(&url);
        let request = CompletionRequest {
            model: provider.model.clone(),
            messages: vec![
                Message::user("What is 2+2?"),
                Message::tool(Role::Tool, "previous", Some("c0".to_string())),
            ],
            tools: vec![ToolDef {
                name: "calculator".to_string(),
                description: "A math calculator.".to_string(),
                parameters: json!({"type": "object"}),
            }],
            temperature: Some(0.1),
            max_tokens: Some(50),
        };
        let response = provider.complete(&request).await.unwrap();
        assert_eq!(response.content, "");
        assert_eq!(response.tool_calls[0].name, "calculator");
        assert_eq!(response.tool_calls[0].arguments, json!({"input": 2}));
        let (line, body) = server.join().unwrap();
        assert_eq!(line, "POST /v1/chat/completions HTTP/1.1");
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["messages"][1]["tool_call_id"], "c0");
        assert_eq!(body["max_tokens"], 50);
    }

    #[tokio::test]
    async fn test_complete_success_path() {
        let (url, server) = serve(
            200,
            json!({
                "model": "test-model",
                "choices": [{"message": {"role": "assistant", "content": "Hello back"}}],
                "usage": {"prompt_tokens": 2, "completion_tokens": 3, "total_tokens": 5}
            }),
        );
        let provider = setup_mock_provider(&url);
        let request = CompletionRequest {
            messages: vec![Message::user("Hello world.")],
            ..CompletionRequest::default()
        };
        let response = provider.complete(&request).await.unwrap();
        assert_eq!(response.content, "Hello back");
        assert_eq!(response.usage.total_tokens, 5);
        let (_, body) = server.join().unwrap();
        assert!(body.get("tools").is_none());
    }

    #[tokio::test]
    async fn test_local_http_errors() {
        let (url, server) = serve(503, json!({"error": "unavailable"}));
        let provider = setup_mock_provider(&url);
        let error = provider
            .complete(&CompletionRequest::default())
            .await
            .unwrap_err();
        assert!(matches!(error, ProviderError::Http(_)));
        server.join().unwrap();

        let (url, server) = serve(200, json!({"choices": []}));
        let provider = setup_mock_provider(&url);
        let error = provider
            .complete(&CompletionRequest::default())
            .await
            .unwrap_err();
        assert!(matches!(error, ProviderError::Parse(_)));
        server.join().unwrap();
    }

    #[tokio::test]
    async fn test_local_preserves_length_finish_reason() {
        let (url, server) = serve(
            200,
            json!({"choices": [{
                "finish_reason": "length",
                "message": {"role": "assistant", "content": "fn main() {"}
            }]}),
        );
        let provider = setup_mock_provider(&url);
        let response = provider.complete(&CompletionRequest::default()).await.unwrap();
        assert_eq!(response.finish_reason.as_deref(), Some("length"));
        assert!(response.is_truncated());
        assert!(crate::output_guard::check_finish(&response).unwrap_err().to_string().contains("token limit"));
        server.join().unwrap();

        let (url, server) = serve(
            200,
            json!({"choices": [{
                "finish_reason": "length",
                "message": {"role": "assistant", "content": null,
                    "tool_calls": [{"id":"c1","function":{"name":"write_file","arguments":"{\"path\":"}}]}
            }]}),
        );
        let provider = setup_mock_provider(&url);
        let response = provider.complete(&CompletionRequest::default()).await.unwrap();
        assert!(response.is_truncated());
        server.join().unwrap();
    }

    #[test]
    fn test_recovers_only_explicit_tool_calls_from_reasoning() {
        let explicit = json!({"choices":[{"finish_reason":"stop","message":{
            "content":"",
            "reasoning_content":"{\"tool_call\":{\"name\":\"list_files\",\"arguments\":{}}}"
        }}]});
        let parsed = parse_openai(&explicit, "test").unwrap();
        assert!(parsed.content.contains("list_files"));

        let prose = json!({"choices":[{"finish_reason":"stop","message":{
            "content":"",
            "reasoning_content":"I should think about this."
        }}]});
        assert!(parse_openai(&prose, "test").unwrap().content.is_empty());

        let legacy = json!({"choices":[{"finish_reason":"function_call","message":{
            "content":null,
            "function_call":{"name":"list_files","arguments":"{}"}
        }}]});
        assert_eq!(parse_openai(&legacy, "test").unwrap().tool_calls[0].name, "list_files");
    }
}
