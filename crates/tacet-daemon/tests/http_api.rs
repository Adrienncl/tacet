use std::collections::BTreeSet;
use std::fs;
use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{json, Value};
use tacet_core::engine::EngineConfig;
use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall};
use tacet_core::memory::{SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_daemon::parse_api_public_url;
use tacet_daemon::{
    parse_api_bind, resolve_api_token, ApiToken, Daemon, DaemonConfig, DaemonError, TaskLimits,
    API_SCHEMA_VERSION, DEFAULT_ARCHIVE_SEARCH_LIMIT, DEFAULT_AUDIT_EXPORT_LIMIT,
    DEFAULT_AUDIT_LIMIT, DEFAULT_MEMORY_LIMIT, DEFAULT_SESSION_SUMMARY_CHARS, DEFAULT_TASKS_LIMIT,
    MAX_API_BODY_BYTES, MAX_API_PROMPT_BYTES, MAX_API_SESSION_TITLE_BYTES, MAX_ARCHIVE_LIMIT,
    MAX_ARCHIVE_PAYLOAD_BYTES, MAX_ARCHIVE_RESPONSE_BYTES, MAX_ARCHIVE_SEARCH_LIMIT,
    MAX_ARCHIVE_SEARCH_QUERY_BYTES, MAX_ARCHIVE_SEARCH_RESPONSE_BYTES,
    MAX_ARCHIVE_SEARCH_SNIPPET_CHARS, MAX_AUDIT_EXPORT_BYTES, MAX_AUDIT_EXPORT_LIMIT,
    MAX_AUDIT_INTEGRITY_RESPONSE_BYTES, MAX_AUDIT_LIMIT, MAX_EVENT_TEXT_BYTES,
    MAX_MEMORY_CONTENT_BYTES, MAX_MEMORY_SOURCE_BYTES, MAX_METRICS_RESPONSE_BYTES,
    MAX_PLANNING_RESPONSE_BYTES, MAX_PREVIEW_FRAME_BYTES, MAX_SESSIONS_LIMIT,
    MAX_SESSION_DETAIL_CONTENT_BYTES, MAX_SESSION_DETAIL_MESSAGES,
    MAX_SESSION_DETAIL_RESPONSE_BYTES, MAX_SESSION_SUMMARY_CHARS,
    MAX_SESSION_SUMMARY_RESPONSE_BYTES, MAX_SETTINGS_RESPONSE_BYTES, MAX_SSE_EVENT_BYTES,
    MAX_TEAM_RESPONSE_BYTES,
};
use tacet_store::{
    AuditEventInput, MessageRole, RetentionPolicy, SchedulerRunUpdate, Store, TurnAccounting,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::{mpsc, oneshot, Notify};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tacet_http_{label}_{}_{ts}_{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn base_config(dir: &TempDir, engine_config: EngineConfig, grace: Duration) -> DaemonConfig {
    let mut config = DaemonConfig::new(
        dir.path().join("daemon.sock"),
        dir.path().join("daemon-health.json"),
        dir.path().join("sessions.sqlite"),
    );
    config.engine_config = engine_config;
    config.shutdown_grace = grace;
    config.schedules_path = dir.path().join("schedules.json");
    config.drivers_config_path = dir.path().join("drivers.json");
    config.api_bind = "127.0.0.1:0".parse().unwrap();
    config
}

type Seen = Arc<Mutex<Vec<(String, Vec<tacet_core::memory::ConversationMessage>)>>>;

struct StubProvider {
    seen: Seen,
    started: Option<mpsc::UnboundedSender<()>>,
    release: Option<Arc<Notify>>,
}

impl StubProvider {
    fn new(seen: Seen) -> Self {
        Self {
            seen,
            started: None,
            release: None,
        }
    }

    fn slow(started: mpsc::UnboundedSender<()>, release: Arc<Notify>) -> Self {
        Self {
            seen: Arc::new(Mutex::new(Vec::new())),
            started: Some(started),
            release: Some(release),
        }
    }
}

impl LlmProvider for StubProvider {
    fn complete<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        self.seen
            .lock()
            .unwrap()
            .push((current_user_input.to_string(), history.messages().to_vec()));

        if current_user_input.starts_with("fail") {
            return Box::pin(async { Err("simulated provider failure".to_string()) });
        }
        if let Some(secret) = current_user_input.strip_prefix("echo-secret ") {
            let answer = format!("reported {secret} and Authorization: Bearer {secret}");
            return Box::pin(async move {
                Ok(final_response(
                    &answer,
                    TokenUsage {
                        prompt_tokens: 5,
                        completion_tokens: 5,
                        cached_tokens: 0,
                    },
                ))
            });
        }
        if current_user_input.starts_with("slow") {
            let started = self.started.clone();
            let release = self.release.clone();
            return Box::pin(async move {
                if let Some(started) = started {
                    let _ = started.send(());
                }
                if let Some(release) = release {
                    release.notified().await;
                }
                Ok(final_response(
                    "slow answer",
                    TokenUsage {
                        prompt_tokens: 7,
                        completion_tokens: 3,
                        cached_tokens: 0,
                    },
                ))
            });
        }
        if current_user_input.starts_with("use-tool") && scratchpad.entries().is_empty() {
            return Box::pin(async {
                Ok(LlmResponse {
                    output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                        id: "call_1".to_string(),
                        name: "list_files".to_string(),
                        arguments_json: r#"{"path":"."}"#.to_string(),
                    }]),
                    usage: TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 2,
                        cached_tokens: 3,
                    },
                })
            });
        }
        if current_user_input.starts_with("exhaust") {
            if tools.is_empty() {
                return Box::pin(async {
                    Ok(final_response("exhaust answer", TokenUsage::default()))
                });
            }
            return Box::pin(async {
                Ok(LlmResponse {
                    output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                        id: "call_x".to_string(),
                        name: "list_files".to_string(),
                        arguments_json: r#"{"path":"."}"#.to_string(),
                    }]),
                    usage: TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 2,
                        cached_tokens: 0,
                    },
                })
            });
        }
        if let Some(command) = current_user_input.strip_prefix("shell-tool ") {
            if scratchpad.entries().is_empty() {
                let arguments_json = serde_json::to_string(&json!({"command": command})).unwrap();
                return Box::pin(async move {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: "call_shell".to_string(),
                            name: "run_shell".to_string(),
                            arguments_json,
                        }]),
                        usage: TokenUsage {
                            prompt_tokens: 10,
                            completion_tokens: 2,
                            cached_tokens: 0,
                        },
                    })
                });
            }
        }
        if let Some(path) = current_user_input.strip_prefix("write-tool ") {
            if scratchpad.entries().is_empty() {
                let arguments_json = serde_json::to_string(&json!({
                    "path": path.trim(),
                    "content": "approved-content"
                }))
                .unwrap();
                return Box::pin(async move {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: "call_write".to_string(),
                            name: "write_file".to_string(),
                            arguments_json,
                        }]),
                        usage: TokenUsage {
                            prompt_tokens: 10,
                            completion_tokens: 2,
                            cached_tokens: 0,
                        },
                    })
                });
            }
        }
        if current_user_input.starts_with("big-answer") {
            let answer = format!("{}TAIL", "y".repeat(MAX_EVENT_TEXT_BYTES * 2));
            return Box::pin(async move { Ok(final_response(&answer, TokenUsage::default())) });
        }

        let answer = format!("answer for {} chars", current_user_input.chars().count());
        Box::pin(async move {
            Ok(final_response(
                &answer,
                TokenUsage {
                    prompt_tokens: 12,
                    completion_tokens: 4,
                    cached_tokens: 2,
                },
            ))
        })
    }
}

fn final_response(answer: &str, usage: TokenUsage) -> LlmResponse {
    LlmResponse {
        output: LlmTurnOutput::FinalAnswer(answer.to_string()),
        usage,
    }
}

async fn wait_for_health(path: &Path, predicate: impl Fn(&Value) -> bool, label: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(value) = serde_json::from_str::<Value>(&content) {
                if predicate(&value) {
                    return;
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {label}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn start_daemon<P: LlmProvider + 'static>(
    daemon: Daemon<P>,
    health_path: &Path,
) -> (
    oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), DaemonError>>,
) {
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let health_path = health_path.to_path_buf();
    let handle = tokio::spawn(async move {
        daemon
            .run_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    wait_for_health(
        &health_path,
        |health| health["state"] == "ready",
        "health ready",
    )
    .await;
    (shutdown_tx, handle)
}

async fn start_api_daemon<P: LlmProvider + 'static>(
    config: DaemonConfig,
    daemon: Daemon<P>,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), DaemonError>>,
) {
    let slot = Arc::new(OnceLock::new());
    let daemon = daemon.with_api_addr_slot(Arc::clone(&slot));
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
    let addr = *slot.get().expect("API bind address must be published");
    assert!(addr.ip().is_loopback(), "API must bind loopback: {addr}");
    assert_ne!(addr.port(), 0, "API port must be resolved: {addr}");
    (addr, shutdown_tx, handle)
}

async fn socket_request(socket: &Path, request: &Value) -> Value {
    let stream = UnixStream::connect(socket).await.unwrap();
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let raw = request.to_string();
    write_half.write_all(raw.as_bytes()).await.unwrap();
    write_half.write_all(b"\n").await.unwrap();
    write_half.flush().await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert!(!line.is_empty(), "daemon closed socket without response");
    serde_json::from_str(&line).unwrap()
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|err| {
            panic!(
                "invalid JSON body ({err}): {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

async fn read_http_line(reader: &mut BufReader<TcpStream>) -> std::io::Result<String> {
    let mut buf = Vec::new();
    let read = reader.read_until(b'\n', &mut buf).await?;
    if read == 0 && buf.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "unexpected EOF while reading HTTP line",
        ));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn read_http_head(
    reader: &mut BufReader<TcpStream>,
) -> std::io::Result<(u16, Vec<(String, String)>)> {
    let status_line = read_http_line(reader).await?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("bad HTTP status line: {status_line:?}"),
            )
        })?;
    let mut headers = Vec::new();
    loop {
        let line = read_http_line(reader).await?;
        if line.trim().is_empty() {
            break;
        }
        if let Some((key, value)) = line.trim_end().split_once(':') {
            headers.push((key.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    Ok((status, headers))
}

async fn send_raw_http(addr: SocketAddr, raw: &[u8]) -> std::io::Result<HttpResponse> {
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(raw).await?;
    stream.flush().await?;
    let mut reader = BufReader::new(stream);
    let (status, headers) = read_http_head(&mut reader).await?;
    let chunked = headers.iter().any(|(key, value)| {
        key == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
    });
    let content_length = headers
        .iter()
        .find(|(key, _)| key == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok());
    let body = if chunked {
        let mut body = Vec::new();
        loop {
            let size_line = read_http_line(&mut reader).await?;
            let size_text = size_line.trim().split(';').next().unwrap_or("");
            let size = usize::from_str_radix(size_text, 16).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("bad chunk size: {size_line:?}"),
                )
            })?;
            if size == 0 {
                loop {
                    let trailer = read_http_line(&mut reader).await?;
                    if trailer.trim().is_empty() {
                        break;
                    }
                }
                break;
            }
            let mut chunk = vec![0u8; size];
            reader.read_exact(&mut chunk).await?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).await?;
            body.extend_from_slice(&chunk);
        }
        body
    } else if let Some(length) = content_length {
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).await?;
        body
    } else {
        let mut body = Vec::new();
        reader.read_to_end(&mut body).await?;
        body
    };
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

async fn http_method(addr: SocketAddr, method: &str, path: &str) -> HttpResponse {
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    send_raw_http(addr, raw.as_bytes()).await.unwrap()
}

async fn http_get(addr: SocketAddr, path: &str) -> HttpResponse {
    http_method(addr, "GET", path).await
}

struct SseConnection {
    reader: BufReader<TcpStream>,
    chunked: bool,
    buffer: Vec<u8>,
    eof: bool,
    status: u16,
    headers: Vec<(String, String)>,
}

impl SseConnection {
    async fn open(addr: SocketAddr, path: &str) -> Self {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut reader = BufReader::new(stream);
        let (status, headers) = read_http_head(&mut reader).await.unwrap();
        let chunked = headers.iter().any(|(key, value)| {
            key == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
        });
        Self {
            reader,
            chunked,
            buffer: Vec::new(),
            eof: false,
            status,
            headers,
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    async fn read_more(&mut self) -> std::io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        if self.chunked {
            let line = read_http_line(&mut self.reader).await?;
            let size_text = line.trim().split(';').next().unwrap_or("");
            let size = usize::from_str_radix(size_text, 16).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("bad chunk size: {line:?}"),
                )
            })?;
            if size == 0 {
                loop {
                    let trailer = read_http_line(&mut self.reader).await?;
                    if trailer.trim().is_empty() {
                        break;
                    }
                }
                self.eof = true;
                return Ok(false);
            }
            let mut chunk = vec![0u8; size];
            self.reader.read_exact(&mut chunk).await?;
            let mut crlf = [0u8; 2];
            self.reader.read_exact(&mut crlf).await?;
            self.buffer.extend_from_slice(&chunk);
            Ok(true)
        } else {
            let mut temp = [0u8; 1024];
            let read = self.reader.read(&mut temp).await?;
            if read == 0 {
                self.eof = true;
                return Ok(false);
            }
            self.buffer.extend_from_slice(&temp[..read]);
            Ok(true)
        }
    }

    async fn next_frame(&mut self) -> std::io::Result<Option<String>> {
        loop {
            if let Some(pos) = self.buffer.windows(2).position(|window| window == b"\n\n") {
                let frame = String::from_utf8_lossy(&self.buffer[..pos]).into_owned();
                self.buffer.drain(..pos + 2);
                return Ok(Some(frame));
            }
            if let Some(pos) = self
                .buffer
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
            {
                let frame = String::from_utf8_lossy(&self.buffer[..pos]).replace("\r\n", "\n");
                self.buffer.drain(..pos + 4);
                return Ok(Some(frame));
            }
            if !self.read_more().await? {
                if self.buffer.is_empty() {
                    return Ok(None);
                }
                let frame = String::from_utf8_lossy(&self.buffer).into_owned();
                self.buffer.clear();
                return Ok(Some(frame));
            }
        }
    }

    async fn next_data(&mut self) -> std::io::Result<Option<Value>> {
        loop {
            let Some(frame) = self.next_frame().await? else {
                return Ok(None);
            };
            let mut data_lines = Vec::new();
            for line in frame.lines() {
                if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.trim_start().to_string());
                }
            }
            if data_lines.is_empty() {
                continue;
            }
            let text = data_lines.join("\n");
            let value = serde_json::from_str(&text).map_err(|err| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("invalid SSE JSON: {err}: {text}"),
                )
            })?;
            return Ok(Some(value));
        }
    }

    async fn read_handshake(&mut self) -> String {
        let frame = tokio::time::timeout(Duration::from_secs(2), self.next_frame())
            .await
            .expect("timed out reading SSE handshake")
            .unwrap()
            .expect("SSE stream closed before handshake");
        assert_eq!(frame, ": connected", "unexpected SSE handshake: {frame:?}");
        frame
    }
}

async fn collect_sse_until(
    sse: &mut SseConnection,
    predicate: impl Fn(&[Value]) -> bool,
) -> Vec<Value> {
    let collect = async {
        let mut events = Vec::new();
        while let Some(event) = sse.next_data().await.unwrap() {
            events.push(event);
            if predicate(&events) {
                break;
            }
        }
        events
    };
    tokio::time::timeout(Duration::from_secs(3), collect)
        .await
        .expect("timed out collecting SSE events")
}

fn keys(value: &Value) -> BTreeSet<String> {
    value
        .as_object()
        .unwrap_or_else(|| panic!("expected JSON object, got {value}"))
        .keys()
        .cloned()
        .collect()
}

fn expected_keys(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|key| (*key).to_string()).collect()
}

fn metrics_summary_keys() -> BTreeSet<String> {
    expected_keys(&[
        "prompt_tokens",
        "completion_tokens",
        "cached_tokens",
        "total_tokens",
        "tool_calls_count",
        "raw_tool_chars",
        "sent_tool_chars",
        "tool_rust_ms",
        "llm_ms",
        "history_compactions",
        "history_compacted_chars",
    ])
}

