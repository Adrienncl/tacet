//! Lightweight stdio MCP (Model Context Protocol) JSON-RPC 2.0 client.

use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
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
}
