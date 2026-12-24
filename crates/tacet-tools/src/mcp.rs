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
const MAX_TIMEOUT_MS: u64 = 120_000;
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
/// Default maximum bytes returned by one MCP `tools/call` invocation.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// Hard upper bound accepted for a per-server `max_response_bytes` setting.
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

fn default_max_response_bytes() -> usize {
    DEFAULT_MAX_RESPONSE_BYTES
}

/// Network policy for a stdio MCP server. Denied (`none`) is the default and
/// runs the server under `bwrap --unshare-net`; `host` explicitly opts out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpNetworkPolicy {
    #[default]
    None,
    Host,
}

/// Configuration for spawning a stdio MCP server process.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub network: McpNetworkPolicy,
    #[serde(default = "default_max_response_bytes")]
    pub max_response_bytes: usize,
    /// Runtime-only workspace-local secret directories to mask inside bwrap.
    #[serde(skip)]
    pub sandbox_masked_paths: Vec<std::path::PathBuf>,
}

impl McpServerConfig {
    /// Validates bounded config fields before spawning or loading tools.
    pub fn validate(&self) -> Result<(), String> {
        if self.command.trim().is_empty() {
            return Err("MCP server command must not be empty".to_string());
        }
        if self.command.contains('\0') || self.args.iter().any(|arg| arg.contains('\0')) {
            return Err("MCP server config must not contain NUL bytes".to_string());
        }
        if self.env.len() > 64 {
            return Err("MCP server env must contain at most 64 variables".to_string());
        }
        for (key, value) in &self.env {
            let valid_key = !key.is_empty()
                && key.len() <= 128
                && key
                    .bytes()
                    .next()
                    .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
            if !valid_key {
                return Err(format!("MCP server env key `{key}` is invalid"));
            }
            if value.contains('\0') || value.len() > 16 * 1024 {
                return Err(format!("MCP server env value for `{key}` is invalid"));
            }
        }
        let timeout_ms = if self.timeout_ms == 0 {
            DEFAULT_TIMEOUT_MS
        } else {
            self.timeout_ms
        };
        if timeout_ms > MAX_TIMEOUT_MS {
            return Err(format!(
                "MCP timeout_ms must be between 1 and {MAX_TIMEOUT_MS}"
            ));
        }
        if self.max_response_bytes == 0 || self.max_response_bytes > MAX_RESPONSE_BYTES {
            return Err(format!(
                "MCP max_response_bytes must be between 1 and {MAX_RESPONSE_BYTES}"
            ));
        }
        Ok(())
    }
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

/// Builds the spawn command for an MCP server. Network-denied servers (the
/// default) are wrapped in `bwrap --unshare-net`; this fails closed if the
/// sandbox is unavailable. Only `network: "host"` spawns directly.
pub fn build_mcp_command(config: &McpServerConfig) -> Result<Command, String> {
    config.validate()?;
    match config.network {
        McpNetworkPolicy::Host => {
            let mut cmd = Command::new(&config.command);
            cmd.args(&config.args);
            if !config.env.is_empty() {
                cmd.envs(&config.env);
            }
            crate::process::hide_console_window(&mut cmd);
            Ok(cmd)
        }
        McpNetworkPolicy::None => {
            let env: Vec<(String, String)> = config
                .env
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            crate::shell::sandboxed_program_command_with_env_and_masks(
                &config.command,
                &config.args,
                true,
                &env,
                &config.sandbox_masked_paths,
            )
        }
    }
}

/// Builds the `bwrap` argv for a network-denied MCP server in `workspace`.
#[cfg(any(target_os = "linux", test))]
pub fn build_mcp_bwrap_args(
    workspace: &Path,
    config: &McpServerConfig,
    env: &[(String, String)],
) -> Result<Vec<std::ffi::OsString>, String> {
    config.validate()?;
    if config.network != McpNetworkPolicy::None {
        return Err("MCP server network policy is not 'none'".to_string());
    }
    let args: Vec<std::ffi::OsString> = config.args.iter().map(Into::into).collect();
    crate::shell::build_bwrap_program_args_masking(
        workspace,
        &config.command,
        &args,
        env,
        true,
        &config.sandbox_masked_paths,
    )
}

/// Stdio JSON-RPC 2.0 client for communicating with a single MCP server process.
pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    next_id: u64,
    timeout: Duration,
    max_response_bytes: usize,
}

