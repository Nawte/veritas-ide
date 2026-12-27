use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

pub const PROTOCOL_VERSION: &str = "2025-06-18";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

struct Transport {
    reader: BufReader<Box<dyn AsyncRead + Send + Unpin>>,
    writer: Box<dyn AsyncWrite + Send + Unpin>,
    next_id: u64,
    broken: bool,
}

impl Transport {
    async fn send(&mut self, message: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        self.writer
            .write_all(&line)
            .await
            .context("Failed to write to MCP server")?;
        self.writer
            .flush()
            .await
            .context("Failed to flush MCP request")?;
        Ok(())
    }

    async fn exchange(&mut self, message: &Value, id: u64) -> Result<Result<Value>> {
        self.send(message).await?;
        loop {
            let incoming = self.receive().await?;
            if let Some(server_method) = incoming.get("method").and_then(Value::as_str) {
                if let Some(server_id) = incoming.get("id") {
                    let reply = if server_method == "ping" {
                        json!({"jsonrpc": "2.0", "id": server_id, "result": {}})
                    } else {
                        json!({
                            "jsonrpc": "2.0",
                            "id": server_id,
                            "error": {"code": -32601, "message": "Method not found"}
                        })
                    };
                    self.send(&reply).await?;
                }
                continue;
            }
            ensure!(
                incoming.get("id") == Some(&json!(id)),
                "MCP response ID mismatch; expected {}",
                id
            );
            let has_result = incoming.get("result").is_some();
            let has_error = incoming.get("error").is_some();
            ensure!(
                has_result != has_error,
                "MCP response must contain exactly one of result or error"
            );
            if has_error {
                let error = &incoming["error"];
                let code = error
                    .get("code")
                    .and_then(Value::as_i64)
                    .context("MCP error is missing a numeric code")?;
                let text = error
                    .get("message")
                    .and_then(Value::as_str)
                    .context("MCP error is missing a message")?;
                let inner: Result<Value> = Err(anyhow!("MCP RPC Error {}: {}", code, text));
                return Ok::<Result<Value>, anyhow::Error>(inner);
            }
            return Ok::<Result<Value>, anyhow::Error>(Ok(incoming["result"].clone()));
        }
    }

    async fn receive(&mut self) -> Result<Value> {
        loop {
            let mut line = String::new();
            let n = self
                .reader
                .read_line(&mut line)
                .await
                .context("Failed to read from MCP server")?;
            if n == 0 {
                bail!("MCP server closed the connection before responding");
            }
            if line.trim().is_empty() {
                continue;
            }
            let message: Value =
                serde_json::from_str(line.trim()).context("Invalid JSON from MCP server")?;
            ensure!(message.is_object(), "MCP message must be a JSON object");
            ensure!(
                message.get("jsonrpc").and_then(Value::as_str) == Some("2.0"),
                "MCP message has an invalid JSON-RPC version"
            );
            return Ok(message);
        }
    }
}

/// Windows installs npx as a .cmd launcher, which cannot be started by the bare name.
fn mcp_command(command: &str) -> Command {
    #[cfg(windows)]
    if command.eq_ignore_ascii_case("npx") {
        if let Some(path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path) {
                if dir.as_os_str().is_empty() {
                    continue;
                }
                let exe = dir.join("npx.exe");
                if exe.is_file() {
                    return Command::new(exe);
                }
                let launcher = dir.join("npx.cmd");
                if launcher.is_file() {
                    return Command::new(launcher);
                }
            }
        }
    }
    Command::new(command)
}

/// MCP client that exchanges newline-delimited JSON-RPC 2.0 messages with a child process.
pub struct McpClient {
    transport: Mutex<Option<Transport>>,
    child: Mutex<Option<Child>>,
    timeout: Duration,
}

