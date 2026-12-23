//! Generic ACP (Agent Client Protocol) driver over newline-delimited JSON-RPC on stdio.
//!
//! Spawns an ACP-speaking agent CLI (or bridge) inside the same `bwrap` sandbox
//! and process-group isolation used by the headless CLI drivers, performs the
//! `initialize` -> `session/new` (or `session/load`) -> `session/prompt`
//! handshake, maps `session/update` notifications to [`DriverEvent`]s, and
//! denies interactive `session/request_permission` requests by default until
//! an approval handler is wired in.

use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tacet_core::permissions::{ToolPermissionDecision, ToolPermissionGate};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::cli_runner::{build_driver_command, error_from, str_at, u64_at, DriverFuture};
use crate::{
    kill_process_tree, parse_quota_error, terminate_child, Driver, DriverConfig, DriverError,
    DriverEvent, DriverEventSender, DriverKind, DriverRunRequest, ProcessGroupGuard,
};

const MAX_STDERR_BYTES: usize = 64 * 1024;
const PROTOCOL_VERSION: u64 = 1;
const CANCEL_GRACE_MS: u64 = 200;
const SHUTDOWN_GRACE_MS: u64 = 500;

#[derive(Default)]
struct AcpRunState {
    pid: Mutex<Option<u32>>,
    cancelled: AtomicBool,
    cancel_tx: Mutex<Option<mpsc::Sender<String>>>,
    session_id: Mutex<Option<String>>,
}

impl AcpRunState {
    fn set_pid(&self, pid: Option<u32>) {
        *self.pid.lock().unwrap_or_else(|err| err.into_inner()) = pid;
    }

    fn set_cancel_tx(&self, tx: Option<mpsc::Sender<String>>) {
        *self.cancel_tx.lock().unwrap_or_else(|err| err.into_inner()) = tx;
    }

    fn set_session_id(&self, session_id: Option<String>) {
        *self
            .session_id
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = session_id;
    }

    fn cancel_now(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let mut pid = self.pid.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(pid) = pid.take() {
            kill_process_tree(pid);
        }
    }

    async fn cancel_graceful(&self) -> Result<(), DriverError> {
        self.cancelled.store(true, Ordering::SeqCst);
        let tx = self
            .cancel_tx
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        let session_id = self
            .session_id
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone();
        if let (Some(tx), Some(session_id)) = (tx, session_id) {
            let notif = json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": session_id }
            });
            let _ = tx.send(notif.to_string()).await;
            tokio::time::sleep(Duration::from_millis(CANCEL_GRACE_MS)).await;
        }
        self.cancel_now();
        Ok(())
    }
}

struct StateClear<'a>(&'a AcpRunState);

impl Drop for StateClear<'_> {
    fn drop(&mut self) {
        self.0.set_pid(None);
        self.0.set_cancel_tx(None);
        self.0.set_session_id(None);
    }
}

/// Drives any ACP-compatible CLI or bridge over JSON-RPC stdio.
pub struct AcpDriver {
    config: DriverConfig,
    state: AcpRunState,
    permission_gate: Option<Arc<dyn ToolPermissionGate>>,
}

impl AcpDriver {
    /// Creates a new ACP driver from static configuration.
    pub fn new(config: DriverConfig) -> Self {
        Self {
            config,
            state: AcpRunState::default(),
            permission_gate: None,
        }
    }

    /// Attaches an interactive [`ToolPermissionGate`] used to resolve ACP
    /// `session/request_permission` requests. When unset, permissions are
    /// denied by default.
    pub fn with_permission_gate(mut self, gate: Arc<dyn ToolPermissionGate>) -> Self {
        self.permission_gate = Some(gate);
        self
    }
}

impl Driver for AcpDriver {
    fn kind(&self) -> DriverKind {
        self.config.kind
    }

    fn transport(&self) -> crate::DriverTransport {
        crate::DriverTransport::Acp
    }