impl McpClient {
    /// Spawns the configured MCP server and completes the `initialize` handshake.
    pub async fn connect(config: McpServerConfig) -> Result<Self, String> {
        config.validate()?;
        let mut command = build_mcp_command(&config)?;
        let mut child = command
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
            max_response_bytes: config.max_response_bytes,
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
        if text.len() > self.max_response_bytes {
            return Err(format!(
                "MCP tool '{name}' response exceeds the {} byte limit",
                self.max_response_bytes
            ));
        }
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
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    #[serde(rename = "mcpServers", default)]
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

/// Loads an MCP configuration file if present, returning `Ok(None)` when missing.
pub fn load_mcp_config(path: &Path) -> Result<Option<McpConfig>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            let config: McpConfig = serde_json::from_str(&raw)
                .map_err(|e| format!("Failed to parse MCP config '{}': {e}", path.display()))?;
            for (name, server) in &config.mcp_servers {
                server.validate().map_err(|e| {
                    format!(
                        "Invalid MCP config '{}' for server '{name}': {e}",
                        path.display()
                    )
                })?;
            }
            Ok(Some(config))
        }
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
    network: McpNetworkPolicy,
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
            network: McpNetworkPolicy::None,
        }
    }

    /// Marks the adapter as network-enabled when its server uses `network: "host"`.
    pub fn with_network(mut self, network: McpNetworkPolicy) -> Self {
        self.network = network;
        self
    }
}

impl Tool for McpToolAdapter {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn is_network_tool(&self) -> bool {
        self.network == McpNetworkPolicy::Host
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
    load_mcp_tools_from_config(config).await
}

/// Connects to every server of an already loaded [`McpConfig`] and returns
/// ready-to-register [`Tool`] adapters along with any non-fatal warnings.
pub async fn load_mcp_tools_from_config(config: McpConfig) -> (Vec<Box<dyn Tool>>, Vec<String>) {
    let mut tools: Vec<Box<dyn Tool>> = Vec::new();
    let mut warnings = Vec::new();

    for (server_name, server_cfg) in config.mcp_servers {
        let network = server_cfg.network;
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
            tools.push(Box::new(
                McpToolAdapter::new(&server_name, info, Arc::clone(&shared)).with_network(network),
            ));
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
            env: BTreeMap::new(),
            timeout_ms,
            network: McpNetworkPolicy::Host,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            sandbox_masked_paths: Vec::new(),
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
        assert_eq!(demo.network, McpNetworkPolicy::None);
        assert_eq!(demo.max_response_bytes, DEFAULT_MAX_RESPONSE_BYTES);
    }

    #[test]
    fn load_mcp_config_rejects_unknown_fields_and_invalid_values() {
        let cases = [
            r#"{"mcpServers":{"demo":{"command":"sh","unknown":true}}}"#,
            r#"{"mcpServers":{"demo":{"command":"sh","network":"internet"}}}"#,
            r#"{"mcpServers":{"demo":{"command":"sh","timeout_ms":9999999}}}"#,
            r#"{"mcpServers":{"demo":{"command":"sh","max_response_bytes":0}}}"#,
            r#"{"unknownRoot":{},"mcpServers":{}}"#,
        ];
        for (idx, raw) in cases.iter().enumerate() {
            let path = std::env::temp_dir().join(format!(
                "tacet_test_invalid_mcp_config_{}_{idx}.json",
                std::process::id()
            ));
            std::fs::write(&path, raw).unwrap();
            let result = load_mcp_config(&path);
            let _ = std::fs::remove_file(&path);
            assert!(result.is_err(), "case {idx} should be rejected: {raw}");
        }
    }

    #[test]
    fn load_mcp_config_accepts_explicit_network_policies() {
        let path = std::env::temp_dir().join(format!(
            "tacet_test_network_policy_mcp_{}.json",
            std::process::id()
        ));
        let raw = r#"{
            "mcpServers": {
                "denied": {"command": "sh", "network": "none"},
                "allowed": {"command": "sh", "network": "host", "max_response_bytes": 1024}
            }
        }"#;
        std::fs::write(&path, raw).unwrap();
        let cfg = load_mcp_config(&path).unwrap().unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(cfg.mcp_servers["denied"].network, McpNetworkPolicy::None);
        assert_eq!(cfg.mcp_servers["allowed"].network, McpNetworkPolicy::Host);
        assert_eq!(cfg.mcp_servers["allowed"].max_response_bytes, 1024);
    }