impl McpClient {
    /// Creates an unconfigured client. Use spawn or from_io to connect one.
    pub fn new() -> Self {
        Self {
            transport: Mutex::new(None),
            child: Mutex::new(None),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn spawn(command: &str, args: &[String]) -> Result<Self> {
        ensure!(!command.trim().is_empty(), "MCP server command is empty");
        let mut cmd = mcp_command(command);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to start MCP server '{}'", command))?;
        let stdin = child.stdin.take().context("MCP server stdin is unavailable")?;
        let stdout = child.stdout.take().context("MCP server stdout is unavailable")?;
        if let Some(stderr) = child.stderr.take() {
            // Drain diagnostics so a verbose server cannot block on a full pipe.
            tokio::spawn(async move {
                let mut stderr = stderr;
                let mut sink = tokio::io::sink();
                let _ = tokio::io::copy(&mut stderr, &mut sink).await;
            });
        }
        let client = Self::from_io(stdout, stdin);
        *client
            .child
            .try_lock()
            .map_err(|_| anyhow!("Failed to store MCP child process"))? = Some(child);
        Ok(client)
    }

    pub fn from_config(config: &crate::config::McpServerConfig) -> Result<Self> {
        ensure!(
            config.transport.eq_ignore_ascii_case("stdio"),
            "MCP server '{}' is not configured for stdio",
            config.name
        );
        let command = config
            .command
            .as_deref()
            .context("MCP stdio server has no command configured")?;
        Self::spawn(command, &config.args)
    }

    pub fn from_io<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        Self {
            transport: Mutex::new(Some(Transport {
                reader: BufReader::new(Box::new(reader)),
                writer: Box::new(writer),
                next_id: 1,
                broken: false,
            })),
            child: Mutex::new(None),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let mut guard = self.transport.lock().await;
        let transport = guard
            .as_mut()
            .context("MCP client is not connected; start a server with McpClient::spawn")?;
        ensure!(!transport.broken, "MCP connection is closed or unusable");

        let id = transport.next_id;
        transport.next_id += 1;
        let message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        // If this future is cancelled or the stream fails, do not reuse a partial stream.
        transport.broken = true;
        let exchange = transport.exchange(&message, id);

        let outcome: Result<Value> = tokio::time::timeout(self.timeout, exchange)
            .await
            .map_err(|_| anyhow!("MCP request '{}' timed out", method))??;
        transport.broken = false;
        outcome
    }

    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        let mut guard = self.transport.lock().await;
        let transport = guard
            .as_mut()
            .context("MCP client is not connected; start a server with McpClient::spawn")?;
        ensure!(!transport.broken, "MCP connection is closed or unusable");
        let mut message = json!({"jsonrpc": "2.0", "method": method});
        if let Some(params) = params {
            message["params"] = params;
        }
        transport.broken = true;
        tokio::time::timeout(self.timeout, transport.send(&message))
            .await
            .map_err(|_| anyhow!("MCP notification '{}' timed out", method))??;
        transport.broken = false;
        Ok(())
    }

    /// Sends the initialize request. Call notify_initialized after it succeeds.
    pub async fn initialize(&self) -> Result<Value> {
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "veritas-ide",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            )
            .await?;
        let version = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .context("MCP initialize response is missing protocolVersion")?;
        ensure!(
            matches!(
                version,
                "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25"
            ),
            "Unsupported MCP protocol version: {}",
            version
        );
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
                    ensure!(seen.insert(next.clone()), "MCP tools/list repeated a pagination cursor");
                    cursor = Some(next.clone());
                }
                Some(_) => bail!("MCP tools/list returned an invalid pagination cursor"),
            }
        }
        Ok(tools)
    }

    pub async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<Value> {
        ensure!(!tool_name.trim().is_empty(), "MCP tool name is empty");
        ensure!(arguments.is_object(), "MCP tool arguments must be a JSON object");
        self.request(
            "tools/call",
            json!({"name": tool_name, "arguments": arguments}),
        )
        .await
    }

    pub async fn shutdown(&self) -> Result<()> {
        {
            let mut transport = self.transport.lock().await;
            if let Some(t) = transport.as_mut() {
                if !t.broken {
                    let _ = tokio::time::timeout(Duration::from_secs(1), t.writer.shutdown()).await;
                }
            }
            *transport = None;
        }
        let mut child = self.child.lock().await;
        if let Some(mut process) = child.take() {
            match tokio::time::timeout(Duration::from_secs(1), process.wait()).await {
                Ok(Ok(_)) => {}
                _ => {
                    process
                        .kill()
                        .await
                        .context("Failed to stop MCP server process")?;
                }
            }
        }
        Ok(())
    }
}

