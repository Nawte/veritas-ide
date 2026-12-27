use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use veritas_ide::config::{AppConfig, FrontierConfig, LocalModelConfig, SecretString};
use veritas_ide::mcp::{stdio::McpClient, McpManager};
use veritas_ide::provider::{
    frontier::{AnthropicProvider, GeminiProvider, OpenAIProvider, XaiProvider},
    local::LocalOpenAiProvider,
    AiProvider, CompletionRequest, Message, ProviderError, Role,
};
use veritas_ide::router::ModelRouter;
use veritas_ide::workspace::Workspace;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("veritas_integration_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone)]
struct Captured {
    line: String,
    body: Value,
}

/// Minimal HTTP server on an ephemeral loopback port.
struct HttpServer {
    root: String,
    requests: Arc<Mutex<Vec<Captured>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl HttpServer {
    fn start(responses: Vec<(u16, Value)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let captured = requests.clone();
        let stopped = stop.clone();
        let handle = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut index = 0;
            while index < responses.len()
                && !stopped.load(std::sync::atomic::Ordering::SeqCst)
                && Instant::now() < deadline
            {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut len = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = header.split_once(':') {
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
                captured.lock().unwrap().push(Captured {
                    line: line.trim().to_string(),
                    body,
                });
                let (status, response) = &responses[index];
                index += 1;
                let response = response.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    status,
                    response.len(),
                    response
                )
                .unwrap();
                stream.flush().unwrap();
            }
        });
        Self {
            root,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn v1(&self) -> String {
        format!("{}/v1", self.root)
    }

    fn requests(&self) -> Vec<Captured> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn chat_response(text: &str) -> Value {
    json!({
        "model": "integration-model",
        "choices": [{"index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": text}}],
        "usage": {"prompt_tokens": 4, "completion_tokens": 2, "total_tokens": 6}
    })
}

fn local_config(server: &HttpServer) -> LocalModelConfig {
    LocalModelConfig {
        base_url: server.v1(),
        model: "integration-model".to_string(),
        timeout_secs: 10,
    }
}

fn request() -> CompletionRequest {
    CompletionRequest {
        model: "integration-model".to_string(),
        messages: vec![Message::user("Hello from integration test")],
        ..CompletionRequest::default()
    }
}

#[test]
fn workspace_write_read_backup_and_listing() {
    let dir = TempDir::new();
    let ws = Workspace::new(&dir.0).unwrap();
    ws.write_atomic_with_backup("src/main.rs", "fn main() {}\n")
        .unwrap();
    ws.write_atomic_with_backup("target/ignored.txt", "ignored")
        .unwrap();
    ws.write_atomic_with_backup("src/main.rs", "fn main() {\n    println!(\"hi\");\n}\n")
        .unwrap();

    let numbered = ws.read_numbered("src/main.rs", Some(2), Some(2)).unwrap();
    assert!(numbered.contains("println!"));
    assert!(!numbered.contains("fn main"));
    assert_eq!(
        fs::read_to_string(dir.0.join("src/main.bak")).unwrap(),
        "fn main() {}\n"
    );
    let files = ws.list_files().unwrap();
    assert!(files.contains(&PathBuf::from("src/main.rs")));
    assert!(!files.iter().any(|p| p.starts_with("target")));

    let diff = Workspace::unified_diff("old", "new", "src/main.rs");
    assert!(diff.contains("-old"));
    assert!(diff.contains("+new"));
}

#[test]
fn workspace_rejects_paths_outside_root() {
    let dir = TempDir::new();
    let ws = Workspace::new(&dir.0).unwrap();
    assert!(ws.resolve_safe_path("../outside.txt").is_err());
    assert!(ws.write_atomic_with_backup("../outside.txt", "no").is_err());
    assert!(ws.read_numbered("missing.txt", None, None).is_err());
}

#[tokio::test]
async fn mcp_stdio_handshake_paginated_tools_and_errors() {
    let (client_stream, server_stream) = tokio::io::duplex(16384);
    let (reader, writer) = tokio::io::split(client_stream);
    let manager = McpManager::with_client(
        McpClient::from_io(reader, writer).with_timeout(Duration::from_secs(10)),
    );
    let server = tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(server_stream);
        let mut lines = tokio::io::BufReader::new(reader).lines();
        let mut initialized = false;
        while let Some(line) = lines.next_line().await.unwrap() {
            let req: Value = serde_json::from_str(&line).unwrap();
            let method = req["method"].as_str().unwrap();
            if method == "notifications/initialized" {
                initialized = true;
                continue;
            }
            let response = match method {
                "initialize" => json!({"jsonrpc":"2.0","id":req["id"],"result":{
                    "protocolVersion": veritas_ide::mcp::stdio::PROTOCOL_VERSION,
                    "capabilities":{"tools":{}},
                    "serverInfo":{"name":"mock","version":"1"}
                }}),
                "tools/list" => {
                    assert!(initialized);
                    let result = if req["params"].get("cursor").is_some() {
                        json!({"tools":[{"name":"second","inputSchema":{"type":"object"}}]})
                    } else {
                        json!({"tools":[{"name":"echo","inputSchema":{"type":"object"}}],"nextCursor":"page2"})
                    };
                    json!({"jsonrpc":"2.0","id":req["id"],"result":result})
                }
                "tools/call" if req["params"]["name"] == "echo" => {
                    json!({"jsonrpc":"2.0","id":req["id"],"result":{
                        "content":[{"type":"text","text":req["params"]["arguments"]["text"]}]
                    }})
                }
                _ => json!({"jsonrpc":"2.0","id":req["id"],
                    "error":{"code":-32602,"message":"Unknown tool"}}),
            };
            writer
                .write_all(format!("{}\n", response).as_bytes())
                .await
                .unwrap();
            writer.flush().await.unwrap();
        }
    });

    manager.connect().await.unwrap();
    let tools = manager.get_tools().await.unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["echo", "second"]
    );
    let result = manager
        .execute_tool("echo", json!({"text":"hello"}))
        .await
        .unwrap();
    assert_eq!(result["content"][0]["text"], "hello");
    let error = manager
        .execute_tool("missing", json!({}))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Unknown tool"));
    manager.shutdown().await.unwrap();
    server.await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn mcp_stdio_real_child_process() {
    let script = r#"
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $req = $line | ConvertFrom-Json
  if ($null -ne $req.id) {
    $id = $req.id
    if ($req.method -eq 'initialize') {
      $result = '{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"process-mock","version":"1"}}'
    } elseif ($req.method -eq 'tools/list') {
      $result = '{"tools":[{"name":"process_tool","inputSchema":{"type":"object"}}]}'
    } else {
      $result = '{"content":[{"type":"text","text":"process ok"}]}'
    }
    [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":' + $id + ',"result":' + $result + '}')
    [Console]::Out.Flush()
  }
}
"#;
    let dir = TempDir::new();
    let path = dir.0.join("mock_mcp.ps1");
    fs::write(&path, script).unwrap();
    let args = vec![
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        path.to_string_lossy().to_string(),
    ];
    let manager = McpManager::spawn("powershell.exe", &args).unwrap();
    let result = async {
        manager.connect().await?;
        let tools = manager.get_tools().await?;
        let call = manager.execute_tool("process_tool", json!({})).await?;
        Ok::<_, anyhow::Error>((tools, call))
    }
    .await;
    let shutdown = manager.shutdown().await;
    let (tools, call) = result.unwrap();
    shutdown.unwrap();
    assert_eq!(tools[0]["name"], "process_tool");
    assert_eq!(call["content"][0]["text"], "process ok");
}

