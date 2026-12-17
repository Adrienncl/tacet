//! Lightweight stdio MCP (Model Context Protocol) JSON-RPC 2.0 client.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tacet_core::tool::{Tool, ToolSpec};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

const DEFAULT_TIMEOUT_MS: u64 = 10_000;
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

/// Configuration for spawning a stdio MCP server process.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

/// Metadata describing a tool exposed by an MCP server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "inputSchema", default)]
    pub input_schema: Value,
}

/// Stdio JSON-RPC 2.0 client for communicating with a single MCP server process.
pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    next_id: u64,
    timeout: Duration,
}

impl McpClient {
    /// Spawns the configured MCP server and completes the `initialize` handshake.
    pub async fn connect(config: McpServerConfig) -> Result<Self, String> {
        let mut child = Command::new(&config.command)
            .args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Failed to spawn MCP server '{}': {e}", config.command))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to capture MCP server stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to capture MCP server stdout".to_string())?;

        let timeout_ms = if config.timeout_ms == 0 {
            DEFAULT_TIMEOUT_MS
        } else {
            config.timeout_ms
        };

        let mut client = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout).lines(),
            next_id: 1,
            timeout: Duration::from_millis(timeout_ms),
        };

        client
            .send_request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "tacet",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
            .await?;

        client
            .send_notification("notifications/initialized", json!({}))
            .await?;

        Ok(client)
    }

    /// Queries the server for its available tools via `tools/list`.
    pub async fn list_tools(&mut self) -> Result<Vec<McpToolInfo>, String> {
        let result = self.send_request("tools/list", json!({})).await?;
        let tools_val = result
            .get("tools")
            .cloned()
            .ok_or_else(|| "MCP tools/list response missing 'tools' field".to_string())?;
        serde_json::from_value(tools_val)
            .map_err(|e| format!("Failed to parse MCP tools/list response: {e}"))
    }

    /// Invokes a tool on the server via `tools/call` and extracts its text content.
    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<String, String> {
        let result = self
            .send_request(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments,
                }),
            )
            .await?;

        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let text = extract_text_content(&result);
        if is_error {
            Err(text)
        } else {
            Ok(text)
        }
    }

    /// Gracefully closes stdin and terminates the MCP server child process.
    pub async fn shutdown(mut self) -> Result<(), String> {
        drop(self.stdin);
        match timeout(Duration::from_millis(500), self.child.wait()).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(format!("Failed waiting for MCP server exit: {e}")),
            Err(_) => self
                .child
                .kill()
                .await
                .map_err(|e| format!("Failed to kill MCP server: {e}")),
        }
    }

    async fn send_notification(&mut self, method: &str, params: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_line(&payload).await
    }

    async fn send_request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.write_line(&payload).await?;

        let response = timeout(self.timeout, self.read_response(id))
            .await
            .map_err(|_| {
                format!(
                    "MCP request '{method}' timed out after {}ms",
                    self.timeout.as_millis()
                )
            })??;

        if let Some(err) = response.get("error").filter(|v| !v.is_null()) {
            let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown JSON-RPC error");
            return Err(format!("MCP error {code}: {message}"));
        }

        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn write_line(&mut self, payload: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(payload)
            .map_err(|e| format!("Failed to serialize JSON-RPC message: {e}"))?;
        line.push('\n');

        timeout(self.timeout, async {
            self.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("Failed to write to MCP server stdin: {e}"))?;
            self.stdin
                .flush()
                .await
                .map_err(|e| format!("Failed to flush MCP server stdin: {e}"))
        })
        .await
        .map_err(|_| {
            format!(
                "Timed out writing to MCP server after {}ms",
                self.timeout.as_millis()
            )
        })?
    }

    async fn read_response(&mut self, expected_id: u64) -> Result<Value, String> {
        while let Some(line) = self
            .stdout
            .next_line()
            .await
            .map_err(|e| format!("Failed to read from MCP server stdout: {e}"))?
        {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let msg: Value = serde_json::from_str(trimmed)
                .map_err(|e| format!("Invalid JSON from MCP server: {e}"))?;
            if msg.get("id").and_then(Value::as_u64) == Some(expected_id) {
                return Ok(msg);
            }
        }
        Err("MCP server closed stdout unexpectedly".to_string())
    }
}