fn event_types(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|event| event["type"].as_str().unwrap_or("").to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_api_serves_read_only_endpoints_and_pins_json_contract() {
    let tmp = TempDir::new("endpoints");
    let config = base_config(
        &tmp,
        EngineConfig {
            max_tool_calls: Some(1),
            ..EngineConfig::default()
        },
        Duration::from_secs(2),
    );
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store.create_session("empty-session").unwrap();
    }
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)));
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let socket_health = socket_request(&config.socket_path, &json!({"op": "health"})).await;
    assert_eq!(socket_health["ok"], true);
    assert_eq!(socket_health["health"]["state"], "ready");

    let r1 = socket_request(
        &config.socket_path,
        &json!({
            "op": "turn",
            "session_id": "alpha",
            "prompt": "use-tool prompt-sentinel-alpha"
        }),
    )
    .await;
    assert_eq!(r1["ok"], true, "turn1: {r1}");
    let r2 = socket_request(
        &config.socket_path,
        &json!({
            "op": "turn",
            "session_id": "alpha",
            "prompt": "use-tool second-alpha"
        }),
    )
    .await;
    assert_eq!(r2["ok"], true, "turn2: {r2}");
    let r3 = socket_request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "beta", "prompt": "hello beta"}),
    )
    .await;
    assert_eq!(r3["ok"], true, "turn3: {r3}");
    let failed = socket_request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "gamma", "prompt": "fail please"}),
    )
    .await;
    assert_eq!(failed["ok"], false);
    assert_eq!(failed["error"]["code"], "provider_error");

    // Health contract.
    let health = http_get(addr, "/v1/health").await;
    assert_eq!(health.status, 200);
    assert_eq!(health.header("content-type"), Some("application/json"));
    let health_body = health.json();
    assert_eq!(
        keys(&health_body),
        expected_keys(&[
            "pid",
            "started_at",
            "state",
            "turns_completed",
            "turns_failed",
            "last_turn_at",
            "scheduler",
            "task_budget",
            "emergency_stop"
        ])
    );
    assert_eq!(health_body["emergency_stop"]["active"], false);
    assert!(health_body["task_budget"]["day"].is_string());
    assert_eq!(
        keys(&health_body["task_budget"]),
        expected_keys(&[
            "day",
            "runs_used",
            "runs_limit",
            "tokens_used",
            "tokens_limit",
            "tokens_per_task_limit"
        ])
    );
    assert_eq!(
        health_body["task_budget"]["tokens_per_task_limit"],
        tacet_store::DEFAULT_TASK_MAX_TOKENS_PER_TASK
    );
    assert_eq!(health_body["state"], "ready");
    assert_eq!(health_body["turns_completed"], 3);
    assert_eq!(health_body["turns_failed"], 1);
    assert_eq!(
        keys(&health_body["scheduler"]),
        expected_keys(&[
            "enabled_jobs",
            "next_due_at",
            "last_run_at",
            "last_run_job_id",
            "last_run_outcome",
            "last_run_tokens",
            "max_turns_per_day",
            "max_tokens_per_day"
        ])
    );

    // Sessions list contract, ordering, pagination and limit cap.
    let sessions_response = http_get(addr, "/v1/sessions").await;
    assert_eq!(sessions_response.status, 200);
    let sessions_body = sessions_response.json();
    assert_eq!(
        keys(&sessions_body),
        expected_keys(&["limit", "next_before", "sessions"])
    );
    assert_eq!(sessions_body["limit"], 50);
    assert!(sessions_body["next_before"].is_null());
    let sessions = sessions_body["sessions"].as_array().unwrap();
    assert_eq!(
        sessions.len(),
        3,
        "seeded empty session is listed and failed gamma must not exist"
    );
    let ids: Vec<&str> = sessions
        .iter()
        .map(|session| session["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"alpha"));
    assert!(ids.contains(&"beta"));
    assert!(ids.contains(&"empty-session"));
    assert!(!ids.contains(&"gamma"));
    let mut previous: Option<(i64, String)> = None;
    for session in sessions {
        assert_eq!(
            keys(session),
            expected_keys(&[
                "id",
                "created_at",
                "updated_at",
                "message_count",
                "archived_count"
            ])
        );
        let updated_at = session["updated_at"].as_i64().unwrap();
        let id = session["id"].as_str().unwrap().to_string();
        if let Some((prev_updated, prev_id)) = previous {
            assert!(
                updated_at < prev_updated || (updated_at == prev_updated && id > prev_id),
                "sessions must be newest updated_at first with id tie-break"
            );
        }
        previous = Some((updated_at, id));
    }
    let alpha_summary = sessions
        .iter()
        .find(|session| session["id"] == "alpha")
        .unwrap();
    assert_eq!(alpha_summary["message_count"], 5);
    assert_eq!(alpha_summary["archived_count"], 2);
    let beta_summary = sessions
        .iter()
        .find(|session| session["id"] == "beta")
        .unwrap();
    assert_eq!(beta_summary["message_count"], 3);
    assert_eq!(beta_summary["archived_count"], 0);
    let empty_summary = sessions
        .iter()
        .find(|session| session["id"] == "empty-session")
        .unwrap();
    assert_eq!(empty_summary["message_count"], 0);
    assert_eq!(empty_summary["archived_count"], 0);

    let page1 = http_get(addr, "/v1/sessions?limit=2").await;
    assert_eq!(page1.status, 200);
    let page1_body = page1.json();
    assert_eq!(page1_body["limit"], 2);
    assert_eq!(page1_body["sessions"].as_array().unwrap().len(), 2);
    let cursor = page1_body["next_before"]
        .as_str()
        .expect("next_before cursor expected")
        .to_string();
    let page2 = http_get(addr, &format!("/v1/sessions?limit=10&before={cursor}")).await;
    assert_eq!(page2.status, 200);
    let page2_body = page2.json();
    assert_eq!(page2_body["sessions"].as_array().unwrap().len(), 1);
    let page1_ids: Vec<&str> = page1_body["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["id"].as_str().unwrap())
        .collect();
    assert!(!page1_ids.contains(&page2_body["sessions"][0]["id"].as_str().unwrap()));
    assert!(page2_body["next_before"].is_null());
    let capped = http_get(addr, "/v1/sessions?limit=999999").await.json();
    assert_eq!(capped["limit"], MAX_SESSIONS_LIMIT);
    assert_eq!(capped["sessions"].as_array().unwrap().len(), 3);
    let bad_limit = http_get(addr, "/v1/sessions?limit=0").await;
    assert_eq!(bad_limit.status, 400);
    assert_eq!(bad_limit.json()["error"]["code"], "invalid_query");
    let bad_limit_text = http_get(addr, "/v1/sessions?limit=abc").await;
    assert_eq!(bad_limit_text.status, 400);
    assert_eq!(bad_limit_text.json()["error"]["code"], "invalid_query");

    // Session detail contract: permanent roles only, separate from archive.
    let detail = http_get(addr, "/v1/sessions/alpha").await;
    assert_eq!(detail.status, 200);
    let detail_body = detail.json();
    assert_eq!(keys(&detail_body), expected_keys(&["session", "messages"]));
    assert_eq!(
        keys(&detail_body["session"]),
        expected_keys(&["id", "created_at", "updated_at"])
    );
    assert_eq!(detail_body["session"]["id"], "alpha");
    let messages = detail_body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 5);
    let roles: Vec<&str> = messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        vec!["system", "user", "assistant", "user", "assistant"]
    );
    for (index, message) in messages.iter().enumerate() {
        assert_eq!(
            keys(message),
            expected_keys(&["position", "role", "content", "created_at"])
        );
        assert_eq!(message["position"], index as u64);
        assert!(matches!(
            message["role"].as_str().unwrap(),
            "system" | "user" | "assistant"
        ));
    }
    assert!(!detail_body.to_string().contains("ToolRequest"));
    assert!(!detail_body.to_string().contains("BoundedToolResult"));
    assert!(!detail_body.to_string().contains("list_files"));

    let unknown_detail = http_get(addr, "/v1/sessions/unknown-session").await;
    assert_eq!(unknown_detail.status, 404);
    assert_eq!(unknown_detail.json()["error"]["code"], "session_not_found");

    // Archive contract and separate pagination.
    let archive = http_get(addr, "/v1/sessions/alpha/archive").await;
    assert_eq!(archive.status, 200);
    let archive_body = archive.json();
    assert_eq!(
        keys(&archive_body),
        expected_keys(&["session_id", "limit", "next_before", "archived_turns"])
    );
    assert_eq!(archive_body["session_id"], "alpha");
    assert_eq!(archive_body["limit"], 20);
    assert!(archive_body["next_before"].is_null());
    let archive_turns = archive_body["archived_turns"].as_array().unwrap();
    assert_eq!(archive_turns.len(), 2);
    assert_eq!(archive_turns[0]["turn_index"], 1);
    assert_eq!(archive_turns[1]["turn_index"], 0);
    for turn in archive_turns {
        assert_eq!(
            keys(turn),
            expected_keys(&["turn_index", "payload", "created_at"])
        );
        assert!(turn["payload"].to_string().contains("list_files"));
    }
    let archive_page = http_get(addr, "/v1/sessions/alpha/archive?limit=1").await;
    assert_eq!(archive_page.status, 200);
    let archive_page_body = archive_page.json();
    assert_eq!(archive_page_body["limit"], 1);
    assert_eq!(
        archive_page_body["archived_turns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(archive_page_body["archived_turns"][0]["turn_index"], 1);
    assert_eq!(archive_page_body["next_before"], 1);
    let archive_page2 = http_get(addr, "/v1/sessions/alpha/archive?limit=1&before=1").await;
    assert_eq!(archive_page2.status, 200);
    let archive_page2_body = archive_page2.json();
    assert_eq!(
        archive_page2_body["archived_turns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(archive_page2_body["archived_turns"][0]["turn_index"], 0);
    assert!(archive_page2_body["next_before"].is_null());
    let archive_capped = http_get(addr, "/v1/sessions/alpha/archive?limit=99999")
        .await
        .json();
    assert_eq!(archive_capped["limit"], MAX_ARCHIVE_LIMIT);
    let unknown_archive = http_get(addr, "/v1/sessions/missing/archive").await;
    assert_eq!(unknown_archive.status, 404);
    assert_eq!(unknown_archive.json()["error"]["code"], "session_not_found");

    // Metrics contract, newest first, matching turn responses.
    let metrics = http_get(addr, "/v1/sessions/alpha/metrics").await;
    assert_eq!(metrics.status, 200);
    let metrics_body = metrics.json();
    assert_eq!(
        keys(&metrics_body),
        expected_keys(&["session_id", "limit", "metrics"])
    );
    assert_eq!(metrics_body["session_id"], "alpha");
    assert_eq!(metrics_body["limit"], 50);
    let metric_rows = metrics_body["metrics"].as_array().unwrap();
    assert_eq!(metric_rows.len(), 2);
    assert_eq!(metric_rows[0]["turn_index"], 1);
    assert_eq!(metric_rows[1]["turn_index"], 0);
    assert_eq!(metric_rows[0]["summary"], r2["metrics"]);
    assert_eq!(metric_rows[1]["summary"], r1["metrics"]);
    for row in metric_rows {
        assert_eq!(
            keys(row),
            expected_keys(&["turn_index", "created_at", "summary"])
        );
        assert_eq!(keys(&row["summary"]), metrics_summary_keys());
    }
    assert!(!metrics_body.to_string().contains("prompt-sentinel-alpha"));
    assert!(!metrics_body.to_string().contains("answer for"));
    let beta_metrics = http_get(addr, "/v1/sessions/beta/metrics").await;
    assert_eq!(beta_metrics.status, 200);
    let beta_metrics_body = beta_metrics.json();
    assert_eq!(beta_metrics_body["session_id"], "beta");
    let beta_rows = beta_metrics_body["metrics"].as_array().unwrap();
    assert_eq!(beta_rows.len(), 1);
    assert_eq!(beta_rows[0]["summary"], r3["metrics"]);
    let empty_metrics = http_get(addr, "/v1/sessions/empty-session/metrics").await;
    assert_eq!(empty_metrics.status, 200);
    let empty_metrics_body = empty_metrics.json();
    assert_eq!(empty_metrics_body["session_id"], "empty-session");
    assert_eq!(empty_metrics_body["metrics"], json!([]));
    let unknown_metrics = http_get(addr, "/v1/sessions/missing/metrics").await;
    assert_eq!(unknown_metrics.status, 404);
    assert_eq!(unknown_metrics.json()["error"]["code"], "session_not_found");

    // Structured 404 and 405 responses; every non-GET is refused.
    let unknown_route = http_get(addr, "/v1/nope").await;
    assert_eq!(unknown_route.status, 404);
    let unknown_body = unknown_route.json();
    assert_eq!(keys(&unknown_body), expected_keys(&["error"]));
    assert_eq!(
        keys(&unknown_body["error"]),
        expected_keys(&["code", "message"])
    );
    assert_eq!(unknown_body["error"]["code"], "not_found");
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        let response = http_method(addr, method, "/v1/sessions/alpha/metrics").await;
        assert_eq!(response.status, 405, "method {method}");
        assert_eq!(response.header("allow"), Some("GET"));
        let body = response.json();
        assert_eq!(body["error"]["code"], "method_not_allowed");
    }
    for method in ["POST", "PUT"] {
        let response = http_method(addr, method, "/v1/sessions/alpha").await;
        assert_eq!(response.status, 405, "method {method}");
        assert_eq!(response.header("allow"), Some("GET"));
        let body = response.json();
        assert_eq!(body["error"]["code"], "method_not_allowed");
    }
    for method in ["PATCH", "DELETE"] {
        let response = http_method(addr, method, "/v1/sessions/alpha").await;
        assert_eq!(response.status, 401, "method {method}");
    }

    // All GETs and refused methods leave the SQLite file byte-identical.
    let db_before = fs::read(&config.database_path).unwrap();
    for path in [
        "/v1/health",
        "/v1/sessions",
        "/v1/sessions/alpha",
        "/v1/sessions/alpha/archive",
        "/v1/sessions/alpha/metrics",
        "/v1/sessions/missing",
        "/v1/sessions/alpha/archive?limit=1&before=1",
        "/v1/events",
    ] {
        let response = if path == "/v1/events" {
            let mut sse = SseConnection::open(addr, path).await;
            let handshake = tokio::time::timeout(Duration::from_secs(2), sse.next_frame())
                .await
                .unwrap()
                .unwrap();
            drop(handshake);
            drop(sse);
            continue;
        } else {
            http_get(addr, path).await
        };
        assert!(
            response.status == 200 || response.status == 404,
            "unexpected status {} for {path}",
            response.status
        );
    }
    let _ = http_method(addr, "POST", "/v1/sessions/alpha").await;
    let _ = http_get(addr, "/v1/sessions/%ZZ").await;
    let db_after = fs::read(&config.database_path).unwrap();
    assert_eq!(
        db_before, db_after,
        "read-only HTTP requests must not mutate SQLite"
    );

    // Contract constants remain bounded and documented.
    const {
        assert!(API_SCHEMA_VERSION == 1);
        assert!(MAX_EVENT_TEXT_BYTES >= 1024);
        assert!(MAX_SSE_EVENT_BYTES <= 64 * 1024);
        assert!(MAX_ARCHIVE_PAYLOAD_BYTES <= MAX_ARCHIVE_RESPONSE_BYTES);
        assert!(MAX_METRICS_RESPONSE_BYTES <= 1024 * 1024);
        assert!(MAX_SESSION_DETAIL_MESSAGES > 0);
        assert!(MAX_SESSION_DETAIL_CONTENT_BYTES <= MAX_SESSION_DETAIL_RESPONSE_BYTES);
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn metrics_persist_for_socket_and_scheduled_turns_and_survive_restart() {
    let tmp = TempDir::new("metrics_restart");
    let config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    let schedules = json!({"schedules": [{
        "id": "job-due",
        "schedule": "* * * * *",
        "session_id": "sched-sess",
        "prompt": "scheduled prompt sentinel"
    }]});
    fs::write(
        &config.schedules_path,
        serde_json::to_string_pretty(&schedules).unwrap(),
    )
    .unwrap();
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store
            .initialize_scheduler_job("job-due", "sched-sess", 1, 1)
            .unwrap();
    }
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)));
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    wait_for_health(
        &config.health_path,
        |health| {
            health["scheduler"]["last_run_job_id"] == "job-due"
                && health["scheduler"]["last_run_outcome"] == "success"
        },
        "scheduled job completion",
    )
    .await;
    let health = http_get(addr, "/v1/health").await.json();
    let scheduled_tokens = health["scheduler"]["last_run_tokens"].as_u64().unwrap();

    let socket_turn = socket_request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "socket-sess", "prompt": "hello-socket"}),
    )
    .await;
    assert_eq!(socket_turn["ok"], true, "turn: {socket_turn}");
    let socket_metrics = socket_turn["metrics"].clone();

    let scheduled = http_get(addr, "/v1/sessions/sched-sess/metrics")
        .await
        .json();
    let scheduled_rows = scheduled["metrics"].as_array().unwrap();
    assert_eq!(scheduled_rows.len(), 1);
    assert_eq!(scheduled_rows[0]["turn_index"], 0);
    assert_eq!(
        scheduled_rows[0]["summary"]["total_tokens"],
        scheduled_tokens
    );
    assert_eq!(keys(&scheduled_rows[0]["summary"]), metrics_summary_keys());

    let socket_rows = http_get(addr, "/v1/sessions/socket-sess/metrics")
        .await
        .json();
    let socket_rows = socket_rows["metrics"].as_array().unwrap();
    assert_eq!(socket_rows.len(), 1);
    assert_eq!(socket_rows[0]["summary"], socket_metrics);
    let serialized_metrics = serde_json::to_string(&socket_rows).unwrap();
    assert!(!serialized_metrics.contains("hello-socket"));
    assert!(!serialized_metrics.contains("scheduled prompt sentinel"));
    assert!(!serialized_metrics.contains("answer for"));
    assert!(!serialized_metrics.contains("scheduled prompt sentinel"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();

    // Restart on the same database without the schedule; metrics survive.
    fs::write(&config.schedules_path, r#"{"schedules":[]}"#).unwrap();
    let seen2: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon2 = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen2)));
    let (addr2, shutdown_tx2, handle2) = start_api_daemon(config.clone(), daemon2).await;
    let restarted_socket = http_get(addr2, "/v1/sessions/socket-sess/metrics")
        .await
        .json();
    assert_eq!(
        restarted_socket["metrics"].as_array().unwrap()[0]["summary"],
        socket_metrics
    );
    let restarted_scheduled = http_get(addr2, "/v1/sessions/sched-sess/metrics")
        .await
        .json();
    assert_eq!(
        restarted_scheduled["metrics"].as_array().unwrap()[0]["summary"]["total_tokens"],
        scheduled_tokens
    );
    shutdown_tx2.send(()).unwrap();
    handle2.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_turn_and_failed_persistence_write_no_metrics() {
    let tmp = TempDir::new("failed_metrics");
    let mut config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    config.retention_policy =
        RetentionPolicy::new_with_turn_metrics(32, 32, 8, 200, 1024 * 1024).unwrap();
    let schedules = json!({"schedules": [{
        "id": "job-fail",
        "schedule": "* * * * *",
        "session_id": "sched-fail",
        "prompt": "fail scheduled"
    }]});
    fs::write(
        &config.schedules_path,
        serde_json::to_string_pretty(&schedules).unwrap(),
    )
    .unwrap();
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store
            .initialize_scheduler_job("job-fail", "sched-fail", 1, 1)
            .unwrap();
    }
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)));
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let failed = socket_request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "failed-socket", "prompt": "fail socket"}),
    )
    .await;
    assert_eq!(failed["ok"], false);

    let oversized = socket_request(
        &config.socket_path,
        &json!({
            "op": "turn",
            "session_id": "oversized-archive",
            "prompt": "use-tool archive too large"
        }),
    )
    .await;
    assert_eq!(oversized["ok"], false);
    assert_eq!(oversized["error"]["code"], "archive_too_large");

    wait_for_health(
        &config.health_path,
        |health| {
            health["scheduler"]["last_run_job_id"] == "job-fail"
                && health["scheduler"]["last_run_outcome"] != "success"
                && health["scheduler"]["last_run_outcome"] != Value::Null
        },
        "failed scheduled job",
    )
    .await;

    for session in ["failed-socket", "oversized-archive", "sched-fail"] {
        let detail = http_get(addr, &format!("/v1/sessions/{session}")).await;
        assert_eq!(detail.status, 404, "session {session} must not exist");
        let metrics = http_get(addr, &format!("/v1/sessions/{session}/metrics")).await;
        assert_eq!(metrics.status, 404, "metrics {session} must not exist");
    }
    let sessions = http_get(addr, "/v1/sessions").await.json();
    assert_eq!(sessions["sessions"], json!([]));

    {
        let store =
            Store::open_with_retention(&config.database_path, config.retention_policy).unwrap();
        assert!(store.load_messages("failed-socket").unwrap().is_empty());
        assert!(store
            .load_turn_metrics("failed-socket", 10)
            .unwrap()
            .is_empty());
        assert!(store.load_messages("oversized-archive").unwrap().is_empty());
        assert!(store
            .load_turn_metrics("oversized-archive", 10)
            .unwrap()
            .is_empty());
        assert!(store.load_messages("sched-fail").unwrap().is_empty());
        assert!(store
            .load_turn_metrics("sched-fail", 10)
            .unwrap()
            .is_empty());
        let runs = store.load_scheduler_runs().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].outcome, "failed");
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sse_streams_ordered_bounded_events_to_multiple_subscribers() {
    let tmp = TempDir::new("sse_events");
    let mut config = base_config(
        &tmp,
        EngineConfig {
            max_tool_calls: Some(2),
            history_max_chars: 1500,
            history_keep_recent_turns: 2,
            ..EngineConfig::default()
        },
        Duration::from_secs(2),
    );
    config.api_sse_keepalive = Duration::from_millis(50);
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store.create_session("long-session").unwrap();
        store
            .append_message("long-session", MessageRole::System, &config.system_prompt)
            .unwrap();
        for index in 0..3 {
            let user = format!("old-user-{index} {}", "u".repeat(500));
            let answer = format!("old-answer-{index} {}", "a".repeat(500));
            store
                .append_message("long-session", MessageRole::User, &user)
                .unwrap();
            store
                .append_message("long-session", MessageRole::Assistant, &answer)
                .unwrap();
        }
        for index in 0..2 {
            store
                .append_message(
                    "long-session",
                    MessageRole::User,
                    &format!("recent-user-{index}"),
                )
                .unwrap();
            store
                .append_message(
                    "long-session",
                    MessageRole::Assistant,
                    &format!("recent-answer-{index}"),
                )
                .unwrap();
        }
    }
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)));
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let mut sse_a = SseConnection::open(addr, "/v1/events").await;
    let mut sse_b = SseConnection::open(addr, "/v1/events").await;
    assert_eq!(sse_a.status, 200);
    assert_eq!(sse_a.header("content-type"), Some("text/event-stream"));
    assert_eq!(sse_a.header("cache-control"), Some("no-cache"));
    sse_a.read_handshake().await;
    sse_b.read_handshake().await;

    // A third subscriber disconnects cleanly; the others keep working.
    let mut sse_c = SseConnection::open(addr, "/v1/events").await;
    sse_c.read_handshake().await;
    drop(sse_c);

    let prompt_sentinel = "prompt-sentinel-events-do-not-echo";
    let turn1 = socket_request(
        &config.socket_path,
        &json!({
            "op": "turn",
            "session_id": "long-session",
            "prompt": prompt_sentinel
        }),
    )
    .await;
    assert_eq!(turn1["ok"], true, "turn1: {turn1}");
    let events_a = collect_sse_until(&mut sse_a, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == "long-session")
    })
    .await;
    let events_b = collect_sse_until(&mut sse_b, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == "long-session")
    })
    .await;
    assert_eq!(
        events_a, events_b,
        "all subscribers receive the same events"
    );
    let types = event_types(&events_a);
    assert!(
        types.contains(&"history_compacted".to_string()),
        "types: {types:?}"
    );
    assert!(
        types.contains(&"turn_started".to_string()),
        "types: {types:?}"
    );
    assert!(
        types.contains(&"turn_completed".to_string()),
        "types: {types:?}"
    );
    assert_eq!(types.first().map(String::as_str), Some("history_compacted"));
    assert_eq!(types.last().map(String::as_str), Some("turn_completed"));
    let base_event_keys = expected_keys(&[
        "schema_version",
        "cursor",
        "timestamp",
        "session_id",
        "type",
    ]);
    let mut previous_cursor = 0u64;
    for event in &events_a {
        let mut expected = base_event_keys.clone();
        match event["type"].as_str().unwrap() {
            "history_compacted" => {
                expected.extend(expected_keys(&["removed", "kept"]));
            }
            "scratchpad_purged" => {
                expected.extend(expected_keys(&["entries_cleared"]));
            }
            "turn_completed" => {
                expected.extend(expected_keys(&["final_answer", "metrics"]));
                assert_eq!(
                    event["final_answer"],
                    format!("answer for {} chars", prompt_sentinel.len())
                );
                assert_eq!(keys(&event["metrics"]), metrics_summary_keys());
            }
            "turn_started" | "session_created" => {}
            other => panic!("unexpected event type {other} in {events_a:?}"),
        }
        assert_eq!(keys(event), expected);
        assert_eq!(event["schema_version"], API_SCHEMA_VERSION);
        assert_eq!(event["session_id"], "long-session");
        assert!(event["timestamp"].is_i64());
        let cursor = event["cursor"].as_u64().unwrap();
        assert!(cursor > previous_cursor, "cursors must be ordered");
        previous_cursor = cursor;
    }

    // Tool turn emits the full tool/event contract.
    let tool_turn = socket_request(
        &config.socket_path,
        &json!({
            "op": "turn",
            "session_id": "sse-tools",
            "prompt": "use-tool tool prompt sentinel"
        }),
    )
    .await;
    assert_eq!(tool_turn["ok"], true, "tool turn: {tool_turn}");
    let tool_events_a = collect_sse_until(&mut sse_a, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == "sse-tools")
    })
    .await;
    let tool_events_b = collect_sse_until(&mut sse_b, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == "sse-tools")
    })
    .await;
    assert_eq!(tool_events_a, tool_events_b);
    let tool_types = event_types(&tool_events_a);
    for expected in [
        "turn_started",
        "tool_started",
        "tool_completed",
        "scratchpad_purged",
        "turn_completed",
    ] {
        assert!(
            tool_types.contains(&expected.to_string()),
            "missing {expected} in {tool_types:?}"
        );
    }
    for event in &tool_events_a {
        assert!(event.get("user_input").is_none());
        match event["type"].as_str().unwrap() {
            "tool_started" => {
                assert_eq!(
                    keys(event),
                    expected_keys(&[
                        "schema_version",
                        "cursor",
                        "timestamp",
                        "session_id",
                        "type",
                        "tool_name",
                        "arguments_json"
                    ])
                );
                assert_eq!(event["tool_name"], "list_files");
            }
            "tool_completed" => {
                assert_eq!(
                    keys(event),
                    expected_keys(&[
                        "schema_version",
                        "cursor",
                        "timestamp",
                        "session_id",
                        "type",
                        "tool_name",
                        "duration_ms",
                        "raw_chars",
                        "sent_chars",
                        "vault_id"
                    ])
                );
            }
            "scratchpad_purged" => {
                assert_eq!(
                    keys(event),
                    expected_keys(&[
                        "schema_version",
                        "cursor",
                        "timestamp",
                        "session_id",
                        "type",
                        "entries_cleared"
                    ])
                );
            }
            "turn_started" | "session_created" => {
                assert_eq!(
                    keys(event),
                    expected_keys(&[
                        "schema_version",
                        "cursor",
                        "timestamp",
                        "session_id",
                        "type"
                    ])
                );
            }
            "turn_completed" => {
                assert_eq!(
                    keys(event),
                    expected_keys(&[
                        "schema_version",
                        "cursor",
                        "timestamp",
                        "session_id",
                        "type",
                        "final_answer",
                        "metrics"
                    ])
                );
                assert_eq!(keys(&event["metrics"]), metrics_summary_keys());
            }
            other => panic!("unexpected event type {other}"),
        }
    }

    // Budget exhaustion event and final synthesis.
    let exhaust_turn = socket_request(
        &config.socket_path,
        &json!({
            "op": "turn",
            "session_id": "sse-tools",
            "prompt": "exhaust prompt sentinel"
        }),
    )
    .await;
    assert_eq!(exhaust_turn["ok"], true, "exhaust turn: {exhaust_turn}");
    let exhaust_events_a = collect_sse_until(&mut sse_a, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == "sse-tools")
    })
    .await;
    let exhaust_events_b = collect_sse_until(&mut sse_b, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == "sse-tools")
    })
    .await;
    assert_eq!(exhaust_events_a, exhaust_events_b);
    let exhaust_types = event_types(&exhaust_events_a);
    assert!(
        exhaust_types.contains(&"tool_budget_exhausted".to_string()),
        "types: {exhaust_types:?}"
    );
    let exhausted = exhaust_events_a
        .iter()
        .find(|event| event["type"] == "tool_budget_exhausted")
        .unwrap();
    assert_eq!(
        keys(exhausted),
        expected_keys(&[
            "schema_version",
            "cursor",
            "timestamp",
            "session_id",
            "type",
            "calls_used"
        ])
    );
    assert_eq!(
        exhaust_types.first().map(String::as_str),
        Some("turn_started")
    );
    assert_eq!(
        exhaust_types.last().map(String::as_str),
        Some("turn_completed")
    );

    // No raw prompt or system prompt leaked in any frame.
    let mut all_serialized = String::new();
    for event in events_a
        .iter()
        .chain(tool_events_a.iter())
        .chain(exhaust_events_a.iter())
    {
        all_serialized.push_str(&serde_json::to_string(event).unwrap());
    }
    for forbidden in [
        prompt_sentinel,
        "tool prompt sentinel",
        "exhaust prompt sentinel",
        "assistant autonome",
        "Réponds de façon concise",
    ] {
        assert!(
            !all_serialized.contains(forbidden),
            "SSE stream leaked forbidden text: {forbidden}"
        );
    }

    // Idle keepalive comment arrives; disconnect one subscriber, the other survives.
    let mut saw_keepalive = false;
    for _ in 0..20 {
        let frame = tokio::time::timeout(Duration::from_secs(1), sse_a.next_frame())
            .await
            .expect("timed out waiting for keepalive")
            .unwrap();
        match frame {
            Some(frame) if frame == ": keepalive" => {
                saw_keepalive = true;
                break;
            }
            Some(_) => continue,
            None => break,
        }
    }
    assert!(saw_keepalive, "expected an SSE keepalive comment when idle");
    drop(sse_b);
    let after_disconnect = socket_request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "after-drop", "prompt": "still works"}),
    )
    .await;
    assert_eq!(after_disconnect["ok"], true);
    let after_events = collect_sse_until(&mut sse_a, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == "after-drop")
    })
    .await;
    assert_eq!(after_events.last().unwrap()["type"], "turn_completed");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sse_stream_emits_scheduled_outcome_and_shutdown_closes_open_streams() {
    let tmp = TempDir::new("sse_scheduled");
    let config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    let schedules = json!({"schedules": [{
        "id": "job-slow",
        "schedule": "* * * * *",
        "session_id": "sched-sse",
        "prompt": "slow scheduled prompt sentinel"
    }]});
    fs::write(
        &config.schedules_path,
        serde_json::to_string_pretty(&schedules).unwrap(),
    )
    .unwrap();
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store
            .initialize_scheduler_job("job-slow", "sched-sse", 1, 1)
            .unwrap();
    }
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::slow(started_tx, Arc::clone(&release)),
    );
    let slot = Arc::new(OnceLock::new());
    let daemon = daemon.with_api_addr_slot(Arc::clone(&slot));
    // Start without waiting for ready first: the scheduled slow turn begins immediately.
    let (shutdown_tx, handle) = {
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            daemon
                .run_with_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
        });
        (shutdown_tx, handle)
    };
    tokio::time::timeout(Duration::from_secs(3), started_rx.recv())
        .await
        .expect("timed out waiting for scheduled slow turn")
        .unwrap();
    wait_for_health(
        &config.health_path,
        |health| health["state"] == "busy" || health["state"] == "ready",
        "daemon ready/busy",
    )
    .await;
    let addr = *slot.get().expect("API address published");
    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;
    release.notify_one();

    let events = collect_sse_until(&mut sse, |events| {
        events
            .iter()
            .any(|event| event["type"] == "scheduler_run_finished")
    })
    .await;
    let types = event_types(&events);
    assert!(
        types.contains(&"turn_completed".to_string()),
        "scheduled turn must emit turn_completed: {types:?}"
    );
    assert_eq!(
        types.last().map(String::as_str),
        Some("scheduler_run_finished")
    );
    let completed = events
        .iter()
        .find(|event| event["type"] == "turn_completed")
        .unwrap();
    assert_eq!(completed["session_id"], "sched-sse");
    assert_eq!(keys(&completed["metrics"]), metrics_summary_keys());
    let scheduled = events.last().unwrap();
    assert_eq!(scheduled["session_id"], "sched-sse");
    assert_eq!(
        keys(scheduled),
        expected_keys(&[
            "schema_version",
            "cursor",
            "timestamp",
            "session_id",
            "type",
            "job_id",
            "outcome",
            "tokens",
            "error_code",
            "next_run_at"
        ])
    );
    assert_eq!(scheduled["job_id"], "job-slow");
    assert_eq!(scheduled["outcome"], "success");
    assert_eq!(scheduled["error_code"], Value::Null);
    assert!(scheduled["tokens"].as_u64().unwrap() > 0);
    assert!(scheduled["next_run_at"].is_i64());
    let serialized = serde_json::to_string(&events).unwrap();
    assert!(!serialized.contains("slow scheduled prompt sentinel"));
    assert!(!serialized.contains("assistant autonome"));

    // Shutdown grace closes the open SSE stream cleanly and returns Ok.
    shutdown_tx.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("daemon shutdown exceeded grace")
        .unwrap();
    assert!(result.is_ok(), "shutdown result: {result:?}");
    let end = tokio::time::timeout(Duration::from_secs(2), sse.next_frame())
        .await
        .expect("SSE stream did not close on shutdown")
        .unwrap();
    assert!(end.is_none(), "expected EOF after shutdown, got {end:?}");
    assert!(!config.socket_path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_bounds_concurrent_gets_and_malformed_requests_stay_responsive() {
    let tmp = TempDir::new("bounds");
    let mut config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    config.retention_policy =
        RetentionPolicy::new_with_turn_metrics(128, 32, 8 * 1024 * 1024, 200, 1024 * 1024).unwrap();
    {
        let mut store =
            Store::open_with_retention(&config.database_path, config.retention_policy).unwrap();
        for index in 0..60 {
            store.create_session(&format!("seed-{index:02}")).unwrap();
        }
    }
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::slow(started_tx, Arc::clone(&release)),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let socket = config.socket_path.clone();
    let turn_task = tokio::spawn(async move {
        socket_request(
            &socket,
            &json!({"op": "turn", "session_id": "in-flight", "prompt": "slow"}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
        .await
        .expect("timed out waiting for slow turn")
        .unwrap();

    // Concurrent GETs stay responsive while the socket turn waits on the provider.
    let health = tokio::time::timeout(Duration::from_millis(500), http_get(addr, "/v1/health"))
        .await
        .expect("health GET blocked during in-flight turn");
    assert_eq!(health.status, 200);
    assert_eq!(health.json()["state"], "busy");
    let mut get_tasks = Vec::new();
    for _ in 0..5 {
        get_tasks.push(tokio::spawn(async move {
            http_get(addr, "/v1/sessions?limit=5").await
        }));
    }
    for task in get_tasks {
        let response = tokio::time::timeout(Duration::from_millis(500), task)
            .await
            .expect("sessions GET blocked during in-flight turn")
            .unwrap();
        assert_eq!(response.status, 200);
    }
    release.notify_one();
    let response = turn_task.await.unwrap();
    assert_eq!(response["ok"], true, "turn: {response}");

    // Many seeded sessions are paged and capped.
    let first_page = http_get(addr, "/v1/sessions").await.json();
    assert_eq!(first_page["limit"], 50);
    assert_eq!(first_page["sessions"].as_array().unwrap().len(), 50);
    let cursor = first_page["next_before"].as_str().unwrap().to_string();
    let second_page = http_get(addr, &format!("/v1/sessions?limit=200&before={cursor}"))
        .await
        .json();
    assert_eq!(second_page["sessions"].as_array().unwrap().len(), 11);
    assert!(second_page["next_before"].is_null());

    for (path, expected_code) in [
        ("/v1/sessions?limit=-1", "invalid_query"),
        ("/v1/sessions?limit=0", "invalid_query"),
        ("/v1/sessions?limit=abc", "invalid_query"),
        ("/v1/sessions?before=not-a-cursor", "invalid_query"),
        ("/v1/sessions/%ZZ", "invalid_path"),
        ("/v1/sessions/%FF", "invalid_path"),
    ] {
        let response = http_get(addr, path).await;
        assert_eq!(response.status, 400, "path {path}");
        let body = response.json();
        assert_eq!(body["error"]["code"], expected_code, "path {path}");
    }
    let long_path = format!("/v1/sessions/{}", "a".repeat(3000));
    let long_path_response = http_get(addr, &long_path).await;
    assert_eq!(long_path_response.status, 400);
    assert_eq!(
        long_path_response.json()["error"]["code"],
        "request_too_large"
    );
    let long_query = format!("/v1/sessions?before={}", "1".repeat(2000));
    let long_query_response = http_get(addr, &long_query).await;
    assert_eq!(long_query_response.status, 400);
    assert_eq!(
        long_query_response.json()["error"]["code"],
        "request_too_large"
    );
    let malformed_unknown = http_get(addr, "/not/v1").await;
    assert_eq!(malformed_unknown.status, 404);
    assert_eq!(malformed_unknown.json()["error"]["code"], "not_found");

    // DNS-rebinding style Host headers cannot reach any route.
    for host in [
        "evil.example:7878",
        "localhost.evil.example",
        "127.0.0.1.evil.example",
        "0.0.0.0:7878",
        "192.0.2.10:7878",
        "localhost@evil.example",
    ] {
        let raw = format!("GET /v1/sessions HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        let response = send_raw_http(addr, raw.as_bytes()).await.unwrap();
        assert_eq!(response.status, 403, "Host: {host}");
        assert_eq!(response.json()["error"]["code"], "forbidden_host");
    }
    let missing_host = b"GET /v1/health HTTP/1.1\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
    let response = send_raw_http(addr, missing_host).await.unwrap();
    assert_eq!(response.status, 403);
    assert_eq!(response.json()["error"]["code"], "forbidden_host");
    for host in [
        "127.0.0.1",
        "127.0.0.2:7878",
        "[::1]:7878",
        "LOCALHOST:7878",
    ] {
        let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        let response = send_raw_http(addr, raw.as_bytes()).await.unwrap();
        assert_eq!(response.status, 200, "Host: {host}");
    }

    // Oversized request lines/headers are rejected or closed cleanly, never crash
    // or slip through as 200 across repeated runs.
    let oversized_line = format!(
        "GET /v1/{} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        "a".repeat(500 * 1024)
    );
    for _ in 0..25 {
        if let Ok(response) = send_raw_http(addr, oversized_line.as_bytes()).await {
            assert!(
                matches!(response.status, 400 | 431),
                "oversized request line returned {}",
                response.status
            );
        }
    }
    let health = http_get(addr, "/v1/health").await;
    assert_eq!(health.status, 200);
    let mut many_headers =
        "GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n".to_string();
    for index in 0..120 {
        many_headers.push_str(&format!("X-Header-{index}: value\r\n"));
    }
    many_headers.push_str("\r\n");
    for _ in 0..25 {
        if let Ok(response) = send_raw_http(addr, many_headers.as_bytes()).await {
            assert!(
                matches!(response.status, 400 | 431),
                "too many headers returned {}",
                response.status
            );
        }
    }
    let health = http_get(addr, "/v1/health").await;
    assert_eq!(health.status, 200);
    let mut huge_header =
        "GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n".to_string();
    huge_header.push_str(&format!("X-Huge: {}\r\n\r\n", "v".repeat(500 * 1024)));
    for _ in 0..25 {
        if let Ok(response) = send_raw_http(addr, huge_header.as_bytes()).await {
            assert_eq!(
                response.status, 431,
                "oversized header must be deterministically rejected"
            );
        }
    }
    let health = http_get(addr, "/v1/health").await;
    assert_eq!(health.status, 200);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[test]
fn parse_and_validate_api_bind_refuses_non_loopback_and_invalid_addresses() {
    assert!(parse_api_bind("127.0.0.1:7878").is_ok());
    assert!(parse_api_bind("127.0.0.2:0").is_ok());
    assert!(parse_api_bind("[::1]:7878").is_ok());
    assert!(parse_api_bind("0.0.0.0:7878").is_err());
    assert!(parse_api_bind("[::]:7878").is_err());
    assert!(parse_api_bind("192.0.2.10:7878").is_err());
    assert!(parse_api_bind("localhost:7878").is_err());
    assert!(parse_api_bind("not-an-address").is_err());
    assert!(parse_api_bind("").is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn library_refuses_non_loopback_before_binding_socket() {
    let tmp = TempDir::new("nonloopback");
    let mut config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(1));
    config.api_bind = "0.0.0.0:0".parse().unwrap();
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(seen));
    let result = daemon.run().await;
    assert!(
        matches!(result, Err(DaemonError::NonLoopbackApiBind(_))),
        "result: {result:?}"
    );
    assert!(!config.socket_path.exists());
    assert!(!config.health_path.exists());
    assert!(!config.database_path.exists());

    config.api_bind = "127.0.0.1:0".parse().unwrap();
    config.api_event_queue_capacity = 0;
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let result = Daemon::new(config.clone(), StubProvider::new(seen))
        .run()
        .await;
    assert!(
        matches!(result, Err(DaemonError::InvalidApiConfig(_))),
        "result: {result:?}"
    );
}

#[test]
fn binary_rejects_invalid_non_loopback_and_bind_failures_with_structured_errors() {
    let tmp = TempDir::new("binary_bind");
    let socket = tmp.path().join("daemon.sock");
    let health = tmp.path().join("daemon-health.json");
    let database = tmp.path().join("sessions.sqlite");

    for (bind, expected_code) in [
        ("0.0.0.0:0", "non_loopback_api_bind"),
        ("localhost:7878", "invalid_api_bind"),
        ("", "invalid_api_bind"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"))
            .env("TACET_DAEMON_SOCKET", &socket)
            .env("TACET_DAEMON_HEALTH", &health)
            .env("TACET_DB_PATH", &database)
            .env("TACET_DAEMON_API_BIND", bind)
            .env("TACET_API_KEY", "synthetic-token-http-bind-test")
            .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
            .env("TACET_MODEL", "stub-model")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert!(!output.status.success(), "bind {bind:?} must fail startup");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected_code),
            "bind {bind:?} stderr: {stderr}"
        );
        assert!(!stderr.contains("panicked"), "stderr: {stderr}");
        assert!(output.stdout.is_empty());
        let log_line = stderr.lines().find(|line| !line.trim().is_empty()).unwrap();
        let entry: Value = serde_json::from_str(log_line).unwrap();
        assert_eq!(entry["event"], "daemon_failed");
        assert_eq!(entry["code"], expected_code);
        assert!(!socket.exists());
        assert!(!health.exists());
        assert!(!database.exists());
    }

    // Occupy an ephemeral loopback port, then verify a clean startup failure.
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let occupied = probe.local_addr().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"))
        .env("TACET_DAEMON_SOCKET", &socket)
        .env("TACET_DAEMON_HEALTH", &health)
        .env("TACET_DB_PATH", &database)
        .env("TACET_DAEMON_API_BIND", occupied.to_string())
        .env("TACET_API_KEY", "synthetic-token-http-bind-test")
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("TACET_MODEL", "stub-model")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(tmp.path())
        .output()
        .unwrap();
    drop(probe);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("api_bind_failed"), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
    let log_line = stderr.lines().find(|line| !line.trim().is_empty()).unwrap();
    let entry: Value = serde_json::from_str(log_line).unwrap();
    assert_eq!(entry["code"], "api_bind_failed");
    assert!(
        !socket.exists(),
        "startup bind failure must clean up the Unix socket"
    );
    assert!(!health.exists());
    assert!(!database.exists());
}

#[test]
fn binary_sigterm_with_open_sse_stream_exits_zero_within_grace() {
    use std::io::{BufRead, BufReader as StdBufReader, Read, Write};

    let tmp = TempDir::new("binary_sse_sigterm");
    let socket = tmp.path().join("daemon.sock");
    let health = tmp.path().join("daemon-health.json");
    let database = tmp.path().join("sessions.sqlite");
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api_addr = probe.local_addr().unwrap();
    drop(probe);

    let mut child = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"))
        .env("TACET_DAEMON_SOCKET", &socket)
        .env("TACET_DAEMON_HEALTH", &health)
        .env("TACET_DB_PATH", &database)
        .env("TACET_DAEMON_API_BIND", api_addr.to_string())
        .env("TACET_DAEMON_SHUTDOWN_GRACE_SECS", "2")
        .env("TACET_API_KEY", "synthetic-token-http-sse-test")
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("TACET_MODEL", "stub-model")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(tmp.path())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(content) = fs::read_to_string(&health) {
            if let Ok(value) = serde_json::from_str::<Value>(&content) {
                if value["state"] == "ready" {
                    break;
                }
            }
        }
        assert!(Instant::now() < deadline, "daemon did not become ready");
        std::thread::sleep(Duration::from_millis(10));
    }

    let mut sse = std::net::TcpStream::connect(api_addr).unwrap();
    sse.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    sse.write_all(
        b"GET /v1/events HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\n\r\n",
    )
    .unwrap();
    sse.flush().unwrap();
    let mut reader = StdBufReader::new(sse.try_clone().unwrap());
    let mut line = String::new();
    let mut saw_event_stream = false;
    loop {
        line.clear();
        let read = reader.read_line(&mut line).unwrap();
        if read == 0 {
            break;
        }
        if line.to_ascii_lowercase().contains("text/event-stream") {
            saw_event_stream = true;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    assert!(saw_event_stream, "expected SSE content-type headers");
    // Consume the initial connected comment (possibly chunk-framed) so the stream is open.
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !String::from_utf8_lossy(&received).contains(": connected") {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for SSE handshake"
        );
        let mut temp = [0u8; 256];
        let read = reader.read(&mut temp).unwrap();
        assert!(read > 0, "SSE stream closed before handshake");
        received.extend_from_slice(&temp[..read]);
    }

    let kill_status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill_status.success());
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("daemon did not exit after SIGTERM with open SSE stream");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_string(&mut stderr).unwrap();
    }
    assert_eq!(status.code(), Some(0), "daemon stderr: {stderr}");
    assert!(!stderr.contains("synthetic-token-http-sse-test"));
    let mut remaining = Vec::new();
    reader.read_to_end(&mut remaining).unwrap();
    let tail = String::from_utf8_lossy(&remaining);
    assert!(
        !tail.contains("data:"),
        "no event should be claimed after shutdown: {tail}"
    );
    assert!(!socket.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_events_are_truncated_and_archive_payloads_are_bounded() {
    let tmp = TempDir::new("event_bounds");
    let config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    {
        let mut store = Store::open(&config.database_path).unwrap();
        let large_payload = json!({"blob": "x".repeat(MAX_ARCHIVE_PAYLOAD_BYTES + 1024)});
        // Keep the archive payload below the default 8 MiB session budget so it is stored.
        const { assert!(MAX_ARCHIVE_PAYLOAD_BYTES < 8 * 1024 * 1024) };
        store
            .create_session_with_turn("big-archive", "SYS", "q", "a", Some((0, &large_payload)))
            .unwrap();
    }
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let response = http_get(addr, "/v1/sessions/big-archive/archive").await;
    assert_eq!(
        response.status, 413,
        "oversized archived payload must be refused"
    );
    assert_eq!(
        response.json()["error"]["code"],
        "archive_payload_too_large"
    );

    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;
    let turn = socket_request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "big-answer", "prompt": "big-answer"}),
    )
    .await;
    assert_eq!(turn["ok"], true, "turn: {turn}");
    let events = collect_sse_until(&mut sse, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == "big-answer")
    })
    .await;
    let completed = events
        .iter()
        .find(|event| event["type"] == "turn_completed")
        .unwrap();
    let final_answer = completed["final_answer"].as_str().unwrap();
    assert!(final_answer.len() <= MAX_EVENT_TEXT_BYTES);
    assert!(final_answer.ends_with("...[truncated]"));
    assert!(!final_answer.contains("TAIL"));
    let frame = serde_json::to_vec(completed).unwrap();
    assert!(frame.len() <= MAX_SSE_EVENT_BYTES);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
    let store = Store::open(&config.database_path).unwrap();
    assert_eq!(store.load_archived_turns("big-archive").unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_persists_metrics_with_completed_turn_messages() {
    // Store tests cover rollback; this verifies the daemon wires every
    // successful turn through the atomic completed-turn API with metrics rows.
    let tmp = TempDir::new("atomic_daemon");
    let config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(seen));
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let first = socket_request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "atomic", "prompt": "first"}),
    )
    .await;
    assert_eq!(first["ok"], true);
    let second = socket_request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "atomic", "prompt": "second"}),
    )
    .await;
    assert_eq!(second["ok"], true);
    let store = Store::open(&config.database_path).unwrap();
    assert_eq!(store.load_messages("atomic").unwrap().len(), 5);
    let metrics = store.load_turn_metrics("atomic", 10).unwrap();
    assert_eq!(metrics.len(), 2);
    assert_eq!(metrics[0].turn_index, 1);
    assert_eq!(metrics[1].turn_index, 0);
    drop(store);
    let api_metrics = http_get(addr, "/v1/sessions/atomic/metrics").await.json();
    assert_eq!(api_metrics["metrics"].as_array().unwrap().len(), 2);
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

const TEST_API_TOKEN: &str = "synthetic-api-token-for-http-tests";

fn auth_config(tmp: &TempDir, engine_config: EngineConfig) -> DaemonConfig {
    let mut config = base_config(tmp, engine_config, Duration::from_secs(2));
    config.api_token = Some(ApiToken::new(TEST_API_TOKEN).unwrap());
    config
}