    fn run<'a>(&'a self, request: DriverRunRequest, events: DriverEventSender) -> DriverFuture<'a> {
        let gate = self.permission_gate.clone();
        Box::pin(async move { run_acp(&self.config, request, &self.state, gate, events).await })
    }

    fn cancel<'a>(&'a self) -> DriverFuture<'a> {
        Box::pin(async move { self.state.cancel_graceful().await })
    }

    fn request_cancel(&self) {
        self.state.cancel_now();
    }
}

async fn send_json(tx: &mpsc::Sender<String>, payload: &Value) -> Result<(), DriverError> {
    tx.send(payload.to_string())
        .await
        .map_err(|_| DriverError::Io("ACP stdin channel closed".into()))
}

fn rpc_error_to_driver_error(error: &Value, raw_line: &str) -> DriverError {
    let message = str_at(error, "/message")
        .or_else(|| str_at(error, "/data/message"))
        .unwrap_or(raw_line);
    error_from(message, raw_line)
}

fn map_session_update(params: &Value) -> Vec<DriverEvent> {
    let Some(update) = params.get("update") else {
        return Vec::new();
    };
    let kind = str_at(update, "/sessionUpdate")
        .or_else(|| str_at(update, "/type"))
        .unwrap_or_default();
    match kind {
        "agent_message_chunk" => {
            let mut events = Vec::new();
            if let Some(text) = str_at(update, "/content/text").filter(|t| !t.is_empty()) {
                events.push(DriverEvent::Output { text: text.into() });
            } else if let Some(blocks) = update.pointer("/content").and_then(Value::as_array) {
                for block in blocks {
                    if let Some(text) = str_at(block, "/text").filter(|t| !t.is_empty()) {
                        events.push(DriverEvent::Output { text: text.into() });
                    }
                }
            }
            events
        }
        "tool_call" | "tool_call_update" => {
            let tool = str_at(update, "/title")
                .or_else(|| str_at(update, "/toolName"))
                .or_else(|| str_at(update, "/name"))
                .unwrap_or("tool");
            let status = str_at(update, "/status").unwrap_or("update");
            vec![DriverEvent::Progress {
                message: format!("{tool}: {status}"),
            }]
        }
        "plan" => vec![DriverEvent::Progress {
            message: "plan updated".into(),
        }],
        _ => Vec::new(),
    }
}

fn extract_usage(result: &Value) -> Option<DriverEvent> {
    let usage = result.get("usage")?;
    let input = u64_at(usage, "/inputTokens")
        .or_else(|| u64_at(usage, "/input_tokens"))
        .unwrap_or(0);
    let output = u64_at(usage, "/outputTokens")
        .or_else(|| u64_at(usage, "/output_tokens"))
        .unwrap_or(0);
    let cached =
        u64_at(usage, "/cachedInputTokens").or_else(|| u64_at(usage, "/cached_input_tokens"));
    Some(DriverEvent::Usage {
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: cached,
    })
}

fn pick_option_id(params: Option<&Value>, kinds: &[&str]) -> Option<String> {
    let options = params?.get("options")?.as_array()?;
    for wanted in kinds {
        if let Some(id) = options.iter().find_map(|opt| {
            if str_at(opt, "/kind") == Some(*wanted) {
                str_at(opt, "/optionId").map(str::to_string)
            } else {
                None
            }
        }) {
            return Some(id);
        }
    }
    None
}

fn build_deny_permission_response(id: &Value, params: Option<&Value>) -> Value {
    let outcome = match pick_option_id(params, &["reject_once", "reject_always"]) {
        Some(option_id) => json!({ "outcome": "selected", "optionId": option_id }),
        None => json!({ "outcome": "cancelled" }),
    };
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": { "outcome": outcome }
    })
}