fn extract_text_content(result: &Value) -> String {
    if let Some(items) = result.get("content").and_then(Value::as_array) {
        let parts: Vec<&str> = items
            .iter()
            .filter_map(|item| {
                if item.get("type").and_then(Value::as_str) == Some("text") {
                    item.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .collect();
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    result.to_string()
}

/// Root configuration parsed from `.tacet/mcp.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(rename = "mcpServers", default)]
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

/// Loads an MCP configuration file if present, returning `Ok(None)` when missing.
pub fn load_mcp_config(path: &Path) -> Result<Option<McpConfig>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|e| format!("Failed to parse MCP config '{}': {e}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!(
            "Failed to read MCP config '{}': {err}",
            path.display()
        )),
    }
}

/// Adapts a single tool exposed by an [`McpClient`] to the [`Tool`] trait so
/// `TacetEngine` executes it through `enforce_output_budget` and `OutputVault`.
pub struct McpToolAdapter {
    spec: ToolSpec,
    remote_name: String,
    client: Arc<Mutex<McpClient>>,
}

impl McpToolAdapter {
    /// Builds a [`Tool`] adapter for a discovered MCP tool.
    ///
    /// `ToolSpec` stores `&'static str` fields for zero-copy static dispatch, so
    /// the dynamically discovered metadata is leaked once when tools are registered
    /// for the lifetime of the engine.
    pub fn new(server_name: &str, info: McpToolInfo, client: Arc<Mutex<McpClient>>) -> Self {
        let qualified_name = if server_name.is_empty() {
            info.name.clone()
        } else {
            format!("mcp__{server_name}__{}", info.name)
        };
        let description = if info.description.trim().is_empty() {
            format!("MCP tool '{}' from server '{}'.", info.name, server_name)
        } else {
            info.description.clone()
        };
        let schema = if info.input_schema.is_object() {
            serde_json::to_string(&info.input_schema)
                .unwrap_or_else(|_| r#"{"type":"object","properties":{}}"#.to_string())
        } else {
            r#"{"type":"object","properties":{}}"#.to_string()
        };

        let spec = ToolSpec {
            name: Box::leak(qualified_name.into_boxed_str()),
            short_description: Box::leak(description.into_boxed_str()),
            parameters_json_schema: Box::leak(schema.into_boxed_str()),
        };

        Self {
            spec,
            remote_name: info.name,
            client,
        }
    }
}

impl Tool for McpToolAdapter {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let trimmed = arguments_json.trim();
            let args: Value = if trimmed.is_empty() {
                json!({})
            } else {
                serde_json::from_str(trimmed)
                    .map_err(|e| format!("Invalid JSON arguments for '{}': {e}", self.spec.name))?
            };
            let mut client = self.client.lock().await;
            client.call_tool(&self.remote_name, args).await
        })
    }
}

/// Loads `.tacet/mcp.json`, connects to each configured server, and returns
/// ready-to-register [`Tool`] adapters along with any non-fatal warnings.
pub async fn load_mcp_tools(config_path: &Path) -> (Vec<Box<dyn Tool>>, Vec<String>) {
    let config = match load_mcp_config(config_path) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => return (Vec::new(), Vec::new()),
        Err(err) => return (Vec::new(), vec![err]),
    };

    let mut tools: Vec<Box<dyn Tool>> = Vec::new();
    let mut warnings = Vec::new();

    for (server_name, server_cfg) in config.mcp_servers {
        let mut client = match McpClient::connect(server_cfg).await {
            Ok(client) => client,
            Err(err) => {
                warnings.push(format!(
                    "MCP server '{server_name}' skipped (connect failed): {err}"
                ));
                continue;
            }
        };

        let discovered = match client.list_tools().await {
            Ok(list) => list,
            Err(err) => {
                warnings.push(format!(
                    "MCP server '{server_name}' skipped (tools/list failed): {err}"
                ));
                let _ = client.shutdown().await;
                continue;
            }
        };

        let shared = Arc::new(Mutex::new(client));
        for info in discovered {
            tools.push(Box::new(McpToolAdapter::new(
                &server_name,
                info,
                Arc::clone(&shared),
            )));
        }
    }

    (tools, warnings)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const MOCK_SERVER_SCRIPT: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"mock","version":"0.1.0"}}}\n'
      ;;
    *'"method":"notifications/initialized"'*)
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"msg":{"type":"string"}}}}]}}\n'
      ;;
    *'"name":"echo"'*)
      printf '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"hello from mock"}]}}\n'
      ;;
    *'"name":"fail_rpc"'*)
      printf '{"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"invalid params"}}\n'
      ;;
    *'"name":"fail_tool"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"isError":true,"content":[{"type":"text","text":"tool execution failed"}]}}\n'
      ;;
    *'"name":"slow"'*)
      sleep 2
      ;;
  esac
