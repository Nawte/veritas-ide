use anyhow::{anyhow, bail, ensure, Context, Result};
use reqwest::{header, Client, RequestBuilder, Response, Url};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinHandle;

use super::stdio::PROTOCOL_VERSION;

const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
    pub id: Option<String>,
}

#[derive(Default)]
pub struct SseParser {
    line: Vec<u8>,
    previous_cr: bool,
    event: String,
    data: Vec<String>,
    id: Option<String>,
}

impl SseParser {
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>> {
        let mut events = Vec::new();
        for &byte in bytes {
            if self.previous_cr {
                self.previous_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\r' => {
                    self.previous_cr = true;
                    self.finish_line(&mut events)?;
                }
                b'\n' => self.finish_line(&mut events)?,
                _ => {
                    self.line.push(byte);
                    ensure!(
                        self.line.len() <= MAX_MESSAGE_BYTES,
                        "MCP SSE line is too large"
                    );
                }
            }
        }
        Ok(events)
    }

    fn finish_line(&mut self, events: &mut Vec<SseEvent>) -> Result<()> {
        let bytes = std::mem::take(&mut self.line);
        let line = String::from_utf8(bytes).context("MCP SSE stream contains invalid UTF-8")?;
        if line.is_empty() {
            if !self.data.is_empty() {
                events.push(SseEvent {
                    event: if self.event.is_empty() {
                        "message".to_string()
                    } else {
                        std::mem::take(&mut self.event)
                    },
                    data: self.data.join("\n"),
                    id: self.id.clone(),
                });
            }
            self.event.clear();
            self.data.clear();
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(());
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line.as_str(), ""),
        };
        match field {
            "event" => self.event = value.to_string(),
            "data" => {
                let size: usize = self.data.iter().map(String::len).sum();
                ensure!(
                    size + value.len() <= MAX_MESSAGE_BYTES,
                    "MCP SSE event is too large"
                );
                self.data.push(value.to_string());
            }
            "id" if !value.contains('\0') => self.id = Some(value.to_string()),
            _ => {}
        }
        Ok(())
    }
}

struct LegacyStream {
    post_url: Url,
    receiver: mpsc::UnboundedReceiver<std::result::Result<Value, String>>,
    task: JoinHandle<()>,
}

impl Drop for LegacyStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
struct State {
    next_id: u64,
    session_id: Option<String>,
    protocol_version: Option<String>,
    legacy: Option<LegacyStream>,
    closed: bool,
}

/// MCP client for Streamable HTTP and the legacy HTTP+SSE transport.
pub struct HttpMcpClient {
    client: Client,
    url: Url,
    timeout: Duration,
    bearer_token: Option<String>,
    legacy_mode: bool,
    state: Mutex<State>,
}

fn content_type(response: &Response) -> String {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn parse_response(message: &Value, id: u64) -> Result<Value> {
    ensure!(
        message.get("jsonrpc").and_then(Value::as_str) == Some("2.0"),
        "MCP message has an invalid JSON-RPC version"
    );
    ensure!(
        message.get("id") == Some(&json!(id)),
        "MCP response ID mismatch; expected {}",
        id
    );
    let has_result = message.get("result").is_some();
    let has_error = message.get("error").is_some();
    ensure!(
        has_result != has_error,
        "MCP response must contain exactly one of result or error"
    );
    if has_error {
        let error = &message["error"];
        let code = error
            .get("code")
            .and_then(Value::as_i64)
            .context("MCP error is missing a numeric code")?;
        let text = error
            .get("message")
            .and_then(Value::as_str)
            .context("MCP error is missing a message")?;
        bail!("MCP RPC Error {}: {}", code, text);
    }
    Ok(message["result"].clone())
}

fn server_request_reply(message: &Value) -> Option<Value> {
    let method = message.get("method")?.as_str()?;
    let id = message.get("id")?;
    Some(if method == "ping" {
        json!({"jsonrpc": "2.0", "id": id, "result": {}})
    } else {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": "Method not found"}
        })
    })
}

