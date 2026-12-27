use anyhow::Result;
use serde_json::Value;

pub mod stdio;

/// Manages an MCP (Model Context Protocol) connection via stdio JSON-RPC 2.0.
pub struct McpManager {
    client: stdio::McpClient,
}

impl McpManager {
    pub fn new() -> Self {
        Self::with_client(stdio::McpClient::new())
    }

    pub fn with_client(client: stdio::McpClient) -> Self {
        Self { client }
    }

    pub fn spawn(command: &str, args: &[String]) -> Result<Self> {
        Ok(Self::with_client(stdio::McpClient::spawn(command, args)?))
    }

    pub fn from_config(config: &crate::config::McpServerConfig) -> Result<Self> {
        Ok(Self::with_client(stdio::McpClient::from_config(config)?))
    }

    /// Performs the complete initialization handshake.
    pub async fn connect(&self) -> Result<Value> {
        let result = self.client.initialize().await?;
        self.client.notify_initialized().await?;
        Ok(result)
    }

    pub async fn notify_ready(&self) -> Result<()> {
        self.client.notify_initialized().await
    }

    pub async fn get_tools(&self) -> Result<Vec<Value>> {
        self.client.list_tools().await
    }

    pub async fn execute_tool(&self, tool_name: &str, params: Value) -> Result<Value> {
        self.client.call_tool(tool_name, params).await
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.client.shutdown().await
    }
}

impl Default for McpManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn manager_delegates_handshake_and_tools() {
        let (client, server) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client);
        let manager = McpManager::with_client(stdio::McpClient::from_io(cr, cw));
        let task = tokio::spawn(async move {
            let (sr, mut sw) = tokio::io::split(server);
            let mut lines = BufReader::new(sr).lines();
            let mut methods = Vec::new();
            while let Some(line) = lines.next_line().await.unwrap() {
                let req: Value = serde_json::from_str(&line).unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                let result = match method.as_str() {
                    "initialize" => json!({"protocolVersion": stdio::PROTOCOL_VERSION}),
                    "tools/list" => json!({"tools": [{"name": "echo"}]}),
                    "tools/call" => json!({"content": []}),
                    _ => Value::Null,
                };
                methods.push(method);
                if req.get("id").is_some() {
                    let response = json!({"jsonrpc": "2.0", "id": req["id"], "result": result});
                    sw.write_all(format!("{}\n", response).as_bytes()).await.unwrap();
                }
            }
            methods
        });

        manager.connect().await.unwrap();
        assert_eq!(manager.get_tools().await.unwrap()[0]["name"], "echo");
        assert_eq!(
            manager.execute_tool("echo", json!({})).await.unwrap(),
            json!({"content": []})
        );
        manager.shutdown().await.unwrap();
        assert_eq!(
            task.await.unwrap(),
            vec![
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call"
            ]
        );
    }

    #[tokio::test]
    async fn unconfigured_manager_returns_error() {
        let manager = McpManager::new();
        assert!(manager.connect().await.is_err());
        let config = crate::config::McpServerConfig::default();
        assert!(McpManager::from_config(&config).is_err());
    }
}


pub mod http;

/// Common interface implemented by all MCP transports.
#[async_trait::async_trait]
pub trait McpTransport: Send + Sync {
    async fn connect(&self) -> Result<Value>;
    async fn list_tools(&self) -> Result<Vec<Value>>;
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value>;
    async fn shutdown(&self) -> Result<()>;
}

macro_rules! impl_client_transport {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl McpTransport for $ty {
            async fn connect(&self) -> Result<Value> {
                let result = self.initialize().await?;
                self.notify_initialized().await?;
                Ok(result)
            }
            async fn list_tools(&self) -> Result<Vec<Value>> {
                <$ty>::list_tools(self).await
            }
            async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value> {
                <$ty>::call_tool(self, name, arguments).await
            }
            async fn shutdown(&self) -> Result<()> {
                <$ty>::shutdown(self).await
            }
        }
    };
}

impl_client_transport!(stdio::McpClient);
impl_client_transport!(http::HttpMcpClient);