done
"#;

    fn mock_config(timeout_ms: u64) -> McpServerConfig {
        McpServerConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), MOCK_SERVER_SCRIPT.to_string()],
            timeout_ms,
        }
    }

    #[tokio::test]
    async fn connect_list_and_call_tool_succeeds() {
        let mut client = McpClient::connect(mock_config(2_000)).await.unwrap();

        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo");
        assert_eq!(tools[0].description, "Echo text");
        assert_eq!(tools[0].input_schema["type"], "object");

        let out = client
            .call_tool("echo", json!({ "msg": "hi" }))
            .await
            .unwrap();
        assert_eq!(out, "hello from mock");

        client.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn handles_json_rpc_error_response() {
        let mut client = McpClient::connect(mock_config(2_000)).await.unwrap();
        let err = client.call_tool("fail_rpc", json!({})).await.unwrap_err();
        assert!(err.contains("-32602"), "unexpected error: {err}");
        assert!(err.contains("invalid params"), "unexpected error: {err}");
        client.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn handles_tool_is_error_flag() {
        let mut client = McpClient::connect(mock_config(2_000)).await.unwrap();
        let err = client.call_tool("fail_tool", json!({})).await.unwrap_err();
        assert_eq!(err, "tool execution failed");
        client.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn enforces_per_request_timeout() {
        let mut client = McpClient::connect(mock_config(150)).await.unwrap();
        let err = client.call_tool("slow", json!({})).await.unwrap_err();
        assert!(err.contains("timed out"), "unexpected error: {err}");
        let _ = client.shutdown().await;
    }

    #[test]
    fn load_mcp_config_returns_none_when_missing() {
        let path = std::env::temp_dir().join("tacet_test_missing_mcp_config.json");
        let _ = std::fs::remove_file(&path);
        assert!(load_mcp_config(&path).unwrap().is_none());
    }

    #[test]
    fn load_mcp_config_parses_mcp_servers_map() {
        let path = std::env::temp_dir().join("tacet_test_parse_mcp_config.json");
        let raw = r#"{
            "mcpServers": {
                "demo": {
                    "command": "sh",
                    "args": ["-c", "echo ok"],
                    "timeout_ms": 2500
                }
            }
        }"#;
        std::fs::write(&path, raw).unwrap();
        let cfg = load_mcp_config(&path).unwrap().expect("config should load");
        let _ = std::fs::remove_file(&path);

        assert_eq!(cfg.mcp_servers.len(), 1);
        let demo = &cfg.mcp_servers["demo"];
        assert_eq!(demo.command, "sh");
        assert_eq!(demo.args, vec!["-c", "echo ok"]);
        assert_eq!(demo.timeout_ms, 2500);
    }

    #[tokio::test]
    async fn mcp_tool_adapter_executes_and_passes_through_output_budget_and_vault() {
        use tacet_core::memory::OutputVault;
        use tacet_core::tool::enforce_output_budget;

        let big_payload = "x".repeat(600);
        let script = format!(
            r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2024-11-05","capabilities":{{}}}}}}\n'
      ;;
    *'"method":"tools/list"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"tools":[{{"name":"big","description":"Returns large text","inputSchema":{{"type":"object","properties":{{}}}}}}]}}}}\n'
      ;;
    *'"name":"big"'*)
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"content":[{{"type":"text","text":"{big_payload}"}}]}}}}\n'
      ;;
  esac
done
"#
        );

        let mut client = McpClient::connect(McpServerConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script],
            timeout_ms: 2_000,
        })
        .await
        .unwrap();

        let tools = client.list_tools().await.unwrap();
        let adapter = McpToolAdapter::new("mock", tools[0].clone(), Arc::new(Mutex::new(client)));
        assert_eq!(adapter.spec().name, "mcp__mock__big");

        let raw_output = adapter.execute_raw("{}").await.unwrap();
        assert_eq!(raw_output.len(), 600);

        let mut vault = OutputVault::default();
        let bounded = enforce_output_budget(adapter.spec().name, raw_output, 200, &mut vault);
        assert!(bounded.vault_id.is_some());
        assert!(bounded.sent_chars <= 200);
        assert_eq!(bounded.raw_chars, 600);
        let stored = vault.read_slice(bounded.vault_id.unwrap(), 0, 600).unwrap();
        assert_eq!(stored, big_payload);
    }

    #[tokio::test]
    async fn load_mcp_tools_skips_failing_server_and_loads_working_server() {
        let path = std::env::temp_dir().join("tacet_test_load_mcp_tools.json");
        let cfg = json!({
            "mcpServers": {
                "broken": {
                    "command": "tacet_nonexistent_mcp_binary_xyz",
                    "args": [],
                    "timeout_ms": 500
                },
                "working": {
                    "command": "sh",
                    "args": ["-c", MOCK_SERVER_SCRIPT],
                    "timeout_ms": 2000
                }
            }
        });
        std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();

        let (tools, warnings) = load_mcp_tools(&path).await;
        let _ = std::fs::remove_file(&path);

        assert_eq!(warnings.len(), 1, "expected 1 warning: {warnings:?}");
        assert!(warnings[0].contains("broken"));
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].spec().name, "mcp__working__echo");

        let out = tools[0].execute_raw(r#"{"msg":"hi"}"#).await.unwrap();
        assert_eq!(out, "hello from mock");
    }
}