async fn resolve_permission_request(
    id: &Value,
    params: Option<&Value>,
    gate: Option<&Arc<dyn ToolPermissionGate>>,
) -> Value {
    let Some(gate) = gate else {
        return build_deny_permission_response(id, params);
    };
    let tool_name = params
        .and_then(|p| {
            str_at(p, "/toolCall/title")
                .or_else(|| str_at(p, "/toolCall/toolName"))
                .or_else(|| str_at(p, "/toolCall/kind"))
        })
        .unwrap_or("acp_tool");
    let arguments_json = params
        .and_then(|p| p.pointer("/toolCall/rawInput"))
        .map(|v| v.to_string())
        .unwrap_or_else(|| "{}".to_string());
    match gate.check(tool_name, &arguments_json).await {
        ToolPermissionDecision::Allow => {
            if let Some(option_id) = pick_option_id(params, &["allow_once", "allow_always"]) {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "outcome": { "outcome": "selected", "optionId": option_id } }
                })
            } else {
                build_deny_permission_response(id, params)
            }
        }
        ToolPermissionDecision::Deny(_) => build_deny_permission_response(id, params),
    }
}

async fn handle_incoming_non_target(
    value: &Value,
    stdin_tx: &mpsc::Sender<String>,
    gate: Option<&Arc<dyn ToolPermissionGate>>,
    events: &DriverEventSender,
) {
    let Some(method) = str_at(value, "/method") else {
        return;
    };
    if let Some(req_id) = value.get("id") {
        let reply = if method == "session/request_permission" {
            resolve_permission_request(req_id, value.get("params"), gate).await
        } else {
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("unsupported method: {method}") }
            })
        };
        let _ = send_json(stdin_tx, &reply).await;
        return;
    }
    if method == "session/update" {
        if let Some(params) = value.get("params") {
            for event in map_session_update(params) {
                let _ = events.send(event).await;
            }
        }
    }
}