#[async_trait::async_trait]
impl McpTransport for McpManager {
    async fn connect(&self) -> Result<Value> {
        McpManager::connect(self).await
    }
    async fn list_tools(&self) -> Result<Vec<Value>> {
        self.get_tools().await
    }
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value> {
        self.execute_tool(name, arguments).await
    }
    async fn shutdown(&self) -> Result<()> {
        McpManager::shutdown(self).await
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RegisteredTool {
    pub server: String,
    pub name: String,
    pub qualified_name: String,
    pub definition: Value,
}

#[derive(Default)]
struct RegistryState {
    servers: std::collections::BTreeMap<String, std::sync::Arc<dyn McpTransport>>,
    tools: std::collections::BTreeMap<String, RegisteredTool>,
}

/// Combines tools from multiple MCP servers and routes calls to the owning server.
#[derive(Default)]
pub struct McpRegistry {
    state: tokio::sync::RwLock<RegistryState>,
}

impl McpRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn validate_name(state: &RegistryState, name: &str) -> Result<()> {
        anyhow::ensure!(!name.trim().is_empty(), "MCP server name is empty");
        anyhow::ensure!(
            !state.servers.contains_key(name),
            "MCP server '{}' is already registered",
            name
        );
        Ok(())
    }

    /// Registers an already initialized server.
    pub async fn register(
        &self,
        name: impl Into<String>,
        server: std::sync::Arc<dyn McpTransport>,
    ) -> Result<()> {
        let name = name.into();
        let mut state = self.state.write().await;
        Self::validate_name(&state, &name)?;
        state.servers.insert(name, server);
        Ok(())
    }

    pub async fn connect_config(&self, config: &crate::config::McpServerConfig) -> Result<()> {
        if !config.enabled {
            return Ok(());
        }
        {
            let state = self.state.read().await;
            Self::validate_name(&state, &config.name)?;
        }
        let server: std::sync::Arc<dyn McpTransport> =
            match config.transport.to_ascii_lowercase().as_str() {
                "stdio" => std::sync::Arc::new(stdio::McpClient::from_config(config)?),
                "http" | "streamable-http" | "streamable_http" | "sse" => {
                    std::sync::Arc::new(http::HttpMcpClient::from_config(config)?)
                }
                other => anyhow::bail!("Unsupported MCP transport: {}", other),
            };
        if let Err(error) = server.connect().await {
            let _ = server.shutdown().await;
            return Err(error);
        }
        if let Err(error) = self.register(config.name.clone(), server.clone()).await {
            let _ = server.shutdown().await;
            return Err(error);
        }
        Ok(())
    }

    pub async fn server_names(&self) -> Vec<String> {
        self.state.read().await.servers.keys().cloned().collect()
    }

    /// Refreshes all tools, preserving the previous contents if any server fails.
    pub async fn refresh_tools(&self) -> Result<Vec<RegisteredTool>> {
        let mut state = self.state.write().await;
        let mut merged = std::collections::BTreeMap::new();
        for (server_name, server) in &state.servers {
            let tools = server.list_tools().await.map_err(|e| {
                anyhow::anyhow!("Failed to list tools from MCP server '{}': {}", server_name, e)
            })?;
            for mut definition in tools {
                let name = definition
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| {
                        anyhow::anyhow!("MCP server '{}' returned a tool without a name", server_name)
                    })?
                    .to_string();
                let qualified_name = format!("{}__{}", server_name, name);
                anyhow::ensure!(
                    !merged.contains_key(&qualified_name),
                    "Duplicate MCP tool name '{}'",
                    qualified_name
                );
                definition["name"] = Value::String(qualified_name.clone());
                merged.insert(
                    qualified_name.clone(),
                    RegisteredTool {
                        server: server_name.clone(),
                        name,
                        qualified_name,
                        definition,
                    },
                );
            }
        }
        state.tools = merged;
        Ok(state.tools.values().cloned().collect())
    }

    pub async fn tools(&self) -> Vec<RegisteredTool> {
        self.state.read().await.tools.values().cloned().collect()
    }