async fn http_post_json(
    addr: SocketAddr,
    path: &str,
    token: Option<&str>,
    body: &Value,
) -> HttpResponse {
    let body = serde_json::to_vec(body).unwrap();
    let mut raw = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(token) = token {
        raw.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    raw.push_str("\r\n");
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(&body);
    send_raw_http(addr, &bytes).await.unwrap()
}

async fn paired_panel_cookie(addr: SocketAddr) -> String {
    let mint = http_post_json(
        addr,
        "/v1/auth/pairing-codes",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(mint.status, 200, "mint: {}", mint.text());
    let code = mint.json()["code"].as_str().unwrap().to_string();
    let pair = http_post_json(addr, "/v1/auth/pair", None, &json!({"code": code})).await;
    assert_eq!(pair.status, 200, "pair: {}", pair.text());
    let set_cookie = pair
        .header("set-cookie")
        .expect("pair must set a cookie")
        .to_string();
    set_cookie.split(';').next().unwrap_or_default().to_string()
}

async fn http_post_cookie_json(
    addr: SocketAddr,
    path: &str,
    cookie: &str,
    body: &Value,
) -> HttpResponse {
    let body = serde_json::to_vec(body).unwrap();
    let length = body.len().to_string();
    let headers = [
        ("Cookie", cookie),
        ("Content-Type", "application/json"),
        ("Content-Length", length.as_str()),
    ];
    http_post_custom(addr, path, &headers, &body).await
}

async fn wait_for_pending_approval(addr: SocketAddr, session_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let response = http_get(addr, "/v1/approvals").await;
        assert_eq!(response.status, 200);
        let body = response.json();
        if let Some(found) = body["approvals"].as_array().and_then(|rows| {
            rows.iter()
                .find(|row| row["session_id"] == session_id)
                .cloned()
        }) {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for pending approval"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_for_routine_run_status(
    addr: SocketAddr,
    routine_id: &str,
    statuses: &[&str],
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let response = http_get(addr, &format!("/v1/routines/{routine_id}/runs?limit=5")).await;
        assert_eq!(response.status, 200, "{}", response.text());
        let body = response.json();
        if let Some(run) = body["runs"].as_array().and_then(|rows| rows.first()) {
            if statuses.contains(&run["status"].as_str().unwrap_or("")) {
                return run.clone();
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for routine run status {statuses:?}: {body}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn http_put_json(
    addr: SocketAddr,
    path: &str,
    token: Option<&str>,
    body: &Value,
) -> HttpResponse {
    let body = serde_json::to_vec(body).unwrap();
    let mut raw = format!(
        "PUT {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(token) = token {
        raw.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    raw.push_str("\r\n");
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(&body);
    send_raw_http(addr, &bytes).await.unwrap()
}

async fn http_patch_json(
    addr: SocketAddr,
    path: &str,
    token: Option<&str>,
    body: &Value,
) -> HttpResponse {
    let body = serde_json::to_vec(body).unwrap();
    let mut raw = format!(
        "PATCH {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(token) = token {
        raw.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    raw.push_str("\r\n");
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(&body);
    send_raw_http(addr, &bytes).await.unwrap()
}

async fn http_delete_json(
    addr: SocketAddr,
    path: &str,
    token: Option<&str>,
    body: &Value,
) -> HttpResponse {
    let body = serde_json::to_vec(body).unwrap();
    let mut raw = format!(
        "DELETE {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(token) = token {
        raw.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    raw.push_str("\r\n");
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(&body);
    send_raw_http(addr, &bytes).await.unwrap()
}

async fn http_post_custom(
    addr: SocketAddr,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> HttpResponse {
    let mut raw = format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    raw.push_str("\r\n");
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(body);
    send_raw_http(addr, &bytes).await.unwrap()
}

fn write_test_script(dir: &Path, name: &str, content: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, content).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn process_running(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let state = stat
        .rsplit_once(')')
        .map(|(_, rest)| rest.trim_start().chars().next())
        .unwrap_or(None);
    !matches!(state, Some('Z') | Some('X') | None)
}

async fn wait_for_pid_file(path: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(pid) = content.trim().parse::<u32>() {
                return pid;
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for pid file");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_until_process_gone(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while process_running(pid) {
        assert!(
            Instant::now() < deadline,
            "descendant process {pid} is still running"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_for_task_status(addr: SocketAddr, task_id: &str, expected: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = http_get(addr, &format!("/v1/tasks/{task_id}")).await;
        if response.status == 200 {
            let value = response.json();
            if value["task"]["status"] == expected {
                return value;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for task {task_id} status {expected}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn post(
    addr: SocketAddr,
    path: &str,
    origin: &str,
    extra: &[(&str, &str)],
    body: &Value,
) -> HttpResponse {
    let body = serde_json::to_vec(body).unwrap();
    let mut raw = format!(
        "POST {path} HTTP/1.1\r\nHost: tacet.example.com\r\nConnection: close\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in extra {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    raw.push_str("\r\n");
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(&body);
    send_raw_http(addr, &bytes).await.unwrap()
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_public_url_guard_and_cookie_auth_lifecycle() {
    let tmp = TempDir::new("public_auth");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.api_public_url = Some(parse_api_public_url("https://tacet.example.com").unwrap());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let origin = "https://tacet.example.com";
    let bearer = format!("Bearer {TEST_API_TOKEN}");
    for (host, expected) in [
        ("tacet.example.com", 200),
        ("tacet.example.com.evil.example", 403),
    ] {
        let raw = format!("GET /v1/health HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        let response = send_raw_http(addr, raw.as_bytes()).await.unwrap();
        assert_eq!(response.status, expected, "Host: {host}");
    }
    let auth = [("Authorization", bearer.as_str())];
    let evil = "https://evil.example";
    let rejected = post(addr, "/v1/sessions", evil, &auth, &json!({})).await;
    assert_eq!(rejected.status, 403);
    assert_eq!(rejected.json()["error"]["code"], "forbidden_origin");
    let mint = post(addr, "/v1/auth/pairing-codes", origin, &auth, &json!({})).await;
    assert_eq!(mint.status, 200);
    let mint_json = mint.json();
    let code = mint_json["code"].as_str().unwrap().to_string();
    assert!(!mint.text().contains(TEST_API_TOKEN));
    let pair_body = json!({"code": code});
    let legacy = post(
        addr,
        "/v1/auth/pair",
        origin,
        &[],
        &json!({"token": TEST_API_TOKEN}),
    )
    .await;
    assert_eq!(legacy.status, 400);
    assert_eq!(legacy.json()["error"]["code"], "invalid_request");
    let pair = post(addr, "/v1/auth/pair", origin, &[], &pair_body).await;
    assert_eq!(pair.status, 200);
    let set_cookie = pair.header("set-cookie").unwrap_or_default().to_string();
    assert!(set_cookie.contains("HttpOnly; SameSite=Strict"));
    assert!(set_cookie.contains("Secure"));
    let cookie = set_cookie.split(';').next().unwrap_or_default().to_string();
    let cookie_hdr = [("Cookie", cookie.as_str())];
    let with_cookie = post(addr, "/v1/sessions", origin, &cookie_hdr, &json!({})).await;
    assert_eq!(with_cookie.status, 201);
    let replay = post(addr, "/v1/auth/pair", origin, &[], &pair_body).await;
    assert_eq!(replay.status, 401);
    assert_eq!(replay.json()["error"]["code"], "unauthorized");
    let logout = post(addr, "/v1/auth/logout", origin, &cookie_hdr, &json!({})).await;
    assert_eq!(logout.json()["revoked"], true);
    let after = post(addr, "/v1/sessions", origin, &cookie_hdr, &json!({})).await;
    assert_eq!(after.status, 401);
    let wrong = json!({"code": "wrong-pairing-code"});
    // The replay above already counted as one failed attempt; four more reach the lockout.
    for _ in 0..4 {
        let failed = post(addr, "/v1/auth/pair", origin, &[], &wrong).await;
        assert_eq!(failed.status, 401);
    }
    let locked = post(addr, "/v1/auth/pair", origin, &[], &pair_body).await;
    assert_eq!(locked.status, 429);
    assert_eq!(locked.json()["error"]["code"], "too_many_attempts");
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_pairing_code_ttl_bounds_sessions_listing_and_revocation() {
    let tmp = TempDir::new("pairing");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.api_pairing_code_ttl = Duration::from_secs(60);
    config.api_pairing_code_max_outstanding = 2;
    let clock = Arc::new(AtomicI64::new(1_800_000_000));
    let daemon_clock = Arc::clone(&clock);
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_clock(Arc::new(move || daemon_clock.load(Ordering::SeqCst)));
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let origin = format!("http://{addr}");

    let no_auth = http_post_json(addr, "/v1/auth/pairing-codes", None, &json!({})).await;
    assert_eq!(no_auth.status, 401);
    let bearer_header = format!("Bearer {TEST_API_TOKEN}");
    let bad_origin = http_post_custom(
        addr,
        "/v1/auth/pairing-codes",
        &[
            ("Authorization", bearer_header.as_str()),
            ("Origin", "https://evil.example"),
            ("Content-Type", "application/json"),
            ("Content-Length", "2"),
        ],
        b"{}",
    )
    .await;
    assert_eq!(bad_origin.status, 403);
    let query = http_post_json(
        addr,
        "/v1/auth/pairing-codes?token=leak",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(query.status, 400);

    let first = http_post_json(
        addr,
        "/v1/auth/pairing-codes",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(first.status, 200);
    let first_json = first.json();
    let code1 = first_json["code"].as_str().unwrap().to_string();
    assert_eq!(first_json["ttl_secs"], 60);
    assert_eq!(first_json["expires_at"], 1_800_000_060_i64);
    assert!(!first.text().contains(TEST_API_TOKEN));
    let second = http_post_json(
        addr,
        "/v1/auth/pairing-codes",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(second.status, 200);
    let code2 = second.json()["code"].as_str().unwrap().to_string();
    let bounded = http_post_json(
        addr,
        "/v1/auth/pairing-codes",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(bounded.status, 429);
    assert_eq!(bounded.json()["error"]["code"], "too_many_pairing_codes");

    let unknown = http_post_json(
        addr,
        "/v1/auth/pair",
        None,
        &json!({"code": "unknown-pairing-code"}),
    )
    .await;
    assert_eq!(unknown.status, 401);
    assert_eq!(unknown.json()["error"]["code"], "unauthorized");
    assert!(unknown.json()["error"]["message"].as_str().unwrap().len() <= 128);

    let pair1 = http_post_json(addr, "/v1/auth/pair", None, &json!({"code": code1})).await;
    assert_eq!(pair1.status, 200);
    let set_cookie1 = pair1.header("set-cookie").unwrap().to_string();
    assert!(set_cookie1.contains("HttpOnly; SameSite=Strict"));
    assert!(!set_cookie1.contains("Secure"));
    assert!(!set_cookie1.contains(TEST_API_TOKEN));
    let cookie1 = set_cookie1.split(';').next().unwrap().to_string();
    let cookie_token1 = cookie1.trim_start_matches("tacet_session=").to_string();

    let replay = http_post_json(addr, "/v1/auth/pair", None, &json!({"code": code1})).await;
    assert_eq!(replay.status, 401);

    let list0 = http_get(addr, "/v1/auth/sessions").await;
    assert_eq!(list0.status, 200);
    let list0_json = list0.json();
    let sessions0 = list0_json["sessions"].as_array().unwrap();
    assert_eq!(sessions0.len(), 1);
    assert_eq!(list0_json["current_session_id"], Value::Null);
    let session_id1 = sessions0[0]["id"].as_str().unwrap().to_string();
    assert!(sessions0[0].get("token").is_none());
    assert!(sessions0[0].get("cookie").is_none());
    assert!(sessions0[0]["created_at"].is_i64());
    assert!(sessions0[0]["last_seen_at"].is_i64());
    let list0_text = list0.text();
    assert!(!list0_text.contains(&cookie_token1));
    assert!(!list0_text.contains(&code1));
    assert!(!list0_text.contains(TEST_API_TOKEN));
    assert!(list0.body.len() <= 64 * 1024);

    let raw = format!(
        "GET /v1/auth/sessions HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nCookie: {cookie1}\r\n\r\n"
    );
    let list1 = send_raw_http(addr, raw.as_bytes()).await.unwrap();
    assert_eq!(list1.status, 200);
    assert_eq!(list1.json()["current_session_id"], session_id1);

    clock.store(1_800_000_060, Ordering::SeqCst);
    let expired = http_post_json(addr, "/v1/auth/pair", None, &json!({"code": code2})).await;
    assert_eq!(expired.status, 401);
    let after_expiry = http_post_json(
        addr,
        "/v1/auth/pairing-codes",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(after_expiry.status, 200);
    let code3 = after_expiry.json()["code"].as_str().unwrap().to_string();
    let pair2 = http_post_json(addr, "/v1/auth/pair", None, &json!({"code": code3})).await;
    assert_eq!(pair2.status, 200);
    let set_cookie2 = pair2.header("set-cookie").unwrap().to_string();
    let cookie2 = set_cookie2.split(';').next().unwrap().to_string();
    let cookie_token2 = cookie2.trim_start_matches("tacet_session=").to_string();

    let list2 = http_get(addr, "/v1/auth/sessions").await.json();
    assert_eq!(list2["sessions"].as_array().unwrap().len(), 2);
    assert!(!list2.to_string().contains(&cookie_token2));

    let revoke_body = serde_json::to_vec(&json!({"session_id": session_id1})).unwrap();
    let revoke_len = revoke_body.len().to_string();
    let revoked1 = http_post_custom(
        addr,
        "/v1/auth/sessions/revoke",
        &[
            ("Origin", origin.as_str()),
            ("Cookie", cookie2.as_str()),
            ("Content-Type", "application/json"),
            ("Content-Length", revoke_len.as_str()),
        ],
        &revoke_body,
    )
    .await;
    assert_eq!(revoked1.status, 200);
    assert_eq!(revoked1.json()["ok"], true);
    assert_eq!(revoked1.json()["revoked"], 1);
    assert_eq!(revoked1.json()["remaining"], 1);
    let after_revoke = http_post_custom(
        addr,
        "/v1/sessions",
        &[
            ("Origin", origin.as_str()),
            ("Cookie", cookie1.as_str()),
            ("Content-Type", "application/json"),
            ("Content-Length", "2"),
        ],
        b"{}",
    )
    .await;
    assert_eq!(after_revoke.status, 401);
    let still_valid = http_post_custom(
        addr,
        "/v1/sessions",
        &[
            ("Origin", origin.as_str()),
            ("Cookie", cookie2.as_str()),
            ("Content-Type", "application/json"),
            ("Content-Length", "2"),
        ],
        b"{}",
    )
    .await;
    assert_eq!(still_valid.status, 201);

    let invalid_revoke = http_post_json(
        addr,
        "/v1/auth/sessions/revoke",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(invalid_revoke.status, 400);
    let revoked_all = http_post_json(
        addr,
        "/v1/auth/sessions/revoke",
        Some(TEST_API_TOKEN),
        &json!({"all": true}),
    )
    .await;
    assert_eq!(revoked_all.status, 200);
    assert_eq!(revoked_all.json()["revoked"], 1);
    assert_eq!(revoked_all.json()["remaining"], 0);
    assert!(revoked_all.header("set-cookie").is_some());
    let after_all = http_post_custom(
        addr,
        "/v1/sessions",
        &[
            ("Origin", origin.as_str()),
            ("Cookie", cookie2.as_str()),
            ("Content-Type", "application/json"),
            ("Content-Length", "2"),
        ],
        b"{}",
    )
    .await;
    assert_eq!(after_all.status, 401);
    assert_eq!(
        http_get(addr, "/v1/auth/sessions").await.json()["sessions"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let locked_code = http_post_json(
        addr,
        "/v1/auth/pairing-codes",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await
    .json()["code"]
        .as_str()
        .unwrap()
        .to_string();
    let wrong = json!({"code": "wrong-pairing-code"});
    for _ in 0..5 {
        let failed = http_post_json(addr, "/v1/auth/pair", None, &wrong).await;
        assert_eq!(failed.status, 401);
    }
    let locked = http_post_json(addr, "/v1/auth/pair", None, &json!({"code": locked_code})).await;
    assert_eq!(locked.status, 429);
    assert_eq!(locked.json()["error"]["code"], "too_many_attempts");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_paired_sessions_persist_hashed_across_daemon_restart() {
    let tmp = TempDir::new("persistent_sessions");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.api_session_ttl = Duration::from_secs(7 * 24 * 60 * 60);
    let clock = Arc::new(AtomicI64::new(1_800_000_000));

    let clock_1 = Arc::clone(&clock);
    let daemon_1 = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_clock(Arc::new(move || clock_1.load(Ordering::SeqCst)));
    let (addr_1, shutdown_1, handle_1) = start_api_daemon(config.clone(), daemon_1).await;

    let code_resp = http_post_json(
        addr_1,
        "/v1/auth/pairing-codes",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(code_resp.status, 200);
    let code = code_resp.json()["code"].as_str().unwrap().to_string();

    let pair_resp = http_post_json(addr_1, "/v1/auth/pair", None, &json!({ "code": code })).await;
    assert_eq!(pair_resp.status, 200);
    let set_cookie = pair_resp.header("set-cookie").unwrap().to_string();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    assert!(set_cookie.contains("Max-Age=604800"));
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();
    let raw_token = cookie_pair.strip_prefix("tacet_session=").unwrap();

    // Plaintext session token must never be stored in SQLite.
    let db_bytes = std::fs::read(&config.database_path).unwrap();
    assert!(
        !db_bytes
            .windows(raw_token.len())
            .any(|window| window == raw_token.as_bytes()),
        "raw session token must not appear in SQLite file"
    );

    let raw_list_1 = format!(
        "GET /v1/auth/sessions HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nCookie: {cookie_pair}\r\n\r\n"
    );
    let list_1 = send_raw_http(addr_1, raw_list_1.as_bytes()).await.unwrap();
    assert_eq!(list_1.status, 200);
    let list_1_json = list_1.json();
    let session_id = list_1_json["current_session_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(list_1_json["sessions"].as_array().unwrap().len(), 1);

    // Stop the first daemon cleanly to simulate restart.
    shutdown_1.send(()).unwrap();
    handle_1.await.unwrap().unwrap();

    // Advance the clock by 2 days (well inside the 7-day sliding TTL) and restart.
    clock.store(1_800_000_000 + 2 * 24 * 60 * 60, Ordering::SeqCst);
    let clock_2 = Arc::clone(&clock);
    let daemon_2 = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_clock(Arc::new(move || clock_2.load(Ordering::SeqCst)));
    let (addr_2, shutdown_2, handle_2) = start_api_daemon(config.clone(), daemon_2).await;

    let raw_list_2 = format!(
        "GET /v1/auth/sessions HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nCookie: {cookie_pair}\r\n\r\n"
    );
    let list_2 = send_raw_http(addr_2, raw_list_2.as_bytes()).await.unwrap();
    assert_eq!(list_2.status, 200);
    let list_2_json = list_2.json();
    assert_eq!(
        list_2_json["current_session_id"].as_str(),
        Some(session_id.as_str())
    );
    let session = &list_2_json["sessions"][0];
    assert_eq!(
        session["last_seen_at"].as_i64(),
        Some(1_800_000_000 + 2 * 24 * 60 * 60)
    );
    assert_eq!(
        session["expires_at"].as_i64(),
        Some(1_800_000_000 + 9 * 24 * 60 * 60)
    );

    // Revoking by session ID removes it from SQLite.
    let origin_2 = format!("http://{addr_2}");
    let revoke_body = serde_json::to_vec(&json!({ "session_id": session_id })).unwrap();
    let revoke_len = revoke_body.len().to_string();
    let revoke = http_post_custom(
        addr_2,
        "/v1/auth/sessions/revoke",
        &[
            ("Origin", origin_2.as_str()),
            ("Cookie", cookie_pair.as_str()),
            ("Content-Type", "application/json"),
            ("Content-Length", revoke_len.as_str()),
        ],
        &revoke_body,
    )
    .await;
    assert_eq!(revoke.status, 200);
    assert_eq!(revoke.json()["revoked"], 1);
    assert_eq!(revoke.json()["remaining"], 0);

    let after_revoke = http_post_custom(
        addr_2,
        "/v1/sessions",
        &[
            ("Origin", origin_2.as_str()),
            ("Cookie", cookie_pair.as_str()),
            ("Content-Type", "application/json"),
            ("Content-Length", "2"),
        ],
        b"{}",
    )
    .await;
    assert_eq!(after_revoke.status, 401);

    shutdown_2.send(()).unwrap();
    handle_2.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_magic_link_consumes_code_sets_cookie_redirects_and_is_single_use() {
    let tmp = TempDir::new("magic_link_local");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.api_pairing_code_ttl = Duration::from_secs(60);
    let clock = Arc::new(AtomicI64::new(1_800_000_000));
    let daemon_clock = Arc::clone(&clock);
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_clock(Arc::new(move || daemon_clock.load(Ordering::SeqCst)));
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    // Mint a code with the bearer token.
    let mint = http_post_json(
        addr,
        "/v1/auth/pairing-codes",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(mint.status, 200);
    let mint_json = mint.json();
    let code = mint_json["code"].as_str().unwrap().to_string();
    let magic_path = mint_json["magic_path"].as_str().unwrap().to_string();
    assert_eq!(magic_path, format!("/v1/auth/magic?code={code}"));
    assert!(mint_json.get("magic_url").is_none());

    // POST is refused on the magic link endpoint.
    let post_refused = http_post_json(addr, "/v1/auth/magic", None, &json!({})).await;
    assert_eq!(post_refused.status, 405);
    assert_eq!(post_refused.header("allow"), Some("GET"));

    // Missing or extra query parameters are rejected without consuming the code.
    let missing_param = http_get(addr, "/v1/auth/magic").await;
    assert_eq!(missing_param.status, 400);
    assert_eq!(missing_param.header("cache-control"), Some("no-store"));
    assert_eq!(missing_param.header("referrer-policy"), Some("no-referrer"));

    let extra_param = http_get(addr, &format!("/v1/auth/magic?code={code}&extra=1")).await;
    assert_eq!(extra_param.status, 400);

    // Valid magic link atomically consumes the code, sets the cookie, and redirects to /.
    let magic = http_get(addr, &magic_path).await;
    assert_eq!(magic.status, 303);
    assert_eq!(magic.header("location"), Some("/"));
    assert_eq!(magic.header("cache-control"), Some("no-store"));
    assert_eq!(magic.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(magic.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(magic.header("x-frame-options"), Some("DENY"));
    assert!(magic.body.is_empty());
    assert!(!magic.text().contains(&code));
    let set_cookie = magic.header("set-cookie").unwrap().to_string();
    assert!(set_cookie.contains("tacet_session="));
    assert!(set_cookie.contains("HttpOnly; SameSite=Strict"));
    assert!(!set_cookie.contains("Secure"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();

    // The issued session cookie authenticates write routes and can mint a new pairing code for another device.
    let origin = format!("http://{addr}");
    let mint_from_cookie = http_post_custom(
        addr,
        "/v1/auth/pairing-codes",
        &[
            ("Origin", origin.as_str()),
            ("Cookie", cookie.as_str()),
            ("Content-Type", "application/json"),
            ("Content-Length", "2"),
        ],
        b"{}",
    )
    .await;
    assert_eq!(mint_from_cookie.status, 200);
    let second_code = mint_from_cookie.json()["code"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(second_code, code);

    // Replaying the first magic link fails with 401 (single-use).
    let replay = http_get(addr, &magic_path).await;
    assert_eq!(replay.status, 401);
    assert_eq!(replay.header("cache-control"), Some("no-store"));
    assert_eq!(replay.header("referrer-policy"), Some("no-referrer"));
    assert!(!replay.text().contains(&code));

    // Expired code is rejected.
    clock.store(1_800_000_060, Ordering::SeqCst);
    let expired = http_get(addr, &format!("/v1/auth/magic?code={second_code}")).await;
    assert_eq!(expired.status, 401);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_magic_link_public_url_secure_cookie_origin_and_lockout() {
    let tmp = TempDir::new("magic_link_public");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.api_public_url =
        Some(tacet_daemon::parse_api_public_url("https://tacet.example.com").unwrap());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let mint = http_post_json(
        addr,
        "/v1/auth/pairing-codes",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(mint.status, 200);
    let mint_json = mint.json();
    let code = mint_json["code"].as_str().unwrap().to_string();
    assert_eq!(mint_json["public_url"], "https://tacet.example.com");
    assert_eq!(
        mint_json["magic_url"],
        format!("https://tacet.example.com/v1/auth/magic?code={code}")
    );

    // Cross-origin request is rejected without consuming the code.
    let bad_origin = send_raw_http(
        addr,
        format!(
            "GET /v1/auth/magic?code={code} HTTP/1.1\r\nHost: tacet.example.com\r\nOrigin: https://evil.example\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(bad_origin.status, 403);
    assert_eq!(bad_origin.header("cache-control"), Some("no-store"));

    // Valid request through the public host sets Secure cookie and redirects to /.
    let magic = send_raw_http(
        addr,
        format!(
            "GET /v1/auth/magic?code={code} HTTP/1.1\r\nHost: tacet.example.com\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(magic.status, 303);
    assert_eq!(magic.header("location"), Some("/"));
    let set_cookie = magic.header("set-cookie").unwrap();
    assert!(set_cookie.contains("HttpOnly; SameSite=Strict"));
    assert!(set_cookie.contains("Secure"));

    // Mint a fresh code to verify lockout blocks valid magic links after repeated failures.
    let fresh_code = http_post_json(
        addr,
        "/v1/auth/pairing-codes",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await
    .json()["code"]
        .as_str()
        .unwrap()
        .to_string();
    for _ in 0..5 {
        let wrong = http_get(addr, "/v1/auth/magic?code=wrong-code").await;
        assert_eq!(wrong.status, 401);
    }
    let locked = http_get(addr, &format!("/v1/auth/magic?code={fresh_code}")).await;
    assert_eq!(locked.status, 429);
    assert_eq!(locked.json()["error"]["code"], "too_many_attempts");
    assert_eq!(locked.header("cache-control"), Some("no-store"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_write_api_authenticates_sessions_turns_and_guards() {
    let tmp = TempDir::new("write_api");
    let config = auth_config(&tmp, EngineConfig::default());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;

    // Missing and wrong bearer tokens fail closed before any route logic.
    let missing = http_post_json(addr, "/v1/sessions", None, &json!({})).await;
    assert_eq!(missing.status, 401);
    assert_eq!(missing.json()["error"]["code"], "unauthorized");
    assert_eq!(missing.header("www-authenticate"), Some("Bearer"));
    let wrong = http_post_json(addr, "/v1/sessions", Some("wrong-token"), &json!({})).await;
    assert_eq!(wrong.status, 401);
    let unknown_interrupt = http_post_json(
        addr,
        "/v1/sessions/missing-session/interrupt",
        None,
        &json!({}),
    )
    .await;
    assert_eq!(unknown_interrupt.status, 401);
    assert_ne!(
        unknown_interrupt.json()["error"]["code"],
        "session_not_found",
        "401 must not reveal whether a session exists"
    );

    // Tokens in URLs, non-loopback Origin and wrong media/length headers are refused.
    let query_token = http_post_json(
        addr,
        &format!("/v1/sessions?token={TEST_API_TOKEN}"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(query_token.status, 400);
    assert_eq!(query_token.json()["error"]["code"], "query_not_allowed");
    let bad_origin = http_post_custom(
        addr,
        "/v1/sessions",
        &[
            ("Origin", "http://evil.example"),
            ("Authorization", &format!("Bearer {TEST_API_TOKEN}")),
            ("Content-Type", "application/json"),
            ("Content-Length", "2"),
        ],
        b"{}",
    )
    .await;
    assert_eq!(bad_origin.status, 403);
    assert_eq!(bad_origin.json()["error"]["code"], "forbidden_origin");
    let bad_media = http_post_custom(
        addr,
        "/v1/sessions",
        &[
            ("Authorization", &format!("Bearer {TEST_API_TOKEN}")),
            ("Content-Type", "text/plain"),
            ("Content-Length", "2"),
        ],
        b"{}",
    )
    .await;
    assert_eq!(bad_media.status, 415);
    let missing_length = http_post_custom(
        addr,
        "/v1/sessions",
        &[
            ("Authorization", &format!("Bearer {TEST_API_TOKEN}")),
            ("Content-Type", "application/json"),
        ],
        b"",
    )
    .await;
    assert_eq!(missing_length.status, 411);
    let oversized_header = format!(
        "POST /v1/sessions HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nOrigin: http://localhost:3000\r\nAuthorization: Bearer {TEST_API_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        MAX_API_BODY_BYTES + 1
    );
    let oversized = send_raw_http(addr, oversized_header.as_bytes())
        .await
        .unwrap();
    assert_eq!(oversized.status, 413);
    assert_eq!(oversized.json()["error"]["code"], "request_too_large");

    // Titled session creation, read-only visibility and optional title omission.
    let created = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_API_TOKEN),
        &json!({"title": "Demo session"}),
    )
    .await;
    assert_eq!(
        created.status,
        201,
        "created: {:?}",
        String::from_utf8_lossy(&created.body)
    );
    let created_body = created.json();
    let session_id = created_body["session"]["id"].as_str().unwrap().to_string();
    assert!(session_id.starts_with("session-"));
    assert_eq!(created_body["session"]["title"], "Demo session");
    let detail = http_get(addr, &format!("/v1/sessions/{session_id}"))
        .await
        .json();
    assert_eq!(detail["session"]["title"], "Demo session");
    let messages = detail["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["role"], "system");
    let listed = http_get(addr, "/v1/sessions").await.json();
    let listed_session = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == session_id.as_str())
        .unwrap();
    assert_eq!(listed_session["title"], "Demo session");
    let untitled = http_post_json(addr, "/v1/sessions", Some(TEST_API_TOKEN), &json!({})).await;
    assert_eq!(untitled.status, 201);
    assert!(untitled.json()["session"].get("title").is_none());

    // Submitting a turn to an existing session and to a newly created session id.
    let turn_existing = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({"prompt": "hello from api"}),
    )
    .await;
    assert_eq!(
        turn_existing.status,
        200,
        "turn existing: {}",
        String::from_utf8_lossy(&turn_existing.body)
    );
    let turn_body = turn_existing.json();
    assert_eq!(turn_body["ok"], true);
    assert_eq!(turn_body["session_id"], session_id);
    assert!(turn_body["answer"].as_str().unwrap().contains("answer for"));
    assert!(turn_body["metrics"]["total_tokens"].as_u64().unwrap() > 0);
    let detail = http_get(addr, &format!("/v1/sessions/{session_id}"))
        .await
        .json();
    let roles: Vec<&str> = detail["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, vec!["system", "user", "assistant"]);
    let metrics = http_get(addr, &format!("/v1/sessions/{session_id}/metrics"))
        .await
        .json();
    assert_eq!(metrics["metrics"].as_array().unwrap().len(), 1);

    let new_turn = http_post_json(
        addr,
        "/v1/sessions/api-new-session/turns",
        Some(TEST_API_TOKEN),
        &json!({"prompt": "created by turn"}),
    )
    .await;
    assert_eq!(new_turn.status, 200);
    let new_detail = http_get(addr, "/v1/sessions/api-new-session").await.json();
    assert_eq!(new_detail["messages"].as_array().unwrap().len(), 3);

    // Validation errors stay structured.
    let empty_prompt = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({"prompt": "   "}),
    )
    .await;
    assert_eq!(empty_prompt.status, 400);
    let long_prompt = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({"prompt": "p".repeat(MAX_API_PROMPT_BYTES + 1)}),
    )
    .await;
    assert_eq!(long_prompt.status, 413);
    assert_eq!(long_prompt.json()["error"]["code"], "prompt_too_long");
    let long_title = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_API_TOKEN),
        &json!({"title": "t".repeat(MAX_API_SESSION_TITLE_BYTES + 1)}),
    )
    .await;
    assert_eq!(long_title.status, 413);
    assert_eq!(long_title.json()["error"]["code"], "title_too_long");
    let invalid_json = http_post_custom(
        addr,
        "/v1/sessions",
        &[
            ("Authorization", &format!("Bearer {TEST_API_TOKEN}")),
            ("Content-Type", "application/json"),
            ("Content-Length", "3"),
        ],
        b"{no",
    )
    .await;
    assert_eq!(invalid_json.status, 400);
    assert_eq!(invalid_json.json()["error"]["code"], "invalid_json");
    let unknown_interrupt = http_post_json(
        addr,
        "/v1/sessions/missing-session/interrupt",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(unknown_interrupt.status, 404);
    assert_eq!(
        unknown_interrupt.json()["error"]["code"],
        "session_not_found"
    );
    let unknown_post = http_post_json(addr, "/v1/nope", Some(TEST_API_TOKEN), &json!({})).await;
    assert_eq!(unknown_post.status, 404);
    assert_eq!(unknown_post.json()["error"]["code"], "not_found");

    let events = collect_sse_until(&mut sse, |events| {
        events.iter().any(|event| {
            event["type"] == "session_created" && event["session_id"] == "api-new-session"
        })
    })
    .await;
    assert!(events.iter().any(|event| {
        event["type"] == "session_created"
            && event["session_id"] == session_id.as_str()
            && event["title"] == "Demo session"
    }));
    assert!(events.iter().any(|event| {
        event["type"] == "session_created"
            && event["session_id"] == "api-new-session"
            && event.get("title").is_none()
    }));
    assert!(events.iter().any(|event| {
        event["type"] == "turn_completed" && event["session_id"] == session_id.as_str()
    }));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_interrupt_cancels_active_turn_and_idle_is_noop() {
    let tmp = TempDir::new("interrupt");
    let config = auth_config(&tmp, EngineConfig::default());
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::slow(started_tx, Arc::clone(&release)),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let created = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_API_TOKEN),
        &json!({"title": "Interruptible"}),
    )
    .await
    .json();
    let session_id = created["session"]["id"].as_str().unwrap().to_string();
    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;

    let turn_addr = addr;
    let turn_session = session_id.clone();
    let turn_task = tokio::spawn(async move {
        http_post_json(
            turn_addr,
            &format!("/v1/sessions/{turn_session}/turns"),
            Some(TEST_API_TOKEN),
            &json!({"prompt": "slow turn"}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
        .await
        .expect("timed out waiting for slow turn")
        .unwrap();
    let second_same_session = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({"prompt": "slow turn"}),
    )
    .await;
    assert_eq!(second_same_session.status, 409);
    assert_eq!(
        second_same_session.json()["error"]["code"],
        "turn_in_progress"
    );

    let interrupt = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/interrupt"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(interrupt.status, 200);
    assert_eq!(interrupt.json()["ok"], true);
    assert_eq!(interrupt.json()["interrupted"], true);
    let turn_response = tokio::time::timeout(Duration::from_secs(2), turn_task)
        .await
        .expect("interrupted turn did not return")
        .unwrap();
    assert_eq!(turn_response.status, 409);
    assert_eq!(turn_response.json()["error"]["code"], "interrupted");

    let detail = http_get(addr, &format!("/v1/sessions/{session_id}"))
        .await
        .json();
    assert_eq!(
        detail["messages"].as_array().unwrap().len(),
        1,
        "interrupted turn must leave no partial messages"
    );
    let metrics = http_get(addr, &format!("/v1/sessions/{session_id}/metrics"))
        .await
        .json();
    assert!(metrics["metrics"].as_array().unwrap().is_empty());
    let health = http_get(addr, "/v1/health").await.json();
    assert_eq!(health["state"], "ready");
    assert_eq!(health["turns_completed"], 0);
    assert_eq!(health["turns_failed"], 1);

    let events = collect_sse_until(&mut sse, |events| {
        event_types(events)
            .iter()
            .any(|kind| kind == "turn_interrupted")
    })
    .await;
    let interrupted_count = events
        .iter()
        .filter(|event| {
            event["type"] == "turn_interrupted" && event["session_id"] == session_id.as_str()
        })
        .count();
    assert_eq!(
        interrupted_count, 1,
        "cooperative cancellation must emit exactly one turn_interrupted event"
    );

    let idle = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/interrupt"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(idle.status, 200);
    assert_eq!(idle.json()["interrupted"], false);

    release.notify_waiters();
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_interrupt_kills_running_shell_tool_process_group() {
    // Disable the default bwrap sandbox so the test can read the host PID file and /proc entry.
    struct SandboxOffGuard;
    impl Drop for SandboxOffGuard {
        fn drop(&mut self) {
            std::env::remove_var("TACET_SHELL_SANDBOX");
        }
    }
    std::env::set_var("TACET_SHELL_SANDBOX", "off");
    let _guard = SandboxOffGuard;
    let tmp = TempDir::new("interrupt_shell");
    let mut config = auth_config(&tmp, EngineConfig::default());
    // Interactive approval is covered by dedicated approval tests; this test
    // asserts cancellation kills the running shell process group.
    config.approval_timeout = None;
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let created = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_API_TOKEN),
        &json!({"title": "Shell interrupt"}),
    )
    .await;
    assert_eq!(created.status, 201);
    let session_id = created.json()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let pid_path = tmp.path().join("shell-child.pid");
    let prompt = format!(
        "shell-tool sleep 30 & echo $! > '{}'; wait",
        pid_path.display()
    );
    let turn_addr = addr;
    let turn_session = session_id.clone();
    let turn_task = tokio::spawn(async move {
        http_post_json(
            turn_addr,
            &format!("/v1/sessions/{turn_session}/turns"),
            Some(TEST_API_TOKEN),
            &json!({"prompt": prompt}),
        )
        .await
    });
    let pid = wait_for_pid_file(&pid_path).await;
    let interrupt = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/interrupt"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(interrupt.status, 200);
    assert_eq!(interrupt.json()["interrupted"], true);
    let turn_response = tokio::time::timeout(Duration::from_secs(2), turn_task)
        .await
        .expect("interrupted shell turn did not return")
        .unwrap();
    assert_eq!(turn_response.status, 409);
    assert_eq!(turn_response.json()["error"]["code"], "interrupted");
    wait_until_process_gone(pid).await;

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_write_concurrency_and_size_limits_return_structured_errors() {
    let tmp = TempDir::new("write_limits");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.api_max_active_turns = 1;
    config.api_max_task_processes = 1;
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::slow(started_tx, Arc::clone(&release)),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let first_addr = addr;
    let first_turn = tokio::spawn(async move {
        http_post_json(
            first_addr,
            "/v1/sessions/s1/turns",
            Some(TEST_API_TOKEN),
            &json!({"prompt": "slow turn"}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
        .await
        .expect("timed out waiting for slow turn")
        .unwrap();
    let overloaded = http_post_json(
        addr,
        "/v1/sessions/s2/turns",
        Some(TEST_API_TOKEN),
        &json!({"prompt": "another turn"}),
    )
    .await;
    assert_eq!(overloaded.status, 429);
    assert_eq!(overloaded.json()["error"]["code"], "too_many_active_turns");
    release.notify_one();
    let first_response = first_turn.await.unwrap();
    assert_eq!(first_response.status, 200);

    // Per-route payload limits stay below the fixed body cap.
    let oversized_body = http_post_custom(
        addr,
        "/v1/sessions",
        &[
            ("Authorization", &format!("Bearer {TEST_API_TOKEN}")),
            ("Content-Type", "application/json"),
            ("Content-Length", &(MAX_API_BODY_BYTES + 10).to_string()),
        ],
        b"",
    )
    .await;
    assert_eq!(oversized_body.status, 413);
    assert_eq!(oversized_body.json()["error"]["code"], "request_too_large");

    let token_in_query = http_post_json(
        addr,
        &format!("/v1/tasks?access_token={TEST_API_TOKEN}"),
        Some(TEST_API_TOKEN),
        &json!({"input": "#75"}),
    )
    .await;
    assert_eq!(token_in_query.status, 400);
    assert_eq!(token_in_query.json()["error"]["code"], "query_not_allowed");

    // Task process concurrency gate.
    let release_marker = tmp.path().join("release-task");
    let script = write_test_script(
        tmp.path(),
        "slow-task.sh",
        &format!(
            "#!/bin/sh\nwhile [ ! -f '{}' ]; do sleep 0.05; done\nprintf '{{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"task-session\",\"status\":\"success\"}}\\n' \"$TACET_TASK_ID\"\n",
            release_marker.display()
        ),
    );
    let mut task_config = config.clone();
    task_config.task_cli_path = Some(script);
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
    let daemon = Daemon::new(
        task_config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(task_config, daemon).await;
    let launched = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "#75"}),
    )
    .await;
    assert_eq!(
        launched.status,
        202,
        "launch: {}",
        String::from_utf8_lossy(&launched.body)
    );
    let first_task_id = launched.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let second = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "second task"}),
    )
    .await;
    assert_eq!(second.status, 429);
    assert_eq!(second.json()["error"]["code"], "too_many_task_runs");
    fs::write(&release_marker, "go").unwrap();
    let detail = wait_for_task_status(addr, &first_task_id, "success").await;
    assert_eq!(detail["task"]["task_id"], first_task_id);
    assert_eq!(detail["task"]["report"]["task_id"], first_task_id);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_tasks_launches_lists_and_survives_restart() {
    let tmp = TempDir::new("tasks_api");
    let mut config = auth_config(&tmp, EngineConfig::default());
    let script = write_test_script(
        tmp.path(),
        "fake-tacet.sh",
        "#!/bin/sh\nprintf '{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"task-session-1\",\"status\":\"success\",\"steps\":[],\"tokens\":{\"prompt\":1,\"completion\":1,\"cached\":0,\"total\":2},\"duration_ms\":1,\"changed_files\":[],\"diff_summary\":{\"files_changed\":0,\"insertions\":0,\"deletions\":0},\"checks\":[],\"commit\":null,\"pr\":null,\"error_step\":null,\"error\":null}\\n' \"$TACET_TASK_ID\"\n",
    );
    config.task_cli_path = Some(script);
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;

    let launched = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "#75", "push": false, "pr": false}),
    )
    .await;
    assert_eq!(
        launched.status,
        202,
        "launch: {}",
        String::from_utf8_lossy(&launched.body)
    );
    let task_id = launched.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(launched.json()["task"]["status"], "running");
    let detail = wait_for_task_status(addr, &task_id, "success").await;
    assert_eq!(detail["task"]["session_id"], "task-session-1");
    assert_eq!(detail["task"]["report"]["status"], "success");
    assert_eq!(detail["task"]["report"]["tokens"]["total"], 2);

    let list = http_get(addr, "/v1/tasks").await;
    assert_eq!(list.status, 200);
    let list_body = list.json();
    assert_eq!(list_body["limit"], DEFAULT_TASKS_LIMIT);
    assert!(list_body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|task| task["task_id"] == task_id.as_str()));
    let unknown = http_get(addr, "/v1/tasks/missing-task").await;
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.json()["error"]["code"], "task_not_found");

    let events = collect_sse_until(&mut sse, |events| {
        events.iter().any(|event| {
            event["type"] == "task_status_changed"
                && event["task_id"] == task_id.as_str()
                && event["status"] == "success"
        })
    })
    .await;
    assert!(events.iter().any(|event| {
        event["type"] == "task_status_changed" && event["task_id"] == task_id.as_str()
    }));

    // Create a session and turn, stop the daemon, seed an orphaned running
    // task, then restart and verify persistence plus clean startup recovery.
    let session_turn = http_post_json(
        addr,
        "/v1/sessions/persisted/turns",
        Some(TEST_API_TOKEN),
        &json!({"prompt": "persist me"}),
    )
    .await;
    assert_eq!(session_turn.status, 200);
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store
            .save_task_run(
                "orphan-task",
                "orphan-session",
                "running",
                &json!({"task_id": "orphan-task", "session_id": "orphan-session", "status": "running"}),
            )
            .unwrap();
    }
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let persisted = http_get(addr, "/v1/sessions/persisted").await.json();
    assert_eq!(persisted["messages"].as_array().unwrap().len(), 3);
    let persisted_metrics = http_get(addr, "/v1/sessions/persisted/metrics")
        .await
        .json();
    assert_eq!(persisted_metrics["metrics"].as_array().unwrap().len(), 1);
    let completed_task = http_get(addr, &format!("/v1/tasks/{task_id}")).await.json();
    assert_eq!(completed_task["task"]["status"], "success");
    let orphan = http_get(addr, "/v1/tasks/orphan-task").await.json();
    assert_eq!(orphan["task"]["status"], "failed");
    assert_eq!(orphan["task"]["report"]["error_step"], "startup");
    assert!(orphan["task"]["report"]["error"]
        .as_str()
        .unwrap()
        .contains("restarted"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_task_timeout_and_output_bounds_mark_runs_failed() {
    let tmp = TempDir::new("task_bounds");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.api_max_task_processes = 2;
    config.api_task_timeout = Duration::from_millis(150);
    let timeout_script = write_test_script(
        tmp.path(),
        "timeout-task.sh",
        "#!/bin/sh\nsleep 5\nprintf '{\"task_id\":\"%s\",\"status\":\"success\"}\\n' \"$TACET_TASK_ID\"\n",
    );
    config.task_cli_path = Some(timeout_script);
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let launched = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "slow task"}),
    )
    .await;
    assert_eq!(launched.status, 202);
    let task_id = launched.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let timed_out = wait_for_task_status(addr, &task_id, "failed").await;
    assert_eq!(timed_out["task"]["report"]["error_step"], "timeout");
    assert!(timed_out["task"]["report"]["error"]
        .as_str()
        .unwrap()
        .contains("timed out"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();

    // Oversized stdout is drained without unbounded memory and marks the run failed.
    let huge_script = write_test_script(
        tmp.path(),
        "huge-task.sh",
        "#!/bin/sh\nhead -c 600000 /dev/zero | tr '\\0' 'x'\n",
    );
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.api_task_timeout = Duration::from_secs(2);
    config.task_cli_path = Some(huge_script);
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
    let launched = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "huge output"}),
    )
    .await;
    assert_eq!(launched.status, 202);
    let task_id = launched.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let failed = wait_for_task_status(addr, &task_id, "failed").await;
    assert_eq!(failed["task"]["report"]["error_step"], "output");
    assert!(failed["task"]["report"]["error"]
        .as_str()
        .unwrap()
        .contains("exceeded"));
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_task_process_group_is_killed_on_timeout_exit_and_shutdown() {
    // Timeout kills descendants too.
    {
        let tmp = TempDir::new("task_group_timeout");
        let mut config = auth_config(&tmp, EngineConfig::default());
        config.api_max_task_processes = 2;
        config.api_task_timeout = Duration::from_millis(300);
        let pid_path = tmp.path().join("descendant.pid");
        let script = write_test_script(
            tmp.path(),
            "timeout-group.sh",
            &format!(
                "#!/bin/sh\nsleep 30 & echo $! > '{}'\nwait\n",
                pid_path.display()
            ),
        );
        config.task_cli_path = Some(script);
        let daemon = Daemon::new(
            config.clone(),
            StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
        );
        let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
        let launched = http_post_json(
            addr,
            "/v1/tasks",
            Some(TEST_API_TOKEN),
            &json!({"input": "timeout group"}),
        )
        .await;
        assert_eq!(launched.status, 202);
        let task_id = launched.json()["task"]["task_id"]
            .as_str()
            .unwrap()
            .to_string();
        let failed = wait_for_task_status(addr, &task_id, "failed").await;
        assert_eq!(failed["task"]["report"]["error_step"], "timeout");
        let pid = wait_for_pid_file(&pid_path).await;
        wait_until_process_gone(pid).await;
        shutdown_tx.send(()).unwrap();
        handle.await.unwrap().unwrap();
    }

    // Normal exit also cleans up lingering descendants and closes their pipes.
    {
        let tmp = TempDir::new("task_group_exit");
        let mut config = auth_config(&tmp, EngineConfig::default());
        config.api_task_timeout = Duration::from_secs(2);
        let pid_path = tmp.path().join("descendant.pid");
        let script = write_test_script(
            tmp.path(),
            "exit-group.sh",
            &format!(
                "#!/bin/sh\nsleep 30 >/dev/null 2>&1 & echo $! > '{}'\nprintf '{{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"task-session\",\"status\":\"success\"}}\\n' \"$TACET_TASK_ID\"\n",
                pid_path.display()
            ),
        );
        config.task_cli_path = Some(script);
        let daemon = Daemon::new(
            config.clone(),
            StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
        );
        let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
        let launched = http_post_json(
            addr,
            "/v1/tasks",
            Some(TEST_API_TOKEN),
            &json!({"input": "exit group"}),
        )
        .await;
        assert_eq!(launched.status, 202);
        let task_id = launched.json()["task"]["task_id"]
            .as_str()
            .unwrap()
            .to_string();
        let done = wait_for_task_status(addr, &task_id, "success").await;
        assert_eq!(done["task"]["report"]["status"], "success");
        let pid = wait_for_pid_file(&pid_path).await;
        wait_until_process_gone(pid).await;
        shutdown_tx.send(()).unwrap();
        handle.await.unwrap().unwrap();
    }

    // Daemon shutdown kills the running task process group.
    {
        let tmp = TempDir::new("task_group_shutdown");
        let mut config = auth_config(&tmp, EngineConfig::default());
        config.api_task_timeout = Duration::from_secs(10);
        let pid_path = tmp.path().join("descendant.pid");
        let script = write_test_script(
            tmp.path(),
            "shutdown-group.sh",
            &format!(
                "#!/bin/sh\nsleep 30 & echo $! > '{}'\nwait\n",
                pid_path.display()
            ),
        );
        config.task_cli_path = Some(script);
        let daemon = Daemon::new(
            config.clone(),
            StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
        );
        let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
        let launched = http_post_json(
            addr,
            "/v1/tasks",
            Some(TEST_API_TOKEN),
            &json!({"input": "shutdown group"}),
        )
        .await;
        assert_eq!(launched.status, 202);
        let pid = wait_for_pid_file(&pid_path).await;
        shutdown_tx.send(()).unwrap();
        handle.await.unwrap().unwrap();
        wait_until_process_gone(pid).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_token_file_is_generated_owner_only_and_env_token_wins() {
    let tmp = TempDir::new("token_file");
    let config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    let expected_token_path = tmp.path().join("api-token");
    assert_eq!(config.api_token_path, expected_token_path);
    let token = resolve_api_token(&config).unwrap();
    let metadata = fs::metadata(&expected_token_path).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    let raw = fs::read_to_string(&expected_token_path).unwrap();
    let trimmed = raw.trim();
    assert_eq!(trimmed.len(), 64);
    assert!(trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert!(!format!("{token:?}").contains(trimmed));
    assert!(!format!("{config:?}").contains(trimmed));
    // Reading again returns the same persisted token.
    let reread = resolve_api_token(&config).unwrap();
    assert_eq!(reread, token);
    let known = ApiToken::new("synthetic-token-value").unwrap();
    assert!(!format!("{known:?}").contains("synthetic-token-value"));
    // A token file readable by group/others is refused.
    fs::set_permissions(&expected_token_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(resolve_api_token(&config).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_token_authenticates_library_daemon() {
    let tmp = TempDir::new("token_auth");
    let mut config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    config.api_token = None;
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let token = fs::read_to_string(&config.api_token_path).unwrap();
    let token = token.trim();
    let created = http_post_json(
        addr,
        "/v1/sessions",
        Some(token),
        &json!({"title": "Authed"}),
    )
    .await;
    assert_eq!(created.status, 201);
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[test]
fn binary_env_token_authenticates_writes_and_is_never_logged() {
    use std::io::{Read as _, Write as _};

    let tmp = TempDir::new("binary_write_token");
    let socket = tmp.path().join("daemon.sock");
    let health = tmp.path().join("daemon-health.json");
    let database = tmp.path().join("sessions.sqlite");
    let token_path = tmp.path().join("api-token");
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api_addr = probe.local_addr().unwrap();
    drop(probe);
    let token = "synthetic-local-bearer-token-never-logged";
    let mut child = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"))
        .env("TACET_DAEMON_SOCKET", &socket)
        .env("TACET_DAEMON_HEALTH", &health)
        .env("TACET_DB_PATH", &database)
        .env("TACET_DAEMON_API_BIND", api_addr.to_string())
        .env("TACET_DAEMON_API_TOKEN", token)
        .env("TACET_DAEMON_API_TOKEN_PATH", &token_path)
        .env("TACET_DAEMON_SHUTDOWN_GRACE_SECS", "2")
        .env("TACET_API_KEY", "synthetic-token-http-write-test")
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("TACET_MODEL", "stub-model")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(tmp.path())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(content) = fs::read_to_string(&health) {
            if let Ok(value) = serde_json::from_str::<Value>(&content) {
                if value["state"] == "ready" {
                    break;
                }
            }
        }
        assert!(Instant::now() < deadline, "daemon did not become ready");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !token_path.exists(),
        "env token must win over generating a token file"
    );

    let send = |raw: &str| -> String {
        let mut stream = std::net::TcpStream::connect(api_addr).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        stream.flush().unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    };
    let body = b"{}";
    let request = format!(
        "POST /v1/sessions HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nOrigin: http://localhost:3000\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let mut response_stream = std::net::TcpStream::connect(api_addr).unwrap();
    response_stream.write_all(request.as_bytes()).unwrap();
    response_stream.write_all(body).unwrap();
    response_stream.flush().unwrap();
    let mut response = String::new();
    response_stream.read_to_string(&mut response).unwrap();
    assert!(
        response.starts_with("HTTP/1.1 201"),
        "unexpected response: {response}"
    );
    assert!(!response.contains(token));

    let mint_request = format!(
        "POST /v1/auth/pairing-codes HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nOrigin: http://localhost:3000\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
    );
    let mint_response = send(&mint_request);
    assert!(
        mint_response.starts_with("HTTP/1.1 200"),
        "unexpected mint response: {mint_response}"
    );
    assert!(!mint_response.contains(token));
    let (mint_headers, mint_body) = mint_response.split_once("\r\n\r\n").unwrap();
    assert!(!mint_headers.contains(token));
    let mint_json: Value = serde_json::from_str(mint_body).unwrap();
    let code = mint_json["code"].as_str().unwrap().to_string();
    let pair_body = serde_json::to_string(&json!({"code": code})).unwrap();
    let pair_request = format!(
        "POST /v1/auth/pair HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nOrigin: http://localhost:3000\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{pair_body}",
        pair_body.len()
    );
    let pair_response = send(&pair_request);
    assert!(
        pair_response.starts_with("HTTP/1.1 200"),
        "unexpected pair response: {pair_response}"
    );
    assert!(!pair_response.contains(token));
    assert!(!pair_response.contains(&code));
    let (pair_headers, _) = pair_response.split_once("\r\n\r\n").unwrap();
    let set_cookie = pair_headers
        .lines()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
                .map(|(_, value)| value.trim().to_string())
        })
        .expect("pair response must set a session cookie");
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let cookie_secret = cookie.trim_start_matches("tacet_session=").to_string();
    let sessions_request = format!(
        "GET /v1/auth/sessions HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nCookie: {cookie}\r\n\r\n"
    );
    let sessions_response = send(&sessions_request);
    assert!(sessions_response.starts_with("HTTP/1.1 200"));
    assert!(!sessions_response.contains(&cookie_secret));
    assert!(!sessions_response.contains(&code));
    assert!(!sessions_response.contains(token));
    assert!(!mint_json.to_string().contains(&cookie_secret));

    let kill_status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill_status.success());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait().unwrap() {
            Some(status) => {
                assert!(status.success(), "daemon exited with {status}");
                break;
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("daemon did not exit after SIGTERM");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_string(&mut stderr).unwrap();
    }
    assert!(!stderr.contains(token), "token leaked to stderr: {stderr}");
    assert!(
        !stderr.contains(&code),
        "pairing code leaked to stderr: {stderr}"
    );
    assert!(
        !stderr.contains(&cookie_secret),
        "session secret leaked to stderr: {stderr}"
    );
    assert!(!stderr.contains("Authorization"));
    assert!(!stderr.contains("tacet_session="));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_audit_and_emergency_stop_lifecycle_survive_restart() {
    let tmp = TempDir::new("safety_lifecycle");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.api_task_timeout = Duration::from_secs(10);
    let pid_path = tmp.path().join("descendant.pid");
    let release_path = tmp.path().join("release-task");
    let script = write_test_script(
        tmp.path(),
        "slow-group.sh",
        &format!(
            "#!/bin/sh\nsleep 30 & echo $! > '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done\nprintf '{{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"task-session\",\"status\":\"success\"}}\\n' \"$TACET_TASK_ID\"\n",
            pid_path.display(),
            release_path.display()
        ),
    );
    config.task_cli_path = Some(script);
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(config.clone(), StubProvider::slow(started_tx, release));
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;

    // Emergency endpoints always require the bearer token.
    for path in ["/v1/emergency-stop", "/v1/emergency-stop/reset"] {
        let unauth = http_post_json(addr, path, None, &json!({"source": "ui"})).await;
        assert_eq!(unauth.status, 401, "{path}");
        assert_eq!(unauth.json()["error"]["code"], "unauthorized");
        let wrong = http_post_json(addr, path, Some("wrong-token"), &json!({})).await;
        assert_eq!(wrong.status, 401, "{path}");
    }

    // Normal session creation and turn are audited.
    let created = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_API_TOKEN),
        &json!({"title": "Audited"}),
    )
    .await;
    assert_eq!(created.status, 201);
    let session_id = created.json()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let idle_interrupt = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/interrupt"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(idle_interrupt.status, 200);
    assert_eq!(idle_interrupt.json()["interrupted"], false);

    // Active slow turn.
    let turn_addr = addr;
    let turn_handle = tokio::spawn(async move {
        http_post_json(
            turn_addr,
            "/v1/sessions/slow-session/turns",
            Some(TEST_API_TOKEN),
            &json!({"prompt": "slow secret prompt text that must not be audited"}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(3), started_rx.recv())
        .await
        .unwrap()
        .unwrap();

    // Active task with a descendant process in its group.
    let launched = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "slow task secret prompt must not be audited"}),
    )
    .await;
    assert_eq!(launched.status, 202);
    let task_id = launched.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pid = wait_for_pid_file(&pid_path).await;

    let stop = http_post_json(
        addr,
        "/v1/emergency-stop",
        Some(TEST_API_TOKEN),
        &json!({"source": "ui"}),
    )
    .await;
    assert_eq!(stop.status, 200, "{}", String::from_utf8_lossy(&stop.body));
    let stop_body = stop.json();
    assert_eq!(stop_body["ok"], true);
    assert_eq!(stop_body["stopped"], true);
    assert!(stop_body["stopped_at"].as_i64().is_some());
    assert!(stop_body["interrupted_turns"].as_u64().unwrap() >= 1);
    assert!(stop_body["interrupted_tasks"].as_u64().unwrap() >= 1);

    let turn_response = turn_handle.await.unwrap();
    assert_eq!(turn_response.status, 409);
    assert_eq!(turn_response.json()["error"]["code"], "interrupted");

    let interrupted = wait_for_task_status(addr, &task_id, "interrupted").await;
    assert_eq!(interrupted["task"]["report"]["status"], "interrupted");
    assert_eq!(
        interrupted["task"]["report"]["error_step"],
        "emergency_stop"
    );
    wait_until_process_gone(pid).await;

    // New turns and tasks are refused while stopped.
    let blocked_turn = http_post_json(
        addr,
        "/v1/sessions/after-stop/turns",
        Some(TEST_API_TOKEN),
        &json!({"prompt": "should be refused"}),
    )
    .await;
    assert_eq!(blocked_turn.status, 409);
    assert_eq!(
        blocked_turn.json()["error"]["code"],
        "emergency_stop_active"
    );
    let blocked_task = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "should be refused"}),
    )
    .await;
    assert_eq!(blocked_task.status, 409);
    assert_eq!(
        blocked_task.json()["error"]["code"],
        "emergency_stop_active"
    );

    let events = collect_sse_until(&mut sse, |events| {
        events
            .iter()
            .any(|event| event["type"] == "emergency_stop_changed" && event["stopped"] == true)
    })
    .await;
    assert!(events.iter().any(|event| {
        event["type"] == "emergency_stop_changed"
            && event["stopped"] == true
            && event["actor"] == "ui"
            && event["session_id"] == "system"
    }));

    let health = http_get(addr, "/v1/health").await.json();
    assert_eq!(health["emergency_stop"]["active"], true);
    assert!(health["emergency_stop"]["stopped_at"].as_i64().is_some());
    assert_eq!(health["task_budget"]["runs_used"], 1);
    assert_eq!(health["task_budget"]["day"].as_str().unwrap().len(), 10);

    // Audit trail: bounded, paginated, redacted and free of prompts.
    let audit = http_get(addr, "/v1/audit").await;
    assert_eq!(audit.status, 200);
    let audit_body = audit.json();
    assert_eq!(audit_body["limit"], DEFAULT_AUDIT_LIMIT);
    assert!(audit_body["next_before"].is_null());
    let events = audit_body["events"].as_array().unwrap();
    let actions: Vec<&str> = events
        .iter()
        .map(|event| event["action"].as_str().unwrap())
        .collect();
    for expected in [
        "session_create",
        "session_interrupt",
        "turn_submit",
        "turn_fail",
        "task_launch",
        "task_interrupt",
        "emergency_stop",
    ] {
        assert!(
            actions.contains(&expected),
            "missing audit action {expected}: {actions:?}"
        );
    }
    let raw_audit = String::from_utf8_lossy(&audit.body);
    assert!(!raw_audit.contains("secret prompt"));
    assert!(!raw_audit.contains(TEST_API_TOKEN));
    let stop_event = events
        .iter()
        .find(|event| event["action"] == "emergency_stop")
        .unwrap();
    assert_eq!(stop_event["actor"], "ui");
    assert_eq!(stop_event["outcome"], "success");
    assert!(stop_event["summary"].as_str().unwrap().len() <= 200);

    let page1 = http_get(addr, "/v1/audit?limit=2").await.json();
    assert_eq!(page1["events"].as_array().unwrap().len(), 2);
    let cursor = page1["next_before"].as_i64().unwrap();
    assert!(cursor > 0);
    let page2 = http_get(addr, &format!("/v1/audit?limit=2&before={cursor}"))
        .await
        .json();
    assert_eq!(page2["events"].as_array().unwrap().len(), 2);
    assert!(page2["events"][0]["id"].as_i64().unwrap() < cursor);
    let capped = http_get(addr, "/v1/audit?limit=999").await.json();
    assert_eq!(capped["limit"], MAX_AUDIT_LIMIT);
    let bad = http_get(addr, "/v1/audit?before=abc").await;
    assert_eq!(bad.status, 400);
    assert_eq!(bad.json()["error"]["code"], "invalid_query");

    // Persisted stop state survives a daemon restart and reset re-enables work.
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let health = http_get(addr, "/v1/health").await.json();
    assert_eq!(health["emergency_stop"]["active"], true);
    let blocked = http_post_json(
        addr,
        "/v1/sessions/restart-blocked/turns",
        Some(TEST_API_TOKEN),
        &json!({"prompt": "still stopped"}),
    )
    .await;
    assert_eq!(blocked.status, 409);
    assert_eq!(blocked.json()["error"]["code"], "emergency_stop_active");
    let audit_after_restart = http_get(addr, "/v1/audit?limit=50").await.json();
    assert!(audit_after_restart["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["action"] == "emergency_stop"));

    let mut sse2 = SseConnection::open(addr, "/v1/events").await;
    sse2.read_handshake().await;
    let reset = http_post_json(
        addr,
        "/v1/emergency-stop/reset",
        Some(TEST_API_TOKEN),
        &json!({"source": "ui"}),
    )
    .await;
    assert_eq!(reset.status, 200);
    assert_eq!(reset.json()["stopped"], false);
    let events = collect_sse_until(&mut sse2, |events| {
        events
            .iter()
            .any(|event| event["type"] == "emergency_stop_changed" && event["stopped"] == false)
    })
    .await;
    assert!(events.iter().any(|event| {
        event["type"] == "emergency_stop_changed"
            && event["stopped"] == false
            && event["actor"] == "ui"
    }));
    let allowed = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({"prompt": "works after reset"}),
    )
    .await;
    assert_eq!(allowed.status, 200);
    let audit = http_get(addr, "/v1/audit?limit=50").await.json();
    let actions: Vec<&str> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"emergency_stop_reset"));
    assert!(actions.contains(&"turn_finish"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_task_daily_budget_is_shared_and_survives_restart() {
    let tmp = TempDir::new("task_budget_api");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.task_limits = TaskLimits {
        max_runs_per_day: 2,
        max_tokens_per_day: 100,
        max_tokens_per_task: 50,
    };
    let script = write_test_script(
        tmp.path(),
        "budget-task.sh",
        "#!/bin/sh\nprintf '{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"task-session\",\"status\":\"success\"}\\n' \"$TACET_TASK_ID\"\n",
    );
    config.task_cli_path = Some(script);
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    for _ in 0..2 {
        let launched = http_post_json(
            addr,
            "/v1/tasks",
            Some(TEST_API_TOKEN),
            &json!({"input": "budget run"}),
        )
        .await;
        assert_eq!(launched.status, 202);
        let task_id = launched.json()["task"]["task_id"]
            .as_str()
            .unwrap()
            .to_string();
        wait_for_task_status(addr, &task_id, "success").await;
    }
    let limited = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "third run"}),
    )
    .await;
    assert_eq!(limited.status, 429);
    assert_eq!(limited.json()["error"]["code"], "task_budget_exceeded");
    assert!(limited.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("run limit"));

    let health = http_get(addr, "/v1/health").await.json();
    assert_eq!(health["task_budget"]["runs_used"], 2);
    assert_eq!(health["task_budget"]["runs_limit"], 2);
    assert_eq!(health["task_budget"]["tokens_used"], 0);
    assert_eq!(health["task_budget"]["tokens_limit"], 100);
    let day = health["task_budget"]["day"].as_str().unwrap().to_string();

    // Simulate CLI-side token usage in the same SQLite counter.
    {
        let mut store = Store::open(&config.database_path).unwrap();
        assert_eq!(
            store.add_task_tokens(&day, 150, 100).unwrap(),
            Some(tacet_store::TaskBudgetKind::Tokens)
        );
    }
    let token_limited = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "over token budget"}),
    )
    .await;
    assert_eq!(token_limited.status, 429);
    assert_eq!(
        token_limited.json()["error"]["code"],
        "task_budget_exceeded"
    );

    // Run cap persists across daemon restart.
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
    let mut restart_config = config.clone();
    restart_config.task_limits = TaskLimits {
        max_runs_per_day: 2,
        max_tokens_per_day: 1000,
        max_tokens_per_task: 500,
    };
    let daemon = Daemon::new(
        restart_config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(restart_config, daemon).await;
    let still_limited = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "after restart"}),
    )
    .await;
    assert_eq!(still_limited.status, 429);
    assert_eq!(
        still_limited.json()["error"]["code"],
        "task_budget_exceeded"
    );
    let health = http_get(addr, "/v1/health").await.json();
    assert_eq!(health["task_budget"]["runs_used"], 2);
    assert_eq!(health["task_budget"]["tokens_used"], 150);
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_tasks_passes_task_limits_and_pre_reserved_budget_to_child() {
    let tmp = TempDir::new("task_env_passthrough");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.task_limits = TaskLimits {
        max_runs_per_day: 7,
        max_tokens_per_day: 7_000,
        max_tokens_per_task: 700,
    };
    let env_log = tmp.path().join("task-env.txt");
    let script = write_test_script(
        tmp.path(),
        "env-task.sh",
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$TACET_TASK_MAX_RUNS_PER_DAY\" \"$TACET_TASK_MAX_TOKENS_PER_DAY\" \"$TACET_TASK_MAX_TOKENS_PER_TASK\" \"$TACET_TASK_BUDGET_PRE_RESERVED\" > '{}'\nprintf '{{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"task-session\",\"status\":\"success\"}}\\n' \"$TACET_TASK_ID\"\n",
            env_log.display()
        ),
    );
    config.task_cli_path = Some(script);
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let launched = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "check env passthrough"}),
    )
    .await;
    assert_eq!(launched.status, 202);
    let task_id = launched.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_task_status(addr, &task_id, "success").await;
    let lines: Vec<String> = fs::read_to_string(&env_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines, vec!["7", "7000", "700", "1"]);
    let health = http_get(addr, "/v1/health").await.json();
    assert_eq!(health["task_budget"]["tokens_per_task_limit"], 700);
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_permissions_put_is_bearer_protected_and_drivers_report_has_no_secrets() {
    let tmp = TempDir::new("permissions_drivers");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.permissions_path = tmp.path().join(".tacet/permissions.json");
    let permissions_path = config.permissions_path.clone();
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
    let payload = json!({"allow": [{"tool": "write_file", "prefix": "src/"}], "deny": [{"tool": "run_shell"}]});
    let unauth = http_put_json(addr, "/v1/permissions", None, &payload).await;
    assert_eq!(unauth.status, 401);
    assert_eq!(unauth.json()["error"]["code"], "unauthorized");
    assert!(!permissions_path.exists());

    let saved = http_put_json(addr, "/v1/permissions", Some(TEST_API_TOKEN), &payload).await;
    assert_eq!(saved.status, 200);
    assert_eq!(saved.json()["allow"][0]["prefix"], "src/");
    assert!(fs::read_to_string(&permissions_path)
        .unwrap()
        .contains("run_shell"));

    let invalid_payload = json!({"allow": [{"prefix": "src/"}]});
    let invalid = http_put_json(
        addr,
        "/v1/permissions",
        Some(TEST_API_TOKEN),
        &invalid_payload,
    )
    .await;
    assert_eq!(invalid.status, 400);
    assert_eq!(invalid.json()["error"]["code"], "invalid_permissions");
    assert!(fs::read_to_string(&permissions_path)
        .unwrap()
        .contains("run_shell"));
    assert_eq!(
        http_get(addr, "/v1/permissions").await.json()["deny"][0]["tool"],
        "run_shell"
    );

    let drivers = http_get(addr, "/v1/drivers").await;
    assert_eq!(drivers.status, 200);
    let body = drivers.text();
    let tmp_path = tmp.path().to_string_lossy().into_owned();
    assert!(!body.contains(TEST_API_TOKEN) && !body.contains(&tmp_path));
    let drivers_json = drivers.json();
    let list = drivers_json["drivers"].as_array().unwrap();
    assert!(list.len() >= 4);
    for kind in ["claude", "codex", "agy", "opencode"] {
        let entry = list.iter().find(|entry| entry["kind"] == kind).unwrap();
        assert!(entry["detected"].is_boolean());
        assert_eq!(entry["configured"], false);
        assert!(entry["quota"]["status"].is_string() && entry.get("path").is_none());
    }

    let panel = http_get(addr, "/").await.text();
    let js = http_get(addr, "/assets/app.js").await.text();
    assert!(panel.contains("<div id=\"root\"></div>"));
    assert!(js.contains("/v1/permissions") && js.contains("/v1/drivers") && js.contains("PUT"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_memory_crud_search_auth_audit_validation_purge_and_restart() {
    let tmp = TempDir::new("memory_crud");
    let config = auth_config(&tmp, EngineConfig::default());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    // Reads stay open and start empty.
    let empty = http_get(addr, "/v1/memory").await;
    assert_eq!(empty.status, 200);
    let empty_body = empty.json();
    assert_eq!(empty_body["limit"], DEFAULT_MEMORY_LIMIT);
    assert!(empty_body["entries"].as_array().unwrap().is_empty());

    // Invalid query parameters are rejected.
    for path in [
        "/v1/memory?category=unknown",
        "/v1/memory?limit=0",
        "/v1/memory?limit=abc",
        "/v1/memory?query=%00",
    ] {
        let response = http_get(addr, path).await;
        assert_eq!(response.status, 400, "GET {path}");
        assert_eq!(response.json()["error"]["code"], "invalid_query");
    }

    let secret_sentinel = "private memory payload must not be audited";
    let fact = json!({
        "category": "fact",
        "content": format!("loopback only: {secret_sentinel}"),
        "source": "issue #213"
    });
    let unauth = http_post_json(addr, "/v1/memory", None, &fact).await;
    assert_eq!(unauth.status, 401);
    assert_eq!(unauth.json()["error"]["code"], "unauthorized");
    let wrong = http_post_json(addr, "/v1/memory", Some("wrong-token"), &fact).await;
    assert_eq!(wrong.status, 401);
    assert!(http_get(addr, "/v1/memory").await.json()["entries"]
        .as_array()
        .unwrap()
        .is_empty());

    let created_fact = http_post_json(addr, "/v1/memory", Some(TEST_API_TOKEN), &fact).await;
    assert_eq!(created_fact.status, 201);
    let fact_body = created_fact.json();
    let fact_id = fact_body["entry"]["id"].as_i64().unwrap();
    assert_eq!(fact_body["entry"]["category"], "fact");
    assert_eq!(fact_body["entry"]["source"], "issue #213");
    assert_eq!(fact_body["entry"]["content"], fact["content"]);

    let lesson = http_post_json(
        addr,
        "/v1/memory",
        Some(TEST_API_TOKEN),
        &json!({"category": "lesson", "content": "Read the issue before coding.", "source": "session-1"}),
    )
    .await;
    assert_eq!(lesson.status, 201);
    let lesson_id = lesson.json()["entry"]["id"].as_i64().unwrap();
    let rule = http_post_json(
        addr,
        "/v1/memory",
        Some(TEST_API_TOKEN),
        &json!({"category": "rule", "content": "Never push directly to main.", "source": "AGENTS.md"}),
    )
    .await;
    assert_eq!(rule.status, 201);
    let rule_id = rule.json()["entry"]["id"].as_i64().unwrap();

    // Newest first.
    let listed = http_get(addr, "/v1/memory?limit=10").await.json();
    let ids: Vec<i64> = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![rule_id, lesson_id, fact_id]);

    let searched = http_get(addr, "/v1/memory?query=loopback").await.json();
    assert_eq!(searched["entries"].as_array().unwrap().len(), 1);
    assert_eq!(searched["entries"][0]["id"], fact_id);
    let filtered = http_get(addr, "/v1/memory?category=lesson").await.json();
    assert_eq!(filtered["entries"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["entries"][0]["id"], lesson_id);

    // Edit requires auth and validates inputs.
    let updated_payload = json!({
        "category": "rule",
        "content": format!("updated rule: {secret_sentinel}"),
        "source": "issue #214"
    });
    let unauth_put = http_put_json(
        addr,
        &format!("/v1/memory/{fact_id}"),
        None,
        &updated_payload,
    )
    .await;
    assert_eq!(unauth_put.status, 401);
    let updated = http_put_json(
        addr,
        &format!("/v1/memory/{fact_id}"),
        Some(TEST_API_TOKEN),
        &updated_payload,
    )
    .await;
    assert_eq!(updated.status, 200);
    let updated_body = updated.json();
    assert_eq!(updated_body["entry"]["id"], fact_id);
    assert_eq!(updated_body["entry"]["category"], "rule");
    assert_eq!(updated_body["entry"]["source"], "issue #214");
    assert_eq!(updated_body["entry"]["content"], updated_payload["content"]);

    let invalid_cases = [
        (
            json!({"category": "bogus", "content": "x", "source": "s"}),
            400,
        ),
        (
            json!({"category": "fact", "content": "   ", "source": "s"}),
            400,
        ),
        (
            json!({"category": "fact", "content": "bad\u{0007}bell", "source": "s"}),
            400,
        ),
        (
            json!({"category": "fact", "content": "ok", "source": "bad\nsource"}),
            400,
        ),
        (
            json!({"category": "fact", "content": "x", "source": "s", "extra": 1}),
            400,
        ),
        (
            json!({
                "category": "fact",
                "content": "x".repeat(MAX_MEMORY_CONTENT_BYTES + 1),
                "source": "s"
            }),
            413,
        ),
        (
            json!({
                "category": "fact",
                "content": "x",
                "source": "s".repeat(MAX_MEMORY_SOURCE_BYTES + 1)
            }),
            413,
        ),
    ];
    for (index, (body, expected_status)) in invalid_cases.iter().enumerate() {
        let response = http_post_json(addr, "/v1/memory", Some(TEST_API_TOKEN), body).await;
        assert_eq!(
            response.status,
            *expected_status,
            "invalid case {index}: {}",
            response.text()
        );
    }
    for path in ["/v1/memory/0", "/v1/memory/abc"] {
        let put = http_put_json(
            addr,
            path,
            Some(TEST_API_TOKEN),
            &json!({"category": "fact", "content": "x", "source": "s"}),
        )
        .await;
        assert_eq!(put.status, 400, "PUT {path}");
        assert_eq!(put.json()["error"]["code"], "invalid_memory_id");
        let delete = http_delete_json(addr, path, Some(TEST_API_TOKEN), &json!({})).await;
        assert_eq!(delete.status, 400, "DELETE {path}");
        assert_eq!(delete.json()["error"]["code"], "invalid_memory_id");
    }
    let missing = http_put_json(
        addr,
        "/v1/memory/999999",
        Some(TEST_API_TOKEN),
        &json!({"category": "fact", "content": "x", "source": "s"}),
    )
    .await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json()["error"]["code"], "memory_not_found");

    // Delete requires auth and removes the entry.
    let unauth_delete =
        http_delete_json(addr, &format!("/v1/memory/{lesson_id}"), None, &json!({})).await;
    assert_eq!(unauth_delete.status, 401);
    let deleted = http_delete_json(
        addr,
        &format!("/v1/memory/{lesson_id}"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(deleted.status, 200);
    assert_eq!(deleted.json()["deleted"], true);
    let delete_again = http_delete_json(
        addr,
        &format!("/v1/memory/{lesson_id}"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(delete_again.status, 404);
    assert_eq!(delete_again.json()["error"]["code"], "memory_not_found");

    // Mutations are audited without leaking content.
    let audit = http_get(addr, "/v1/audit?limit=50").await;
    let raw_audit = audit.text();
    assert!(!raw_audit.contains(secret_sentinel));
    let actions: Vec<String> = audit.json()["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["action"].as_str().unwrap().to_string())
        .collect();
    for expected in ["memory_create", "memory_update", "memory_delete"] {
        assert!(
            actions.contains(&expected.to_string()),
            "missing audit action {expected}: {actions:?}"
        );
    }

    // Purge requires auth, validates category and can target one category.
    let unauth_purge = http_post_json(addr, "/v1/memory/purge", None, &json!({})).await;
    assert_eq!(unauth_purge.status, 401);
    let invalid_purge = http_post_json(
        addr,
        "/v1/memory/purge",
        Some(TEST_API_TOKEN),
        &json!({"category": "nope"}),
    )
    .await;
    assert_eq!(invalid_purge.status, 400);
    let purged = http_post_json(
        addr,
        "/v1/memory/purge",
        Some(TEST_API_TOKEN),
        &json!({"category": "rule"}),
    )
    .await;
    assert_eq!(purged.status, 200);
    assert_eq!(purged.json()["category"], "rule");
    assert_eq!(purged.json()["deleted"], 2);
    assert!(http_get(addr, "/v1/memory").await.json()["entries"]
        .as_array()
        .unwrap()
        .is_empty());

    // Entries survive a daemon restart.
    for (category, content, source) in [
        ("fact", "persisted fact", "restart-test"),
        ("lesson", "persisted lesson", "restart-test"),
    ] {
        let response = http_post_json(
            addr,
            "/v1/memory",
            Some(TEST_API_TOKEN),
            &json!({"category": category, "content": content, "source": source}),
        )
        .await;
        assert_eq!(response.status, 201);
    }
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();

    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
    let after_restart = http_get(addr, "/v1/memory").await.json();
    let entries = after_restart["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["content"], "persisted lesson");
    assert_eq!(entries[1]["content"], "persisted fact");

    let purge_all =
        http_post_json(addr, "/v1/memory/purge", Some(TEST_API_TOKEN), &json!({})).await;
    assert_eq!(purge_all.status, 200);
    assert_eq!(purge_all.json()["deleted"], 2);
    assert!(purge_all.json()["category"].is_null());
    assert!(http_get(addr, "/v1/memory").await.json()["entries"]
        .as_array()
        .unwrap()
        .is_empty());

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

fn write_team_profiles(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("01-dev.json"),
        r#"{
            "name": "dev-agent",
            "role": "dev",
            "driver": "opencode",
            "model": "deepseek-v4",
            "allowed_tools": ["read_file", "write_file"],
            "quota_budget": 5,
            "token": "profile-secret-token",
            "headers": {"Authorization": "Bearer profile-secret-header"}
        }"#,
    )
    .unwrap();
    fs::write(
        dir.join("02-reviewer.json"),
        r#"{
            "name": "reviewer-agent",
            "role": "reviewer",
            "driver": "agy",
            "model": "gemini-2.5-pro",
            "allowed_tools": ["read_file"],
            "path": "private/example/config"
        }"#,
    )
    .unwrap();
    fs::write(dir.join("03-broken.json"), "{not valid json").unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_team_view_reports_profiles_active_work_and_redacts_state() {
    let tmp = TempDir::new("team_view");
    let mut config = auth_config(&tmp, EngineConfig::default());
    let agents_dir = tmp.path().join("agents");
    write_team_profiles(&agents_dir);
    config.agents_dir = agents_dir;
    let script = write_test_script(tmp.path(), "slow-team.sh", "#!/bin/sh\nsleep 30\n");
    config.task_cli_path = Some(script);
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let team = http_get(addr, "/v1/team").await;
    assert_eq!(team.status, 200);
    assert!(team.body.len() <= MAX_TEAM_RESPONSE_BYTES);
    let body = team.json();
    for key in [
        "schema_version",
        "generated_at",
        "agents",
        "active_turns",
        "active_tasks",
        "usage",
        "task_budget",
        "emergency_stop",
    ] {
        assert!(body.get(key).is_some(), "missing team field {key}");
    }
    let agents = body["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 2);
    assert_eq!(agents[0]["name"], "dev-agent");
    assert_eq!(agents[0]["role"], "dev");
    assert_eq!(agents[0]["driver"], "opencode");
    assert_eq!(agents[0]["model"], "deepseek-v4");
    assert_eq!(
        agents[0]["allowed_tools"],
        json!(["read_file", "write_file"])
    );
    assert_eq!(agents[0]["quota_budget"], 5);
    assert_eq!(agents[0]["status"], "idle");
    assert_eq!(agents[0]["usage"]["turns"], 0);
    assert_eq!(agents[0]["usage"]["tasks"], 0);
    assert_eq!(agents[0]["usage"]["tokens"], 0);
    assert_eq!(agents[0]["usage"]["used_budget"], 0);
    assert_eq!(agents[0]["usage"]["quota_budget"], 5);
    assert_eq!(agents[0]["usage"]["remaining_budget"], 5);
    assert_eq!(agents[1]["name"], "reviewer-agent");
    assert_eq!(agents[1]["quota_budget"], Value::Null);
    assert_eq!(agents[1]["usage"]["remaining_budget"], Value::Null);
    assert_eq!(agents[1]["usage"]["day"], body["usage"]["day"]);
    assert_eq!(body["usage"]["skipped_profiles"], 1);
    assert_eq!(body["usage"]["agents"], 2);
    assert_eq!(body["emergency_stop"]["active"], false);
    let raw_text = String::from_utf8_lossy(&team.body);
    for secret in [
        "profile-secret-token",
        "profile-secret-header",
        "private/example/config",
        tmp.path().to_str().unwrap(),
    ] {
        assert!(!raw_text.contains(secret), "team view leaked {secret}");
    }

    let unknown_agent = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "task", "agent": "ghost-agent"}),
    )
    .await;
    assert_eq!(unknown_agent.status, 400);
    assert_eq!(unknown_agent.json()["error"]["code"], "unknown_agent");
    let control_agent = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "task", "agent": "dev\nagent"}),
    )
    .await;
    assert_eq!(control_agent.status, 400);
    assert_eq!(control_agent.json()["error"]["code"], "invalid_agent");

    let launched = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "secret task input", "agent": " dev-agent "}),
    )
    .await;
    assert_eq!(launched.status, 202);
    let launched_body = launched.json();
    assert_eq!(launched_body["task"]["agent"], "dev-agent");
    assert_eq!(launched_body["task"]["report"]["agent"], "dev-agent");
    let task_id = launched_body["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();

    let team = http_get(addr, "/v1/team").await;
    assert_eq!(team.status, 200);
    let body = team.json();
    let active_tasks = body["active_tasks"].as_array().unwrap();
    assert!(active_tasks
        .iter()
        .any(|task| task["task_id"] == task_id.as_str() && task["agent"] == "dev-agent"));
    assert_eq!(body["agents"][0]["status"], "working");
    assert_eq!(
        body["agents"][0]["active_tasks"][0]["task_id"],
        task_id.as_str()
    );
    assert_eq!(body["task_budget"]["runs_used"], 1);
    assert_eq!(
        body["task_budget"]["runs_limit"],
        config.task_limits.max_runs_per_day
    );
    assert_eq!(body["agents"][0]["usage"]["tasks"], 1);
    assert_eq!(body["agents"][0]["usage"]["used_budget"], 1);
    assert_eq!(body["agents"][0]["usage"]["remaining_budget"], 4);
    assert_eq!(body["agents"][1]["usage"]["tasks"], 0);
    let raw_text = String::from_utf8_lossy(&team.body);
    for secret in ["secret task input", "profile-secret-token", "Authorization"] {
        assert!(!raw_text.contains(secret), "team view leaked {secret}");
    }

    let stopped = http_post_json(
        addr,
        "/v1/team/stop",
        Some(TEST_API_TOKEN),
        &json!({"source": "ui"}),
    )
    .await;
    assert_eq!(stopped.status, 200);
    assert!(stopped.json()["interrupted_tasks"].as_u64().unwrap() >= 1);
    let interrupted = wait_for_task_status(addr, &task_id, "interrupted").await;
    assert_eq!(interrupted["task"]["report"]["agent"], "dev-agent");
    assert_eq!(interrupted["task"]["report"]["error_step"], "team_stop");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_team_view_reports_per_agent_daily_usage_and_day_rollover() {
    let tmp = TempDir::new("team_usage");
    let mut config = auth_config(&tmp, EngineConfig::default());
    let agents_dir = tmp.path().join("agents");
    write_team_profiles(&agents_dir);
    config.agents_dir = agents_dir;
    let script = write_test_script(
        tmp.path(),
        "usage-task.sh",
        "#!/bin/sh\nprintf '{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"usage-session\",\"status\":\"success\",\"tokens\":{\"prompt\":3,\"completion\":4,\"cached\":0,\"total\":7},\"steps\":[],\"changed_files\":[],\"checks\":[]}\n' \"$TACET_TASK_ID\"\n",
    );
    config.task_cli_path = Some(script);
    let clock = Arc::new(AtomicU64::new(1_768_000_000));
    let clock_for_daemon = Arc::clone(&clock);
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_clock(Arc::new(move || {
        clock_for_daemon.load(Ordering::SeqCst) as i64
    }));
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let initial = http_get(addr, "/v1/team").await;
    assert_eq!(initial.status, 200);
    assert!(initial.body.len() <= MAX_TEAM_RESPONSE_BYTES);
    let initial_body = initial.json();
    let day1 = initial_body["usage"]["day"].as_str().unwrap().to_string();
    for agent in initial_body["agents"].as_array().unwrap() {
        assert_eq!(agent["usage"]["day"], day1.as_str());
        assert_eq!(agent["usage"]["turns"], 0);
        assert_eq!(agent["usage"]["tasks"], 0);
        assert_eq!(agent["usage"]["tokens"], 0);
        assert_eq!(agent["usage"]["used_budget"], 0);
    }
    assert_eq!(initial_body["agents"][0]["usage"]["remaining_budget"], 5);
    assert_eq!(
        initial_body["agents"][1]["usage"]["remaining_budget"],
        Value::Null
    );

    let turn = http_post_json(
        addr,
        "/v1/sessions/team-usage/turns",
        Some(TEST_API_TOKEN),
        &json!({"prompt": "hello usage", "agent": " dev-agent "}),
    )
    .await;
    assert_eq!(turn.status, 200, "turn: {}", turn.text());
    let turn_tokens = turn.json()["metrics"]["total_tokens"].as_u64().unwrap();
    assert!(turn_tokens > 0);
    let launched = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "usage task", "agent": "dev-agent"}),
    )
    .await;
    assert_eq!(launched.status, 202, "launch: {}", launched.text());
    let task_id = launched.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    wait_for_task_status(addr, &task_id, "success").await;

    let team = http_get(addr, "/v1/team").await;
    assert_eq!(team.status, 200);
    assert!(team.body.len() <= MAX_TEAM_RESPONSE_BYTES);
    let body = team.json();
    let dev_usage = &body["agents"][0]["usage"];
    assert_eq!(dev_usage["day"], day1.as_str());
    assert_eq!(dev_usage["turns"], 1);
    assert_eq!(dev_usage["tasks"], 1);
    assert_eq!(dev_usage["tokens"], turn_tokens + 7);
    assert_eq!(dev_usage["quota_budget"], 5);
    assert_eq!(dev_usage["used_budget"], 2);
    assert_eq!(dev_usage["remaining_budget"], 3);
    let reviewer_usage = &body["agents"][1]["usage"];
    assert_eq!(reviewer_usage["turns"], 0);
    assert_eq!(reviewer_usage["tasks"], 0);
    assert_eq!(reviewer_usage["tokens"], 0);
    assert_eq!(reviewer_usage["remaining_budget"], Value::Null);
    let raw_text = String::from_utf8_lossy(&team.body);
    for secret in [
        "profile-secret-token",
        "profile-secret-header",
        "usage task",
        "hello usage",
    ] {
        assert!(
            !raw_text.contains(secret),
            "team usage response leaked sensitive text"
        );
    }

    // Rolling the UTC day resets the displayed per-agent counters.
    clock.fetch_add(86_400, Ordering::SeqCst);
    let rolled = http_get(addr, "/v1/team").await.json();
    assert_ne!(rolled["usage"]["day"], day1.as_str());
    assert_eq!(rolled["agents"][0]["usage"]["day"], rolled["usage"]["day"]);
    assert_eq!(rolled["agents"][0]["usage"]["turns"], 0);
    assert_eq!(rolled["agents"][0]["usage"]["tasks"], 0);
    assert_eq!(rolled["agents"][0]["usage"]["tokens"], 0);
    assert_eq!(rolled["agents"][0]["usage"]["remaining_budget"], 5);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_agent_stop_cancels_only_matching_turns_and_tasks() {
    let tmp = TempDir::new("agent_stop_scope");
    let mut config = auth_config(&tmp, EngineConfig::default());
    let agents_dir = tmp.path().join("agents");
    write_team_profiles(&agents_dir);
    config.agents_dir = agents_dir;
    config.api_max_active_turns = 2;
    config.api_max_task_processes = 2;
    config.api_task_timeout = Duration::from_secs(10);
    let pid_dir = tmp.path().join("pids");
    fs::create_dir_all(&pid_dir).unwrap();
    let release_path = tmp.path().join("release-task");
    let script = write_test_script(
        tmp.path(),
        "agent-stop-task.sh",
        &format!(
            "#!/bin/sh\nsleep 30 &\necho $! > '{}/'\"$TACET_TASK_ID\"\nwhile [ ! -f '{}' ]; do sleep 0.05; done\nprintf '{{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"task-session\",\"status\":\"success\"}}\\n' \"$TACET_TASK_ID\"\n",
            pid_dir.display(),
            release_path.display()
        ),
    );
    config.task_cli_path = Some(script);
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::slow(started_tx, Arc::clone(&release)),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;

    let dev_addr = addr;
    let dev_turn = tokio::spawn(async move {
        http_post_json(
            dev_addr,
            "/v1/sessions/dev-session/turns",
            Some(TEST_API_TOKEN),
            &json!({"prompt": "slow dev turn", "agent": "dev-agent"}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let reviewer_addr = addr;
    let reviewer_turn = tokio::spawn(async move {
        http_post_json(
            reviewer_addr,
            "/v1/sessions/reviewer-session/turns",
            Some(TEST_API_TOKEN),
            &json!({"prompt": "slow reviewer turn", "agent": "reviewer-agent"}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
        .await
        .unwrap()
        .unwrap();

    let dev_task = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "dev task", "agent": "dev-agent"}),
    )
    .await;
    assert_eq!(dev_task.status, 202);
    let dev_task_id = dev_task.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let dev_pid = wait_for_pid_file(&pid_dir.join(&dev_task_id)).await;
    let reviewer_task = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "reviewer task", "agent": "reviewer-agent"}),
    )
    .await;
    assert_eq!(reviewer_task.status, 202);
    let reviewer_task_id = reviewer_task.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let reviewer_pid = wait_for_pid_file(&pid_dir.join(&reviewer_task_id)).await;

    let team = http_get(addr, "/v1/team").await.json();
    assert_eq!(team["active_turns"].as_array().unwrap().len(), 2);
    assert_eq!(team["active_tasks"].as_array().unwrap().len(), 2);
    assert_eq!(team["agents"][0]["status"], "working");
    assert_eq!(team["agents"][1]["status"], "working");

    let unknown = http_post_json(
        addr,
        "/v1/agents/missing-agent/stop",
        Some(TEST_API_TOKEN),
        &json!({"source": "ui"}),
    )
    .await;
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.json()["error"]["code"], "agent_not_found");

    let stopped = http_post_json(
        addr,
        "/v1/agents/dev-agent/stop",
        Some(TEST_API_TOKEN),
        &json!({"source": "ui"}),
    )
    .await;
    assert_eq!(stopped.status, 200);
    assert_eq!(stopped.json()["ok"], true);
    assert_eq!(stopped.json()["agent"], "dev-agent");
    assert_eq!(stopped.json()["interrupted_turns"], 1);
    assert_eq!(stopped.json()["interrupted_tasks"], 1);

    let dev_turn_response = tokio::time::timeout(Duration::from_secs(2), dev_turn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dev_turn_response.status, 409);
    assert_eq!(dev_turn_response.json()["error"]["code"], "interrupted");
    let dev_task_state = wait_for_task_status(addr, &dev_task_id, "interrupted").await;
    assert_eq!(dev_task_state["task"]["report"]["error_step"], "agent_stop");
    assert_eq!(dev_task_state["task"]["report"]["agent"], "dev-agent");
    wait_until_process_gone(dev_pid).await;
    assert!(process_running(reviewer_pid));

    let reviewer_detail = http_get(addr, &format!("/v1/tasks/{reviewer_task_id}")).await;
    assert_eq!(reviewer_detail.json()["task"]["status"], "running");
    let team = http_get(addr, "/v1/team").await.json();
    let active_turns = team["active_turns"].as_array().unwrap();
    assert_eq!(active_turns.len(), 1);
    assert_eq!(active_turns[0]["session_id"], "reviewer-session");
    let active_tasks = team["active_tasks"].as_array().unwrap();
    assert_eq!(active_tasks.len(), 1);
    assert_eq!(active_tasks[0]["task_id"], reviewer_task_id.as_str());
    assert_eq!(team["agents"][0]["status"], "idle");
    assert_eq!(team["agents"][1]["status"], "working");

    let events = collect_sse_until(&mut sse, |events| {
        let turn_interrupted = events.iter().any(|event| {
            event["type"] == "turn_interrupted" && event["session_id"] == "dev-session"
        });
        let task_interrupted = events.iter().any(|event| {
            event["type"] == "task_status_changed"
                && event["task_id"] == dev_task_id.as_str()
                && event["status"] == "interrupted"
        });
        turn_interrupted && task_interrupted
    })
    .await;
    assert!(!events.iter().any(|event| {
        event["type"] == "turn_interrupted" && event["session_id"] == "reviewer-session"
    }));
    assert!(!events.iter().any(|event| {
        event["type"] == "task_status_changed"
            && event["task_id"] == reviewer_task_id.as_str()
            && event["status"] == "interrupted"
    }));

    let idle = http_post_json(
        addr,
        "/v1/agents/dev-agent/stop",
        Some(TEST_API_TOKEN),
        &json!({"source": "ui"}),
    )
    .await;
    assert_eq!(idle.status, 200);
    assert_eq!(idle.json()["interrupted_turns"], 0);
    assert_eq!(idle.json()["interrupted_tasks"], 0);

    let audit = http_get(addr, "/v1/audit?limit=50").await.json();
    let events = audit["events"].as_array().unwrap();
    let stop_event = events
        .iter()
        .find(|event| event["action"] == "agent_stop")
        .unwrap();
    assert_eq!(stop_event["actor"], "ui");
    assert_eq!(stop_event["outcome"], "success");
    let raw_audit = String::from_utf8_lossy(&serde_json::to_vec(&audit).unwrap()).into_owned();
    assert!(!raw_audit.contains("slow dev turn"));
    assert!(!raw_audit.contains("slow reviewer turn"));

    release.notify_waiters();
    let reviewer_response = tokio::time::timeout(Duration::from_secs(2), reviewer_turn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reviewer_response.status, 200);
    fs::write(&release_path, "go").unwrap();
    let done = wait_for_task_status(addr, &reviewer_task_id, "success").await;
    assert_eq!(done["task"]["report"]["agent"], "reviewer-agent");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_team_stop_cancels_all_work_without_persistent_emergency_stop() {
    let tmp = TempDir::new("team_stop");
    let mut config = auth_config(&tmp, EngineConfig::default());
    let agents_dir = tmp.path().join("agents");
    write_team_profiles(&agents_dir);
    config.agents_dir = agents_dir;
    config.api_max_active_turns = 2;
    config.api_max_task_processes = 2;
    config.api_task_timeout = Duration::from_secs(10);
    let release_path = tmp.path().join("release-task");
    let script = write_test_script(
        tmp.path(),
        "team-stop-task.sh",
        &format!(
            "#!/bin/sh\nwhile [ ! -f '{}' ]; do sleep 0.05; done\nprintf '{{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"task-session\",\"status\":\"success\"}}\\n' \"$TACET_TASK_ID\"\n",
            release_path.display()
        ),
    );
    config.task_cli_path = Some(script);
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::slow(started_tx, Arc::clone(&release)),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;

    let turn_addr = addr;
    let turn = tokio::spawn(async move {
        http_post_json(
            turn_addr,
            "/v1/sessions/unattributed-session/turns",
            Some(TEST_API_TOKEN),
            &json!({"prompt": "slow unattributed turn"}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let task = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "unattributed task"}),
    )
    .await;
    assert_eq!(task.status, 202);
    let task_id = task.json()["task"]["task_id"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(60)).await;

    let stopped = http_post_json(
        addr,
        "/v1/team/stop",
        Some(TEST_API_TOKEN),
        &json!({"source": "ui"}),
    )
    .await;
    assert_eq!(stopped.status, 200);
    assert_eq!(stopped.json()["ok"], true);
    assert_eq!(stopped.json()["interrupted_turns"], 1);
    assert_eq!(stopped.json()["interrupted_tasks"], 1);

    let turn_response = tokio::time::timeout(Duration::from_secs(2), turn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turn_response.status, 409);
    assert_eq!(turn_response.json()["error"]["code"], "interrupted");
    let interrupted = wait_for_task_status(addr, &task_id, "interrupted").await;
    assert_eq!(interrupted["task"]["report"]["error_step"], "team_stop");

    let events = collect_sse_until(&mut sse, |events| {
        let turn_interrupted = events.iter().any(|event| {
            event["type"] == "turn_interrupted" && event["session_id"] == "unattributed-session"
        });
        let task_interrupted = events.iter().any(|event| {
            event["type"] == "task_status_changed"
                && event["task_id"] == task_id.as_str()
                && event["status"] == "interrupted"
        });
        turn_interrupted && task_interrupted
    })
    .await;
    assert!(events.iter().any(|event| {
        event["type"] == "task_status_changed"
            && event["task_id"] == task_id.as_str()
            && event["error_code"] == "team_stop"
    }));

    let health = http_get(addr, "/v1/health").await.json();
    assert_eq!(health["emergency_stop"]["active"], false);
    let team = http_get(addr, "/v1/team").await.json();
    assert_eq!(team["emergency_stop"]["active"], false);
    assert!(team["active_turns"].as_array().unwrap().is_empty());
    assert!(team["active_tasks"].as_array().unwrap().is_empty());

    // Team stop is not the persistent emergency stop: new work stays allowed.
    let after_turn = http_post_json(
        addr,
        "/v1/sessions/after-team-stop/turns",
        Some(TEST_API_TOKEN),
        &json!({"prompt": "works after team stop"}),
    )
    .await;
    assert_eq!(after_turn.status, 200);
    fs::write(&release_path, "go").unwrap();
    let after_task = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_API_TOKEN),
        &json!({"input": "task after team stop"}),
    )
    .await;
    assert_eq!(after_task.status, 202);
    let after_task_id = after_task.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = wait_for_task_status(addr, &after_task_id, "success").await;
    assert_eq!(done["task"]["status"], "success");

    let audit = http_get(addr, "/v1/audit?limit=50").await.json();
    let stop_event = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["action"] == "team_stop")
        .unwrap();
    assert_eq!(stop_event["actor"], "ui");
    assert_eq!(stop_event["outcome"], "success");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_team_stop_routes_enforce_host_origin_auth_and_body_guards() {
    let tmp = TempDir::new("team_guards");
    let mut config = auth_config(&tmp, EngineConfig::default());
    let agents_dir = tmp.path().join("agents");
    write_team_profiles(&agents_dir);
    config.agents_dir = agents_dir;
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let bad_host = send_raw_http(
        addr,
        b"GET /v1/team HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    assert_eq!(bad_host.status, 403);
    assert_eq!(bad_host.json()["error"]["code"], "forbidden_host");
    assert_eq!(http_get(addr, "/v1/team").await.status, 200);

    let paths = ["/v1/team/stop", "/v1/agents/dev-agent/stop"];
    for path in paths {
        let missing = http_post_json(addr, path, None, &json!({"source": "ui"})).await;
        assert_eq!(missing.status, 401, "{path}");
        assert_eq!(missing.json()["error"]["code"], "unauthorized");
        let wrong = http_post_json(addr, path, Some("wrong-token"), &json!({})).await;
        assert_eq!(wrong.status, 401, "{path}");

        let bad_origin = http_post_custom(
            addr,
            path,
            &[
                ("Origin", "http://evil.example"),
                ("Authorization", &format!("Bearer {TEST_API_TOKEN}")),
                ("Content-Type", "application/json"),
                ("Content-Length", "2"),
            ],
            b"{}",
        )
        .await;
        assert_eq!(bad_origin.status, 403, "{path}");
        assert_eq!(bad_origin.json()["error"]["code"], "forbidden_origin");

        let bad_host = send_raw_http(
            addr,
            format!(
                "POST {path} HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\nOrigin: http://localhost:3000\r\nAuthorization: Bearer {TEST_API_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        assert_eq!(bad_host.status, 403, "{path}");

        let query = http_post_json(
            addr,
            &format!("{path}?token={TEST_API_TOKEN}"),
            Some(TEST_API_TOKEN),
            &json!({}),
        )
        .await;
        assert_eq!(query.status, 400, "{path}");
        assert_eq!(query.json()["error"]["code"], "query_not_allowed");

        let bad_media = http_post_custom(
            addr,
            path,
            &[
                ("Authorization", &format!("Bearer {TEST_API_TOKEN}")),
                ("Content-Type", "text/plain"),
                ("Content-Length", "2"),
            ],
            b"{}",
        )
        .await;
        assert_eq!(bad_media.status, 415, "{path}");
        let missing_length = http_post_custom(
            addr,
            path,
            &[
                ("Authorization", &format!("Bearer {TEST_API_TOKEN}")),
                ("Content-Type", "application/json"),
            ],
            b"",
        )
        .await;
        assert_eq!(missing_length.status, 411, "{path}");
        let oversized = http_post_custom(
            addr,
            path,
            &[
                ("Authorization", &format!("Bearer {TEST_API_TOKEN}")),
                ("Content-Type", "application/json"),
                ("Content-Length", &(MAX_API_BODY_BYTES + 1).to_string()),
            ],
            b"",
        )
        .await;
        assert_eq!(oversized.status, 413, "{path}");
        assert_eq!(oversized.json()["error"]["code"], "request_too_large");

        let invalid_source = http_post_json(
            addr,
            path,
            Some(TEST_API_TOKEN),
            &json!({"source": "unknown"}),
        )
        .await;
        assert_eq!(invalid_source.status, 400, "{path}");
        assert_eq!(invalid_source.json()["error"]["code"], "invalid_request");

        let invalid_json = http_post_custom(
            addr,
            path,
            &[
                ("Authorization", &format!("Bearer {TEST_API_TOKEN}")),
                ("Content-Type", "application/json"),
                ("Content-Length", "3"),
            ],
            b"{no",
        )
        .await;
        assert_eq!(invalid_json.status, 400, "{path}");
        assert_eq!(invalid_json.json()["error"]["code"], "invalid_json");
    }

    for path in ["/v1/team/stop", "/v1/agents/dev-agent/stop"] {
        let get = http_get(addr, path).await;
        assert_eq!(get.status, 405, "GET {path}");
        assert_eq!(get.header("allow"), Some("POST"));
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

const PLANNING_NOW: i64 = 1_767_355_200; // 2026-01-02T12:00:00Z
const PLANNING_DAY: &str = "2026-01-02";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_planning_view_reports_jobs_limits_usage_and_redacts_prompts() {
    let tmp = TempDir::new("planning_view");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.session_limits = tacet_daemon::SessionLimits {
        max_turns_per_day: 7,
        max_tokens_per_day: 7_000,
    };
    config.task_limits = TaskLimits {
        max_runs_per_day: 11,
        max_tokens_per_day: 11_000,
        max_tokens_per_task: 1_100,
    };
    let prompt_sentinel = "prompt-sentinel-planning-secret";
    let long_id = format!("long-{}", "x".repeat(300));
    let long_session = format!("long-session-{}", "y".repeat(300));
    fs::write(
        &config.schedules_path,
        serde_json::to_string_pretty(&json!({"schedules": [
            {
                "id": "nightly",
                "schedule": "0 3 * * *",
                "session_id": "sess-plan",
                "prompt": prompt_sentinel,
                "enabled": true
            },
            {
                "id": "disabled-job",
                "schedule": "*/5 * * * *",
                "session_id": "sess-off",
                "prompt": "disabled-prompt-sentinel",
                "enabled": false
            },
            {
                "id": long_id,
                "schedule": "* * * * *",
                "session_id": long_session,
                "prompt": "long-prompt-sentinel",
                "enabled": true
            }
        ]}))
        .unwrap(),
    )
    .unwrap();
    {
        let mut store = Store::open(&config.database_path).unwrap();
        let accounting = TurnAccounting {
            day: PLANNING_DAY,
            tokens: 42,
            scheduler: Some(SchedulerRunUpdate {
                job_id: "nightly",
                session_id: "sess-plan",
                due_at: PLANNING_NOW - 60,
                next_run_at: PLANNING_NOW + 3_600,
                outcome: "success",
                tokens: 42,
                error_code: None,
            }),
        };
        store
            .create_session_with_turn_accounted(
                "sess-plan",
                "SYS",
                "question",
                "answer",
                None,
                &accounting,
            )
            .unwrap();
        store.reserve_task_run(PLANNING_DAY, 0, 0).unwrap();
        store.add_task_tokens(PLANNING_DAY, 123, 0).unwrap();
    }
    let clock_now = PLANNING_NOW;
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_clock(Arc::new(move || clock_now));
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let planning = http_get(addr, "/v1/planning").await;
    assert_eq!(planning.status, 200, "{}", planning.text());
    assert!(planning.body.len() <= MAX_PLANNING_RESPONSE_BYTES);
    let body = planning.json();
    assert_eq!(body["schema_version"], API_SCHEMA_VERSION);
    assert_eq!(body["generated_at"], PLANNING_NOW);
    assert_eq!(body["day"], PLANNING_DAY);
    assert_eq!(body["schedules"]["total"], 3);
    assert_eq!(body["schedules"]["enabled"], 2);
    assert_eq!(body["schedules"]["truncated"], false);
    let jobs = body["schedules"]["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[0]["id"], "nightly");
    assert_eq!(jobs[0]["schedule"], "0 3 * * *");
    assert_eq!(jobs[0]["session_id"], "sess-plan");
    assert_eq!(jobs[0]["enabled"], true);
    assert_eq!(jobs[0]["next_run_at"], PLANNING_NOW + 3_600);
    assert!(jobs[0]["last_run_at"].is_number());
    assert_eq!(jobs[0]["last_outcome"], "success");
    assert_eq!(jobs[0]["last_tokens"], 42);
    assert!(jobs[0].get("prompt").is_none());
    assert_eq!(jobs[1]["id"], "disabled-job");
    assert_eq!(jobs[1]["enabled"], false);
    assert!(jobs[1]["next_run_at"].is_null());
    assert!(jobs[1]["last_run_at"].is_null());
    assert_eq!(jobs[1]["last_tokens"], 0);
    assert!(jobs[2]["id"].as_str().unwrap().len() <= 128);
    assert!(jobs[2]["session_id"].as_str().unwrap().len() <= 128);
    assert_eq!(body["session_limits"]["max_turns_per_day"], 7);
    assert_eq!(body["session_limits"]["max_tokens_per_day"], 7_000);
    assert_eq!(body["task_limits"]["max_runs_per_day"], 11);
    assert_eq!(body["task_limits"]["max_tokens_per_day"], 11_000);
    assert_eq!(body["task_limits"]["max_tokens_per_task"], 1_100);
    assert_eq!(body["task_budget"]["day"], PLANNING_DAY);
    assert_eq!(body["task_budget"]["runs_used"], 1);
    assert_eq!(body["task_budget"]["runs_limit"], 11);
    assert_eq!(body["task_budget"]["tokens_used"], 123);
    assert_eq!(body["task_budget"]["tokens_limit"], 11_000);
    assert_eq!(body["task_budget"]["tokens_per_task_limit"], 1_100);
    let usage = body["session_usage"].as_array().unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0]["session_id"], "sess-plan");
    assert_eq!(usage[0]["turns_used"], 1);
    assert_eq!(usage[0]["tokens_used"], 42);
    let raw_text = String::from_utf8_lossy(&planning.body);
    for leaked in [
        prompt_sentinel,
        "disabled-prompt-sentinel",
        "long-prompt-sentinel",
        tmp.path().to_str().unwrap(),
    ] {
        assert!(!raw_text.contains(leaked), "planning view leaked {leaked}");
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_planning_view_handles_missing_invalid_and_unreadable_schedules_safely() {
    let tmp = TempDir::new("planning_bad_schedule");
    let config = auth_config(&tmp, EngineConfig::default());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let missing = http_get(addr, "/v1/planning").await;
    assert_eq!(missing.status, 200);
    assert_eq!(missing.json()["schedules"]["jobs"], json!([]));

    let invalid_json = format!(
        "{{\"schedules\": [ {{not json in {}}}",
        tmp.path().display()
    );
    fs::write(&config.schedules_path, &invalid_json).unwrap();
    let response = http_get(addr, "/v1/planning").await;
    assert_eq!(response.status, 500);
    assert_eq!(response.json()["error"]["code"], "invalid_schedule_config");
    let raw = response.text();
    assert!(!raw.contains(tmp.path().to_str().unwrap()));
    assert!(!raw.contains("not json"));

    fs::write(
        &config.schedules_path,
        r#"{"schedules":[{"id":"bad","schedule":"not-a-cron","session_id":"s","prompt":"bad-prompt-sentinel"}]}"#,
    )
    .unwrap();
    let invalid_cron = http_get(addr, "/v1/planning").await;
    assert_eq!(invalid_cron.status, 500);
    assert_eq!(
        invalid_cron.json()["error"]["code"],
        "invalid_schedule_config"
    );
    assert!(!invalid_cron.text().contains("bad-prompt-sentinel"));
    assert!(!invalid_cron.text().contains(tmp.path().to_str().unwrap()));

    fs::remove_file(&config.schedules_path).unwrap();
    fs::create_dir(&config.schedules_path).unwrap();
    let unreadable = http_get(addr, "/v1/planning").await;
    assert_eq!(unreadable.status, 500);
    assert_eq!(
        unreadable.json()["error"]["code"],
        "invalid_schedule_config"
    );
    assert!(!unreadable.text().contains(tmp.path().to_str().unwrap()));

    let health = http_get(addr, "/v1/health").await;
    assert_eq!(health.status, 200);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_settings_view_reports_effective_config_without_secrets_or_paths() {
    let tmp = TempDir::new("settings_view");
    let mut config = auth_config(
        &tmp,
        EngineConfig {
            context_token_budget: 4_096,
            max_steps: 12,
            max_tool_calls: Some(7),
            history_max_chars: 20_000,
            history_keep_recent_turns: 4,
            ..EngineConfig::default()
        },
    );
    config.active_driver = Some("opencode".to_string());
    config.active_model = Some("deepseek-v4.1-flash".to_string());
    config.session_limits = tacet_daemon::SessionLimits {
        max_turns_per_day: 9,
        max_tokens_per_day: 9_000,
    };
    config.task_limits = TaskLimits {
        max_runs_per_day: 13,
        max_tokens_per_day: 13_000,
        max_tokens_per_task: 1_300,
    };
    config.api_public_url = Some(parse_api_public_url("https://example.com").unwrap());
    let telegram_secret = "synthetic-telegram-bot-token-settings";
    let (notifications, _) = tacet_daemon::resolve_notification_config(|name| match name {
        "TACET_TELEGRAM_BOT_TOKEN" => Some(telegram_secret.to_string()),
        "TACET_TELEGRAM_NOTIFY_CHAT_IDS" => Some("1001".to_string()),
        _ => None,
    });
    config.notifications = notifications;
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let settings = http_get(addr, "/v1/settings").await;
    assert_eq!(settings.status, 200, "{}", settings.text());
    assert!(settings.body.len() <= MAX_SETTINGS_RESPONSE_BYTES);
    let body = settings.json();
    assert_eq!(body["schema_version"], API_SCHEMA_VERSION);
    assert!(body["generated_at"].is_number());
    assert_eq!(body["driver"]["active"], "opencode");
    assert_eq!(body["driver"]["model"], "deepseek-v4.1-flash");
    assert_eq!(body["engine"]["context_token_budget"], 4_096);
    assert_eq!(body["engine"]["max_steps"], 12);
    assert_eq!(body["engine"]["max_tool_calls"], 7);
    assert_eq!(body["engine"]["history_max_chars"], 20_000);
    assert_eq!(body["engine"]["history_keep_recent_turns"], 4);
    assert_eq!(body["session_limits"]["max_turns_per_day"], 9);
    assert_eq!(body["session_limits"]["max_tokens_per_day"], 9_000);
    assert_eq!(body["task_limits"]["max_runs_per_day"], 13);
    assert_eq!(body["task_limits"]["max_tokens_per_day"], 13_000);
    assert_eq!(body["task_limits"]["max_tokens_per_task"], 1_300);
    assert_eq!(body["api"]["bind"], config.api_bind.to_string());
    assert_eq!(body["api"]["public_url_configured"], true);
    assert_eq!(body["notifications"]["enabled"], true);
    assert_eq!(body["notifications"]["telegram_configured"], true);
    assert_eq!(body["notifications"]["discord_configured"], false);
    assert!(body["timeouts"]["shutdown_grace_secs"].is_number());
    assert!(body["timeouts"]["api_task_timeout_secs"].is_number());
    assert!(body["timeouts"]["sse_keepalive_secs"].is_number());
    assert!(body["retention"]["max_sessions"].is_number());
    let raw_text = String::from_utf8_lossy(&settings.body);
    for leaked in [
        TEST_API_TOKEN,
        telegram_secret,
        tmp.path().to_str().unwrap(),
        "api-token",
        "Authorization",
        "TACET_",
    ] {
        assert!(!raw_text.contains(leaked), "settings view leaked {leaked}");
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();

    let tmp2 = TempDir::new("settings_unsafe_labels");
    let mut unsafe_config = auth_config(&tmp2, EngineConfig::default());
    unsafe_config.active_driver = Some("/synthetic/private-driver".to_string());
    unsafe_config.active_model = Some("https://example.com/token-value".to_string());
    let daemon = Daemon::new(
        unsafe_config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(unsafe_config, daemon).await;
    let settings = http_get(addr, "/v1/settings").await;
    assert_eq!(settings.status, 200);
    let body = settings.json();
    assert!(body["driver"]["active"].is_null());
    assert!(body["driver"]["model"].is_null());
    let raw_text = String::from_utf8_lossy(&settings.body);
    assert!(!raw_text.contains("private-driver"));
    assert!(!raw_text.contains("token-value"));
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_planning_and_settings_routes_are_read_only() {
    let tmp = TempDir::new("planning_settings_readonly");
    let config = auth_config(&tmp, EngineConfig::default());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    for path in ["/v1/planning", "/v1/settings"] {
        let get = http_get(addr, path).await;
        assert_eq!(get.status, 200, "GET {path}");
        for method in ["POST", "PUT", "DELETE"] {
            let response = http_method(addr, method, path).await;
            assert_eq!(response.status, 405, "{method} {path}");
            assert_eq!(response.header("allow"), Some("GET"));
            assert_eq!(response.json()["error"]["code"], "method_not_allowed");
        }
        let authenticated = http_post_json(addr, path, Some(TEST_API_TOKEN), &json!({})).await;
        assert_eq!(authenticated.status, 405, "authenticated POST {path}");
        assert_eq!(authenticated.header("allow"), Some("GET"));
        let unknown = http_get(addr, &format!("{path}/extra")).await;
        assert_eq!(unknown.status, 404, "GET {path}/extra");
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

fn append_audit_event(store: &mut Store, timestamp: i64, session_id: &str, summary: &str) -> i64 {
    store
        .append_audit_event(&AuditEventInput {
            timestamp,
            actor: "api",
            action: "session_create",
            session_id: Some(session_id),
            task_id: None,
            outcome: "success",
            summary,
        })
        .unwrap()
        .id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_audit_integrity_and_export_validate_filter_redact_and_allow_only_get() {
    let tmp = TempDir::new("audit_export_integrity");
    let secret_summary = "token=verysecretauditvalue api_key=sk-synthetic-audit-1234567890abcdef";
    let config = auth_config(&tmp, EngineConfig::default());
    {
        let mut store = Store::open(&config.database_path).unwrap();
        append_audit_event(&mut store, 1_000, "session-one", "first");
        append_audit_event(&mut store, 2_000, "session-two", secret_summary);
        append_audit_event(&mut store, 3_000, "session-three", "third");
    }
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let db_before = fs::read(&config.database_path).unwrap();
    let personal_path = tmp.path().to_string_lossy().into_owned();

    let integrity = http_get(addr, "/v1/audit/integrity").await;
    assert_eq!(integrity.status, 200, "{}", integrity.text());
    assert_eq!(integrity.header("content-type"), Some("application/json"));
    assert_eq!(integrity.header("cache-control"), Some("no-store"));
    assert!(integrity.body.len() <= MAX_AUDIT_INTEGRITY_RESPONSE_BYTES);
    let integrity_body = integrity.json();
    assert_eq!(
        keys(&integrity_body),
        expected_keys(&["valid", "checked", "first_bad_id", "reason"])
    );
    assert_eq!(integrity_body["valid"], true);
    assert_eq!(integrity_body["checked"], 3);
    assert!(integrity_body["first_bad_id"].is_null());
    assert!(integrity_body["reason"].is_null());
    let raw_integrity = integrity.text();
    for leaked in [
        personal_path.as_str(),
        TEST_API_TOKEN,
        "verysecretauditvalue",
        "sk-synthetic-audit",
        "audit_events",
        "sqlite",
    ] {
        assert!(
            !raw_integrity.contains(leaked),
            "integrity response leaked {leaked}"
        );
    }

    let exported = http_get(addr, "/v1/audit/export").await;
    assert_eq!(exported.status, 200, "{}", exported.text());
    assert_eq!(exported.header("content-type"), Some("application/json"));
    assert_eq!(exported.header("cache-control"), Some("no-store"));
    assert_eq!(
        exported.header("content-disposition"),
        Some("attachment; filename=\"tacet-audit-export.json\"")
    );
    assert!(exported.body.len() <= MAX_AUDIT_EXPORT_BYTES);
    let export_body = exported.json();
    assert_eq!(export_body["schema_version"], 1);
    assert_eq!(export_body["filters"]["limit"], DEFAULT_AUDIT_EXPORT_LIMIT);
    assert!(export_body["filters"]["before_id"].is_null());
    assert!(export_body["filters"]["timestamp_from"].is_null());
    assert!(export_body["filters"]["timestamp_to"].is_null());
    assert_eq!(export_body["truncated"], false);
    let events = export_body["events"].as_array().unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["id"], 3);
    assert_eq!(events[1]["id"], 2);
    assert_eq!(events[2]["id"], 1);
    assert_eq!(export_body["integrity"]["valid"], true);
    assert_eq!(export_body["integrity"]["checked"], 3);
    assert!(export_body["integrity"]["first_bad_id"].is_null());
    assert!(export_body["integrity"]["reason"].is_null());
    let exported_again = http_get(addr, "/v1/audit/export").await;
    assert_eq!(
        exported.body, exported_again.body,
        "audit export must be deterministic"
    );
    let raw_export = exported.text();
    assert!(raw_export.contains("[redacted]"));
    for leaked in [
        personal_path.as_str(),
        TEST_API_TOKEN,
        "verysecretauditvalue",
        "sk-synthetic-audit",
    ] {
        assert!(!raw_export.contains(leaked), "audit export leaked {leaked}");
    }

    let limited = http_get(addr, "/v1/audit/export?limit=2").await.json();
    assert_eq!(limited["filters"]["limit"], 2);
    assert_eq!(limited["truncated"], true);
    let limited_events = limited["events"].as_array().unwrap();
    assert_eq!(limited_events.len(), 2);
    assert_eq!(limited_events[0]["id"], 3);
    assert_eq!(limited_events[1]["id"], 2);
    let capped = http_get(addr, "/v1/audit/export?limit=999").await.json();
    assert_eq!(capped["filters"]["limit"], MAX_AUDIT_EXPORT_LIMIT);
    assert_eq!(capped["events"].as_array().unwrap().len(), 3);

    let before = http_get(addr, "/v1/audit/export?before_id=2&limit=10")
        .await
        .json();
    assert_eq!(before["filters"]["before_id"], 2);
    let before_events = before["events"].as_array().unwrap();
    assert_eq!(before_events.len(), 1);
    assert_eq!(before_events[0]["id"], 1);

    let range = http_get(
        addr,
        "/v1/audit/export?timestamp_from=2000&timestamp_to=2000",
    )
    .await
    .json();
    assert_eq!(range["filters"]["timestamp_from"], 2_000);
    assert_eq!(range["filters"]["timestamp_to"], 2_000);
    let range_events = range["events"].as_array().unwrap();
    assert_eq!(range_events.len(), 1);
    assert_eq!(range_events[0]["id"], 2);

    for query in [
        "limit=0",
        "limit=abc",
        "before_id=0",
        "before_id=-1",
        "before_id=abc",
        "timestamp_from=abc",
        "timestamp_to=1.5",
        "timestamp_from=3000&timestamp_to=1000",
        "unknown=1",
        "before=2",
    ] {
        let response = http_get(addr, &format!("/v1/audit/export?{query}")).await;
        assert_eq!(response.status, 400, "GET export?{query}");
        assert_eq!(
            response.json()["error"]["code"],
            "invalid_query",
            "GET export?{query}"
        );
    }

    for path in ["/v1/audit/integrity", "/v1/audit/export"] {
        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            let response = http_method(addr, method, path).await;
            assert_eq!(response.status, 405, "{method} {path}");
            assert_eq!(response.header("allow"), Some("GET"));
            assert_eq!(response.json()["error"]["code"], "method_not_allowed");
        }
        let authenticated = http_post_json(addr, path, Some(TEST_API_TOKEN), &json!({})).await;
        assert_eq!(authenticated.status, 405, "authenticated POST {path}");
        assert_eq!(authenticated.header("allow"), Some("GET"));
        let unknown = http_get(addr, &format!("{path}/extra")).await;
        assert_eq!(unknown.status, 404, "GET {path}/extra");
        let bad_host = send_raw_http(
            addr,
            format!("GET {path} HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        assert_eq!(bad_host.status, 403, "bad host {path}");
        assert_eq!(bad_host.json()["error"]["code"], "forbidden_host");
    }

    let db_after = fs::read(&config.database_path).unwrap();
    assert_eq!(
        db_before, db_after,
        "read-only audit routes and refused methods must not mutate SQLite"
    );

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_audit_integrity_reports_tampering_broken_chain_and_store_failures_safely() {
    let tmp = TempDir::new("audit_integrity_tamper");
    let config = auth_config(&tmp, EngineConfig::default());
    {
        let mut store = Store::open(&config.database_path).unwrap();
        append_audit_event(&mut store, 10, "session-one", "first");
        append_audit_event(&mut store, 20, "session-two", "second");
        append_audit_event(&mut store, 30, "session-three", "third");
    }
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let personal_path = tmp.path().to_string_lossy().into_owned();

    let valid = http_get(addr, "/v1/audit/integrity").await.json();
    assert_eq!(valid["valid"], true);
    assert_eq!(valid["checked"], 3);

    {
        let conn = Connection::open(&config.database_path).unwrap();
        conn.execute(
            "UPDATE audit_events SET summary = 'tampered' WHERE id = 2",
            [],
        )
        .unwrap();
    }
    let tampered = http_get(addr, "/v1/audit/integrity").await;
    assert_eq!(tampered.status, 200);
    let tampered_body = tampered.json();
    assert_eq!(
        keys(&tampered_body),
        expected_keys(&["valid", "checked", "first_bad_id", "reason"])
    );
    assert_eq!(tampered_body["valid"], false);
    assert_eq!(tampered_body["checked"], 2);
    assert_eq!(tampered_body["first_bad_id"], 2);
    assert_eq!(tampered_body["reason"], "entry_hash_mismatch");
    let exported_tampered = http_get(addr, "/v1/audit/export").await;
    assert_eq!(exported_tampered.status, 200);
    let exported_tampered_body = exported_tampered.json();
    assert_eq!(exported_tampered_body["integrity"]["valid"], false);
    assert_eq!(exported_tampered_body["integrity"]["first_bad_id"], 2);
    assert_eq!(
        exported_tampered_body["integrity"]["reason"],
        "entry_hash_mismatch"
    );
    let tampered_text = tampered.text();
    assert!(!tampered_text.contains(personal_path.as_str()));
    assert!(!tampered_text.contains("sqlite"));

    {
        let conn = Connection::open(&config.database_path).unwrap();
        conn.execute("DELETE FROM audit_events WHERE id = 2", [])
            .unwrap();
    }
    let broken = http_get(addr, "/v1/audit/integrity").await.json();
    assert_eq!(broken["valid"], false);
    assert_eq!(broken["checked"], 2);
    assert_eq!(broken["first_bad_id"], 3);
    assert_eq!(broken["reason"], "prev_hash_mismatch");

    {
        let conn = Connection::open(&config.database_path).unwrap();
        conn.execute("DROP TABLE audit_events", []).unwrap();
    }
    for path in ["/v1/audit/integrity", "/v1/audit/export"] {
        let failed = http_get(addr, path).await;
        assert_eq!(failed.status, 500, "GET {path}");
        assert_eq!(failed.json()["error"]["code"], "internal_error");
        let raw = failed.text();
        assert!(
            !raw.contains(personal_path.as_str()),
            "leaked path on {path}"
        );
        for leaked in ["audit_events", "no such table", "sqlite", "SELECT"] {
            assert!(!raw.contains(leaked), "{path} leaked {leaked}");
        }
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_audit_export_enforces_serialized_byte_cap() {
    let tmp = TempDir::new("audit_export_cap");
    let config = auth_config(&tmp, EngineConfig::default());
    let long_session = "s".repeat(200);
    let long_task = "t".repeat(200);
    let long_summary = "x".repeat(200);
    {
        let mut store = Store::open(&config.database_path).unwrap();
        for index in 0..MAX_AUDIT_EXPORT_LIMIT {
            store
                .append_audit_event(&AuditEventInput {
                    timestamp: index as i64,
                    actor: "scheduler",
                    action: "scheduled_turn",
                    session_id: Some(&long_session),
                    task_id: Some(&long_task),
                    outcome: "success",
                    summary: &long_summary,
                })
                .unwrap();
        }
    }
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let exported = http_get(
        addr,
        &format!("/v1/audit/export?limit={MAX_AUDIT_EXPORT_LIMIT}"),
    )
    .await;
    assert_eq!(exported.status, 200, "{}", exported.text());
    assert!(
        exported.body.len() <= MAX_AUDIT_EXPORT_BYTES,
        "export body {} exceeds cap {}",
        exported.body.len(),
        MAX_AUDIT_EXPORT_BYTES
    );
    assert_eq!(
        exported.header("content-disposition"),
        Some("attachment; filename=\"tacet-audit-export.json\"")
    );
    let body = exported.json();
    assert_eq!(body["filters"]["limit"], MAX_AUDIT_EXPORT_LIMIT);
    assert_eq!(body["truncated"], true);
    let events = body["events"].as_array().unwrap();
    assert!(!events.is_empty());
    assert!(events.len() < MAX_AUDIT_EXPORT_LIMIT);
    assert_eq!(body["integrity"]["valid"], true);
    assert_eq!(body["integrity"]["checked"], MAX_AUDIT_EXPORT_LIMIT);

    let integrity = http_get(addr, "/v1/audit/integrity").await;
    assert_eq!(integrity.status, 200);
    assert!(integrity.body.len() <= MAX_AUDIT_INTEGRITY_RESPONSE_BYTES);
    assert_eq!(integrity.json()["checked"], MAX_AUDIT_EXPORT_LIMIT);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_archive_search_and_session_summary_validate_clamp_and_stay_secret_free() {
    let tmp = TempDir::new("archive_summary");
    let config = auth_config(&tmp, EngineConfig::default());
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store.create_session("s-alpha").unwrap();
        store
            .append_message("s-alpha", MessageRole::System, "system rules")
            .unwrap();
        store
            .append_message("s-alpha", MessageRole::User, "question one")
            .unwrap();
        store
            .append_message(
                "s-alpha",
                MessageRole::Assistant,
                &format!("answer one {}", "é".repeat(400)),
            )
            .unwrap();
        store
            .append_message("s-alpha", MessageRole::User, "question two")
            .unwrap();
        store
            .append_archived_turn(
                "s-alpha",
                0,
                &json!({
                    "output": format!(
                        "Alpha 100% ready {} ARCHIVED_PAYLOAD_SENTINEL",
                        "x".repeat(1000)
                    )
                }),
            )
            .unwrap();
        store
            .append_archived_turn(
                "s-alpha",
                1,
                &json!({"text": format!("start {} target {} end", "é".repeat(400), "😀".repeat(100))}),
            )
            .unwrap();
        store.create_session("s-beta").unwrap();
        store
            .append_archived_turn("s-beta", 0, &json!({"text": "alpha café marker"}))
            .unwrap();
        store
            .append_archived_turn("s-beta", 1, &json!({"text": "plain text"}))
            .unwrap();
    }
    {
        let conn = Connection::open(&config.database_path).unwrap();
        conn.execute(
            "UPDATE archived_turns SET created_at = 10 WHERE session_id = 's-alpha' AND turn_index = 0",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE archived_turns SET created_at = 20 WHERE session_id = 's-alpha' AND turn_index = 1",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE archived_turns SET created_at = 30 WHERE session_id = 's-beta' AND turn_index = 0",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE archived_turns SET created_at = 40 WHERE session_id = 's-beta' AND turn_index = 1",
            [],
        )
        .unwrap();
    }
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let all = http_get(addr, "/v1/archive/search?limit=999&snippet_chars=9999").await;
    assert_eq!(all.status, 200, "{}", all.text());
    assert_eq!(all.header("content-type"), Some("application/json"));
    assert_eq!(all.header("cache-control"), Some("no-store"));
    assert!(all.header("authorization").is_none());
    assert!(all.body.len() <= MAX_ARCHIVE_SEARCH_RESPONSE_BYTES);
    let body = all.json();
    assert_eq!(body["schema_version"], 1);
    assert_eq!(body["limit"], MAX_ARCHIVE_SEARCH_LIMIT);
    assert_eq!(body["snippet_chars"], MAX_ARCHIVE_SEARCH_SNIPPET_CHARS);
    assert_eq!(body["count"], 4);
    assert_eq!(body["matches"][0]["session_id"], "s-beta");
    assert_eq!(body["matches"][0]["turn_index"], 1);
    assert_eq!(body["matches"][0]["created_at"], 40);
    assert!(!all.text().contains("ARCHIVED_PAYLOAD_SENTINEL"));

    let filtered = http_get(
        addr,
        "/v1/archive/search?query=ALPHA&session_id=s-alpha&from=10&to=10&snippet_chars=12",
    )
    .await;
    assert_eq!(filtered.status, 200, "{}", filtered.text());
    let body = filtered.json();
    assert_eq!(body["text"], "ALPHA");
    assert_eq!(body["session_id"], "s-alpha");
    assert_eq!(body["created_at_from"], 10);
    assert_eq!(body["created_at_to"], 10);
    assert_eq!(body["count"], 1);
    assert_eq!(body["matches"][0]["turn_index"], 0);
    assert!(
        body["matches"][0]["snippet"]
            .as_str()
            .unwrap()
            .chars()
            .count()
            <= 12
    );

    let unicode = http_get(addr, "/v1/archive/search?query=CAF%C3%89").await;
    assert_eq!(unicode.status, 200, "{}", unicode.text());
    assert_eq!(unicode.json()["count"], 1);
    assert_eq!(unicode.json()["matches"][0]["session_id"], "s-beta");

    let literal = http_get(addr, "/v1/archive/search?query=100%25").await;
    assert_eq!(literal.status, 200, "{}", literal.text());
    assert_eq!(literal.json()["count"], 1);

    let default_limit = http_get(addr, "/v1/archive/search").await;
    assert_eq!(default_limit.status, 200);
    assert_eq!(default_limit.json()["limit"], DEFAULT_ARCHIVE_SEARCH_LIMIT);

    let too_long_query = "a".repeat(MAX_ARCHIVE_SEARCH_QUERY_BYTES + 1);
    let invalid_paths = [
        "/v1/archive/search?bogus=1".to_string(),
        "/v1/archive/search?limit=0".to_string(),
        "/v1/archive/search?limit=abc".to_string(),
        "/v1/archive/search?limit=secret-sentinel".to_string(),
        "/v1/archive/search?snippet_chars=abc".to_string(),
        "/v1/archive/search?from=abc".to_string(),
        "/v1/archive/search?to=abc".to_string(),
        "/v1/archive/search?from=20&to=10".to_string(),
        "/v1/archive/search?session_id=".to_string(),
        "/v1/archive/search?query=%00".to_string(),
        format!("/v1/archive/search?query={too_long_query}"),
        format!("/v1/archive/search?query={}", "a".repeat(1100)),
    ];
    let tmp_path = tmp.path().to_string_lossy().into_owned();
    for path in invalid_paths {
        let response = http_get(addr, &path).await;
        assert_eq!(response.status, 400, "GET {path}");
        assert_eq!(response.header("content-type"), Some("application/json"));
        let raw = response.text();
        for leaked in [
            tmp_path.as_str(),
            "SELECT",
            "SQLite",
            "ARCHIVED_PAYLOAD_SENTINEL",
            "secret-sentinel",
        ] {
            assert!(
                !raw.contains(leaked),
                "error for {path} leaked {leaked}: {raw}"
            );
        }
        assert!(response.json()["error"]["code"].is_string());
    }

    for method in ["POST", "PUT", "DELETE"] {
        let response = http_method(addr, method, "/v1/archive/search").await;
        assert_eq!(response.status, 405, "{method} archive search");
        assert_eq!(response.header("allow"), Some("GET"));
        assert_eq!(response.json()["error"]["code"], "method_not_allowed");
    }
    let authenticated =
        http_post_json(addr, "/v1/archive/search", Some(TEST_API_TOKEN), &json!({})).await;
    assert_eq!(authenticated.status, 405);
    assert_eq!(authenticated.header("allow"), Some("GET"));
    let bad_host = send_raw_http(
        addr,
        b"GET /v1/archive/search HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    assert_eq!(bad_host.status, 403);
    assert_eq!(bad_host.json()["error"]["code"], "forbidden_host");

    let summary = http_get(addr, "/v1/sessions/s-alpha/summary?max_chars=999999").await;
    assert_eq!(summary.status, 200, "{}", summary.text());
    assert_eq!(summary.header("content-type"), Some("application/json"));
    assert_eq!(summary.header("cache-control"), Some("no-store"));
    assert!(summary.body.len() <= MAX_SESSION_SUMMARY_RESPONSE_BYTES);
    let body = summary.json();
    assert_eq!(body["schema_version"], 1);
    assert_eq!(body["session_id"], "s-alpha");
    assert_eq!(body["max_chars"], MAX_SESSION_SUMMARY_CHARS);
    assert_eq!(body["message_count"], 4);
    assert_eq!(body["system_messages"], 1);
    assert_eq!(body["user_messages"], 2);
    assert_eq!(body["assistant_messages"], 1);
    assert_eq!(
        body["included_messages"].as_u64().unwrap() + body["omitted_messages"].as_u64().unwrap(),
        4
    );
    assert_eq!(body["truncated"], true);
    assert!(body["text"].as_str().unwrap().chars().count() <= MAX_SESSION_SUMMARY_CHARS);
    assert!(!summary.text().contains("ARCHIVED_PAYLOAD_SENTINEL"));

    let default_summary = http_get(addr, "/v1/sessions/s-alpha/summary").await;
    assert_eq!(default_summary.status, 200);
    assert_eq!(
        default_summary.json()["max_chars"],
        DEFAULT_SESSION_SUMMARY_CHARS
    );
    let tiny = http_get(addr, "/v1/sessions/s-alpha/summary?max_chars=60").await;
    assert_eq!(tiny.status, 200, "{}", tiny.text());
    let body = tiny.json();
    assert_eq!(body["max_chars"], 60);
    assert!(body["text"].as_str().unwrap().chars().count() <= 60);
    assert_eq!(body["truncated"], true);

    let zero = http_get(addr, "/v1/sessions/s-alpha/summary?max_chars=0").await;
    assert_eq!(zero.status, 200, "{}", zero.text());
    let body = zero.json();
    assert_eq!(body["text"], "");
    assert_eq!(body["included_messages"], 0);
    assert_eq!(body["omitted_messages"], 4);
    assert_eq!(body["truncated"], true);

    let missing = http_get(addr, "/v1/sessions/missing-session/summary").await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json()["error"]["code"], "session_not_found");

    for path in [
        "/v1/sessions/s-alpha/summary?bogus=1",
        "/v1/sessions/s-alpha/summary?max_chars=abc",
        &format!("/v1/sessions/{}/summary", "s".repeat(129)),
    ] {
        let response = http_get(addr, path).await;
        assert_eq!(response.status, 400, "GET {path}");
        let raw = response.text();
        for leaked in [tmp_path.as_str(), "SELECT", "SQLite"] {
            assert!(
                !raw.contains(leaked),
                "summary error leaked {leaked}: {raw}"
            );
        }
    }
    for method in ["POST", "PUT", "DELETE"] {
        let response = http_method(addr, method, "/v1/sessions/s-alpha/summary").await;
        assert_eq!(response.status, 405, "{method} summary");
        assert_eq!(response.header("allow"), Some("GET"));
    }
    let bad_summary_host = send_raw_http(
        addr,
        b"GET /v1/sessions/s-alpha/summary HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    assert_eq!(bad_summary_host.status, 403);
    assert_eq!(bad_summary_host.json()["error"]["code"], "forbidden_host");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_archive_search_caps_results_and_serialized_response() {
    let tmp = TempDir::new("archive_caps");
    let config = auth_config(&tmp, EngineConfig::default());
    {
        let mut store = Store::open(&config.database_path).unwrap();
        for session in 0..4 {
            let id = format!("s-cap-{session}");
            store.create_session(&id).unwrap();
            for turn in 0..30 {
                let payload = if session == 0 && turn == 0 {
                    json!({"text": "giant marker"})
                } else {
                    json!({"text": format!("cap payload {session} {turn}")})
                };
                store.append_archived_turn(&id, turn, &payload).unwrap();
            }
        }
    }
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let capped = http_get(addr, "/v1/archive/search?limit=1000").await;
    assert_eq!(capped.status, 200, "{}", capped.text());
    assert!(capped.body.len() <= MAX_ARCHIVE_SEARCH_RESPONSE_BYTES);
    let body = capped.json();
    assert_eq!(body["limit"], MAX_ARCHIVE_SEARCH_LIMIT);
    assert_eq!(body["count"], MAX_ARCHIVE_SEARCH_LIMIT);
    assert_eq!(
        body["matches"].as_array().unwrap().len(),
        MAX_ARCHIVE_SEARCH_LIMIT
    );
    for hit in body["matches"].as_array().unwrap() {
        assert!(
            hit["snippet"].as_str().unwrap().chars().count() <= MAX_ARCHIVE_SEARCH_SNIPPET_CHARS
        );
    }

    {
        let conn = Connection::open(&config.database_path).unwrap();
        let oversized_id = "g".to_string() + &"x".repeat(300 * 1024);
        conn.execute(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES (?1, 1, 1)",
            rusqlite::params![oversized_id],
        )
        .unwrap();
        conn.execute(
            "UPDATE archived_turns SET session_id = ?1 WHERE session_id = 's-cap-0' AND turn_index = 0",
            rusqlite::params![oversized_id],
        )
        .unwrap();
    }
    let oversized = http_get(addr, "/v1/archive/search?query=giant").await;
    assert_eq!(oversized.status, 413, "{}", oversized.text());
    assert_eq!(oversized.json()["error"]["code"], "response_too_large");
    let raw = oversized.text();
    assert!(!raw.contains("SELECT") && !raw.contains("SQLite"));
    assert!(oversized.body.len() <= 1024);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_are_absent_from_sse_events_and_json_responses() {
    let tmp = TempDir::new("secret_redaction");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.api_sse_keepalive = Duration::from_millis(50);
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;

    let secret = format!("{}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
    let turn = http_post_json(
        addr,
        "/v1/sessions/secret-session/turns",
        Some(TEST_API_TOKEN),
        &json!({"prompt": format!("echo-secret {secret}")}),
    )
    .await;
    assert_eq!(turn.status, 200);
    let response_text = turn.text();
    assert!(
        !response_text.contains(&secret),
        "turn JSON response leaked secret: {response_text}"
    );
    assert!(response_text.contains("[redacted]"), "{response_text}");

    let events = collect_sse_until(&mut sse, |events| {
        events.iter().any(|event| {
            event["type"] == "turn_completed" && event["session_id"] == "secret-session"
        })
    })
    .await;
    let sse_text = serde_json::to_string(&events).unwrap();
    assert!(
        !sse_text.contains(&secret),
        "SSE events leaked secret: {sse_text}"
    );
    assert!(sse_text.contains("[redacted]"), "{sse_text}");

    let session = http_get(addr, "/v1/sessions/secret-session").await;
    assert_eq!(session.status, 200);
    let session_text = session.text();
    assert!(
        !session_text.contains(&secret),
        "stored session JSON leaked secret: {session_text}"
    );

    let export = http_get(addr, "/v1/audit/export").await;
    assert_eq!(export.status, 200);
    assert!(!export.text().contains(&secret));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_tool_approval_flow_requires_paired_cookie_executes_tool_and_audits() {
    let tmp = TempDir::new("approval_flow");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.approval_timeout = Some(Duration::from_secs(5));
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let cookie = paired_panel_cookie(addr).await;
    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;

    let settings = http_get(addr, "/v1/settings").await.json();
    assert_eq!(settings["timeouts"]["tool_approval_timeout_secs"], 5);

    let path = tmp.path().join("approved.txt");
    let prompt = format!("write-tool {}", path.display());
    let session_id = "approval-approve";
    let turn_addr = addr;
    let turn_prompt = prompt.clone();
    let turn_task = tokio::spawn(async move {
        http_post_json(
            turn_addr,
            &format!("/v1/sessions/{session_id}/turns"),
            Some(TEST_API_TOKEN),
            &json!({"prompt": turn_prompt}),
        )
        .await
    });
    let pending = wait_for_pending_approval(addr, session_id).await;
    let list = http_get(addr, "/v1/approvals").await.json();
    assert_eq!(list["schema_version"], API_SCHEMA_VERSION);
    assert_eq!(list["max_pending"], 32);
    assert_eq!(list["timeout_secs"], 5);
    assert_eq!(list["approvals"].as_array().unwrap().len(), 1);
    assert_eq!(pending["tool_name"], "write_file");
    assert_eq!(pending["session_id"], session_id);
    assert!(pending["arguments_json"]
        .as_str()
        .unwrap()
        .contains("approved.txt"));
    let id = pending["id"].as_str().unwrap().to_string();
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));

    // Bearer-only and anonymous decisions are rejected; the pending request stays.
    for token in [Some(TEST_API_TOKEN), None] {
        let rejected = http_post_json(
            addr,
            &format!("/v1/approvals/{id}/approve"),
            token,
            &json!({}),
        )
        .await;
        assert_eq!(rejected.status, 401);
        assert_eq!(rejected.json()["error"]["code"], "unauthorized");
    }
    let bad_origin = http_post_custom(
        addr,
        &format!("/v1/approvals/{id}/approve"),
        &[
            ("Cookie", cookie.as_str()),
            ("Origin", "http://evil.example"),
            ("Content-Type", "application/json"),
            ("Content-Length", "2"),
        ],
        b"{}",
    )
    .await;
    assert_eq!(bad_origin.status, 403);
    assert_eq!(bad_origin.json()["error"]["code"], "forbidden_origin");
    let query = http_post_cookie_json(
        addr,
        &format!("/v1/approvals/{id}/approve?token=leak"),
        &cookie,
        &json!({}),
    )
    .await;
    assert_eq!(query.status, 400);
    assert_eq!(query.json()["error"]["code"], "query_not_allowed");
    let bad_media = http_post_custom(
        addr,
        &format!("/v1/approvals/{id}/approve"),
        &[
            ("Cookie", cookie.as_str()),
            ("Content-Type", "text/plain"),
            ("Content-Length", "2"),
        ],
        b"{}",
    )
    .await;
    assert_eq!(bad_media.status, 415);
    assert_eq!(
        http_get(addr, "/v1/approvals").await.json()["approvals"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let approved = http_post_cookie_json(
        addr,
        &format!("/v1/approvals/{id}/approve"),
        &cookie,
        &json!({}),
    )
    .await;
    assert_eq!(approved.status, 200, "{}", approved.text());
    let approved_body = approved.json();
    assert_eq!(approved_body["ok"], true);
    assert_eq!(approved_body["decision"], "approved");
    assert_eq!(approved_body["tool_name"], "write_file");
    assert_eq!(approved_body["session_id"], session_id);
    let replay = http_post_cookie_json(
        addr,
        &format!("/v1/approvals/{id}/approve"),
        &cookie,
        &json!({}),
    )
    .await;
    assert_eq!(replay.status, 409);
    assert_eq!(replay.json()["error"]["code"], "approval_already_resolved");
    let unknown = http_post_cookie_json(
        addr,
        "/v1/approvals/00000000000000000000000000000000/deny",
        &cookie,
        &json!({}),
    )
    .await;
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.json()["error"]["code"], "approval_not_found");

    let turn_response = tokio::time::timeout(Duration::from_secs(3), turn_task)
        .await
        .expect("approved turn did not return")
        .unwrap();
    assert_eq!(turn_response.status, 200, "{}", turn_response.text());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "approved-content",
        "approved tool must execute"
    );
    let turn_json = turn_response.json();
    let turn_events = turn_json["events"].as_array().unwrap();
    assert!(turn_events
        .iter()
        .any(|event| event["type"] == "tool_started"));
    assert!(turn_events
        .iter()
        .any(|event| event["type"] == "tool_completed"));

    let events = collect_sse_until(&mut sse, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == session_id)
    })
    .await;
    let requested = events
        .iter()
        .find(|event| event["type"] == "tool_approval_requested")
        .expect("missing requested SSE event");
    assert_eq!(requested["session_id"], session_id);
    assert_eq!(requested["tool_name"], "write_file");
    assert_eq!(
        keys(requested),
        expected_keys(&[
            "schema_version",
            "cursor",
            "timestamp",
            "session_id",
            "type",
            "approval_id",
            "tool_name",
            "arguments_json",
            "created_at",
            "expires_at"
        ])
    );
    let resolved = events
        .iter()
        .find(|event| event["type"] == "tool_approval_resolved")
        .expect("missing resolved SSE event");
    assert_eq!(resolved["decision"], "approved");
    assert_eq!(resolved["actor"], "panel");
    assert_eq!(
        keys(resolved),
        expected_keys(&[
            "schema_version",
            "cursor",
            "timestamp",
            "session_id",
            "type",
            "approval_id",
            "tool_name",
            "decision",
            "reason",
            "actor",
            "resolved_at"
        ])
    );

    let audit = http_get(addr, "/v1/audit?limit=100").await.json();
    let audit_events = audit["events"].as_array().unwrap();
    assert!(audit_events.iter().any(|event| {
        event["action"] == "tool_approval_requested" && event["session_id"] == session_id
    }));
    let approved_audit = audit_events
        .iter()
        .find(|event| event["action"] == "tool_approval_approved")
        .expect("missing approved audit row");
    assert_eq!(approved_audit["actor"], "panel");
    assert_eq!(approved_audit["outcome"], "approved");
    assert_eq!(approved_audit["session_id"], session_id);
    assert!(audit_events.iter().all(|event| {
        let summary = event["summary"].as_str().unwrap_or("");
        !summary.contains("approved-content") && !summary.contains("approved.txt")
    }));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_tool_approval_deny_blocks_execution_and_audits() {
    let tmp = TempDir::new("approval_deny");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.approval_timeout = Some(Duration::from_secs(5));
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let cookie = paired_panel_cookie(addr).await;
    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;

    let path = tmp.path().join("denied.txt");
    let session_id = "approval-deny";
    let turn_addr = addr;
    let prompt = format!("write-tool {}", path.display());
    let turn_task = tokio::spawn(async move {
        http_post_json(
            turn_addr,
            &format!("/v1/sessions/{session_id}/turns"),
            Some(TEST_API_TOKEN),
            &json!({"prompt": prompt}),
        )
        .await
    });
    let pending = wait_for_pending_approval(addr, session_id).await;
    let id = pending["id"].as_str().unwrap().to_string();
    let denied = http_post_cookie_json(
        addr,
        &format!("/v1/approvals/{id}/deny"),
        &cookie,
        &json!({}),
    )
    .await;
    assert_eq!(denied.status, 200, "{}", denied.text());
    assert_eq!(denied.json()["decision"], "denied");

    let turn_response = tokio::time::timeout(Duration::from_secs(3), turn_task)
        .await
        .expect("denied turn did not return")
        .unwrap();
    assert_eq!(turn_response.status, 200, "{}", turn_response.text());
    assert!(!path.exists(), "denied tool must not execute");
    let turn_json = turn_response.json();
    assert!(turn_json["events"].as_array().unwrap().iter().any(|event| {
        event["type"] == "tool_permission_denied"
            && event["tool_name"] == "write_file"
            && event["reason"]
                .as_str()
                .unwrap_or("")
                .contains("denied via paired panel session")
    }));
    assert!(!turn_json["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["type"] == "tool_started"));

    let events = collect_sse_until(&mut sse, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == session_id)
    })
    .await;
    assert!(events.iter().any(|event| {
        event["type"] == "tool_approval_resolved" && event["decision"] == "denied"
    }));
    let audit = http_get(addr, "/v1/audit?limit=100").await.json();
    let denied_audit = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["action"] == "tool_approval_denied")
        .expect("missing denied audit row");
    assert_eq!(denied_audit["actor"], "panel");
    assert_eq!(denied_audit["outcome"], "denied");
    assert_eq!(denied_audit["session_id"], session_id);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_tool_approval_timeout_defaults_to_deny_and_rejects_late_decision() {
    let tmp = TempDir::new("approval_timeout");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.approval_timeout = Some(Duration::from_secs(2));
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let cookie = paired_panel_cookie(addr).await;

    let path = tmp.path().join("timed-out.txt");
    let session_id = "approval-timeout";
    let turn_addr = addr;
    let prompt = format!("write-tool {}", path.display());
    let turn_task = tokio::spawn(async move {
        http_post_json(
            turn_addr,
            &format!("/v1/sessions/{session_id}/turns"),
            Some(TEST_API_TOKEN),
            &json!({"prompt": prompt}),
        )
        .await
    });
    let pending = wait_for_pending_approval(addr, session_id).await;
    let id = pending["id"].as_str().unwrap().to_string();
    let turn_response = tokio::time::timeout(Duration::from_secs(4), turn_task)
        .await
        .expect("timed out approval turn did not return")
        .unwrap();
    assert_eq!(turn_response.status, 200, "{}", turn_response.text());
    assert!(!path.exists(), "expired approval must not execute the tool");
    let turn_json = turn_response.json();
    assert!(turn_json["events"].as_array().unwrap().iter().any(|event| {
        event["type"] == "tool_permission_denied"
            && event["reason"].as_str().unwrap_or("").contains("timed out")
    }));
    assert!(http_get(addr, "/v1/approvals").await.json()["approvals"]
        .as_array()
        .unwrap()
        .is_empty());
    let late = http_post_cookie_json(
        addr,
        &format!("/v1/approvals/{id}/approve"),
        &cookie,
        &json!({}),
    )
    .await;
    assert_eq!(late.status, 409);
    let code = late.json()["error"]["code"].as_str().unwrap().to_string();
    assert_eq!(
        code, "approval_expired",
        "unexpected late decision code: {code}"
    );
    let audit = http_get(addr, "/v1/audit?limit=100").await.json();
    assert!(audit["events"].as_array().unwrap().iter().any(|event| {
        event["action"] == "tool_approval_expired"
            && event["outcome"] == "expired"
            && event["session_id"] == session_id
            && event["actor"] == "system"
    }));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_tool_approval_wait_is_cancelled_by_turn_interrupt() {
    let tmp = TempDir::new("approval_cancel");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.approval_timeout = Some(Duration::from_secs(10));
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let created = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_API_TOKEN),
        &json!({"title": "Approval cancel"}),
    )
    .await;
    assert_eq!(created.status, 201);
    let session_id = created.json()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = tmp.path().join("cancelled.txt");
    let turn_addr = addr;
    let prompt = format!("write-tool {}", path.display());
    let turn_session_id = session_id.clone();
    let turn_task = tokio::spawn(async move {
        http_post_json(
            turn_addr,
            &format!("/v1/sessions/{turn_session_id}/turns"),
            Some(TEST_API_TOKEN),
            &json!({"prompt": prompt}),
        )
        .await
    });
    wait_for_pending_approval(addr, &session_id).await;
    let interrupt = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/interrupt"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(interrupt.status, 200);
    assert_eq!(interrupt.json()["interrupted"], true);
    let turn_response = tokio::time::timeout(Duration::from_secs(3), turn_task)
        .await
        .expect("interrupted approval turn did not return")
        .unwrap();
    assert_eq!(turn_response.status, 409);
    assert_eq!(turn_response.json()["error"]["code"], "interrupted");
    assert!(!path.exists());
    assert!(http_get(addr, "/v1/approvals").await.json()["approvals"]
        .as_array()
        .unwrap()
        .is_empty());
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let audit = http_get(addr, "/v1/audit?limit=100").await.json();
        let found = audit["events"].as_array().unwrap().iter().any(|event| {
            let summary = event["summary"].as_str().unwrap_or("");
            event["action"] == "tool_approval_denied"
                && event["outcome"] == "denied"
                && event["session_id"] == session_id
                && (summary.contains("cancelled")
                    || summary.contains("interrupted")
                    || summary.contains("waiter_dropped"))
        });
        if found {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for cancelled approval audit row: {audit}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_routines_crud_run_history_validation_and_auth() {
    let tmp = TempDir::new("routines_crud");
    let config = auth_config(&tmp, EngineConfig::default());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let empty = http_get(addr, "/v1/routines").await;
    assert_eq!(empty.status, 200);
    let empty_body = empty.json();
    assert_eq!(empty_body["schema_version"], API_SCHEMA_VERSION);
    assert_eq!(empty_body["limit"], 50);
    assert!(empty_body["routines"].as_array().unwrap().is_empty());

    let routine_body = json!({
        "name": "Morning briefing",
        "description": "Collect updates and summarize them",
        "steps": [
            {
                "title": "Collect",
                "instruction": "Collect the morning updates",
                "requires_approval": false
            },
            {
                "title": "Send",
                "instruction": "Send the digest",
                "requires_approval": true
            }
        ],
        "trigger_mode": "schedule",
        "trigger_config": "0 9 * * 1-5"
    });

    let unauth = http_post_json(addr, "/v1/routines", None, &routine_body).await;
    assert_eq!(unauth.status, 401);
    assert_eq!(unauth.json()["error"]["code"], "unauthorized");
    let wrong = http_post_json(addr, "/v1/routines", Some("wrong-token"), &routine_body).await;
    assert_eq!(wrong.status, 401);

    for (label, body, code) in [
        (
            "empty name",
            json!({"name": " ", "description": "", "steps": [{"instruction": "x"}], "trigger_mode": "manual"}),
            "invalid_routine_name",
        ),
        (
            "no steps",
            json!({"name": "R", "steps": [], "trigger_mode": "manual"}),
            "invalid_routine_steps",
        ),
        (
            "bad mode",
            json!({"name": "R", "steps": [{"instruction": "x"}], "trigger_mode": "webhook"}),
            "invalid_trigger_mode",
        ),
        (
            "bad cron",
            json!({"name": "R", "steps": [{"instruction": "x"}], "trigger_mode": "schedule", "trigger_config": "not-a-cron"}),
            "invalid_trigger_config",
        ),
        (
            "missing schedule",
            json!({"name": "R", "steps": [{"instruction": "x"}], "trigger_mode": "schedule"}),
            "invalid_trigger_config",
        ),
        (
            "missing event",
            json!({"name": "R", "steps": [{"instruction": "x"}], "trigger_mode": "event"}),
            "invalid_trigger_config",
        ),
        (
            "unknown field",
            json!({"name": "R", "steps": [{"instruction": "x"}], "trigger_mode": "manual", "extra": true}),
            "invalid_request",
        ),
    ] {
        let response = http_post_json(addr, "/v1/routines", Some(TEST_API_TOKEN), &body).await;
        assert_eq!(response.status, 400, "{label}: {}", response.text());
        assert_eq!(response.json()["error"]["code"], code, "{label}");
    }

    let created = http_post_json(addr, "/v1/routines", Some(TEST_API_TOKEN), &routine_body).await;
    assert_eq!(created.status, 201, "{}", created.text());
    let created_body = created.json();
    let routine = &created_body["routine"];
    let routine_id = routine["id"].as_str().unwrap().to_string();
    assert_eq!(routine_id.len(), 32);
    assert!(routine_id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(routine["name"], "Morning briefing");
    assert_eq!(routine["description"], "Collect updates and summarize them");
    assert_eq!(routine["trigger_mode"], "schedule");
    assert_eq!(routine["trigger_config"], "0 9 * * 1-5");
    assert_eq!(routine["steps"].as_array().unwrap().len(), 2);
    assert_eq!(routine["steps"][0]["title"], "Collect");
    assert_eq!(routine["steps"][1]["requires_approval"], true);
    assert!(routine.get("agent").is_none());

    let detail = http_get(addr, &format!("/v1/routines/{routine_id}")).await;
    assert_eq!(detail.status, 200);
    assert_eq!(detail.json()["routine"]["id"], routine_id);
    let missing = http_get(addr, "/v1/routines/00000000000000000000000000000000").await;
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json()["error"]["code"], "routine_not_found");

    let updated_body = json!({
        "name": "Evening digest",
        "description": "Single event triggered step",
        "steps": [{"title": "Digest", "instruction": "Prepare the digest", "requires_approval": false}],
        "trigger_mode": "event",
        "trigger_config": "issue.ready",
        "agent": "writer"
    });
    let unauth_put = http_put_json(
        addr,
        &format!("/v1/routines/{routine_id}"),
        None,
        &updated_body,
    )
    .await;
    assert_eq!(unauth_put.status, 401);
    let updated = http_put_json(
        addr,
        &format!("/v1/routines/{routine_id}"),
        Some(TEST_API_TOKEN),
        &updated_body,
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.text());
    let updated_json = updated.json();
    assert_eq!(updated_json["routine"]["name"], "Evening digest");
    assert_eq!(updated_json["routine"]["trigger_mode"], "event");
    assert_eq!(updated_json["routine"]["trigger_config"], "issue.ready");
    assert_eq!(updated_json["routine"]["agent"], "writer");
    assert_eq!(
        updated_json["routine"]["steps"].as_array().unwrap().len(),
        1
    );
    let missing_update = http_put_json(
        addr,
        "/v1/routines/00000000000000000000000000000000",
        Some(TEST_API_TOKEN),
        &updated_body,
    )
    .await;
    assert_eq!(missing_update.status, 404);

    let list = http_get(addr, "/v1/routines?limit=10").await.json();
    assert_eq!(list["routines"].as_array().unwrap().len(), 1);
    assert_eq!(list["routines"][0]["id"], routine_id);

    let unauth_run = http_post_json(
        addr,
        &format!("/v1/routines/{routine_id}/run"),
        None,
        &json!({}),
    )
    .await;
    assert_eq!(unauth_run.status, 401);
    let started = http_post_json(
        addr,
        &format!("/v1/routines/{routine_id}/run"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(started.status, 202, "{}", started.text());
    let run = started.json()["run"].clone();
    assert_eq!(run["routine_id"], routine_id);
    assert_eq!(run["trigger"], "manual");
    assert!(run["session_id"]
        .as_str()
        .unwrap()
        .starts_with("routine-run-"));
    let finished = wait_for_routine_run_status(addr, &routine_id, &["success"]).await;
    assert_eq!(finished["id"], run["id"]);
    assert_eq!(finished["current_step"], 1);
    assert_eq!(finished["steps"][0]["status"], "success");
    assert!(finished["steps"][0]["answer"]
        .as_str()
        .unwrap()
        .contains("answer for"));
    assert!(finished["finished_at"].is_i64());

    let runs = http_get(addr, &format!("/v1/routines/{routine_id}/runs?limit=5"))
        .await
        .json();
    assert_eq!(runs["routine_id"], routine_id);
    assert_eq!(runs["runs"].as_array().unwrap().len(), 1);
    let bad_runs = http_get(addr, &format!("/v1/routines/{routine_id}/runs?limit=0")).await;
    assert_eq!(bad_runs.status, 400);
    assert_eq!(bad_runs.json()["error"]["code"], "invalid_query");

    let audit = http_get(addr, "/v1/audit?limit=100").await.json();
    let actions: Vec<&str> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|event| event["action"].as_str())
        .collect();
    for expected in [
        "routine_create",
        "routine_update",
        "routine_run_started",
        "routine_run_finished",
    ] {
        assert!(
            actions.contains(&expected),
            "missing audit action {expected}: {actions:?}"
        );
    }

    let unauth_delete = http_delete_json(
        addr,
        &format!("/v1/routines/{routine_id}"),
        None,
        &json!({}),
    )
    .await;
    assert_eq!(unauth_delete.status, 401);
    let deleted = http_delete_json(
        addr,
        &format!("/v1/routines/{routine_id}"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(deleted.status, 200);
    assert_eq!(deleted.json()["deleted"], true);
    assert_eq!(
        http_get(addr, &format!("/v1/routines/{routine_id}"))
            .await
            .status,
        404
    );
    assert_eq!(
        http_get(addr, &format!("/v1/routines/{routine_id}/runs"))
            .await
            .status,
        404
    );
    let delete_again = http_delete_json(
        addr,
        &format!("/v1/routines/{routine_id}"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(delete_again.status, 404);

    let bad_id = http_get(addr, "/v1/routines/%00").await;
    assert_eq!(bad_id.status, 400);
    assert_eq!(bad_id.json()["error"]["code"], "invalid_routine_id");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_routine_approval_checkpoint_requires_paired_cookie_and_executes_after_approval() {
    let tmp = TempDir::new("routine_approval_approve");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.approval_timeout = Some(Duration::from_secs(5));
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let cookie = paired_panel_cookie(addr).await;

    let created = http_post_json(
        addr,
        "/v1/routines",
        Some(TEST_API_TOKEN),
        &json!({
            "name": "Approval routine",
            "description": "Requires a human checkpoint",
            "steps": [{
                "title": "Sensitive step",
                "instruction": "Summarize private notes",
                "requires_approval": true
            }],
            "trigger_mode": "manual",
            "trigger_config": ""
        }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text());
    let routine_id = created.json()["routine"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let started = http_post_json(
        addr,
        &format!("/v1/routines/{routine_id}/run"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(started.status, 202, "{}", started.text());
    let run = started.json()["run"].clone();
    let session_id = run["session_id"].as_str().unwrap().to_string();

    let pending = wait_for_pending_approval(addr, &session_id).await;
    assert_eq!(pending["tool_name"], "routine_step");
    let out_of_queue = http_get(addr, "/v1/approvals").await.json();
    assert_eq!(out_of_queue["approvals"].as_array().unwrap().len(), 1);
    assert!(pending["arguments_json"]
        .as_str()
        .unwrap()
        .contains("Sensitive step"));
    assert!(pending["arguments_json"]
        .as_str()
        .unwrap()
        .contains("Approval routine"));

    let awaiting = http_get(addr, &format!("/v1/routines/{routine_id}/runs?limit=5"))
        .await
        .json();
    assert_eq!(awaiting["runs"][0]["status"], "awaiting_approval");
    assert_eq!(awaiting["runs"][0]["current_step"], 1);
    assert_eq!(
        awaiting["runs"][0]["steps"][0]["status"],
        "awaiting_approval"
    );
    let sessions_before = http_get(addr, "/v1/sessions?limit=50").await.json();
    assert!(
        !sessions_before["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == session_id),
        "the routine step must not execute before approval"
    );

    let id = pending["id"].as_str().unwrap();
    let bearer_only = http_post_json(
        addr,
        &format!("/v1/approvals/{id}/approve"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(bearer_only.status, 401);
    let anonymous = http_post_json(
        addr,
        &format!("/v1/approvals/{id}/approve"),
        None,
        &json!({}),
    )
    .await;
    assert_eq!(anonymous.status, 401);

    let approved = http_post_cookie_json(
        addr,
        &format!("/v1/approvals/{id}/approve"),
        &cookie,
        &json!({}),
    )
    .await;
    assert_eq!(approved.status, 200, "{}", approved.text());
    assert_eq!(approved.json()["decision"], "approved");
    assert_eq!(approved.json()["tool_name"], "routine_step");

    let finished = wait_for_routine_run_status(addr, &routine_id, &["success"]).await;
    assert_eq!(finished["steps"][0]["status"], "success");
    assert!(finished["steps"][0]["answer"]
        .as_str()
        .unwrap()
        .contains("answer for"));
    assert_eq!(
        http_get(addr, "/v1/approvals").await.json()["approvals"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let audit = http_get(addr, "/v1/audit?limit=100").await.json();
    let events = audit["events"].as_array().unwrap();
    assert!(events.iter().any(|event| {
        event["action"] == "tool_approval_requested" && event["session_id"] == session_id
    }));
    assert!(events
        .iter()
        .any(|event| event["action"] == "tool_approval_approved"
            && event["session_id"] == session_id
            && event["outcome"] == "approved"));
    assert!(events.iter().any(|event| {
        event["action"] == "routine_run_finished" && event["outcome"] == "success"
    }));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_routine_approval_deny_stops_run_and_skips_remaining_steps() {
    let tmp = TempDir::new("routine_approval_deny");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.approval_timeout = Some(Duration::from_secs(5));
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;
    let cookie = paired_panel_cookie(addr).await;

    let created = http_post_json(
        addr,
        "/v1/routines",
        Some(TEST_API_TOKEN),
        &json!({
            "name": "Denied routine",
            "description": "",
            "steps": [
                {"title": "First", "instruction": "First sensitive step", "requires_approval": true},
                {"title": "Second", "instruction": "Second step", "requires_approval": false}
            ],
            "trigger_mode": "manual",
            "trigger_config": ""
        }),
    )
    .await;
    let routine_id = created.json()["routine"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let started = http_post_json(
        addr,
        &format!("/v1/routines/{routine_id}/run"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(started.status, 202);
    let session_id = started.json()["run"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pending = wait_for_pending_approval(addr, &session_id).await;
    let id = pending["id"].as_str().unwrap();
    let denied = http_post_cookie_json(
        addr,
        &format!("/v1/approvals/{id}/deny"),
        &cookie,
        &json!({}),
    )
    .await;
    assert_eq!(denied.status, 200, "{}", denied.text());
    assert_eq!(denied.json()["decision"], "denied");
    let finished = wait_for_routine_run_status(addr, &routine_id, &["denied"]).await;
    assert_eq!(finished["error_code"], "approval_denied");
    assert_eq!(finished["current_step"], 1);
    assert_eq!(finished["steps"][0]["status"], "denied");
    assert_eq!(finished["steps"][1]["status"], "pending");
    let audit = http_get(addr, "/v1/audit?limit=100").await.json();
    let events = audit["events"].as_array().unwrap();
    assert!(events.iter().any(
        |event| event["action"] == "tool_approval_denied" && event["session_id"] == session_id
    ));
    assert!(events
        .iter()
        .any(|event| event["action"] == "routine_run_finished" && event["outcome"] == "denied"));
    let sessions = http_get(addr, "/v1/sessions?limit=50").await.json();
    assert!(!sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|session| session["id"] == session_id));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_routine_approval_timeout_denies_by_default() {
    let tmp = TempDir::new("routine_approval_timeout");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.approval_timeout = Some(Duration::from_millis(300));
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let created = http_post_json(
        addr,
        "/v1/routines",
        Some(TEST_API_TOKEN),
        &json!({
            "name": "Timeout routine",
            "description": "",
            "steps": [{"title": "Wait", "instruction": "Sensitive", "requires_approval": true}],
            "trigger_mode": "manual"
        }),
    )
    .await;
    let routine_id = created.json()["routine"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let started = http_post_json(
        addr,
        &format!("/v1/routines/{routine_id}/run"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(started.status, 202);
    let finished = wait_for_routine_run_status(addr, &routine_id, &["denied"]).await;
    assert_eq!(finished["error_code"], "approval_expired");
    assert_eq!(finished["steps"][0]["status"], "denied");
    let audit = http_get(addr, "/v1/audit?limit=100").await.json();
    let events = audit["events"].as_array().unwrap();
    assert!(events
        .iter()
        .any(|event| event["action"] == "tool_approval_expired"));
    assert!(events
        .iter()
        .any(|event| event["action"] == "routine_run_finished" && event["outcome"] == "denied"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_routine_checkpoint_denies_when_interactive_approvals_disabled() {
    let tmp = TempDir::new("routine_approval_disabled");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.approval_timeout = None;
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let created = http_post_json(
        addr,
        "/v1/routines",
        Some(TEST_API_TOKEN),
        &json!({
            "name": "Disabled approval routine",
            "description": "",
            "steps": [{"title": "Blocked", "instruction": "Sensitive action", "requires_approval": true}],
            "trigger_mode": "manual"
        }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text());
    let routine_id = created.json()["routine"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let started = http_post_json(
        addr,
        &format!("/v1/routines/{routine_id}/run"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(started.status, 202, "{}", started.text());
    let session_id = started.json()["run"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let finished = wait_for_routine_run_status(addr, &routine_id, &["denied"]).await;
    assert_eq!(finished["error_code"], "approval_denied");
    assert_eq!(finished["steps"][0]["status"], "denied");
    assert!(http_get(addr, "/v1/approvals").await.json()["approvals"]
        .as_array()
        .unwrap()
        .is_empty());
    let sessions = http_get(addr, "/v1/sessions?limit=50").await.json();
    assert!(!sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|session| session["id"] == session_id));
    let audit = http_get(addr, "/v1/audit?limit=100").await.json();
    let events = audit["events"].as_array().unwrap();
    assert!(events.iter().any(
        |event| event["action"] == "tool_approval_denied" && event["session_id"] == session_id
    ));
    assert!(events
        .iter()
        .any(|event| event["action"] == "routine_run_finished" && event["outcome"] == "denied"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_connectors_guided_activation_isolation_status_redaction_and_one_click_revoke() {
    let tmp = TempDir::new("connectors");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.mcp_config_path = tmp.path().join(".tacet/mcp.json");
    config.connectors_dir = tmp.path().join(".tacet/connectors");
    let connectors_dir = config.connectors_dir.clone();
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let catalog = http_get(addr, "/v1/connectors").await;
    assert_eq!(catalog.status, 200);
    let catalog_json = catalog.json();
    let template_ids: Vec<String> = catalog_json["templates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|template| template["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(template_ids, vec!["email", "calendar", "files", "custom"]);
    assert!(catalog_json["bindings"].as_array().unwrap().is_empty());

    let secret = "synthetic-email-app-password-value";
    let real_bin = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let payload = json!({
        "template": "email",
        "agent": "inbox-agent",
        "config": {
            "command": real_bin,
            "imap_host": "imap.example.com",
            "smtp_host": "smtp.example.com",
            "account": "assistant@example.com"
        },
        "credentials": { "token": secret }
    });
    let unauth = http_post_json(addr, "/v1/connectors", None, &payload).await;
    assert_eq!(unauth.status, 401);
    let wrong = http_post_json(addr, "/v1/connectors", Some("wrong-token"), &payload).await;
    assert_eq!(wrong.status, 401);
    assert!(!connectors_dir.join("agents").exists());

    let activated = http_post_json(addr, "/v1/connectors", Some(TEST_API_TOKEN), &payload).await;
    assert_eq!(activated.status, 201, "{}", activated.text());
    let activated_text = activated.text();
    assert!(
        !activated_text.contains(secret),
        "API leaked secret: {activated_text}"
    );
    let activated_json = activated.json();
    let binding_id = activated_json["binding"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(activated_json["binding"]["template"], "email");
    assert_eq!(activated_json["binding"]["name"], "email");
    assert_eq!(activated_json["binding"]["agent"], "inbox-agent");
    assert_eq!(activated_json["binding"]["network"], "host");
    assert_eq!(activated_json["binding"]["status"], "active");
    assert_eq!(
        activated_json["binding"]["credential_fields"],
        json!(["token"])
    );

    let isolated_file = connectors_dir
        .join("agents")
        .join("inbox-agent")
        .join("email.json");
    let raw_file = fs::read_to_string(&isolated_file).unwrap();
    assert!(raw_file.contains(secret));
    #[cfg(unix)]
    {
        let mode = fs::metadata(&isolated_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "isolated connector file must be owner-only");
    }
    assert!(tmp
        .path()
        .join(".tacet/skills/email-assistant.md")
        .is_file());

    // A second connector bound to another agent lives in a separate isolated file.
    let files_payload = json!({
        "template": "files",
        "agent": "files-agent",
        "config": { "root": "./documents" },
        "credentials": {}
    });
    let files_activated =
        http_post_json(addr, "/v1/connectors", Some(TEST_API_TOKEN), &files_payload).await;
    assert_eq!(files_activated.status, 201, "{}", files_activated.text());
    let files_file = connectors_dir
        .join("agents")
        .join("files-agent")
        .join("files.json");
    assert!(files_file.is_file());
    assert!(!raw_file.contains("files-agent"));
    let files_raw = fs::read_to_string(&files_file).unwrap();
    assert!(!files_raw.contains(secret));

    // All read routes redact credential values.
    let listed = http_get(addr, "/v1/connectors").await;
    assert_eq!(listed.status, 200);
    let listed_text = listed.text();
    assert!(!listed_text.contains(secret));
    assert_eq!(listed.json()["bindings"].as_array().unwrap().len(), 2);
    let detail = http_get(addr, &format!("/v1/connectors/{binding_id}")).await;
    assert_eq!(detail.status, 200);
    assert!(!detail.text().contains(secret));
    assert_eq!(detail.json()["binding"]["status"], "active");

    // Invalid guided requests fail closed without creating files.
    for (body, expected_code) in [
        (
            json!({"template": "missing", "agent": "a", "config": {}, "credentials": {}}),
            "unknown_template",
        ),
        (
            json!({"template": "email", "agent": "a", "config": {}, "credentials": {}}),
            "missing_credentials",
        ),
        (
            json!({"template": "files", "agent": "../escape", "config": {}, "credentials": {}}),
            "invalid_agent",
        ),
        (
            json!({"template": "files", "name": "../escape", "agent": "a", "config": {}, "credentials": {}}),
            "invalid_connector_name",
        ),
        (
            json!({"template": "files", "agent": "a", "config": {"hidden": "x"}, "credentials": {}}),
            "invalid_config",
        ),
    ] {
        let response = http_post_json(addr, "/v1/connectors", Some(TEST_API_TOKEN), &body).await;
        assert_eq!(
            response.status,
            400,
            "payload {body} -> {}",
            response.text()
        );
        assert_eq!(response.json()["error"]["code"], expected_code);
    }
    assert!(connectors_dir.join("agents").is_dir());
    assert!(!connectors_dir.join("agents").join("a").exists());
    assert!(!tmp.path().join(".tacet/escape.json").exists());

    let custom_secret = "synthetic-custom-mcp-secret-value";
    let custom_payload = json!({
        "template": "custom",
        "name": "notes-mcp",
        "agent": "notes-agent",
        "config": {
            "command": "notes-mcp-server",
            "args": "--vault\n./notes",
            "network": "none"
        },
        "credentials": { "NOTES_MCP_TOKEN": custom_secret }
    });
    let custom = http_post_json(
        addr,
        "/v1/connectors",
        Some(TEST_API_TOKEN),
        &custom_payload,
    )
    .await;
    assert_eq!(custom.status, 201, "{}", custom.text());
    assert!(!custom.text().contains(custom_secret));
    assert_eq!(
        custom.json()["binding"]["credential_fields"],
        json!(["NOTES_MCP_TOKEN"])
    );
    assert_eq!(custom.json()["binding"]["status"], "missing_binary");
    let custom_path = connectors_dir
        .join("agents")
        .join("notes-agent")
        .join("notes-mcp.json");
    let custom_config = tacet_tools::load_mcp_config(&custom_path).unwrap().unwrap();
    assert_eq!(
        custom_config.mcp_servers["notes-mcp"]
            .env
            .get("NOTES_MCP_TOKEN")
            .map(String::as_str),
        Some(custom_secret)
    );

    // Audit trail records field names only, never credential values.
    let audit = http_get(addr, "/v1/audit?limit=50").await;
    assert_eq!(audit.status, 200);
    let audit_text = audit.text();
    assert!(!audit_text.contains(secret));
    assert!(!audit_text.contains(custom_secret));
    let actions: Vec<String> = audit.json()["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["action"].as_str().unwrap().to_string())
        .collect();
    assert!(actions.iter().any(|action| action == "connector_activate"));
    let export = http_get(addr, "/v1/audit/export").await;
    assert!(!export.text().contains(secret));
    assert!(!export.text().contains(custom_secret));

    // Missing isolated file is reported as missing status, not as an active binding.
    fs::remove_file(&isolated_file).unwrap();
    let missing = http_get(addr, &format!("/v1/connectors/{binding_id}")).await;
    assert_eq!(missing.status, 200);
    assert_eq!(missing.json()["binding"]["status"], "missing");

    // One-click revocation requires auth and removes both metadata and isolated files.
    let unauth_delete = http_delete_json(
        addr,
        &format!("/v1/connectors/{binding_id}"),
        None,
        &json!({}),
    )
    .await;
    assert_eq!(unauth_delete.status, 401);
    let revoked = http_delete_json(
        addr,
        &format!("/v1/connectors/{binding_id}"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(revoked.status, 200, "{}", revoked.text());
    assert_eq!(revoked.json()["revoked"], true);
    assert_eq!(revoked.json()["id"], binding_id);
    assert!(!isolated_file.exists());
    let missing_detail = http_get(addr, &format!("/v1/connectors/{binding_id}")).await;
    assert_eq!(missing_detail.status, 404);
    assert_eq!(
        missing_detail.json()["error"]["code"],
        "connector_not_found"
    );
    let delete_again = http_delete_json(
        addr,
        &format!("/v1/connectors/{binding_id}"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(delete_again.status, 404);

    // Remaining bindings survive a daemon restart.
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
    let after_restart = http_get(addr, "/v1/connectors").await.json();
    let bindings = after_restart["bindings"].as_array().unwrap();
    assert_eq!(bindings.len(), 2);
    assert!(bindings
        .iter()
        .all(|binding| binding["agent"] != "inbox-agent"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_agent_profiles_mentions_handoffs_and_scoped_memory() {
    let tmp = TempDir::new("agent_teammates");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.agents_dir = tmp.path().join("agents");
    config.approval_timeout = None;
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let presets = http_get(addr, "/v1/agents/presets").await;
    assert_eq!(presets.status, 200);
    let preset_roles: Vec<String> = presets.json()["presets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|preset| preset["role"].as_str().unwrap().to_string())
        .collect();
    for role in ["research", "inbox", "monitor", "synthesis", "ops"] {
        assert!(preset_roles.iter().any(|value| value == role));
    }
    assert!(http_get(addr, "/v1/agents").await.json()["agents"]
        .as_array()
        .unwrap()
        .is_empty());

    let research = json!({
        "name": "research",
        "role": "research",
        "driver": "opencode",
        "model": "deepseek-v4",
        "description": "Researches topics into concise briefs",
        "memory_scope": "research-memory",
        "allowed_tools": ["read_file", "search_text"],
        "permissions": {
            "allow": [{"tool": "read_file"}],
            "deny": [{"tool": "run_shell"}]
        }
    });
    let unauth = http_post_json(addr, "/v1/agents", None, &research).await;
    assert_eq!(unauth.status, 401);
    let created = http_post_json(addr, "/v1/agents", Some(TEST_API_TOKEN), &research).await;
    assert_eq!(created.status, 201, "create: {}", created.text());
    let created_body = created.json();
    assert_eq!(created_body["agent"]["name"], "research");
    assert_eq!(created_body["agent"]["role"], "research");
    assert_eq!(created_body["agent"]["memory_scope"], "research-memory");
    assert_eq!(
        created_body["agent"]["description"],
        research["description"]
    );
    assert_eq!(
        created_body["agent"]["permissions"]["allow"][0]["tool"],
        "read_file"
    );
    assert_eq!(
        http_post_json(addr, "/v1/agents", Some(TEST_API_TOKEN), &research)
            .await
            .status,
        409
    );
    let invalid = http_post_json(
        addr,
        "/v1/agents",
        Some(TEST_API_TOKEN),
        &json!({"name": "bad", "role": "architect", "driver": "opencode"}),
    )
    .await;
    assert_eq!(invalid.status, 400);
    assert_eq!(invalid.json()["error"]["code"], "invalid_agent_profile");

    let inbox = json!({
        "name": "inbox",
        "role": "inbox",
        "driver": "agy",
        "description": "Triages incoming mail",
        "memory_scope": "inbox-memory",
        "allowed_tools": ["read_file"]
    });
    assert_eq!(
        http_post_json(addr, "/v1/agents", Some(TEST_API_TOKEN), &inbox)
            .await
            .status,
        201
    );
    let listed = http_get(addr, "/v1/agents").await.json();
    assert_eq!(listed["agents"].as_array().unwrap().len(), 2);
    let detail = http_get(addr, "/v1/agents/research").await;
    assert_eq!(detail.status, 200);
    let detail_json = detail.json();
    assert_eq!(detail_json["agent"]["model"], "deepseek-v4");
    assert_eq!(detail_json["agent"]["avatar"]["shape"], "squircle");
    assert_eq!(detail_json["agent"]["avatar"]["yarn_color"], "#4a647c");
    assert_eq!(detail_json["agent"]["avatar"]["eye_color"], "#4ef2d8");

    let updated = http_put_json(
        addr,
        "/v1/agents/research",
        Some(TEST_API_TOKEN),
        &json!({"role": "research", "driver": "opencode", "description": "Updated briefs"}),
    )
    .await;
    assert_eq!(updated.status, 200, "update: {}", updated.text());
    assert_eq!(updated.json()["agent"]["description"], "Updated briefs");
    assert!(updated.json()["agent"]["model"].is_null());

    let model_updated = http_put_json(
        addr,
        "/v1/agents/research",
        Some(TEST_API_TOKEN),
        &json!({
            "role": "research",
            "driver": "opencode",
            "model": "deepseek-v4.1-flash",
            "description": "Updated briefs",
        }),
    )
    .await;
    assert_eq!(model_updated.status, 200, "{}", model_updated.text());
    assert_eq!(
        model_updated.json()["agent"]["model"],
        "deepseek-v4.1-flash"
    );
    let inherit_again = http_put_json(
        addr,
        "/v1/agents/research",
        Some(TEST_API_TOKEN),
        &json!({
            "role": "research",
            "driver": "opencode",
            "description": "Updated briefs",
        }),
    )
    .await;
    assert_eq!(inherit_again.status, 200, "{}", inherit_again.text());
    assert!(inherit_again.json()["agent"]["model"].is_null());
    assert_eq!(
        http_get(addr, "/v1/agents/research").await.json()["agent"]["model"],
        serde_json::Value::Null
    );
    assert_eq!(
        http_put_json(
            addr,
            "/v1/agents/missing",
            Some(TEST_API_TOKEN),
            &json!({"role": "research", "driver": "opencode"}),
        )
        .await
        .status,
        404
    );

    let session = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_API_TOKEN),
        &json!({"members": ["research", "inbox"]}),
    )
    .await;
    assert_eq!(session.status, 201);
    let session_body = session.json();
    assert_eq!(
        session_body["session"]["members"],
        json!(["research", "inbox"])
    );
    let session_id = session_body["session"]["id"].as_str().unwrap().to_string();

    let unknown_member = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_API_TOKEN),
        &json!({"members": ["ghost"]}),
    )
    .await;
    assert_eq!(unknown_member.status, 400);
    assert_eq!(unknown_member.json()["error"]["code"], "unknown_agent");

    let unknown_mention = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({"prompt": "bonjour @ghost"}),
    )
    .await;
    assert_eq!(unknown_mention.status, 400);
    assert_eq!(unknown_mention.json()["error"]["code"], "unknown_agent");

    let turn = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({"prompt": "@research résume et transmet à @inbox"}),
    )
    .await;
    assert_eq!(turn.status, 200, "turn: {}", turn.text());
    let turn_body = turn.json();
    assert_eq!(turn_body["agent"], "research");
    assert_eq!(turn_body["mentions"], json!(["research", "inbox"]));

    let handoffs = http_get(addr, &format!("/v1/sessions/{session_id}/handoffs")).await;
    assert_eq!(handoffs.status, 200);
    let handoff_list = handoffs.json();
    let rows = handoff_list["handoffs"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["from_agent"] == "user"));
    let to_research = rows
        .iter()
        .find(|row| row["to_agent"] == "research")
        .unwrap();
    let to_inbox = rows.iter().find(|row| row["to_agent"] == "inbox").unwrap();
    for row in [to_research, to_inbox] {
        assert!(row["report"].as_str().unwrap().contains("answer for"));
    }

    let session_detail = http_get(addr, &format!("/v1/sessions/{session_id}"))
        .await
        .json();
    assert_eq!(
        session_detail["session"]["members"],
        json!(["research", "inbox"])
    );
    let messages = session_detail["messages"].as_array().unwrap();
    let assistant = messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["agent"], "research");

    // Scoped profile permissions are enforced per agent in isolation.
    let locked = json!({
        "name": "locked",
        "role": "ops",
        "driver": "opencode",
        "permissions": {"allow": [{"tool": "read_file"}]}
    });
    assert_eq!(
        http_post_json(addr, "/v1/agents", Some(TEST_API_TOKEN), &locked)
            .await
            .status,
        201
    );
    let allowed = json!({
        "name": "allowed",
        "role": "monitor",
        "driver": "opencode",
        "permissions": {"allow": [{"tool": "list_files"}]}
    });
    assert_eq!(
        http_post_json(addr, "/v1/agents", Some(TEST_API_TOKEN), &allowed)
            .await
            .status,
        201
    );
    let denied_turn = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({"prompt": "use-tool", "agent": "locked"}),
    )
    .await;
    assert_eq!(denied_turn.status, 200, "{}", denied_turn.text());
    assert!(denied_turn.json()["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(
            |event| event["type"] == "tool_permission_denied" && event["tool_name"] == "list_files"
        ));
    let allowed_turn = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({"prompt": "use-tool", "agent": "allowed"}),
    )
    .await;
    assert_eq!(allowed_turn.status, 200, "{}", allowed_turn.text());
    assert!(allowed_turn.json()["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["type"] == "tool_started" && event["tool_name"] == "list_files"));

    let scoped = http_post_json(
        addr,
        "/v1/memory",
        Some(TEST_API_TOKEN),
        &json!({
            "category": "fact",
            "content": "recherche les sources primaires",
            "source": "research",
            "scope": "research-memory"
        }),
    )
    .await;
    assert_eq!(scoped.status, 201);
    assert_eq!(scoped.json()["entry"]["scope"], "research-memory");
    assert_eq!(
        http_post_json(
            addr,
            "/v1/memory",
            Some(TEST_API_TOKEN),
            &json!({
                "category": "fact",
                "content": "trier les messages importants",
                "source": "inbox",
                "scope": "inbox-memory"
            }),
        )
        .await
        .status,
        201
    );
    let research_memory = http_get(addr, "/v1/memory?scope=research-memory")
        .await
        .json();
    assert_eq!(research_memory["entries"].as_array().unwrap().len(), 1);
    assert_eq!(research_memory["entries"][0]["scope"], "research-memory");
    assert_eq!(http_get(addr, "/v1/memory?scope=../bad").await.status, 400);
    let purge = http_post_json(
        addr,
        "/v1/memory/purge",
        Some(TEST_API_TOKEN),
        &json!({"scope": "inbox-memory"}),
    )
    .await;
    assert_eq!(purge.status, 200);
    assert_eq!(purge.json()["deleted"], 1);
    assert_eq!(
        http_get(addr, "/v1/memory?scope=inbox-memory").await.json()["entries"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let deleted = http_delete_json(
        addr,
        "/v1/agents/research",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(deleted.status, 200);
    assert_eq!(deleted.json()["deleted"], true);
    assert_eq!(
        http_delete_json(
            addr,
            "/v1/agents/research",
            Some(TEST_API_TOKEN),
            &json!({})
        )
        .await
        .status,
        404
    );

    let audit = http_get(addr, "/v1/audit?limit=100").await.json();
    let actions: Vec<String> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["action"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "agent_create",
        "agent_update",
        "agent_delete",
        "mention_route",
        "handoff_recorded",
    ] {
        assert!(
            actions.iter().any(|action| action == expected),
            "missing audit action {expected}: {actions:?}"
        );
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_triggers_endpoint_exposes_bounded_source_and_state_status() {
    let tmp = TempDir::new("triggers_status");
    let mut config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    let rules_path = tmp.path().join("triggers.json");
    let state_path = tmp.path().join("triggers-state.json");
    fs::write(
        &rules_path,
        r#"{
  "rules": [
    {"kind":"issue_ready","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":2},
    {"kind":"email_received","agent":"inbox-assistant","role":"ops","allowed_action":"run_task","max_retries":0,"max_dispatches":2}
  ],
  "sources": {"email": {"path": "fixtures/email.json"}}
}"#,
    )
    .unwrap();
    fs::write(
        &state_path,
        r#"{
  "seen": ["issue_ready:example/repo:1", "email_received:msg-1"],
  "queue": [{"dedup_key":"email_received:msg-1","kind":"email_received","source":"email","repo":"email","target":7,"resource":"msg-1","agent":"inbox-assistant","role":"ops","allowed_action":"run_task"}],
  "retries": {},
  "dispatches": {"EmailReceived:email:7": 1},
  "audit": [],
  "dropped_overflow": 2,
  "observed": {"web_watch:https://example.com/feed": "hash"}
}"#,
    )
    .unwrap();
    config.triggers_rules_path = rules_path;
    config.triggers_state_path = state_path;
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let response = http_get(addr, "/v1/triggers").await;
    assert_eq!(response.status, 200, "{}", response.text());
    assert_eq!(response.header("content-type"), Some("application/json"));
    let body = response.json();
    assert_eq!(
        keys(&body),
        expected_keys(&[
            "schema_version",
            "generated_at",
            "rules_path",
            "state_path",
            "sources",
            "queue_len",
            "seen_count",
            "audit_len",
            "dropped_overflow",
            "observed_count"
        ])
    );
    assert_eq!(body["schema_version"], 1);
    let sources = body["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 5);
    let email = sources
        .iter()
        .find(|entry| entry["source"] == "email")
        .unwrap();
    assert_eq!(email["configured"], true);
    assert_eq!(email["rules"], 1);
    let github = sources
        .iter()
        .find(|entry| entry["source"] == "github")
        .unwrap();
    assert_eq!(github["configured"], true);
    assert_eq!(github["rules"], 1);
    let local = sources
        .iter()
        .find(|entry| entry["source"] == "local_files")
        .unwrap();
    assert_eq!(local["configured"], false);
    assert_eq!(body["queue_len"], 1);
    assert_eq!(body["seen_count"], 2);
    assert_eq!(body["audit_len"], 0);
    assert_eq!(body["dropped_overflow"], 2);
    assert_eq!(body["observed_count"], 1);
    assert!(
        !body.to_string().contains("inbox-assistant"),
        "status must not leak rule internals: {body}"
    );

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_browser_workspace_isolates_profiles_enforces_permissions_takeover_and_sse() {
    let tmp = TempDir::new("browser");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.browser_profiles_dir = tmp.path().join("browser-profiles");
    config.browser_network_policy_path = tmp.path().join("browser-network.json");
    config.browser_backend_preference = tacet_daemon::BrowserBackendPreference::Simulated;
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let empty = http_get(addr, "/v1/browser/sessions").await;
    assert_eq!(empty.status, 200);
    let empty_body = empty.json();
    assert_eq!(empty_body["schema_version"], API_SCHEMA_VERSION);
    assert_eq!(empty_body["sessions"], json!([]));

    let unauthorized = http_post_json(
        addr,
        "/v1/browser/sessions",
        None,
        &json!({"agent": "research"}),
    )
    .await;
    assert_eq!(unauthorized.status, 401);

    let created = http_post_json(
        addr,
        "/v1/browser/sessions",
        Some(TEST_API_TOKEN),
        &json!({"agent": "research"}),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text());
    let created_body = created.json();
    let session = &created_body["session"];
    assert_eq!(session["agent"], "research");
    assert_eq!(session["control"], "agent");
    let tab_id = session["tabs"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(session["tabs"][0]["url"], "about:blank");
    assert_eq!(session["tabs"][0]["permitted"], false);
    assert!(session["preview"]["data_uri"]
        .as_str()
        .unwrap()
        .starts_with("data:image/svg+xml"));
    assert!(!created.text().contains("browser-profiles"));
    let profile_entries: Vec<_> = fs::read_dir(&config.browser_profiles_dir)
        .unwrap()
        .map(|entry| entry.unwrap())
        .collect();
    assert_eq!(profile_entries.len(), 1);
    assert_eq!(
        profile_entries[0].metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    let panel_cookie = paired_panel_cookie(addr).await;

    // Human-only browser controls must reject the static bearer token alone.
    let human_only_requests = vec![
        (
            format!("/v1/browser/sessions/research/tabs/{tab_id}/permission"),
            json!({"granted": true}),
        ),
        (
            "/v1/browser/sessions/research/takeover".to_string(),
            json!({}),
        ),
        (
            "/v1/browser/sessions/research/handback".to_string(),
            json!({}),
        ),
        (
            "/v1/browser/sessions/research/human-actions".to_string(),
            json!({"action": "navigate", "url": "https://example.org"}),
        ),
    ];
    for (path, body) in human_only_requests {
        let rejected = http_post_json(addr, &path, Some(TEST_API_TOKEN), &body).await;
        assert_eq!(
            rejected.status,
            401,
            "bearer-only must be rejected for {path}: {}",
            rejected.text()
        );
        let rejected_body = rejected.json();
        assert_eq!(rejected_body["error"]["code"], "unauthorized");
        assert!(rejected_body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("paired panel session cookie"));
    }
    let detail = http_get(addr, "/v1/browser/sessions/research").await.json();
    assert_eq!(detail["session"]["tabs"][0]["permitted"], false);
    assert_eq!(detail["session"]["control"], "agent");

    let mut stream = SseConnection::open(addr, "/v1/browser/sessions/research/events").await;
    let denied = http_post_json(
        addr,
        "/v1/browser/sessions/research/actions",
        Some(TEST_API_TOKEN),
        &json!({"action": "navigate", "url": "https://example.com"}),
    )
    .await;
    assert_eq!(denied.status, 403);
    assert_eq!(
        denied.json()["error"]["code"],
        "browser_tab_permission_required"
    );
    let detail = http_get(addr, "/v1/browser/sessions/research").await.json();
    assert_eq!(detail["session"]["tabs"][0]["url"], "about:blank");

    let granted = http_post_cookie_json(
        addr,
        &format!("/v1/browser/sessions/research/tabs/{tab_id}/permission"),
        &panel_cookie,
        &json!({"granted": true}),
    )
    .await;
    assert_eq!(granted.status, 200, "{}", granted.text());
    assert_eq!(granted.json()["session"]["tabs"][0]["permitted"], true);

    let navigated = http_post_json(
        addr,
        "/v1/browser/sessions/research/actions",
        Some(TEST_API_TOKEN),
        &json!({"action": "navigate", "url": "https://example.com"}),
    )
    .await;
    assert_eq!(navigated.status, 200, "{}", navigated.text());
    let navigated_body = navigated.json();
    assert_eq!(navigated_body["ok"], true);
    assert_eq!(navigated_body["action"], "navigate");
    assert_eq!(
        navigated_body["session"]["tabs"][0]["url"],
        "https://example.com/"
    );
    assert!(
        navigated_body["session"]["preview"]["data_uri"]
            .as_str()
            .unwrap()
            .len()
            <= MAX_PREVIEW_FRAME_BYTES
    );

    let events = collect_sse_until(&mut stream, |events| {
        events
            .iter()
            .any(|event| event["type"] == "browser_state_changed")
            && events.iter().any(|event| event["type"] == "browser_frame")
    })
    .await;
    for event in &events {
        assert_eq!(event["session_id"], "browser:research");
        assert_eq!(event["agent"], "research");
    }
    let frame_event = events
        .iter()
        .find(|event| event["type"] == "browser_frame")
        .unwrap();
    assert!(frame_event["frame_data"]
        .as_str()
        .unwrap()
        .starts_with("data:image/svg+xml"));
    assert!(!events
        .iter()
        .any(|event| event.to_string().contains("browser-profiles")));

    let blocked_url = http_post_json(
        addr,
        "/v1/browser/sessions/research/actions",
        Some(TEST_API_TOKEN),
        &json!({"action": "navigate", "url": "file:///etc/passwd"}),
    )
    .await;
    assert_eq!(blocked_url.status, 403);
    assert_eq!(
        blocked_url.json()["error"]["code"],
        "browser_network_denied"
    );

    let taken = http_post_cookie_json(
        addr,
        "/v1/browser/sessions/research/takeover",
        &panel_cookie,
        &json!({}),
    )
    .await;
    assert_eq!(taken.status, 200, "{}", taken.text());
    assert_eq!(taken.json()["control"], "human");
    let locked = http_post_json(
        addr,
        "/v1/browser/sessions/research/actions",
        Some(TEST_API_TOKEN),
        &json!({"action": "screenshot"}),
    )
    .await;
    assert_eq!(locked.status, 409);
    assert_eq!(
        locked.json()["error"]["code"],
        "browser_human_takeover_active"
    );
    let human_nav = http_post_cookie_json(
        addr,
        "/v1/browser/sessions/research/human-actions",
        &panel_cookie,
        &json!({"action": "navigate", "url": "https://example.org"}),
    )
    .await;
    assert_eq!(human_nav.status, 200, "{}", human_nav.text());
    assert_eq!(
        human_nav.json()["session"]["tabs"][0]["url"],
        "https://example.org/"
    );

    let handed = http_post_cookie_json(
        addr,
        "/v1/browser/sessions/research/handback",
        &panel_cookie,
        &json!({}),
    )
    .await;
    assert_eq!(handed.status, 200, "{}", handed.text());
    assert_eq!(handed.json()["control"], "agent");
    let screenshot = http_post_json(
        addr,
        "/v1/browser/sessions/research/actions",
        Some(TEST_API_TOKEN),
        &json!({"action": "screenshot"}),
    )
    .await;
    assert_eq!(screenshot.status, 200, "{}", screenshot.text());
    assert!(screenshot.json()["session"]["preview"]["data_uri"]
        .as_str()
        .unwrap()
        .starts_with("data:image/svg+xml"));

    let revoked = http_post_cookie_json(
        addr,
        &format!("/v1/browser/sessions/research/tabs/{tab_id}/permission"),
        &panel_cookie,
        &json!({"granted": false}),
    )
    .await;
    assert_eq!(revoked.status, 200);
    let denied_again = http_post_json(
        addr,
        "/v1/browser/sessions/research/actions",
        Some(TEST_API_TOKEN),
        &json!({"action": "click", "selector": "#submit"}),
    )
    .await;
    assert_eq!(denied_again.status, 403);
    assert_eq!(
        denied_again.json()["error"]["code"],
        "browser_tab_permission_required"
    );

    let torn = http_post_json(
        addr,
        "/v1/browser/sessions/research/teardown",
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(torn.status, 200, "{}", torn.text());
    assert_eq!(torn.json()["profile_removed"], true);
    assert!(
        http_get(addr, "/v1/browser/sessions/research").await.json()["error"]["code"]
            == "browser_session_not_found"
    );
    assert_eq!(
        fs::read_dir(&config.browser_profiles_dir).unwrap().count(),
        0
    );
    drop(stream);

    let audit = http_get(addr, "/v1/audit?limit=100").await.json();
    let audit_text = audit.to_string();
    for action in [
        "browser_session_started",
        "browser_tab_permission_granted",
        "browser_action_allowed",
        "browser_action_denied",
        "browser_human_takeover",
        "browser_human_action",
        "browser_agent_control_resumed",
        "browser_tab_permission_revoked",
        "browser_session_torn_down",
    ] {
        assert!(
            audit["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["action"] == action),
            "missing audit action {action}: {audit}"
        );
    }
    assert!(!audit_text.contains("example.com"));
    assert!(!audit_text.contains("example.org"));

    let ops = http_post_json(
        addr,
        "/v1/browser/sessions",
        Some(TEST_API_TOKEN),
        &json!({"agent": "ops"}),
    )
    .await;
    assert_eq!(ops.status, 201);
    assert_eq!(
        fs::read_dir(&config.browser_profiles_dir).unwrap().count(),
        1
    );
    let stop = http_post_json(
        addr,
        "/v1/emergency-stop",
        Some(TEST_API_TOKEN),
        &json!({"source": "api"}),
    )
    .await;
    assert_eq!(stop.status, 200, "{}", stop.text());
    assert_eq!(
        http_get(addr, "/v1/browser/sessions").await.json()["sessions"],
        json!([])
    );
    assert_eq!(
        fs::read_dir(&config.browser_profiles_dir).unwrap().count(),
        0
    );
    let reset = http_post_json(
        addr,
        "/v1/emergency-stop/reset",
        Some(TEST_API_TOKEN),
        &json!({"source": "api"}),
    )
    .await;
    assert_eq!(reset.status, 200);

    let missing_stream = http_get(addr, "/v1/browser/sessions/missing/events").await;
    assert_eq!(missing_stream.status, 404);
    assert_eq!(
        missing_stream.json()["error"]["code"],
        "browser_session_not_found"
    );

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_settings_driver_put_validates_auth_and_updates_atomically() {
    let tmp = TempDir::new("settings_driver");
    let config = auth_config(&tmp, EngineConfig::default());
    let drivers_path = config.drivers_config_path.clone();
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    // Non-PUT method is refused with 405.
    let get_resp = http_get(addr, "/v1/settings/driver").await;
    assert_eq!(get_resp.status, 405);

    // Unauthenticated PUT is refused.
    let unauth = http_put_json(
        addr,
        "/v1/settings/driver",
        None,
        &json!({"driver": "claude"}),
    )
    .await;
    assert_eq!(unauth.status, 401);

    // Unknown driver is refused.
    let unknown = http_put_json(
        addr,
        "/v1/settings/driver",
        Some(TEST_API_TOKEN),
        &json!({"driver": "unknown-cli"}),
    )
    .await;
    assert_eq!(unknown.status, 400);
    assert_eq!(unknown.json()["error"]["code"], "invalid_driver");

    // Unsafe or oversized model override is refused.
    let bad_model = http_put_json(
        addr,
        "/v1/settings/driver",
        Some(TEST_API_TOKEN),
        &json!({"driver": "claude", "model": "bad; rm -rf /"}),
    )
    .await;
    assert_eq!(bad_model.status, 400);
    assert_eq!(bad_model.json()["error"]["code"], "invalid_model");

    let long_model = "a".repeat(129);
    let too_long = http_put_json(
        addr,
        "/v1/settings/driver",
        Some(TEST_API_TOKEN),
        &json!({"driver": "claude", "model": long_model}),
    )
    .await;
    assert_eq!(too_long.status, 400);
    assert_eq!(too_long.json()["error"]["code"], "invalid_model");

    // Valid Bearer update succeeds and reflects in GET /v1/settings & GET /v1/drivers.
    let updated = http_put_json(
        addr,
        "/v1/settings/driver",
        Some(TEST_API_TOKEN),
        &json!({"driver": "CLAUDE", "model": "claude-sonnet-4-5"}),
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.text());
    assert_eq!(updated.json()["driver"]["active"], "claude");
    assert_eq!(updated.json()["driver"]["model"], "claude-sonnet-4-5");
    assert_eq!(updated.json()["driver"]["reason"], "settings_selection");
    assert_eq!(updated.json()["restart_required"], false);

    let persisted: Value =
        serde_json::from_str(&fs::read_to_string(&drivers_path).unwrap()).unwrap();
    assert_eq!(persisted["active"], "tacet-settings-selected");
    assert_eq!(
        persisted["profiles"]["tacet-settings-selected"]["kind"],
        "claude"
    );
    assert_eq!(
        persisted["profiles"]["tacet-settings-selected"]["model"],
        "claude-sonnet-4-5"
    );

    let settings = http_get(addr, "/v1/settings").await;
    assert_eq!(settings.status, 200);
    assert_eq!(settings.json()["driver"]["active"], "claude");
    assert_eq!(settings.json()["driver"]["model"], "claude-sonnet-4-5");
    assert_eq!(settings.json()["driver"]["reason"], "settings_selection");

    let drivers = http_get(addr, "/v1/drivers").await;
    assert_eq!(drivers.status, 200);
    let list = drivers.json()["drivers"].as_array().unwrap().clone();
    assert_eq!(
        list.iter().find(|d| d["kind"] == "claude").unwrap()["configured"],
        true
    );
    assert_eq!(
        list.iter().find(|d| d["kind"] == "codex").unwrap()["configured"],
        false
    );

    // Paired session cookie can also update the driver and clear model override.
    let cookie = paired_panel_cookie(addr).await;
    let body = r#"{"driver":"agy","model":null}"#;
    let raw = format!(
        "PUT /v1/settings/driver HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let paired_update = send_raw_http(addr, raw.as_bytes()).await.unwrap();
    assert_eq!(paired_update.status, 200, "{}", paired_update.text());
    assert_eq!(paired_update.json()["driver"]["active"], "agy");
    assert!(paired_update.json()["driver"]["model"].is_null());

    // Audit trail records the updates without secrets.
    let audit = http_get(addr, "/v1/audit?limit=10").await;
    assert_eq!(audit.status, 200);
    let events = audit.json()["events"].as_array().unwrap().clone();
    assert!(events
        .iter()
        .any(|ev| ev["action"] == "settings.driver.updated"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_settings_driver_default_model_round_trip_and_driver_metadata() {
    let tmp = TempDir::new("settings_driver_default_model");
    let config = auth_config(&tmp, EngineConfig::default());
    let drivers_path = config.drivers_config_path.clone();
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let drivers = http_get(addr, "/v1/drivers").await;
    assert_eq!(drivers.status, 200);
    let list = drivers.json()["drivers"].as_array().unwrap().clone();
    for entry in &list {
        let models = entry["models"]
            .as_array()
            .unwrap_or_else(|| panic!("missing models array for {entry}"));
        assert!(!models.is_empty(), "empty models for {entry}");
        assert!(
            matches!(
                entry["models_source"].as_str(),
                Some("detected" | "fallback")
            ),
            "unexpected models_source for {entry}"
        );
        assert!(entry.get("default_model").is_some());
    }
    assert!(list.iter().all(|entry| entry["default_model"].is_null()));

    let get_resp = http_get(addr, "/v1/settings/drivers/claude/default-model").await;
    assert_eq!(get_resp.status, 405);

    let unauth = http_put_json(
        addr,
        "/v1/settings/drivers/claude/default-model",
        None,
        &json!({"model": "claude-sonnet"}),
    )
    .await;
    assert_eq!(unauth.status, 401);

    let unknown_driver = http_put_json(
        addr,
        "/v1/settings/drivers/unknown/default-model",
        Some(TEST_API_TOKEN),
        &json!({"model": "claude-sonnet"}),
    )
    .await;
    assert_eq!(unknown_driver.status, 400);
    assert_eq!(unknown_driver.json()["error"]["code"], "invalid_driver");

    let bad_model = http_put_json(
        addr,
        "/v1/settings/drivers/claude/default-model",
        Some(TEST_API_TOKEN),
        &json!({"model": "bad; rm -rf /"}),
    )
    .await;
    assert_eq!(bad_model.status, 400);
    assert_eq!(bad_model.json()["error"]["code"], "invalid_model");

    let saved = http_put_json(
        addr,
        "/v1/settings/drivers/claude/default-model",
        Some(TEST_API_TOKEN),
        &json!({"model": " claude-sonnet "}),
    )
    .await;
    assert_eq!(saved.status, 200, "{}", saved.text());
    assert_eq!(saved.json()["driver"], "claude");
    assert_eq!(saved.json()["default_model"], "claude-sonnet");

    let persisted: Value =
        serde_json::from_str(&fs::read_to_string(&drivers_path).unwrap()).unwrap();
    assert_eq!(persisted["default_models"]["claude"], "claude-sonnet");

    let drivers = http_get(addr, "/v1/drivers").await.json();
    let claude = drivers["drivers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["kind"] == "claude")
        .unwrap()
        .clone();
    assert_eq!(claude["default_model"], "claude-sonnet");

    // Selecting a driver without an explicit model inherits its provider default.
    let switched = http_put_json(
        addr,
        "/v1/settings/driver",
        Some(TEST_API_TOKEN),
        &json!({"driver": "claude", "model": null}),
    )
    .await;
    assert_eq!(switched.status, 200, "{}", switched.text());
    assert_eq!(switched.json()["driver"]["model"], "claude-sonnet");

    // Clearing the default model returns the provider to automatic mode.
    let cleared = http_put_json(
        addr,
        "/v1/settings/drivers/claude/default-model",
        Some(TEST_API_TOKEN),
        &json!({"model": null}),
    )
    .await;
    assert_eq!(cleared.status, 200, "{}", cleared.text());
    assert!(cleared.json()["default_model"].is_null());
    let persisted: Value =
        serde_json::from_str(&fs::read_to_string(&drivers_path).unwrap()).unwrap();
    assert!(persisted
        .get("default_models")
        .and_then(|map| map.get("claude"))
        .is_none());

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_settings_driver_default_model_preserves_active_named_profile() {
    let tmp = TempDir::new("settings_driver_default_model_named_profile");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.active_driver = Some("claude-main".to_string());
    config.active_model = Some("claude-haiku".to_string());
    config.active_driver_reason = Some("profile".to_string());
    let drivers_path = config.drivers_config_path.clone();
    fs::write(
        &drivers_path,
        r#"{"active":"claude-main","profiles":{"claude-main":{"kind":"claude","executable":"custom-claude","model":"claude-haiku","extra_args":["--flag"],"env":{"CUSTOM_ENV":"1"},"transport":"cli"}}}"#,
    )
    .unwrap();
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_dynamic_driver_switching();
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let saved = http_put_json(
        addr,
        "/v1/settings/drivers/claude/default-model",
        Some(TEST_API_TOKEN),
        &json!({"model": "claude-sonnet"}),
    )
    .await;
    assert_eq!(saved.status, 200, "{}", saved.text());

    let persisted: Value =
        serde_json::from_str(&fs::read_to_string(&drivers_path).unwrap()).unwrap();
    assert_eq!(persisted["active"], "claude-main");
    assert_eq!(
        persisted["profiles"]["claude-main"]["model"], "claude-haiku",
        "explicit named-profile model must be preserved"
    );
    assert_eq!(
        persisted["profiles"]["claude-main"]["executable"],
        "custom-claude"
    );
    assert_eq!(
        persisted["profiles"]["claude-main"]["extra_args"][0],
        "--flag"
    );
    assert_eq!(
        persisted["profiles"]["claude-main"]["env"]["CUSTOM_ENV"],
        "1"
    );
    assert_eq!(persisted["profiles"]["claude-main"]["transport"], "cli");
    assert_eq!(persisted["default_models"]["claude"], "claude-sonnet");

    let settings = http_get(addr, "/v1/settings").await;
    assert_eq!(settings.status, 200);
    assert_eq!(settings.json()["driver"]["active"], "claude-main");
    assert_eq!(settings.json()["driver"]["model"], "claude-haiku");
    assert_eq!(settings.json()["driver"]["reason"], "profile");

    let cleared = http_put_json(
        addr,
        "/v1/settings/drivers/claude/default-model",
        Some(TEST_API_TOKEN),
        &json!({"model": null}),
    )
    .await;
    assert_eq!(cleared.status, 200, "{}", cleared.text());
    assert_eq!(cleared.json()["default_model"], Value::Null);
    let persisted: Value =
        serde_json::from_str(&fs::read_to_string(&drivers_path).unwrap()).unwrap();
    assert_eq!(
        persisted["profiles"]["claude-main"]["model"],
        "claude-haiku"
    );
    let settings = http_get(addr, "/v1/settings").await;
    assert_eq!(settings.status, 200);
    assert_eq!(settings.json()["driver"]["active"], "claude-main");
    assert_eq!(settings.json()["driver"]["model"], "claude-haiku");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_settings_driver_default_model_applies_to_named_profile_without_model() {
    let tmp = TempDir::new("settings_driver_default_model_inherited_profile");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.active_driver = Some("claude-main".to_string());
    config.active_driver_reason = Some("profile".to_string());
    let drivers_path = config.drivers_config_path.clone();
    fs::write(
        &drivers_path,
        r#"{"active":"claude-main","profiles":{"claude-main":{"kind":"claude","executable":"custom-claude","transport":"cli"}}}"#,
    )
    .unwrap();
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_dynamic_driver_switching();
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let saved = http_put_json(
        addr,
        "/v1/settings/drivers/claude/default-model",
        Some(TEST_API_TOKEN),
        &json!({"model": "claude-sonnet"}),
    )
    .await;
    assert_eq!(saved.status, 200, "{}", saved.text());
    let settings = http_get(addr, "/v1/settings").await;
    assert_eq!(settings.json()["driver"]["model"], "claude-sonnet");

    let cleared = http_put_json(
        addr,
        "/v1/settings/drivers/claude/default-model",
        Some(TEST_API_TOKEN),
        &json!({"model": null}),
    )
    .await;
    assert_eq!(cleared.status, 200, "{}", cleared.text());
    let settings = http_get(addr, "/v1/settings").await;
    assert!(settings.json()["driver"]["model"].is_null());

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_settings_driver_put_failed_switch_preserves_persisted_selection() {
    struct ApiKeyEnvGuard(Option<std::ffi::OsString>);

    impl Drop for ApiKeyEnvGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("TACET_API_KEY", value),
                None => std::env::remove_var("TACET_API_KEY"),
            }
        }
    }

    let previous_api_key = std::env::var_os("TACET_API_KEY");
    std::env::remove_var("TACET_API_KEY");
    let _guard = ApiKeyEnvGuard(previous_api_key);

    let tmp = TempDir::new("settings_driver_failed_switch");
    let config = auth_config(&tmp, EngineConfig::default());
    let drivers_path = config.drivers_config_path.clone();
    let original = r#"{"profiles":{"claude-main":{"kind":"claude"}}}"#;
    fs::write(&drivers_path, original).unwrap();
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_dynamic_driver_switching();
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let failed = http_put_json(
        addr,
        "/v1/settings/driver",
        Some(TEST_API_TOKEN),
        &json!({"driver": "api"}),
    )
    .await;
    assert_eq!(failed.status, 500, "{}", failed.text());
    assert_eq!(failed.json()["error"]["code"], "driver_switch_failed");
    assert_eq!(fs::read_to_string(&drivers_path).unwrap(), original);

    let settings = http_get(addr, "/v1/settings").await;
    assert_eq!(settings.status, 200);
    assert!(settings.json()["driver"]["active"].is_null());

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_settings_driver_put_preserves_env_override_at_runtime() {
    let tmp = TempDir::new("settings_driver_env_override");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.active_driver = Some("codex".to_string());
    config.active_model = Some("gpt-5".to_string());
    config.active_driver_reason = Some("env_override".to_string());
    let drivers_path = config.drivers_config_path.clone();
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_dynamic_driver_switching();
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let updated = http_put_json(
        addr,
        "/v1/settings/driver",
        Some(TEST_API_TOKEN),
        &json!({"driver": "claude", "model": "claude-sonnet-4-5"}),
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.text());
    assert_eq!(updated.json()["driver"]["active"], "codex");
    assert_eq!(updated.json()["driver"]["model"], "gpt-5");
    assert_eq!(updated.json()["driver"]["reason"], "env_override");
    assert_eq!(updated.json()["restart_required"], false);

    // Preference is still persisted to disk for when TACET_DRIVER is unset.
    let persisted: Value =
        serde_json::from_str(&fs::read_to_string(&drivers_path).unwrap()).unwrap();
    assert_eq!(persisted["active"], "tacet-settings-selected");
    assert_eq!(
        persisted["profiles"]["tacet-settings-selected"]["kind"],
        "claude"
    );
    assert_eq!(
        persisted["profiles"]["tacet-settings-selected"]["model"],
        "claude-sonnet-4-5"
    );

    // Live daemon remains overridden by the environment.
    let settings = http_get(addr, "/v1/settings").await;
    assert_eq!(settings.status, 200);
    assert_eq!(settings.json()["driver"]["active"], "codex");
    assert_eq!(settings.json()["driver"]["model"], "gpt-5");
    assert_eq!(settings.json()["driver"]["reason"], "env_override");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn http_turn_attachments_validate_bounds_types_filenames_and_redact_secrets() {
    let tmp = TempDir::new("turn_attachments");
    let config = auth_config(&tmp, EngineConfig::default());
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&prompts)));
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let session_id = "attach-session";

    // 1. Valid text attachment + image metadata summary (with secret redaction).
    let synthetic_secret = ["sk", "1234567890abcdef1234567890abcdef"].join("-");
    let ok_resp = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({
            "prompt": "Summarize these files",
            "attachments": [
                {
                    "name": "notes.md",
                    "mime_type": "text/markdown; charset=utf-8",
                    "text": format!("# Summary\nAPI_KEY={synthetic_secret}\nAll clear.")
                },
                {
                    "name": "diagram.png",
                    "mime_type": "image/png",
                    "size_bytes": 4096
                }
            ]
        }),
    )
    .await;
    assert_eq!(ok_resp.status, 200, "{}", ok_resp.text());
    let recorded = prompts
        .lock()
        .unwrap()
        .iter()
        .map(|(prompt, _)| prompt.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        recorded.contains("[Attached file: notes.md (text/markdown"),
        "{recorded}"
    );
    assert!(recorded.contains("All clear."), "{recorded}");
    assert!(
        !recorded.contains(&synthetic_secret),
        "secret leaked: {recorded}"
    );
    assert!(
        recorded.contains("[Attached image: diagram.png (image/png, 4096 bytes)"),
        "{recorded}"
    );

    // 2. Oversized single attachment rejected with 413.
    let huge_text = "x".repeat(16 * 1024 + 1);
    let oversized = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({
            "prompt": "Read this",
            "attachments": [{
                "name": "big.txt",
                "mime_type": "text/plain",
                "text": huge_text
            }]
        }),
    )
    .await;
    assert_eq!(oversized.status, 413, "{}", oversized.text());
    assert_eq!(oversized.json()["error"]["code"], "attachment_too_large");

    // 3. Traversal filename rejected with 400.
    for bad_name in ["../etc/passwd", "sub/file.txt", "a\\b.txt", "..", ""] {
        let bad = http_post_json(
            addr,
            &format!("/v1/sessions/{session_id}/turns"),
            Some(TEST_API_TOKEN),
            &json!({
                "prompt": "Read this",
                "attachments": [{
                    "name": bad_name,
                    "mime_type": "text/plain",
                    "text": "hello"
                }]
            }),
        )
        .await;
        assert_eq!(bad.status, 400, "bad_name={bad_name}: {}", bad.text());
        assert_eq!(bad.json()["error"]["code"], "invalid_attachment_name");
    }

    // 4. Too many attachments rejected with 400.
    let five: Vec<_> = (0..5)
        .map(|i| json!({ "name": format!("f{i}.txt"), "mime_type": "text/plain", "text": "ok" }))
        .collect();
    let too_many = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({ "prompt": "Too many", "attachments": five }),
    )
    .await;
    assert_eq!(too_many.status, 400, "{}", too_many.text());
    assert_eq!(too_many.json()["error"]["code"], "too_many_attachments");

    // 5. Disallowed MIME type rejected with 400.
    let bad_mime = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({
            "prompt": "Run this",
            "attachments": [{
                "name": "payload.exe",
                "mime_type": "application/x-msdownload",
                "size_bytes": 128
            }]
        }),
    )
    .await;
    assert_eq!(bad_mime.status, 400, "{}", bad_mime.text());
    assert_eq!(
        bad_mime.json()["error"]["code"],
        "unsupported_attachment_type"
    );

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

struct StreamingProvider {
    chunks: Vec<&'static str>,
}

impl LlmProvider for StreamingProvider {
    fn complete<'a>(
        &'a self,
        _history: &'a SessionHistory,
        _current_user_input: &'a str,
        _scratchpad: &'a TurnScratchpad,
        _tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        let answer = self.chunks.concat();
        Box::pin(async move {
            Ok(final_response(
                &answer,
                TokenUsage {
                    prompt_tokens: 4,
                    completion_tokens: 3,
                    cached_tokens: 0,
                },
            ))
        })
    }

    fn complete_streaming<'a>(
        &'a self,
        _history: &'a SessionHistory,
        _current_user_input: &'a str,
        _scratchpad: &'a TurnScratchpad,
        _tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
        on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        let chunks = self.chunks.clone();
        Box::pin(async move {
            let mut answer = String::new();
            let mut cb = on_delta;
            for chunk in chunks {
                if let Some(f) = cb.as_deref_mut() {
                    f(chunk);
                }
                answer.push_str(chunk);
            }
            Ok(final_response(
                &answer,
                TokenUsage {
                    prompt_tokens: 4,
                    completion_tokens: 3,
                    cached_tokens: 0,
                },
            ))
        })
    }
}

#[tokio::test]
async fn http_sse_streams_answer_delta_without_persisting_partials() {
    let dir = TempDir::new("sse-answer-delta");
    let mut config = base_config(&dir, EngineConfig::default(), Duration::from_secs(2));
    config.api_token = Some(ApiToken::new(TEST_API_TOKEN).unwrap());
    let provider = StreamingProvider {
        chunks: vec!["Hel", "lo ", "world"],
    };
    let daemon = Daemon::new(config.clone(), provider);
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let mut sse = SseConnection::open(addr, "/v1/events").await;
    assert_eq!(sse.status, 200);
    sse.read_handshake().await;

    let created = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_API_TOKEN),
        &json!({"title": "Stream test"}),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text());
    let session_id = created.json()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let turn_res = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_API_TOKEN),
        &json!({"prompt": "Say hello"}),
    )
    .await;
    assert_eq!(turn_res.status, 200, "{}", turn_res.text());
    let turn_json = turn_res.json();
    assert_eq!(turn_json["answer"], "Hello world");
    let returned_events = turn_json["events"].as_array().unwrap();
    assert!(
        !returned_events
            .iter()
            .any(|event| event["type"] == "answer_delta"),
        "answer_delta must not be recorded in returned turn events"
    );

    let events = collect_sse_until(&mut sse, |events| {
        events
            .iter()
            .any(|event| event["type"] == "turn_completed" && event["session_id"] == session_id)
    })
    .await;
    let deltas: Vec<&str> = events
        .iter()
        .filter(|event| event["session_id"] == session_id && event["type"] == "answer_delta")
        .filter_map(|event| event["delta"].as_str())
        .collect();
    assert_eq!(deltas, vec!["Hel", "lo ", "world"]);
    assert!(events.iter().any(|event| {
        event["session_id"] == session_id
            && event["type"] == "turn_completed"
            && event["final_answer"] == "Hello world"
    }));

    let detail = http_get(addr, &format!("/v1/sessions/{session_id}")).await;
    assert_eq!(detail.status, 200, "{}", detail.text());
    let messages = detail.json()["messages"].as_array().unwrap().clone();
    let assistant_msgs: Vec<&Value> = messages
        .iter()
        .filter(|msg| msg["role"] == "assistant")
        .collect();
    assert_eq!(assistant_msgs.len(), 1);
    assert_eq!(assistant_msgs[0]["content"], "Hello world");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_drivers_reports_configured_active_transport_and_exhausted_quota() {
    let tmp = TempDir::new("drivers_real_status");
    let drivers_path = tmp.path().join("drivers.json");
    fs::write(
        &drivers_path,
        r#"{
            "profiles": {
                "claude-main": { "kind": "claude", "transport": "acp" },
                "codex-backup": { "kind": "codex", "transport": "cli" }
            }
        }"#,
    )
    .unwrap();
    let driver_state = tacet_daemon::SharedDriverState::from_config_path(&drivers_path);
    driver_state.set_active(
        "claude-main",
        tacet_drivers::DriverKind::Claude,
        tacet_drivers::DriverTransport::Acp,
    );
    driver_state.record_error(
        "claude-main",
        tacet_drivers::DriverKind::Claude,
        &tacet_drivers::DriverError::QuotaExhausted {
            reset_at: Some("2026-12-25T12:00:00Z".to_string()),
            message: "usage limit reached".to_string(),
        },
    );

    let config = auth_config(&tmp, EngineConfig::default());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_driver_state(driver_state);
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let drivers = http_get(addr, "/v1/drivers").await;
    assert_eq!(drivers.status, 200);
    let body = drivers.json();
    let list = body["drivers"].as_array().unwrap();

    let claude = list.iter().find(|entry| entry["kind"] == "claude").unwrap();
    assert_eq!(claude["configured"], true);
    assert_eq!(claude["active"], true);
    assert_eq!(claude["transport"], "acp");
    assert_eq!(claude["quota"]["status"], "exhausted");
    assert_eq!(claude["quota"]["resets_at"], "2026-12-25T12:00:00Z");
    assert_eq!(claude["quota"]["message"], "usage limit reached");

    let codex = list.iter().find(|entry| entry["kind"] == "codex").unwrap();
    assert_eq!(codex["configured"], true);
    assert_eq!(codex["active"], false);
    assert_eq!(codex["transport"], "cli");
    assert_eq!(codex["quota"]["status"], "available");

    let agy = list.iter().find(|entry| entry["kind"] == "agy").unwrap();
    assert_eq!(agy["configured"], false);
    assert_eq!(agy["active"], false);
    assert_eq!(agy["quota"]["status"], "unknown");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn http_sessions_rename_delete_auth_audit_and_active_turn_refusal() {
    let dir = TempDir::new("session-rename-delete");
    let mut config = base_config(&dir, EngineConfig::default(), Duration::from_secs(2));
    config.api_token = Some(ApiToken::new(TEST_API_TOKEN).unwrap());
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let provider = StubProvider::slow(started_tx, Arc::clone(&release));
    let daemon = Daemon::new(config.clone(), provider);
    let (addr, shutdown_tx, handle) = start_api_daemon(config.clone(), daemon).await;

    let created = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_API_TOKEN),
        &json!({"title": "Initial"}),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text());
    let session_id = created.json()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Unauthenticated PATCH and DELETE must be rejected.
    let unauth_patch = http_patch_json(
        addr,
        &format!("/v1/sessions/{session_id}"),
        None,
        &json!({"title": "Nope"}),
    )
    .await;
    assert_eq!(unauth_patch.status, 401);
    let unauth_delete = http_delete_json(
        addr,
        &format!("/v1/sessions/{session_id}"),
        None,
        &json!({}),
    )
    .await;
    assert_eq!(unauth_delete.status, 401);

    // Validation errors on PATCH.
    let empty_title = http_patch_json(
        addr,
        &format!("/v1/sessions/{session_id}"),
        Some(TEST_API_TOKEN),
        &json!({"title": "   "}),
    )
    .await;
    assert_eq!(empty_title.status, 400);
    let ctrl_title = http_patch_json(
        addr,
        &format!("/v1/sessions/{session_id}"),
        Some(TEST_API_TOKEN),
        &json!({"title": "bad\ntitle"}),
    )
    .await;
    assert_eq!(ctrl_title.status, 400);
    let long_title = http_patch_json(
        addr,
        &format!("/v1/sessions/{session_id}"),
        Some(TEST_API_TOKEN),
        &json!({"title": "x".repeat(300)}),
    )
    .await;
    assert_eq!(long_title.status, 413);
    let missing_patch = http_patch_json(
        addr,
        "/v1/sessions/does-not-exist",
        Some(TEST_API_TOKEN),
        &json!({"title": "Valid"}),
    )
    .await;
    assert_eq!(missing_patch.status, 404);

    // Valid rename updates both list and detail responses.
    let renamed = http_patch_json(
        addr,
        &format!("/v1/sessions/{session_id}"),
        Some(TEST_API_TOKEN),
        &json!({"title": "Renamed session"}),
    )
    .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text());
    assert_eq!(renamed.json()["session"]["title"], "Renamed session");
    let detail = http_get(addr, &format!("/v1/sessions/{session_id}")).await;
    assert_eq!(detail.status, 200);
    assert_eq!(detail.json()["session"]["title"], "Renamed session");
    let list = http_get(addr, "/v1/sessions").await;
    assert_eq!(list.status, 200);
    assert!(list.json()["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == session_id && s["title"] == "Renamed session"));

    // Start a slow turn and verify DELETE refuses with 409 while active.
    let turn_session = session_id.clone();
    let turn_task = tokio::spawn(async move {
        http_post_json(
            addr,
            &format!("/v1/sessions/{turn_session}/turns"),
            Some(TEST_API_TOKEN),
            &json!({"prompt": "slow work"}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
        .await
        .expect("slow turn started")
        .unwrap();

    let conflict_delete = http_delete_json(
        addr,
        &format!("/v1/sessions/{session_id}"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(conflict_delete.status, 409, "{}", conflict_delete.text());
    assert_eq!(conflict_delete.json()["error"]["code"], "session_active");

    release.notify_waiters();
    let turn_done = turn_task.await.unwrap();
    assert_eq!(turn_done.status, 200, "{}", turn_done.text());

    // Once idle, DELETE removes the session and cascades cleanly.
    let deleted = http_delete_json(
        addr,
        &format!("/v1/sessions/{session_id}"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(deleted.status, 200, "{}", deleted.text());
    assert_eq!(deleted.json()["deleted"], true);
    assert_eq!(
        http_get(addr, &format!("/v1/sessions/{session_id}"))
            .await
            .status,
        404
    );
    let delete_again = http_delete_json(
        addr,
        &format!("/v1/sessions/{session_id}"),
        Some(TEST_API_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(delete_again.status, 404);

    // Audit trail captures rename and delete actions.
    let audit = http_get(addr, "/v1/audit?limit=20").await;
    assert_eq!(audit.status, 200);
    let audit_json = audit.json();
    let actions: Vec<&str> = audit_json["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(actions.contains(&"session_rename"), "actions: {actions:?}");
    assert!(actions.contains(&"session_delete"), "actions: {actions:?}");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_acp_permission_gate_slot_bridges_approvals_with_default_deny() {
    use tacet_core::permissions::{ToolPermissionDecision, ToolPermissionGate};

    let tmp = TempDir::new("acp_permission_gate");
    let mut config = auth_config(&tmp, EngineConfig::default());
    config.approval_timeout = Some(Duration::from_secs(5));
    let slot = tacet_daemon::DaemonPermissionGateSlot::new();

    // Before the daemon binds the slot, calls must be denied by default.
    let before_bind = slot.check("write_file", r#"{"path":"README.md"}"#).await;
    assert!(matches!(before_bind, ToolPermissionDecision::Deny(_)));

    let daemon = Daemon::new(
        config.clone(),
        StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
    )
    .with_permission_gate_slot(slot.clone());
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let slot_for_check = slot.clone();
    let check_task = tokio::spawn(async move {
        slot_for_check
            .check("write_file", r#"{"path":"notes.txt"}"#)
            .await
    });

    // Wait for the approval request to appear in GET /v1/approvals.
    let approval_id = {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let resp = http_get(addr, "/v1/approvals").await;
            if let Some(id) = resp.json()["approvals"]
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(|entry| entry["id"].as_str())
                .map(str::to_string)
            {
                break id;
            }
            assert!(Instant::now() < deadline, "timed out waiting for approval");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };

    let cookie = paired_panel_cookie(addr).await;
    let approve = http_post_cookie_json(
        addr,
        &format!("/v1/approvals/{approval_id}/approve"),
        &cookie,
        &json!({}),
    )
    .await;
    assert_eq!(approve.status, 200, "{}", approve.text());

    let decision = check_task.await.unwrap();
    assert_eq!(decision, ToolPermissionDecision::Allow);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}