async fn read_until_response<R: tokio::io::AsyncBufRead + Unpin>(
    lines: &mut tokio::io::Lines<R>,
    expected_id: u64,
    state: &AcpRunState,
    stdin_tx: &mpsc::Sender<String>,
    gate: Option<&Arc<dyn ToolPermissionGate>>,
    events: &DriverEventSender,
) -> Result<Value, DriverError> {
    loop {
        if state.cancelled.load(Ordering::SeqCst) {
            return Err(DriverError::Cancelled);
        }
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => {
                return if state.cancelled.load(Ordering::SeqCst) {
                    Err(DriverError::Cancelled)
                } else {
                    Err(DriverError::Io(
                        "ACP agent closed stdout before responding".into(),
                    ))
                };
            }
            Err(err) => {
                return if state.cancelled.load(Ordering::SeqCst) {
                    Err(DriverError::Cancelled)
                } else {
                    Err(DriverError::Io(err.to_string()))
                };
            }
        };
        if state.cancelled.load(Ordering::SeqCst) {
            return Err(DriverError::Cancelled);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            if let Some(quota_err) = parse_quota_error(trimmed) {
                return Err(quota_err);
            }
            continue;
        };
        if value.get("method").is_some() {
            handle_incoming_non_target(&value, stdin_tx, gate, events).await;
            continue;
        }
        if value.get("id").and_then(Value::as_u64) == Some(expected_id) {
            if let Some(error) = value.get("error") {
                return Err(rpc_error_to_driver_error(error, trimmed));
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }
}

async fn run_acp(
    config: &DriverConfig,
    request: DriverRunRequest,
    state: &AcpRunState,
    gate: Option<Arc<dyn ToolPermissionGate>>,
    events: DriverEventSender,
) -> Result<(), DriverError> {
    state.cancelled.store(false, Ordering::SeqCst);
    let mut command = build_driver_command(config, &config.extra_args, &request)?;
    command.stdin(Stdio::piped());

    let mut child = command.spawn();
    for _ in 0..5 {
        if !matches!(&child, Err(err) if err.raw_os_error() == Some(26)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        child = command.spawn();
    }
    let mut child = child.map_err(|err| DriverError::Spawn {
        command: config.executable.clone(),
        message: err.to_string(),
    })?;

    let pid = child.id();
    state.set_pid(pid);
    let _clear = StateClear(state);
    let mut group = ProcessGroupGuard::new(pid);

    if state.cancelled.load(Ordering::SeqCst) {
        let _ = terminate_child(&mut child).await;
        return Err(DriverError::Cancelled);
    }

    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");

    let (stdin_tx, mut stdin_rx) = mpsc::channel::<String>(32);
    state.set_cancel_tx(Some(stdin_tx.clone()));

    let writer_task = tokio::spawn(async move {
        while let Some(line) = stdin_rx.recv().await {
            if stdin.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if stdin.write_all(b"\n").await.is_err() {
                break;
            }
            if stdin.flush().await.is_err() {
                break;
            }
        }
    });

    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let mut limited = (&mut stderr).take(MAX_STDERR_BYTES as u64);
        let _ = limited.read_to_end(&mut buf).await;
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut lines = BufReader::new(stdout).lines();

    let protocol_result: Result<(), DriverError> = async {
        // 1. initialize
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {},
                "clientInfo": {
                    "name": "tacet",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        });
        send_json(&stdin_tx, &init_req).await?;
        let _ =
            read_until_response(&mut lines, 1, state, &stdin_tx, gate.as_ref(), &events).await?;

        // 2. session/new or session/load
        let cwd = request.workdir.to_string_lossy().into_owned();
        let session_req = if let Some(sid) = &request.session_id {
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/load",
                "params": {
                    "sessionId": sid,
                    "cwd": cwd,
                    "mcpServers": []
                }
            })
        } else {
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": {
                    "cwd": cwd,
                    "mcpServers": []
                }
            })
        };
        send_json(&stdin_tx, &session_req).await?;
        let session_res =
            read_until_response(&mut lines, 2, state, &stdin_tx, gate.as_ref(), &events).await?;
        let session_id = str_at(&session_res, "/sessionId")
            .map(str::to_string)
            .or_else(|| request.session_id.clone())
            .ok_or_else(|| DriverError::Io("ACP session response missing sessionId".into()))?;
        state.set_session_id(Some(session_id.clone()));

        // 3. session/prompt
        let prompt_req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{ "type": "text", "text": request.prompt }]
            }
        });
        send_json(&stdin_tx, &prompt_req).await?;
        let prompt_res =
            read_until_response(&mut lines, 3, state, &stdin_tx, gate.as_ref(), &events).await?;
        if let Some(usage) = extract_usage(&prompt_res) {
            let _ = events.send(usage).await;
        }
        Ok(())
    }
    .await;

    // Close stdin so the ACP agent can exit cleanly.
    state.set_cancel_tx(None);
    drop(stdin_tx);
    let _ = writer_task.await;

    match protocol_result {
        Ok(()) => {
            let exit_code =
                match tokio::time::timeout(Duration::from_millis(SHUTDOWN_GRACE_MS), child.wait())
                    .await
                {
                    Ok(Ok(status)) => status.code().unwrap_or(0),
                    _ => {
                        let _ = terminate_child(&mut child).await;
                        0
                    }
                };
            group.kill();
            let _ = stderr_task.await;
            let _ = events.send(DriverEvent::Completed { exit_code }).await;
            Ok(())
        }
        Err(err) => {
            let _ = terminate_child(&mut child).await;
            group.kill();
            let stderr_text = stderr_task.await.unwrap_or_default();
            if state.cancelled.load(Ordering::SeqCst) {
                return Err(DriverError::Cancelled);
            }
            let final_err = if matches!(err, DriverError::Io(_)) {
                parse_quota_error(&stderr_text).unwrap_or(err)
            } else {
                err
            };
            let _ = events
                .send(DriverEvent::Failed {
                    message: final_err.to_string(),
                })
                .await;
            Err(final_err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_runner::test_support::run_script;

    const MOCK_ACP_OK: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sess-1"}}'
      ;;
    *'"method":"session/prompt"'*)
      printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-1","update":{"sessionUpdate":"tool_call","title":"read_file","status":"in_progress"}}}'
      printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Hello ACP"}}}}'
      printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn","usage":{"inputTokens":10,"outputTokens":4,"cachedInputTokens":2}}}'
      ;;
  esac
done
"#;

    const MOCK_ACP_QUOTA: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sess-q"}}'
      ;;
    *'"method":"session/prompt"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"Rate limit exceeded, resets at 2026-12-24T00:00:00Z"}}'
      ;;
  esac
done
"#;

    const MOCK_ACP_HANG: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sess-h"}}'
      ;;
    *'"method":"session/prompt"'*)
      printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-h","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"working..."}}}}'
      sleep 30
      ;;
  esac