    /// Calls a tool by qualified name or by an unambiguous original name.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value> {
        let (server, original) = {
            let state = self.state.read().await;
            let tool = if let Some(tool) = state.tools.get(name) {
                tool
            } else {
                let matches: Vec<_> = state.tools.values().filter(|t| t.name == name).collect();
                match matches.len() {
                    0 => anyhow::bail!("Unknown MCP tool '{}'", name),
                    1 => matches[0],
                    _ => anyhow::bail!("Ambiguous MCP tool '{}'; use a qualified name", name),
                }
            };
            let server = state
                .servers
                .get(&tool.server)
                .ok_or_else(|| anyhow::anyhow!("MCP server '{}' is not registered", tool.server))?
                .clone();
            (server, tool.name.clone())
        };
        server.call_tool(&original, arguments).await
    }

    pub async fn remove(&self, name: &str) -> Result<()> {
        let server = {
            let mut state = self.state.write().await;
            let server = state
                .servers
                .remove(name)
                .ok_or_else(|| anyhow::anyhow!("MCP server '{}' is not registered", name))?;
            state.tools.retain(|_, tool| tool.server != name);
            server
        };
        server.shutdown().await
    }

    pub async fn shutdown(&self) -> Result<()> {
        let servers = {
            let mut state = self.state.write().await;
            state.tools.clear();
            std::mem::take(&mut state.servers)
        };
        let mut errors = Vec::new();
        for (name, server) in servers {
            if let Err(e) = server.shutdown().await {
                errors.push(format!("{}: {}", name, e));
            }
        }
        if !errors.is_empty() {
            anyhow::bail!("Failed to shut down MCP servers: {}", errors.join("; "));
        }
        Ok(())
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    struct MockServer {
        tools: Vec<Value>,
        fail: AtomicBool,
        stopped: AtomicBool,
    }

    impl MockServer {
        fn new(names: &[&str]) -> Arc<Self> {
            Arc::new(Self {
                tools: names.iter().map(|n| json!({"name": n})).collect(),
                fail: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
            })
        }
    }

    #[async_trait::async_trait]
    impl McpTransport for MockServer {
        async fn connect(&self) -> Result<Value> {
            Ok(json!({}))
        }
        async fn list_tools(&self) -> Result<Vec<Value>> {
            if self.fail.load(Ordering::SeqCst) {
                anyhow::bail!("mock failure");
            }
            Ok(self.tools.clone())
        }
        async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value> {
            Ok(json!({"called": name, "arguments": arguments}))
        }
        async fn shutdown(&self) -> Result<()> {
            self.stopped.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn merges_and_routes_tools_from_multiple_servers() {
        let registry = McpRegistry::new();
        registry.register("alpha", MockServer::new(&["echo", "unique"])).await.unwrap();
        registry.register("beta", MockServer::new(&["echo"])).await.unwrap();
        assert_eq!(registry.server_names().await, vec!["alpha", "beta"]);
        let tools = registry.refresh_tools().await.unwrap();
        let names: Vec<_> = tools.iter().map(|t| t.qualified_name.as_str()).collect();
        assert_eq!(names, vec!["alpha__echo", "alpha__unique", "beta__echo"]);
        assert_eq!(tools[0].definition["name"], "alpha__echo");
        assert_eq!(
            registry.call_tool("beta__echo", json!({"x": 2})).await.unwrap(),
            json!({"called": "echo", "arguments": {"x": 2}})
        );
        assert_eq!(
            registry.call_tool("unique", json!({})).await.unwrap()["called"],
            "unique"
        );
        assert!(registry.call_tool("echo", json!({})).await.unwrap_err().to_string().contains("Ambiguous"));
        assert!(registry.call_tool("missing", json!({})).await.is_err());
    }

    #[tokio::test]
    async fn failed_refresh_preserves_previous_tools() {
        let registry = McpRegistry::new();
        let server = MockServer::new(&["echo"]);
        registry.register("one", server.clone()).await.unwrap();
        let before = registry.refresh_tools().await.unwrap();
        server.fail.store(true, Ordering::SeqCst);
        assert!(registry.refresh_tools().await.is_err());
        assert_eq!(registry.tools().await, before);

        registry.register("duplicate", MockServer::new(&["same", "same"])).await.unwrap();
        server.fail.store(false, Ordering::SeqCst);
        assert!(registry.refresh_tools().await.unwrap_err().to_string().contains("Duplicate"));
        assert_eq!(registry.tools().await, before);
    }

    #[tokio::test]
    async fn rejects_duplicates_and_removes_and_shuts_down_servers() {
        let registry = McpRegistry::new();
        let a = MockServer::new(&["a"]);
        let b = MockServer::new(&["b"]);
        assert!(registry.register("", a.clone()).await.is_err());
        registry.register("a", a.clone()).await.unwrap();
        assert!(registry.register("a", b.clone()).await.is_err());
        registry.register("b", b.clone()).await.unwrap();
        registry.refresh_tools().await.unwrap();

        registry.remove("a").await.unwrap();
        assert!(a.stopped.load(Ordering::SeqCst));
        assert_eq!(registry.tools().await.len(), 1);
        assert!(registry.remove("a").await.is_err());

        registry.shutdown().await.unwrap();
        assert!(b.stopped.load(Ordering::SeqCst));
        assert!(registry.server_names().await.is_empty());
        assert!(registry.tools().await.is_empty());
    }

    #[tokio::test]
    async fn rejects_unsupported_configuration() {
        let registry = McpRegistry::new();
        let config = crate::config::McpServerConfig {
            name: "bad".to_string(),
            transport: "unknown".to_string(),
            ..Default::default()
        };
        assert!(registry.connect_config(&config).await.is_err());
        assert!(registry.server_names().await.is_empty());
    }
}