impl Default for McpClient {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, DuplexStream, Lines, ReadHalf, WriteHalf};

    struct MockServer {
        lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
        writer: WriteHalf<DuplexStream>,
    }

    impl MockServer {
        async fn read(&mut self) -> Value {
            let line = self
                .lines
                .next_line()
                .await
                .unwrap()
                .expect("client closed connection");
            serde_json::from_str(&line).unwrap()
        }

        async fn write(&mut self, value: Value) {
            self.writer
                .write_all(format!("{}\n", value).as_bytes())
                .await
                .unwrap();
        }

        async fn reply(&mut self, request: &Value, result: Value) {
            self.write(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}))
                .await;
        }
    }

    fn pair() -> (McpClient, MockServer) {
        let (client, server) = duplex(16384);
        let (cr, cw) = tokio::io::split(client);
        let (sr, sw) = tokio::io::split(server);
        (
            McpClient::from_io(cr, cw).with_timeout(Duration::from_secs(5)),
            MockServer {
                lines: BufReader::new(sr).lines(),
                writer: sw,
            },
        )
    }

    #[tokio::test]
    async fn handshake_list_and_call_use_mcp_protocol() {
        let (client, mut server) = pair();
        let task = tokio::spawn(async move {
            let init = server.read().await;
            assert_eq!(init["jsonrpc"], "2.0");
            assert_eq!(init["method"], "initialize");
            assert_eq!(init["params"]["protocolVersion"], PROTOCOL_VERSION);
            assert_eq!(init["params"]["clientInfo"]["name"], "veritas-ide");
            assert!(init["params"]["capabilities"].is_object());
            server
                .reply(
                    &init,
                    json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {"tools": {}}}),
                )
                .await;

            let ready = server.read().await;
            assert_eq!(ready["method"], "notifications/initialized");
            assert!(ready.get("id").is_none());

            let first = server.read().await;
            assert_eq!(first["method"], "tools/list");
            server
                .write(json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {}}))
                .await;
            server
                .reply(
                    &first,
                    json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}], "nextCursor": "page2"}),
                )
                .await;

            let second = server.read().await;
            assert_eq!(second["params"]["cursor"], "page2");
            server
                .reply(&second, json!({"tools": [{"name": "other"}]}))
                .await;

            let call = server.read().await;
            assert_eq!(call["method"], "tools/call");
            assert_eq!(
                call["params"],
                json!({"name": "echo", "arguments": {"text": "hello\nworld"}})
            );
            assert_ne!(call["id"], init["id"]);
            server
                .reply(
                    &call,
                    json!({"content": [{"type": "text", "text": "hello"}], "isError": false}),
                )
                .await;
        });

        let init = client.initialize().await.unwrap();
        assert_eq!(init["protocolVersion"], PROTOCOL_VERSION);
        client.notify_initialized().await.unwrap();
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], "echo");
        assert_eq!(tools[1]["name"], "other");
        let result = client
            .call_tool("echo", json!({"text": "hello\nworld"}))
            .await
            .unwrap();
        assert_eq!(result["content"][0]["text"], "hello");
        task.await.unwrap();
    }

    #[tokio::test]
    async fn rpc_error_is_returned_and_connection_remains_usable() {
        let (client, mut server) = pair();
        let task = tokio::spawn(async move {
            let req = server.read().await;
            server
                .write(json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "error": {"code": -32601, "message": "Method not found"}
                }))
                .await;
            let req = server.read().await;
            server.reply(&req, Value::Null).await;
        });
        let err = client.request("unknown", json!({})).await.unwrap_err();
        assert!(err.to_string().contains("-32601"));
        assert!(err.to_string().contains("Method not found"));
        assert_eq!(client.request("ping", json!({})).await.unwrap(), Value::Null);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn responds_to_server_ping() {
        let (client, mut server) = pair();
        let task = tokio::spawn(async move {
            let req = server.read().await;
            server
                .write(json!({"jsonrpc": "2.0", "id": "server-1", "method": "ping"}))
                .await;
            let pong = server.read().await;
            assert_eq!(pong, json!({"jsonrpc": "2.0", "id": "server-1", "result": {}}));
            server.reply(&req, json!({"tools": []})).await;
        });
        assert!(client.list_tools().await.unwrap().is_empty());
        task.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_mismatched_and_malformed_responses() {
        let (client, mut server) = pair();
        let task = tokio::spawn(async move {
            server.read().await;
            server
                .write(json!({"jsonrpc": "2.0", "id": 999, "result": {}}))
                .await;
        });
        let err = client.list_tools().await.unwrap_err();
        assert!(err.to_string().contains("ID mismatch"));
        task.await.unwrap();

        let (client, mut server) = pair();
        let task = tokio::spawn(async move {
            server.read().await;
            server.writer.write_all(b"not json\n").await.unwrap();
        });
        let err = client.list_tools().await.unwrap_err();
        assert!(err.to_string().contains("Invalid JSON"));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn reports_closed_connection_and_timeout() {
        let (client, mut server) = pair();
        let task = tokio::spawn(async move {
            server.read().await;
        });
        let err = client.list_tools().await.unwrap_err();
        assert!(err.to_string().contains("closed"));
        task.await.unwrap();

        let (client, _server) = pair();
        let client = client.with_timeout(Duration::from_millis(30));
        let err = client.list_tools().await.unwrap_err();
        assert!(err.to_string().contains("timed out"));

        let disconnected = McpClient::new();
        assert!(disconnected.initialize().await.is_err());
        assert!(disconnected.notify_initialized().await.is_err());
    }

    #[tokio::test]
    async fn rejects_invalid_tool_lists_and_arguments() {
        let (client, mut server) = pair();
        assert!(client.call_tool("echo", json!("bad")).await.is_err());
        assert!(client.call_tool("", json!({})).await.is_err());
        let task = tokio::spawn(async move {
            let req = server.read().await;
            server.reply(&req, json!({"tools": "invalid"})).await;
            let req = server.read().await;
            server
                .reply(&req, json!({"tools": [], "nextCursor": "same"}))
                .await;
            let req = server.read().await;
            server
                .reply(&req, json!({"tools": [], "nextCursor": "same"}))
                .await;
        });
        assert!(client.list_tools().await.is_err());
        let err = client.list_tools().await.unwrap_err();
        assert!(err.to_string().contains("repeated"));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn spawn_rejects_missing_executable() {
        assert!(McpClient::spawn("", &[]).is_err());
        let missing = std::env::temp_dir()
            .join(format!("veritas-missing-mcp-{}", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .into_owned();
        assert!(McpClient::spawn(&missing, &[]).is_err());
    }
}