async fn read_json(mut response: Response) -> Result<Value> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            body.len() + chunk.len() <= MAX_MESSAGE_BYTES,
            "MCP HTTP response is too large"
        );
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).context("Invalid JSON from MCP HTTP server")
}

impl HttpMcpClient {
    pub fn new(url: &str) -> Result<Self> {
        let url = Url::parse(url).context("Invalid MCP HTTP URL")?;
        ensure!(
            matches!(url.scheme(), "http" | "https"),
            "MCP HTTP URL must use http or https"
        );
        ensure!(url.host_str().is_some(), "MCP HTTP URL has no host");
        let mut builder = Client::builder().redirect(reqwest::redirect::Policy::none());
        let host = url.host_str().unwrap_or("");
        if matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1") {
            builder = builder.no_proxy();
        }
        Ok(Self {
            client: builder.build().context("Failed to create MCP HTTP client")?,
            url,
            timeout: Duration::from_secs(30),
            bearer_token: None,
            legacy_mode: false,
            state: Mutex::new(State::default()),
        })
    }

    /// Creates a client for the legacy transport: GET opens SSE and announces a POST endpoint.
    pub fn new_sse(url: &str) -> Result<Self> {
        let mut client = Self::new(url)?;
        client.legacy_mode = true;
        Ok(client)
    }

    pub fn from_config(config: &crate::config::McpServerConfig) -> Result<Self> {
        let url = config
            .url
            .as_deref()
            .context("MCP HTTP server has no URL configured")?;
        match config.transport.to_ascii_lowercase().as_str() {
            "http" | "streamable-http" | "streamable_http" => Self::new(url),
            "sse" => Self::new_sse(url),
            other => bail!("Unsupported MCP HTTP transport: {}", other),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }

    fn headers(&self, request: RequestBuilder, state: &State) -> RequestBuilder {
        let mut request = request;
        if let Some(token) = &self.bearer_token {
            request = request.bearer_auth(token);
        }
        if let Some(session) = &state.session_id {
            request = request.header("Mcp-Session-Id", session);
        }
        if let Some(version) = &state.protocol_version {
            request = request.header("MCP-Protocol-Version", version);
        }
        request
    }

    async fn open_legacy(&self, state: &mut State) -> Result<()> {
        if state.legacy.is_some() {
            return Ok(());
        }
        let mut response = self
            .headers(self.client.get(self.url.clone()), state)
            .header(header::ACCEPT, "text/event-stream")
            .send()
            .await
            .context("Failed to open MCP SSE stream")?
            .error_for_status()
            .context("MCP SSE server returned an HTTP error")?;
        ensure!(
            content_type(&response) == "text/event-stream",
            "MCP SSE server did not return text/event-stream"
        );

        let mut parser = SseParser::default();
        let mut endpoint = None;
        let mut pending = Vec::new();
        while endpoint.is_none() {
            let chunk = response
                .chunk()
                .await?
                .context("MCP SSE stream closed before announcing an endpoint")?;
            for event in parser.push(&chunk)? {
                if endpoint.is_none() && event.event == "endpoint" {
                    endpoint = Some(event.data);
                } else if event.event == "message" {
                    pending.push(event.data);
                }
             }
            if endpoint.is_some() {
                break;
            }
        }
        let endpoint = endpoint.context("MCP SSE endpoint is missing")?;
        let post_url = self
            .url
            .join(endpoint.trim())
            .context("MCP SSE server announced an invalid endpoint")?;
        ensure!(
            post_url.origin() == self.url.origin(),
            "MCP SSE endpoint must have the same origin as the server"
        );

        let (sender, receiver) = mpsc::unbounded_channel();
        for data in pending {
            let parsed = serde_json::from_str::<Value>(&data).map_err(|e| e.to_string());
            let _ = sender.send(parsed);
        }
        let task = tokio::spawn(async move {
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => match parser.push(&chunk) {
                        Ok(events) => {
                            for event in events {
                                if event.event == "message" {
                                    let parsed = serde_json::from_str::<Value>(&event.data)
                                        .map_err(|e| format!("Invalid JSON from MCP SSE server: {}", e));
                                    if sender.send(parsed).is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            let _ = sender.send(Err(e.to_string()));
                            return;
                        }
                    },
                    Ok(None) => {
                        let _ = sender.send(Err("MCP SSE stream closed".to_string()));
                        return;
                    }
                    Err(e) => {
                        let _ = sender.send(Err(format!("MCP SSE stream failed: {}", e)));
                        return;
                    }
                }
            }
        });
        state.legacy = Some(LegacyStream {
            post_url,
            receiver,
            task,
        });
        Ok(())
    }

    async fn post(&self, state: &State, message: &Value) -> Result<Response> {
        let url = match &state.legacy {
            Some(legacy) => legacy.post_url.clone(),
            None => self.url.clone(),
        };
        self.headers(self.client.post(url), state)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .json(message)
            .send()
            .await
            .context("Failed to send MCP HTTP request")?
            .error_for_status()
            .context("MCP server returned an HTTP error")
    }

    async fn handle_server_message(&self, state: &State, message: &Value) -> Result<bool> {
        ensure!(
            message.get("jsonrpc").and_then(Value::as_str) == Some("2.0"),
            "MCP message has an invalid JSON-RPC version"
        );
        if message.get("method").is_some() {
            if let Some(reply) = server_request_reply(message) {
                self.post(state, &reply).await?;
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let mut state = self.state.lock().await;
        ensure!(!state.closed, "MCP HTTP client is closed");
        state.next_id += 1;
        let id = state.next_id;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});

        let operation = async {
            if self.legacy_mode {
                self.open_legacy(&mut state).await?;
            }
            let mut response = self.post(&state, &message).await?;
            if method == "initialize" {
                if let Some(session) = response.headers().get("mcp-session-id") {
                    let session = session
                        .to_str()
                        .context("MCP server returned an invalid session ID")?;
                    ensure!(!session.is_empty(), "MCP server returned an empty session ID");
                    state.session_id = Some(session.to_string());
                }
            }

            if self.legacy_mode {
                loop {
                    let incoming = state
                        .legacy
                        .as_mut()
                        .context("MCP SSE stream is not connected")?
                        .receiver
                        .recv()
                        .await
                        .context("MCP SSE stream closed")?
                        .map_err(|e| anyhow!(e))?;
                    if self.handle_server_message(&state, &incoming).await? {
                        continue;
                    }
                    return parse_response(&incoming, id);
                }
            }

            match content_type(&response).as_str() {
                "application/json" => {
                    let incoming = read_json(response).await?;
                    parse_response(&incoming, id)
                }
                "text/event-stream" => {
                    let mut parser = SseParser::default();
                    while let Some(chunk) = response.chunk().await? {
                        for event in parser.push(&chunk)? {
                            if event.event != "message" {
                                continue;
                            }
                            let incoming: Value = serde_json::from_str(&event.data)
                                .context("Invalid JSON in MCP SSE event")?;
                            if self.handle_server_message(&state, &incoming).await? {
                                continue;
                            }
                            return parse_response(&incoming, id);
                        }
                    }
                    bail!("MCP SSE stream closed before responding")
                }
                other => bail!("Unsupported MCP HTTP content type: {}", other),
            }
        };
        tokio::time::timeout(self.timeout, operation)
            .await
            .map_err(|_| anyhow!("MCP HTTP request '{}' timed out", method))?
    }

    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        let mut state = self.state.lock().await;
        ensure!(!state.closed, "MCP HTTP client is closed");
        let mut message = json!({"jsonrpc": "2.0", "method": method});
        if let Some(params) = params {
            message["params"] = params;
        }
        let operation = async {
            if self.legacy_mode {
                self.open_legacy(&mut state).await?;
            }
            self.post(&state, &message).await?;
            Ok(())
        };
        tokio::time::timeout(self.timeout, operation)
            .await
            .map_err(|_| anyhow!("MCP HTTP notification '{}' timed out", method))?
    }

    /// Sends initialize. Call notify_initialized after it succeeds.
    pub async fn initialize(&self) -> Result<Value> {
        let version = if self.legacy_mode {
            "2024-11-05"
        } else {
            PROTOCOL_VERSION
        };
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": version,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "veritas-ide",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            )
            .await?;
        let negotiated = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .context("MCP initialize response is missing protocolVersion")?;
        ensure!(
            matches!(
                negotiated,
                "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25"
            ),
            "Unsupported MCP protocol version: {}",
            negotiated
        );
        self.state.lock().await.protocol_version = Some(negotiated.to_string());
        Ok(result)
    }

    pub async fn notify_initialized(&self) -> Result<()> {
        self.notify("notifications/initialized", None).await
    }

    pub async fn list_tools(&self) -> Result<Vec<Value>> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        loop {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let result = self.request("tools/list", params).await?;
            let page = result
                .get("tools")
                .and_then(Value::as_array)
                .context("MCP tools/list response is missing the tools array")?;
            for tool in page {
                ensure!(
                    tool.get("name").and_then(Value::as_str).is_some(),
                    "MCP tool is missing its name"
                );
                tools.push(tool.clone());
            }
            match result.get("nextCursor") {
                None | Some(Value::Null) => break,
                Some(Value::String(next)) => {
                    ensure!(
                        seen.insert(next.clone()),
                        "MCP tools/list repeated a pagination cursor"
                    );
                    cursor = Some(next.clone());
                }
                Some(_) => bail!("MCP tools/list returned an invalid pagination cursor"),
            }
        }
        Ok(tools)
    }

    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value> {
        ensure!(!name.trim().is_empty(), "MCP tool name is empty");
        ensure!(arguments.is_object(), "MCP tool arguments must be a JSON object");
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
            .await
    }

    pub async fn shutdown(&self) -> Result<()> {
        let mut state = self.state.lock().await;
        if state.closed {
            return Ok(());
        }
        state.closed = true;
        state.legacy = None;
        if !self.legacy_mode && state.session_id.is_some() {
            let request = self.headers(self.client.delete(self.url.clone()), &state);
            let result = tokio::time::timeout(self.timeout, request.send()).await;
            state.session_id = None;
            let response = result.map_err(|_| anyhow!("MCP HTTP shutdown timed out"))??;
            if response.status() != reqwest::StatusCode::METHOD_NOT_ALLOWED {
                response.error_for_status()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    struct HttpRequest {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: Value,
    }

    async fn read_request(stream: &mut TcpStream) -> HttpRequest {
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        reader.read_line(&mut first).await.unwrap();
        let mut parts = first.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();
        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            let (k, v) = line.split_once(':').unwrap();
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
        let len: usize = headers
            .get("content-length")
            .map(|v| v.parse().unwrap())
            .unwrap_or(0);
        let mut body = vec![0; len];
        reader.read_exact(&mut body).await.unwrap();
        HttpRequest {
            method,
            path,
            headers,
            body: if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&body).unwrap()
            },
        }
    }

    async fn respond(stream: &mut TcpStream, status: &str, kind: &str, body: &str, extra: &str) {
        let response = format!(
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n{}",
            status,
            kind,
            body.len(),
            extra,
            body
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
    }

    async fn listener() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        (listener, url)
    }

    #[test]
    fn parses_fragmented_sse_events() {
        let input = ": keepalive\r\nevent: message\r\nid: 7\r\ndata: {\"text\":\r\ndata: \"héllo\"}\r\n\r\ndata: second\n\n";
        let mut parser = SseParser::default();
        let mut events = Vec::new();
        for byte in input.as_bytes() {
            events.extend(parser.push(&[*byte]).unwrap());
        }
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event, "message");
        assert_eq!(events[0].data, "{\"text\":\n\"héllo\"}");
        assert_eq!(events[0].id.as_deref(), Some("7"));
        assert_eq!(events[1].data, "second");
    }

    #[tokio::test]
    async fn streamable_http_supports_json_sse_sessions_and_pagination() {
        let (listener, base) = listener().await;
        let task = tokio::spawn(async move {
            let mut seen = Vec::new();
            for index in 0..6 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_request(&mut stream).await;
                assert_eq!(req.path, "/mcp");
                assert_eq!(
                    req.headers.get("authorization").map(String::as_str),
                    Some("Bearer test-token")
                );
                if index > 0 {
                    assert_eq!(
                        req.headers.get("mcp-session-id").map(String::as_str),
                        Some("session-1")
                    );
                    assert_eq!(
                        req.headers.get("mcp-protocol-version").map(String::as_str),
                        Some(PROTOCOL_VERSION)
                    );
                }
                if req.method == "DELETE" {
                    seen.push("delete".to_string());
                    respond(&mut stream, "200 OK", "application/json", "", "").await;
                    continue;
                }
                assert_eq!(req.method, "POST");
                assert!(req.headers["accept"].contains("text/event-stream"));
                let method = req.body["method"].as_str().unwrap().to_string();
                seen.push(method.clone());
                match method.as_str() {
                    "initialize" => {
                        assert_eq!(req.body["params"]["protocolVersion"], PROTOCOL_VERSION);
                        let body = json!({"jsonrpc":"2.0","id":req.body["id"],"result":{"protocolVersion":PROTOCOL_VERSION}});
                        respond(
                            &mut stream,
                            "200 OK",
                            "application/json",
                            &body.to_string(),
                            "Mcp-Session-Id: session-1\r\n",
                        )
                        .await;
                    }
                    "notifications/initialized" => {
                        assert!(req.body.get("id").is_none());
                        respond(&mut stream, "202 Accepted", "application/json", "", "").await;
                    }
                    "tools/list" => {
                        let result = if req.body["params"].get("cursor").is_none() {
                            json!({"tools":[{"name":"echo"}],"nextCursor":"next"})
                        } else {
                            assert_eq!(req.body["params"]["cursor"], "next");
                            json!({"tools":[{"name":"other"}]})
                        };
                        let notification = json!({"jsonrpc":"2.0","method":"notifications/progress","params":{}});
                        let response = json!({"jsonrpc":"2.0","id":req.body["id"],"result":result});
                        let body = format!("data: {}\n\nevent: message\ndata: {}\n\n", notification, response);
                        respond(&mut stream, "200 OK", "text/event-stream", &body, "").await;
                    }
                    "tools/call" => {
                        assert_eq!(req.body["params"], json!({"name":"echo","arguments":{"x":1}}));
                        let body = json!({"jsonrpc":"2.0","id":req.body["id"],"error":{"code":-32602,"message":"Invalid params"}});
                        respond(&mut stream, "200 OK", "application/json", &body.to_string(), "").await;
                    }
                    other => panic!("Unexpected method {}", other),
                }
            }
            seen
        });

        let client = HttpMcpClient::new(&format!("{}/mcp", base))
            .unwrap()
            .with_bearer_token("test-token")
            .with_timeout(Duration::from_secs(5));
        client.initialize().await.unwrap();
        client.notify_initialized().await.unwrap();
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[1]["name"], "other");
        let err = client.call_tool("echo", json!({"x":1})).await.unwrap_err();
        assert!(err.to_string().contains("-32602"));
        client.shutdown().await.unwrap();
        assert!(client.list_tools().await.is_err());
        assert_eq!(
            task.await.unwrap(),
            vec![
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/list",
                "tools/call",
                "delete"
            ]
        );
    }

    #[tokio::test]
    async fn legacy_sse_discovers_endpoint_and_receives_events() {
        let (listener, base) = listener().await;
        let task = tokio::spawn(async move {
            let (mut sse, _) = listener.accept().await.unwrap();
            let req = read_request(&mut sse).await;
            assert_eq!(req.method, "GET");
            assert_eq!(req.path, "/sse");
            sse.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: endpoint\r\ndata: /messages?session=abc\r\n\r\n",
            )
            .await
            .unwrap();

            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_request(&mut stream).await;
                assert_eq!(req.method, "POST");
                assert_eq!(req.path, "/messages?session=abc");
                respond(&mut stream, "202 Accepted", "application/json", "", "").await;
                if req.body.get("id").is_some() {
                    let result = match req.body["method"].as_str().unwrap() {
                        "initialize" => json!({"protocolVersion":"2024-11-05"}),
                        "tools/list" => json!({"tools":[{"name":"legacy"}]}),
                        "tools/call" => json!({"content":[{"type":"text","text":"done"}]}),
                        other => panic!("Unexpected method {}", other),
                    };
                    let response = json!({"jsonrpc":"2.0","id":req.body["id"],"result":result});
                    sse.write_all(format!("event: message\ndata: {}\n\n", response).as_bytes())
                        .await
                        .unwrap();
                }
            }
            let mut byte = [0u8; 1];
            let closed = tokio::time::timeout(Duration::from_secs(5), sse.read(&mut byte)).await;
            assert!(closed.is_ok(), "SSE connection was not closed on shutdown");
        });

        let client = Arc::new(
            HttpMcpClient::new_sse(&format!("{}/sse", base))
                .unwrap()
                .with_timeout(Duration::from_secs(5)),
        );
        client.initialize().await.unwrap();
        client.notify_initialized().await.unwrap();
        assert_eq!(client.list_tools().await.unwrap()[0]["name"], "legacy");
        let result = client.call_tool("legacy", json!({})).await.unwrap();
        assert_eq!(result["content"][0]["text"], "done");
        client.shutdown().await.unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn reports_http_protocol_and_timeout_errors() {
        let (listener, base) = listener().await;
        let task = tokio::spawn(async move {
            for index in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_request(&mut stream).await;
                match index {
                    0 => respond(&mut stream, "503 Service Unavailable", "text/plain", "unavailable", "").await,
                    1 => {
                        let body = json!({"jsonrpc":"2.0","id":999,"result":{"tools":[]}});
                        respond(&mut stream, "200 OK", "application/json", &body.to_string(), "").await;
                    }
                    2 => respond(&mut stream, "200 OK", "text/event-stream", ": closed\n\n", "").await,
                    _ => {
                        let _ = req;
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
            }
        });
        let client = HttpMcpClient::new(&base)
            .unwrap()
            .with_timeout(Duration::from_millis(250));
        assert!(client.list_tools().await.unwrap_err().to_string().contains("HTTP error"));
        assert!(client.list_tools().await.unwrap_err().to_string().contains("ID mismatch"));
        assert!(client.list_tools().await.unwrap_err().to_string().contains("closed"));
        assert!(client.list_tools().await.unwrap_err().to_string().contains("timed out"));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_invalid_urls_and_cross_origin_sse_endpoints() {
        assert!(HttpMcpClient::new("not a url").is_err());
        assert!(HttpMcpClient::new("file:///tmp/mcp").is_err());

        let (listener, base) = listener().await;
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut stream).await;
            respond(
                &mut stream,
                "200 OK",
                "text/event-stream",
                "event: endpoint\ndata: http://example.invalid/messages\n\n",
                "",
            )
            .await;
        });
        let client = HttpMcpClient::new_sse(&base).unwrap();
        let err = client.initialize().await.unwrap_err();
        assert!(err.to_string().contains("same origin"));
        task.await.unwrap();
    }
}