fn frontier_config() -> FrontierConfig {
    FrontierConfig {
        openai_key: Some(SecretString::new("integration-openai")),
        anthropic_key: Some(SecretString::new("integration-anthropic")),
        xai_key: Some(SecretString::new("integration-xai")),
        gemini_key: Some(SecretString::new("integration-gemini")),
        default_provider: "openai".to_string(),
    }
}

#[tokio::test]
async fn frontier_providers_complete_against_mock_http_servers() {
    let config = frontier_config();

    let openai_server = HttpServer::start(vec![(200, chat_response("openai answer"))]);
    let openai = OpenAIProvider::new(&config).with_base_url(openai_server.v1());
    assert_eq!(
        openai.complete(&request()).await.unwrap().content,
        "openai answer"
    );
    assert_eq!(
        openai_server.requests()[0].line,
        "POST /v1/chat/completions HTTP/1.1"
    );

    let xai_server = HttpServer::start(vec![(200, chat_response("xai answer"))]);
    let xai = XaiProvider::new(&config).with_base_url(xai_server.v1());
    assert_eq!(
        xai.complete(&request()).await.unwrap().content,
        "xai answer"
    );

    let anthropic_server = HttpServer::start(vec![(
        200,
        json!({"model":"integration-model","content":[{"type":"text","text":"anthropic answer"}],
            "usage":{"input_tokens":1,"output_tokens":2}}),
    )]);
    let anthropic = AnthropicProvider::new(&config).with_base_url(anthropic_server.v1());
    assert_eq!(
        anthropic.complete(&request()).await.unwrap().content,
        "anthropic answer"
    );

    let gemini_server = HttpServer::start(vec![(
        200,
        json!({"candidates":[{"content":{"parts":[{"text":"gemini answer"}]}}]}),
    )]);
    let gemini = GeminiProvider::new(&config).with_base_url(gemini_server.v1());
    assert_eq!(
        gemini.complete(&request()).await.unwrap().content,
        "gemini answer"
    );
}