    #[test]
    fn load_mcp_config_parses_and_validates_server_env() {
        let path =
            std::env::temp_dir().join(format!("tacet_test_env_mcp_{}.json", std::process::id()));
        let raw = r#"{
            "mcpServers": {
                "notes": {
                    "command": "notes-mcp",
                    "env": {"NOTES_MCP_TOKEN": "synthetic-env-value"}
                }
            }
        }"#;
        std::fs::write(&path, raw).unwrap();
        let cfg = load_mcp_config(&path).unwrap().unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            cfg.mcp_servers["notes"]
                .env
                .get("NOTES_MCP_TOKEN")
                .map(String::as_str),
            Some("synthetic-env-value")
        );

        for (idx, bad_env) in [r#"{"BAD-KEY":"x"}"#, r#"{"1BAD":"x"}"#, r#"{"": "x"}"#]
            .iter()
            .enumerate()
        {
            let bad_path = std::env::temp_dir().join(format!(
                "tacet_test_bad_env_mcp_{}_{idx}.json",
                std::process::id()
            ));
            let bad = format!(
                r#"{{"mcpServers":{{"notes":{{"command":"notes-mcp","env":{bad_env}}}}}}}"#
            );
            std::fs::write(&bad_path, bad).unwrap();
            assert!(
                load_mcp_config(&bad_path).is_err(),
                "invalid env config {idx} must be rejected"
            );
            let _ = std::fs::remove_file(&bad_path);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mcp_network_denied_uses_bwrap_unshare_net() {
        let ws = std::env::temp_dir().join(format!("tacet_test_mcp_bwrap_{}", std::process::id()));
        std::fs::create_dir_all(&ws).unwrap();
        let config = McpServerConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), "echo ok".to_string()],
            env: BTreeMap::new(),
            timeout_ms: 1_000,
            network: McpNetworkPolicy::None,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            sandbox_masked_paths: Vec::new(),
        };
        let env = crate::shell::sanitized_env([("PATH", "/usr/bin:/bin")], true);
        let args = build_mcp_bwrap_args(&ws, &config, &env).unwrap();
        let rendered: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let _ = std::fs::remove_dir_all(&ws);
        assert!(
            rendered.iter().any(|a| a == "--unshare-net"),
            "{rendered:?}"
        );
        assert!(
            rendered
                .windows(4)
                .any(|w| w == ["--", "sh", "-c", "echo ok"]),
            "{rendered:?}"
        );
    }

    #[tokio::test]
    async fn enforces_max_tool_response_bytes() {
        let mut config = mock_config(2_000);
        config.max_response_bytes = 4;
        let mut client = McpClient::connect(config).await.unwrap();
        let _ = client.list_tools().await.unwrap();
        let err = client.call_tool("echo", json!({})).await.unwrap_err();
        assert!(err.contains("exceeds"), "unexpected error: {err}");
        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn rejects_missing_command_before_spawn() {
        let mut config = mock_config(1_000);
        config.command = "   ".to_string();
        let err = match McpClient::connect(config).await {
            Ok(_) => panic!("blank command must be rejected"),
            Err(err) => err,
        };
        assert!(err.contains("must not be empty"), "unexpected error: {err}");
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
            env: BTreeMap::new(),
            timeout_ms: 2_000,
            network: McpNetworkPolicy::Host,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            sandbox_masked_paths: Vec::new(),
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
                    "timeout_ms": 2000,
                    "network": "host"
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
        assert!(tools[0].is_network_tool());

        let out = tools[0].execute_raw(r#"{"msg":"hi"}"#).await.unwrap();
        assert_eq!(out, "hello from mock");
    }

    #[tokio::test]
    async fn mcp_adapter_network_classification_follows_server_policy() {
        let mut client = McpClient::connect(mock_config(2_000)).await.unwrap();
        let tools = client.list_tools().await.unwrap();
        let shared = Arc::new(Mutex::new(client));
        let denied = McpToolAdapter::new("mock", tools[0].clone(), Arc::clone(&shared));
        assert!(!denied.is_network_tool());
        let allowed = McpToolAdapter::new("mock", tools[0].clone(), shared)
            .with_network(McpNetworkPolicy::Host);
        assert!(allowed.is_network_tool());
    }
}