done
"#;

    const MOCK_ACP_PERMISSION: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sess-p"}}'
      ;;
    *'"method":"session/prompt"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"sessionId":"sess-p","options":[{"optionId":"allow","kind":"allow_once"},{"optionId":"deny","kind":"reject_once"}]}}'
      ;;
    *'"id":99'*)
      case "$line" in
        *'"optionId":"deny"'*)
          printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-p","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"denied as expected"}}}}'
          printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
          ;;
        *)
          printf '%s\n' '{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"unexpected permission outcome"}}'
          ;;
      esac
      ;;
  esac
done
"#;

    #[tokio::test]
    async fn acp_stream_quota_cancel_and_permission_deny() {
        let (result, events) = run_script("acp-ok", MOCK_ACP_OK, false, AcpDriver::new).await;
        assert_eq!(result, Ok(()));
        assert!(matches!(
            &events[0],
            DriverEvent::Progress { message } if message == "read_file: in_progress"
        ));
        assert!(matches!(
            &events[1],
            DriverEvent::Output { text } if text == "Hello ACP"
        ));
        assert!(matches!(
            &events[2],
            DriverEvent::Usage {
                input_tokens: 10,
                output_tokens: 4,
                cached_input_tokens: Some(2)
            }
        ));
        assert!(matches!(
            &events[3],
            DriverEvent::Completed { exit_code: 0 }
        ));

        let (result, _) = run_script("acp-quota", MOCK_ACP_QUOTA, false, AcpDriver::new).await;
        assert!(matches!(result, Err(DriverError::QuotaExhausted { .. })));

        let (result, _) = run_script("acp-hang", MOCK_ACP_HANG, true, AcpDriver::new).await;
        assert_eq!(result, Err(DriverError::Cancelled));

        let (result, events) =
            run_script("acp-perm", MOCK_ACP_PERMISSION, false, AcpDriver::new).await;
        assert_eq!(result, Ok(()));
        assert!(events
            .iter()
            .any(|e| matches!(e, DriverEvent::Output { text } if text == "denied as expected")));
    }

    #[tokio::test]
    async fn acp_permission_gate_allows_when_approved() {
        const MOCK_ACP_ALLOW: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
      ;;
    *'"method":"session/new"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sess-a"}}'
      ;;
    *'"method":"session/prompt"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":42,"method":"session/request_permission","params":{"sessionId":"sess-a","toolCall":{"title":"write_file","rawInput":{"path":"a.txt"}},"options":[{"optionId":"allow","kind":"allow_once"},{"optionId":"deny","kind":"reject_once"}]}}'
      ;;
    *'"id":42'*)
      case "$line" in
        *'"optionId":"allow"'*)
          printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sess-a","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"allowed by gate"}}}}'
          printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
          ;;
        *)
          printf '%s\n' '{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"expected allow"}}'
          ;;
      esac
      ;;
  esac
done
"#;
        let gate: Arc<dyn ToolPermissionGate> = Arc::new(tacet_core::permissions::AllowAllGate);
        let (result, events) = run_script("acp-allow", MOCK_ACP_ALLOW, false, |cfg| {
            AcpDriver::new(cfg).with_permission_gate(gate)
        })
        .await;
        assert_eq!(result, Ok(()));
        assert!(events
            .iter()
            .any(|e| matches!(e, DriverEvent::Output { text } if text == "allowed by gate")));
    }
}