#[tokio::test]
async fn frontier_providers_reject_missing_credentials() {
    let config = FrontierConfig::default();
    let providers: Vec<Box<dyn AiProvider>> = vec![
        Box::new(OpenAIProvider::new(&config)),
        Box::new(AnthropicProvider::new(&config)),
        Box::new(XaiProvider::new(&config)),
        Box::new(GeminiProvider::new(&config)),
    ];
    let names: Vec<&str> = providers.iter().map(|p| p.name()).collect();
    assert_eq!(names, vec!["openai", "anthropic", "xai", "gemini"]);
    for provider in providers {
        assert!(matches!(
            provider.complete(&request()).await,
            Err(ProviderError::Auth(_))
        ));
    }
}

#[tokio::test]
async fn router_defaults_to_local_and_falls_back_when_frontier_is_unconfigured() {
    let server = HttpServer::start(vec![
        (200, chat_response("local default")),
        (200, chat_response("local fallback")),
        (500, json!({"error":"failed"})),
    ]);
    let mut config = AppConfig::default();
    config.local = local_config(&server);
    let router = ModelRouter::new(config).unwrap();

    let first = router.route_completion(&request(), false, 0).await.unwrap();
    assert_eq!(first.content, "local default");
    let second = router.route_completion(&request(), true, 0).await.unwrap();
    assert_eq!(second.content, "local fallback");
    assert!(router.route_completion(&request(), false, 0).await.is_err());

    let stats = router.get_stats().await;
    assert_eq!(stats.total_requests, 3);
    assert_eq!(stats.local_used, 2);
    assert_eq!(stats.frontier_used, 1);
    assert_eq!(stats.fallback_count, 1);
}

#[tokio::test]
async fn local_lm_studio_smoke_test_with_mock_server() {
    let server = HttpServer::start(vec![
        (200, json!({"data":[{"id":"integration-model"}]})),
        (200, chat_response("local answer")),
    ]);
    let provider = LocalOpenAiProvider::new(&local_config(&server));
    assert_eq!(
        provider.list_models().await.unwrap(),
        vec!["integration-model"]
    );
    let response = provider.complete(&request()).await.unwrap();
    assert_eq!(response.content, "local answer");
    assert_eq!(response.usage.total_tokens, 6);
    let requests = server.requests();
    assert_eq!(requests[0].line, "GET /v1/models HTTP/1.1");
    assert_eq!(requests[1].line, "POST /v1/chat/completions HTTP/1.1");
    assert_eq!(
        requests[1].body["messages"][0]["content"],
        "Hello from integration test"
    );
}

/// Read-only check against a running LM Studio. Opt in with:
/// cargo test --test integration_tests live_lm_studio -- --ignored
#[tokio::test]
#[ignore = "requires a running LM Studio; deterministic mock coverage runs by default"]
async fn live_lm_studio_lists_models() {
    let provider = LocalOpenAiProvider::new(&LocalModelConfig::default());
    let models = provider.list_models().await.unwrap();
    assert!(!models.is_empty());
}

#[test]
fn session_persists_messages_across_reopen() {
    let dir = TempDir::new();
    let store = veritas_ide::session::SessionStore::for_workspace(&dir.0).unwrap();
    let mut session = store.create("Integration", "integration-model").unwrap();
    session
        .append_message(Message::user("remember this"))
        .unwrap();
    let id = session.id();
    session.close().unwrap();
    drop(session);
    let reopened = veritas_ide::session::SessionStore::for_workspace(&dir.0).unwrap();
    let restored = reopened.resume(id).unwrap();
    let messages = restored.messages();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].role, Role::User);
    assert_eq!(messages[0].content, "remember this");
}

#[test]
fn binary_help_and_session_listing_work() {
    let dir = TempDir::new();
    let exe = env!("CARGO_BIN_EXE_veritas-ide");
    let help = Command::new(exe)
        .arg("--help")
        .env_remove("VERITAS_MCP_COMMAND")
        .current_dir(&dir.0)
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage:"));

    let sessions = Command::new(exe)
        .args(["sessions", "list", "--workspace"])
        .arg(&dir.0)
        .env_remove("VERITAS_MCP_COMMAND")
        .output()
        .unwrap();
    assert!(sessions.status.success());
    let listed: Value = serde_json::from_slice(&sessions.stdout).unwrap();
    assert_eq!(listed, json!([]));
}
