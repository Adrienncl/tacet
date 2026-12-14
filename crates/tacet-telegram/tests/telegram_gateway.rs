use std::collections::{HashMap, VecDeque};
use std::fs;
use std::future::Future;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tacet_core::engine::EngineConfig;
use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage};
use tacet_core::memory::{ConversationMessage, ConversationRole, SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_daemon::{Daemon, DaemonConfig};
use tacet_store::{MessageRole, Store};
use tacet_telegram::{
    safe_error_message, TelegramConfig, TelegramGateway, TelegramState, GENERIC_FAILURE_NOTICE,
    MAX_DAEMON_RESPONSE_BYTES, MAX_TELEGRAM_MESSAGE_UTF16_UNITS,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, Notify};

const TEST_TOKEN: &str = "100000:TEST_TELEGRAM_TOKEN_SENTINEL";
const OTHER_TOKEN: &str = "200000:OTHER_SENTINEL";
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
            "tacet_telegram_{label}_{}_{ts}_{seq}",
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

fn test_config(
    dir: &TempDir,
    api_base_url: String,
    daemon_socket: PathBuf,
    allowed: &str,
) -> TelegramConfig {
    TelegramConfig::from_raw(
        Some(TEST_TOKEN),
        Some(allowed),
        daemon_socket,
        api_base_url,
        dir.path().join("telegram-state.json"),
        Duration::from_secs(1),
        Duration::from_millis(5),
        Duration::from_secs(2),
    )
    .unwrap()
}

fn update(id: i64, user_id: i64, chat_id: i64, text: &str) -> Value {
    json!({
        "update_id": id,
        "message": {
            "message_id": id,
            "from": {"id": user_id, "is_bot": false, "first_name": "Test"},
            "chat": {"id": chat_id, "type": "private"},
            "date": 1,
            "text": text,
        }
    })
}

async fn wait_until<F: FnMut() -> bool>(mut condition: F, label: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if condition() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {label}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn persisted_update_id(path: &Path) -> Option<i64> {
    TelegramState::load(path)
        .ok()
        .and_then(|state| state.last_update_id)
}

#[derive(Clone)]
struct FakeFault {
    status: u16,
    body: Value,
}

#[derive(Clone)]
struct SentMessage {
    chat_id: i64,
    text: String,
    body: Value,
}

struct FakeTelegramState {
    token: String,
    updates: Vec<Value>,
    sent: Vec<SentMessage>,
    get_updates_calls: Vec<Option<i64>>,
    get_update_queries: Vec<String>,
    get_faults: VecDeque<FakeFault>,
    send_faults: VecDeque<FakeFault>,
    send_calls: usize,
}

struct FakeTelegram {
    base_url: String,
    state: Arc<Mutex<FakeTelegramState>>,
    handle: tokio::task::JoinHandle<()>,
}

impl FakeTelegram {
    async fn start(token: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(FakeTelegramState {
            token: token.to_string(),
            updates: Vec::new(),
            sent: Vec::new(),
            get_updates_calls: Vec::new(),
            get_update_queries: Vec::new(),
            get_faults: VecDeque::new(),
            send_faults: VecDeque::new(),
            send_calls: 0,
        }));
        let server_state = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let connection_state = Arc::clone(&server_state);
                tokio::spawn(async move {
                    let _ = handle_telegram_connection(stream, connection_state).await;
                });
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
            handle,
        }
    }

    fn push_update(&self, update: Value) {
        self.state.lock().unwrap().updates.push(update);
    }

    fn set_get_faults(&self, faults: Vec<FakeFault>) {
        let mut state = self.state.lock().unwrap();
        state.get_faults = faults.into_iter().collect();
    }

    fn set_send_faults(&self, faults: Vec<FakeFault>) {
        let mut state = self.state.lock().unwrap();
        state.send_faults = faults.into_iter().collect();
    }

    fn send_call_count(&self) -> usize {
        self.state.lock().unwrap().send_calls
    }

    fn sent(&self) -> Vec<SentMessage> {
        self.state.lock().unwrap().sent.clone()
    }

    fn get_update_calls(&self) -> usize {
        self.state.lock().unwrap().get_updates_calls.len()
    }

    fn get_update_offsets(&self) -> Vec<Option<i64>> {
        self.state.lock().unwrap().get_updates_calls.clone()
    }

    fn queries(&self) -> Vec<String> {
        self.state.lock().unwrap().get_update_queries.clone()
    }
}

impl Drop for FakeTelegram {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn handle_telegram_connection(
    mut stream: TcpStream,
    state: Arc<Mutex<FakeTelegramState>>,
) -> std::io::Result<()> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > 128 * 1024 {
            return Ok(());
        }
    };
    let header = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = header.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let body = &buffer[body_start..buffer.len().min(body_start + content_length)];
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let token = state.lock().unwrap().token.clone();
    let prefix = format!("/bot{token}/");
    let Some(action) = path.strip_prefix(&prefix) else {
        write_http_response(&mut stream, 404, &json!({"ok": false})).await?;
        return Ok(());
    };

    let mut response_status = 200u16;
    let mut response_body = json!({"ok": true, "result": true});
    match (method, action) {
        ("GET", "getUpdates") => {
            let mut guard = state.lock().unwrap();
            guard.get_update_queries.push(query.to_string());
            let params = parse_query(query);
            let offset = params
                .get("offset")
                .and_then(|value| value.parse::<i64>().ok());
            guard.get_updates_calls.push(offset);
            if let Some(fault) = guard.get_faults.pop_front() {
                response_status = fault.status;
                response_body = fault.body;
            } else {
                let updates: Vec<Value> = guard
                    .updates
                    .iter()
                    .filter(|update| match offset {
                        Some(offset) => update
                            .get("update_id")
                            .and_then(Value::as_i64)
                            .is_none_or(|id| id >= offset),
                        None => true,
                    })
                    .cloned()
                    .collect();
                response_body = json!({"ok": true, "result": updates});
            }
        }
        ("POST", "sendMessage") => {
            let request_body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let chat_id = request_body["chat_id"].as_i64().unwrap_or_default();
            let text = request_body["text"].as_str().unwrap_or("").to_string();
            let mut guard = state.lock().unwrap();
            guard.send_calls += 1;
            if let Some(fault) = guard.send_faults.pop_front() {
                response_status = fault.status;
                response_body = fault.body;
            } else {
                guard.sent.push(SentMessage {
                    chat_id,
                    text,
                    body: request_body,
                });
                response_body = json!({
                    "ok": true,
                    "result": {"message_id": guard.send_calls},
                });
            }
        }
        _ => {
            response_status = 404;
            response_body = json!({"ok": false, "error_code": 404});
        }
    }
    write_http_response(&mut stream, response_status, &response_body).await
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    body: &Value,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        404 => "Not Found",
        _ => "Error",
    };
    let payload = body.to_string();
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}

fn parse_query(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (key.to_string(), percent_decode(value))
        })
        .collect()
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16) {
                output.push(byte);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).to_string()
}

struct ScriptedDaemon {
    socket_path: PathBuf,
    requests: Arc<Mutex<Vec<Value>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl ScriptedDaemon {
    fn start(
        socket_path: PathBuf,
        slow_started: Option<mpsc::UnboundedSender<()>>,
        slow_release: Option<Arc<Notify>>,
    ) -> Self {
        if let Some(parent) = socket_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let _ = fs::remove_file(&socket_path);
        let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = UnixListener::from_std(listener).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let recorded = Arc::clone(&recorded);
                let slow_started = slow_started.clone();
                let slow_release = slow_release.clone();
                tokio::spawn(async move {
                    handle_scripted_daemon_connection(stream, recorded, slow_started, slow_release)
                        .await;
                });
            }
        });
        Self {
            socket_path,
            requests,
            handle,
        }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for ScriptedDaemon {
    fn drop(&mut self) {
        self.handle.abort();
        let _ = fs::remove_file(&self.socket_path);
    }
}

async fn handle_scripted_daemon_connection(
    stream: UnixStream,
    recorded: Arc<Mutex<Vec<Value>>>,
    slow_started: Option<mpsc::UnboundedSender<()>>,
    slow_release: Option<Arc<Notify>>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    if tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut line)
        .await
        .is_err()
    {
        return;
    }
    let Ok(request) = serde_json::from_str::<Value>(&line) else {
        return;
    };
    recorded.lock().unwrap().push(request.clone());
    let prompt = request
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let session_id = request
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let response = match prompt.as_str() {
        "limit" => json!({
            "ok": false,
            "op": "turn",
            "session_id": session_id,
            "error": {
                "code": "session_limit_exceeded",
                "message": "daily turn limit exceeded for this session (limit: 1)",
            }
        }),
        "provider" => json!({
            "ok": false,
            "op": "turn",
            "session_id": session_id,
            "error": {
                "code": "provider_error",
                "message": "secret internal provider detail",
            }
        }),
        "badjson" => {
            let _ = write_half.write_all(b"not valid json\n").await;
            return;
        }
        "emptyline" => {
            let _ = write_half.write_all(b"\n").await;
            return;
        }
        "oversized" => {
            let payload = format!(
                "{{\"ok\":true,\"answer\":\"{}\"}}",
                "x".repeat(MAX_DAEMON_RESPONSE_BYTES + 1024)
            );
            let _ = write_half.write_all(payload.as_bytes()).await;
            let _ = write_half.write_all(b"\n").await;
            return;
        }
        "long" => {
            json!({"ok": true, "answer": long_test_answer()})
        }
        "emptyanswer" => json!({"ok": true, "answer": ""}),
        "slow" => {
            if let Some(started) = &slow_started {
                let _ = started.send(());
            }
            if let Some(release) = &slow_release {
                release.notified().await;
            }
            json!({"ok": true, "answer": "slow final"})
        }
        "normal" => json!({"ok": true, "answer": "safe reply"}),
        "close" => {
            drop(write_half);
            return;
        }
        _ => json!({"ok": true, "answer": format!("reply:{prompt}")}),
    };
    let _ = write_half
        .write_all(format!("{response}\n").as_bytes())
        .await;
    let _ = write_half.flush().await;
}

fn long_test_answer() -> String {
    format!(
        "{} {} {}",
        "A".repeat(4090),
        "B".repeat(4090),
        "C".repeat(100)
    )
}

type Seen = Arc<Mutex<Vec<(String, Vec<ConversationMessage>)>>>;

struct StubProvider {
    seen: Seen,
}

impl StubProvider {
    fn new() -> (Self, Seen) {
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                seen: Arc::clone(&seen),
            },
            seen,
        )
    }
}

impl LlmProvider for StubProvider {
    fn complete<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        _scratchpad: &'a TurnScratchpad,
        _tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        let previous = history.messages().to_vec();
        let previous_users = previous
            .iter()
            .filter(|message| message.role == ConversationRole::User)
            .count();
        self.seen
            .lock()
            .unwrap()
            .push((current_user_input.to_string(), previous));
        if current_user_input.starts_with("fail") {
            return Box::pin(async { Err("simulated provider failure".to_string()) });
        }
        let answer = if current_user_input == "empty" {
            String::new()
        } else {
            format!("ack#{}:{current_user_input}", previous_users + 1)
        };
        Box::pin(async move {
            Ok(LlmResponse {
                output: LlmTurnOutput::FinalAnswer(answer),
                usage: TokenUsage {
                    prompt_tokens: 7,
                    completion_tokens: 4,
                    cached_tokens: 0,
                },
            })
        })
    }
}

fn daemon_config(dir: &TempDir) -> DaemonConfig {
    let mut config = DaemonConfig::new(
        dir.path().join("daemon.sock"),
        dir.path().join("daemon-health.json"),
        dir.path().join("sessions.sqlite"),
    );
    config.engine_config = EngineConfig::default();
    config.shutdown_grace = Duration::from_secs(2);
    config
}

async fn wait_for_daemon_ready(health_path: &Path) {
    wait_until(
        || {
            fs::read_to_string(health_path)
                .ok()
                .and_then(|content| serde_json::from_str::<Value>(&content).ok())
                .is_some_and(|value| value["state"] == "ready")
        },
        "daemon ready",
    )
    .await;
}

struct RunningGateway {
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<Result<(), tacet_telegram::TelegramError>>,
}

impl RunningGateway {
    fn start(config: TelegramConfig) -> Self {
        let gateway = TelegramGateway::new(config).unwrap();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            gateway
                .run_with_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
        });
        Self {
            shutdown_tx: Some(shutdown_tx),
            handle,
        }
    }

    async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let result = self.handle.await.unwrap();
        assert!(result.is_ok(), "gateway shutdown failed: {result:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forwards_allowed_messages_to_real_daemon_and_persists_sessions() {
    let dir = TempDir::new("sessions");
    let daemon_cfg = daemon_config(&dir);
    let (stub, seen) = StubProvider::new();
    let daemon = Daemon::new(daemon_cfg.clone(), stub);
    let (daemon_stop, daemon_rx) = oneshot::channel();
    let daemon_handle = tokio::spawn(async move {
        daemon
            .run_with_shutdown(async move {
                let _ = daemon_rx.await;
            })
            .await
            .unwrap();
    });
    wait_for_daemon_ready(&daemon_cfg.health_path).await;

    let telegram = FakeTelegram::start(TEST_TOKEN).await;
    telegram.push_update(update(10, 2001, 555, "hello one"));
    telegram.push_update(update(11, 2001, 555, "hello two"));
    telegram.push_update(update(12, 2001, 666, "hello other chat"));
    let config = test_config(
        &dir,
        telegram.base_url.clone(),
        daemon_cfg.socket_path.clone(),
        "2001,2002",
    );
    let gateway = RunningGateway::start(config.clone());
    let state_path = config.state_path.clone();
    wait_until(
        || telegram.sent().len() == 3 && persisted_update_id(&state_path) == Some(12),
        "three Telegram replies",
    )
    .await;

    let sent = telegram.sent();
    assert_eq!(sent[0].chat_id, 555);
    assert_eq!(sent[0].text, "ack#1:hello one");
    assert_eq!(sent[1].chat_id, 555);
    assert_eq!(sent[1].text, "ack#2:hello two");
    assert_eq!(sent[2].chat_id, 666);
    assert_eq!(sent[2].text, "ack#1:hello other chat");
    for message in &sent {
        assert!(message.body.get("parse_mode").is_none());
        assert!(!message.body.to_string().contains(TEST_TOKEN));
    }
    assert!(
        seen.lock().unwrap().len() == 3,
        "exactly one turn per allowed message"
    );
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen[1].0, "hello two");
        assert_eq!(seen[1].1.len(), 3);
        assert_eq!(seen[1].1[1].content, "hello one");
        assert_eq!(seen[2].0, "hello other chat");
        assert_eq!(seen[2].1.len(), 1);
        assert_eq!(seen[2].1[0].role, ConversationRole::System);
    }
    let queries = telegram.queries();
    assert!(queries
        .iter()
        .all(|query| query.contains("allowed_updates") && query.contains("timeout")));

    let store = Store::open(&daemon_cfg.database_path).unwrap();
    let first = store.load_messages("telegram-555").unwrap();
    assert_eq!(
        first.iter().map(|m| m.role).collect::<Vec<_>>(),
        vec![
            MessageRole::System,
            MessageRole::User,
            MessageRole::Assistant,
            MessageRole::User,
            MessageRole::Assistant,
        ]
    );
    assert_eq!(first[1].content, "hello one");
    assert_eq!(first[2].content, "ack#1:hello one");
    assert_eq!(first[3].content, "hello two");
    assert_eq!(first[4].content, "ack#2:hello two");
    assert!(store
        .load_archived_turns("telegram-555")
        .unwrap()
        .is_empty());
    let second = store.load_messages("telegram-666").unwrap();
    assert_eq!(second.len(), 3);
    assert!(store
        .load_archived_turns("telegram-666")
        .unwrap()
        .is_empty());
    drop(store);

    let state_text = fs::read_to_string(&state_path).unwrap();
    let state = TelegramState::load(&state_path).unwrap();
    assert_eq!(state.last_update_id, Some(12));
    assert_eq!(
        fs::metadata(&state_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!state_text.contains(TEST_TOKEN));
    assert!(!state_text.contains("hello one"));
    assert!(!state_text.contains("ack#"));
    let db_bytes = fs::read(&daemon_cfg.database_path).unwrap();
    assert!(!db_bytes
        .windows(TEST_TOKEN.len())
        .any(|window| window == TEST_TOKEN.as_bytes()));
    let health_text = fs::read_to_string(&daemon_cfg.health_path).unwrap();
    let health: Value = serde_json::from_str(&health_text).unwrap();
    assert_eq!(health["state"], "ready");
    assert_eq!(health["turns_completed"], 3);
    assert_eq!(health["turns_failed"], 0);
    assert!(!health_text.contains(TEST_TOKEN));
    assert!(!health_text.contains("hello one"));
    assert!(!health_text.contains("ack#"));

    gateway.stop().await;
    let _ = daemon_stop.send(());
    daemon_handle.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filters_not_allowed_non_text_commands_and_malformed_updates() {
    let dir = TempDir::new("filters");
    let daemon_cfg = daemon_config(&dir);
    let (stub, seen) = StubProvider::new();
    let daemon = Daemon::new(daemon_cfg.clone(), stub);
    let (daemon_stop, daemon_rx) = oneshot::channel();
    let daemon_handle = tokio::spawn(async move {
        daemon
            .run_with_shutdown(async move {
                let _ = daemon_rx.await;
            })
            .await
            .unwrap();
    });
    wait_for_daemon_ready(&daemon_cfg.health_path).await;

    let telegram = FakeTelegram::start(TEST_TOKEN).await;
    telegram.push_update(update(20, 9999, 555, "intruder message"));
    telegram.push_update(json!({
        "update_id": 21,
        "message": {
            "message_id": 21,
            "from": {"id": 2001},
            "chat": {"id": 555},
            "photo": [{"file_id": "synthetic"}],
            "caption": "photo caption"
        }
    }));
    telegram.push_update(json!({
        "update_id": 22,
        "edited_message": {
            "message_id": 22,
            "from": {"id": 2001},
            "chat": {"id": 555},
            "text": "edited text"
        }
    }));
    telegram.push_update(update(23, 2001, 555, "/start"));
    telegram.push_update(json!({"update_id": 24, "message": "malformed"}));
    telegram.push_update(update(25, 2001, 555, "allowed hello"));
    telegram.push_update(update(26, 2002, 777, "second allowed"));
    let config = test_config(
        &dir,
        telegram.base_url.clone(),
        daemon_cfg.socket_path.clone(),
        "2001,2002",
    );
    let gateway = RunningGateway::start(config.clone());
    wait_until(
        || telegram.sent().len() == 2 && persisted_update_id(&config.state_path) == Some(26),
        "two allowed replies",
    )
    .await;

    let sent = telegram.sent();
    assert_eq!(sent[0].chat_id, 555);
    assert_eq!(sent[0].text, "ack#1:allowed hello");
    assert_eq!(sent[1].chat_id, 777);
    assert_eq!(sent[1].text, "ack#1:second allowed");
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, "allowed hello");
        assert_eq!(seen[1].0, "second allowed");
    }
    assert_eq!(
        TelegramState::load(&dir.path().join("telegram-state.json"))
            .unwrap()
            .last_update_id,
        Some(26)
    );
    gateway.stop().await;
    let _ = daemon_stop.send(());
    daemon_handle.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_errors_malformed_oversized_chunking_and_empty_answers() {
    let dir = TempDir::new("errors");
    let socket = dir.path().join("daemon.sock");
    let daemon = ScriptedDaemon::start(socket.clone(), None, None);
    let telegram = FakeTelegram::start(TEST_TOKEN).await;
    for (id, prompt) in [
        (30, "limit"),
        (31, "provider"),
        (32, "badjson"),
        (33, "emptyline"),
        (34, "oversized"),
        (35, "long"),
        (36, "emptyanswer"),
        (37, "close"),
        (38, "normal"),
    ] {
        telegram.push_update(update(id, 2001, 555, prompt));
    }
    let config = test_config(&dir, telegram.base_url.clone(), socket, "2001");
    let gateway = RunningGateway::start(config.clone());
    // 5 error notices + 3 chunks for the long answer + 0 for empty + 1 close + 1 normal.
    wait_until(
        || telegram.sent().len() == 10 && persisted_update_id(&config.state_path) == Some(38),
        "ten replies",
    )
    .await;

    let sent = telegram.sent();
    assert_eq!(sent[0].text, safe_error_message("session_limit_exceeded"));
    assert_eq!(sent[1].text, safe_error_message("provider_error"));
    assert!(!sent[1].text.contains("secret internal provider detail"));
    for reply in &sent[2..5] {
        assert_eq!(reply.text, GENERIC_FAILURE_NOTICE);
        assert!(!reply.text.contains("daily turn limit"));
        assert!(!reply.text.contains("not valid json"));
    }
    let long = long_test_answer();
    let long_chunks: Vec<&SentMessage> = sent[5..8].iter().collect();
    assert_eq!(
        long_chunks
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>()
            .concat(),
        long
    );
    for chunk in &long_chunks {
        assert!(chunk.text.encode_utf16().count() <= MAX_TELEGRAM_MESSAGE_UTF16_UNITS);
        assert!(!chunk.text.is_empty());
        assert!(chunk.body.get("parse_mode").is_none());
        assert_eq!(chunk.chat_id, 555);
    }
    assert_eq!(sent[8].text, GENERIC_FAILURE_NOTICE);
    assert_eq!(sent[9].text, "safe reply");
    assert_eq!(
        TelegramState::load(&dir.path().join("telegram-state.json"))
            .unwrap()
            .last_update_id,
        Some(38)
    );
    let requests = daemon.requests();
    assert_eq!(requests.len(), 9);
    assert!(requests
        .iter()
        .all(|request| request["session_id"] == "telegram-555"));
    assert_eq!(requests[0]["prompt"], "limit");
    assert_eq!(requests[8]["prompt"], "normal");
    gateway.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_unavailable_sends_generic_notice_and_recovers() {
    let dir = TempDir::new("unavailable");
    let socket = dir.path().join("daemon.sock");
    let telegram = FakeTelegram::start(TEST_TOKEN).await;
    telegram.push_update(update(1, 2001, 555, "hello"));
    let config = test_config(&dir, telegram.base_url.clone(), socket.clone(), "2001");
    let gateway = RunningGateway::start(config.clone());
    wait_until(
        || telegram.sent().len() == 1 && persisted_update_id(&config.state_path) == Some(1),
        "generic notice",
    )
    .await;
    assert_eq!(telegram.sent()[0].text, GENERIC_FAILURE_NOTICE);
    assert_eq!(
        TelegramState::load(&dir.path().join("telegram-state.json"))
            .unwrap()
            .last_update_id,
        Some(1)
    );

    let daemon = ScriptedDaemon::start(socket, None, None);
    telegram.push_update(update(2, 2001, 555, "hello again"));
    wait_until(
        || telegram.sent().len() == 2 && persisted_update_id(&config.state_path) == Some(2),
        "recovered reply",
    )
    .await;
    assert_eq!(telegram.sent()[1].text, "reply:hello again");
    assert_eq!(
        TelegramState::load(&dir.path().join("telegram-state.json"))
            .unwrap()
            .last_update_id,
        Some(2)
    );
    assert_eq!(daemon.requests().len(), 1);
    gateway.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_failures_are_bounded_and_terminal_without_replaying_turns() {
    let dir = TempDir::new("send_failures");
    let socket = dir.path().join("daemon.sock");
    let daemon = ScriptedDaemon::start(socket.clone(), None, None);
    let telegram = FakeTelegram::start(TEST_TOKEN).await;
    let config = test_config(&dir, telegram.base_url.clone(), socket, "2001");
    let gateway = RunningGateway::start(config.clone());

    // A permanent non-429 4xx is never retried and still advances the update id.
    telegram.set_send_faults(vec![FakeFault {
        status: 400,
        body: json!({"ok": false, "error_code": 400}),
    }]);
    telegram.push_update(update(100, 2001, 555, "normal"));
    wait_until(
        || persisted_update_id(&config.state_path) == Some(100),
        "permanent send failure terminal",
    )
    .await;
    assert!(telegram.sent().is_empty());
    assert_eq!(telegram.send_call_count(), 1, "400 must not be retried");
    assert_eq!(daemon.requests().len(), 1);

    // The next message proceeds and the failed turn is not replayed.
    telegram.push_update(update(101, 2001, 555, "normal"));
    wait_until(
        || telegram.sent().len() == 1 && persisted_update_id(&config.state_path) == Some(101),
        "reply after permanent send failure",
    )
    .await;
    assert_eq!(telegram.sent()[0].text, "safe reply");
    assert_eq!(telegram.send_call_count(), 2);
    assert_eq!(daemon.requests().len(), 2);

    // Exhausted 5xx retries are bounded (4 attempts) and then terminal as well.
    telegram.set_send_faults(vec![
        FakeFault {
            status: 500,
            body: json!({"ok": false, "error_code": 500}),
        };
        4
    ]);
    telegram.push_update(update(102, 2001, 555, "normal"));
    wait_until(
        || persisted_update_id(&config.state_path) == Some(102),
        "exhausted send retries terminal",
    )
    .await;
    assert_eq!(telegram.sent().len(), 1);
    assert_eq!(telegram.send_call_count(), 6);
    assert_eq!(daemon.requests().len(), 3);

    telegram.push_update(update(103, 2001, 555, "normal"));
    wait_until(
        || telegram.sent().len() == 2 && persisted_update_id(&config.state_path) == Some(103),
        "reply after exhausted send retries",
    )
    .await;
    assert_eq!(telegram.sent()[1].text, "safe reply");
    assert_eq!(telegram.send_call_count(), 7);
    assert_eq!(daemon.requests().len(), 4);
    let prompts: Vec<String> = daemon
        .requests()
        .iter()
        .map(|request| request["prompt"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(prompts, vec!["normal", "normal", "normal", "normal"]);

    // A 429 with retry_after is still retried once and delivered.
    telegram.set_send_faults(vec![FakeFault {
        status: 429,
        body: json!({
            "ok": false,
            "error_code": 429,
            "parameters": {"retry_after": 1},
        }),
    }]);
    telegram.push_update(update(104, 2001, 555, "normal"));
    wait_until(
        || telegram.sent().len() == 3 && persisted_update_id(&config.state_path) == Some(104),
        "429 retry reply",
    )
    .await;
    assert_eq!(telegram.sent()[2].text, "safe reply");
    assert_eq!(telegram.send_call_count(), 9);
    assert_eq!(daemon.requests().len(), 5);
    gateway.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_resumes_after_last_update_and_continues_daemon_session() {
    let dir = TempDir::new("restart");
    let daemon_cfg = daemon_config(&dir);
    let telegram = FakeTelegram::start(TEST_TOKEN).await;

    let (stub1, seen1) = StubProvider::new();
    let daemon1 = Daemon::new(daemon_cfg.clone(), stub1);
    let (stop1, rx1) = oneshot::channel();
    let handle1 = tokio::spawn(async move {
        daemon1
            .run_with_shutdown(async move {
                let _ = rx1.await;
            })
            .await
            .unwrap();
    });
    wait_for_daemon_ready(&daemon_cfg.health_path).await;
    telegram.push_update(update(50, 3001, 777, "first message"));
    let config1 = test_config(
        &dir,
        telegram.base_url.clone(),
        daemon_cfg.socket_path.clone(),
        "3001",
    );
    let gateway1 = RunningGateway::start(config1.clone());
    wait_until(
        || telegram.sent().len() == 1 && persisted_update_id(&config1.state_path) == Some(50),
        "first reply",
    )
    .await;
    assert_eq!(telegram.sent()[0].text, "ack#1:first message");
    gateway1.stop().await;
    let _ = stop1.send(());
    handle1.await.unwrap();
    assert_eq!(seen1.lock().unwrap().len(), 1);

    let (stub2, seen2) = StubProvider::new();
    let daemon2 = Daemon::new(daemon_cfg.clone(), stub2);
    let (stop2, rx2) = oneshot::channel();
    let handle2 = tokio::spawn(async move {
        daemon2
            .run_with_shutdown(async move {
                let _ = rx2.await;
            })
            .await
            .unwrap();
    });
    wait_for_daemon_ready(&daemon_cfg.health_path).await;
    // The old update stays in the fake server; the persisted offset must skip it.
    telegram.push_update(update(51, 3001, 777, "second message"));
    let calls_before = telegram.get_update_calls();
    let config2 = test_config(
        &dir,
        telegram.base_url.clone(),
        daemon_cfg.socket_path.clone(),
        "3001",
    );
    let gateway2 = RunningGateway::start(config2.clone());
    wait_until(
        || telegram.sent().len() == 2 && persisted_update_id(&config2.state_path) == Some(51),
        "second reply",
    )
    .await;
    assert_eq!(telegram.sent()[1].text, "ack#2:second message");
    {
        let seen = seen2.lock().unwrap();
        assert_eq!(seen.len(), 1, "already handled update must not rerun");
        assert_eq!(seen[0].0, "second message");
        assert_eq!(seen[0].1.len(), 3);
        assert_eq!(seen[0].1[1].content, "first message");
        assert_eq!(seen[0].1[2].content, "ack#1:first message");
    }
    let offsets = telegram.get_update_offsets();
    assert!(
        offsets[calls_before..].contains(&Some(51)),
        "restarted gateway must resume after the stored update id"
    );
    let store = Store::open(&daemon_cfg.database_path).unwrap();
    let messages = store.load_messages("telegram-777").unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        vec![
            daemon_cfg.system_prompt.as_str(),
            "first message",
            "ack#1:first message",
            "second message",
            "ack#2:second message",
        ]
    );
    drop(store);
    assert_eq!(
        TelegramState::load(&dir.path().join("telegram-state.json"))
            .unwrap()
            .last_update_id,
        Some(51)
    );
    gateway2.stop().await;
    let _ = stop2.send(());
    handle2.await.unwrap();
}

fn binary_workdir(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("work").join("a").join("b");
    fs::create_dir_all(&path).unwrap();
    path
}

fn spawn_gateway_binary(
    dir: &TempDir,
    api_base_url: &str,
    daemon_socket: &Path,
    state_path: &Path,
    poll_timeout_secs: &str,
) -> Child {
    Command::new(env!("CARGO_BIN_EXE_tacet-telegram"))
        .env_clear()
        .env("TACET_TELEGRAM_BOT_TOKEN", TEST_TOKEN)
        .env("TACET_TELEGRAM_ALLOWED_USER_IDS", "2001,2002")
        .env("TACET_DAEMON_SOCKET", daemon_socket)
        .env("TACET_TELEGRAM_API_BASE_URL", api_base_url)
        .env("TACET_TELEGRAM_STATE_PATH", state_path)
        .env("TACET_TELEGRAM_POLL_TIMEOUT_SECS", poll_timeout_secs)
        .env("TACET_TELEGRAM_RETRY_BACKOFF_MS", "5")
        .env("TACET_TELEGRAM_SHUTDOWN_GRACE_SECS", "2")
        .current_dir(binary_workdir(dir))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

async fn wait_child_exit(child: &mut Child, timeout: Duration, label: &str) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("timed out waiting for {label}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn collect_child_output(mut child: Child) -> (String, String) {
    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_string(&mut stdout).unwrap();
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_string(&mut stderr).unwrap();
    }
    (stdout, stderr)
}

fn parse_json_logs(stderr: &str) -> Vec<Value> {
    stderr
        .lines()
        .map(|line| {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|_| panic!("non-JSON log line on stderr: {line}"));
            assert!(value.get("level").and_then(Value::as_str).is_some());
            assert!(value.get("event").and_then(Value::as_str).is_some());
            value
        })
        .collect()
}

fn send_signal(pid: u32, signal: &str) {
    let status = Command::new("kill")
        .args([signal, &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success(), "kill {signal} failed");
}

#[test]
fn startup_validation_fails_closed_with_structured_errors_without_leaking_token() {
    let dir = TempDir::new("config_errors");
    let workdir = binary_workdir(&dir);
    type ConfigCase<'a> = (&'a str, Vec<(&'a str, &'a str)>, &'a str);
    let invalid_tokens = [
        ("malformed token", "not-a-bot-token"),
        ("short token secret", "123:a"),
        ("url unsafe token query", "123456789:abc?def"),
        ("url unsafe token fragment", "123456789:abc#def"),
        ("url unsafe token slash", "123456789:abc/def"),
        ("extra colon token", "123456789:abc:def"),
        ("non numeric bot id", "abc:abcdefgh"),
        ("invalid token char", "123456789:abc$def"),
    ];
    let mut cases: Vec<ConfigCase<'_>> = invalid_tokens
        .iter()
        .map(|(label, token)| {
            (
                *label,
                vec![
                    ("TACET_TELEGRAM_BOT_TOKEN", *token),
                    ("TACET_TELEGRAM_ALLOWED_USER_IDS", "1001"),
                ],
                "invalid_bot_token",
            )
        })
        .collect();
    cases.extend([
        (
            "missing token",
            vec![("TACET_TELEGRAM_ALLOWED_USER_IDS", "1001")],
            "missing_bot_token",
        ),
        (
            "empty token",
            vec![
                ("TACET_TELEGRAM_BOT_TOKEN", "   "),
                ("TACET_TELEGRAM_ALLOWED_USER_IDS", "1001"),
            ],
            "missing_bot_token",
        ),
        (
            "placeholder token",
            vec![
                ("TACET_TELEGRAM_BOT_TOKEN", "your_telegram_bot_token_here"),
                ("TACET_TELEGRAM_ALLOWED_USER_IDS", "1001"),
            ],
            "placeholder_bot_token",
        ),
        (
            "missing allowlist",
            vec![("TACET_TELEGRAM_BOT_TOKEN", TEST_TOKEN)],
            "missing_allowed_user_ids",
        ),
        (
            "empty allowlist",
            vec![
                ("TACET_TELEGRAM_BOT_TOKEN", TEST_TOKEN),
                ("TACET_TELEGRAM_ALLOWED_USER_IDS", " , "),
            ],
            "invalid_allowed_user_ids",
        ),
        (
            "non numeric allowlist",
            vec![
                ("TACET_TELEGRAM_BOT_TOKEN", TEST_TOKEN),
                ("TACET_TELEGRAM_ALLOWED_USER_IDS", "1001,abc"),
            ],
            "invalid_allowed_user_ids",
        ),
        (
            "empty allowlist item",
            vec![
                ("TACET_TELEGRAM_BOT_TOKEN", TEST_TOKEN),
                ("TACET_TELEGRAM_ALLOWED_USER_IDS", "1001,,1002"),
            ],
            "invalid_allowed_user_ids",
        ),
        (
            "zero allowlist id",
            vec![
                ("TACET_TELEGRAM_BOT_TOKEN", TEST_TOKEN),
                ("TACET_TELEGRAM_ALLOWED_USER_IDS", "0"),
            ],
            "invalid_allowed_user_ids",
        ),
        (
            "zero retry backoff",
            vec![
                ("TACET_TELEGRAM_BOT_TOKEN", TEST_TOKEN),
                ("TACET_TELEGRAM_ALLOWED_USER_IDS", "1001"),
                ("TACET_TELEGRAM_RETRY_BACKOFF_MS", "0"),
            ],
            "invalid_retry_backoff",
        ),
        (
            "retry backoff above cap",
            vec![
                ("TACET_TELEGRAM_BOT_TOKEN", TEST_TOKEN),
                ("TACET_TELEGRAM_ALLOWED_USER_IDS", "1001"),
                ("TACET_TELEGRAM_RETRY_BACKOFF_MS", "30001"),
            ],
            "invalid_retry_backoff",
        ),
    ]);
    for (label, envs, expected_code) in cases {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tacet-telegram"));
        command
            .env_clear()
            .current_dir(&workdir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut secrets = Vec::new();
        for (key, value) in &envs {
            command.env(key, value);
            if *key == "TACET_TELEGRAM_BOT_TOKEN" && !value.trim().is_empty() {
                secrets.push(*value);
            }
        }
        let output = command.output().unwrap();
        assert!(!output.status.success(), "case {label} must fail");
        assert!(output.stdout.is_empty(), "case {label} wrote to stdout");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let logs = parse_json_logs(&stderr);
        assert_eq!(logs.len(), 1, "case {label} logs: {logs:?}");
        assert_eq!(logs[0]["level"], "error");
        assert_eq!(logs[0]["event"], "config_error");
        assert_eq!(logs[0]["code"], expected_code, "case {label}");
        assert!(!stderr.contains(TEST_TOKEN));
        assert!(!stderr.contains("your_telegram_bot_token_here"));
        for secret in secrets {
            assert!(!stderr.contains(secret), "case {label} echoed token");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn telegram_api_retries_500_and_429_with_bounded_backoff_and_clean_logs() {
    let dir = TempDir::new("retry");
    let telegram = FakeTelegram::start(TEST_TOKEN).await;
    telegram.set_get_faults(vec![
        FakeFault {
            status: 500,
            body: json!({"ok": false, "error_code": 500}),
        },
        FakeFault {
            status: 429,
            body: json!({
                "ok": false,
                "error_code": 429,
                "parameters": {"retry_after": 1},
            }),
        },
    ]);
    telegram.push_update(update(40, 2001, 555, "normal"));
    let socket = dir.path().join("daemon.sock");
    let _daemon = ScriptedDaemon::start(socket.clone(), None, None);
    let state_path = dir.path().join("telegram-state.json");
    let mut child = spawn_gateway_binary(&dir, &telegram.base_url, &socket, &state_path, "1");
    let pid = child.id();
    wait_until(
        || {
            telegram.sent().len() == 1
                && TelegramState::load(&state_path)
                    .ok()
                    .and_then(|state| state.last_update_id)
                    == Some(40)
        },
        "retried update handled once",
    )
    .await;
    send_signal(pid, "-TERM");
    let status = wait_child_exit(&mut child, Duration::from_secs(5), "gateway exit").await;
    let (stdout, stderr) = collect_child_output(child);
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert!(stdout.is_empty(), "stdout: {stdout}");
    let logs = parse_json_logs(&stderr);
    assert!(logs.iter().any(|log| {
        log["event"] == "telegram_poll_failed"
            && log["code"] == "telegram_http_error"
            && log["status"] == 500
    }));
    assert!(logs.iter().any(|log| {
        log["event"] == "telegram_poll_failed"
            && log["code"] == "telegram_rate_limited"
            && log["retry_after_secs"] == 1
    }));
    assert_eq!(
        telegram.sent().len(),
        1,
        "pending update must be delivered once"
    );
    assert_eq!(telegram.sent()[0].text, "safe reply");
    assert!(telegram.get_update_calls() >= 3);
    assert!(!stderr.contains(TEST_TOKEN));
    assert!(!stdout.contains(TEST_TOKEN));
    let state_text = fs::read_to_string(&state_path).unwrap();
    assert!(!state_text.contains(TEST_TOKEN));
    let state = TelegramState::load(&state_path).unwrap();
    assert_eq!(state.last_update_id, Some(40));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigint_idle_shuts_down_cleanly_and_logs_only_json_to_stderr() {
    let dir = TempDir::new("sigint_idle");
    let telegram = FakeTelegram::start(TEST_TOKEN).await;
    let socket = dir.path().join("daemon.sock");
    let state_path = dir.path().join("telegram-state.json");
    let mut child = spawn_gateway_binary(&dir, &telegram.base_url, &socket, &state_path, "1");
    let pid = child.id();
    wait_until(|| telegram.get_update_calls() >= 1, "gateway polling").await;
    send_signal(pid, "-INT");
    let status = wait_child_exit(&mut child, Duration::from_secs(5), "gateway SIGINT exit").await;
    let (stdout, stderr) = collect_child_output(child);
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert!(stdout.is_empty(), "stdout: {stdout}");
    let logs = parse_json_logs(&stderr);
    assert!(logs
        .iter()
        .any(|log| log["event"] == "telegram_gateway_ready"));
    assert!(logs
        .iter()
        .any(|log| log["event"] == "telegram_gateway_stopped"));
    assert!(!stderr.contains(TEST_TOKEN));
    assert!(!stdout.contains(TEST_TOKEN));
    assert!(!stderr.contains(OTHER_TOKEN));
    let state_text = fs::read_to_string(&state_path).unwrap();
    let state: Value = serde_json::from_str(&state_text).unwrap();
    assert!(state["last_update_id"].is_null());
    assert!(!state_text.contains(TEST_TOKEN));
    assert_eq!(
        fs::metadata(&state_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_during_in_flight_turn_finishes_replies_and_persists_state() {
    let dir = TempDir::new("sigterm_inflight");
    let telegram = FakeTelegram::start(TEST_TOKEN).await;
    let socket = dir.path().join("daemon.sock");
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon =
        ScriptedDaemon::start(socket.clone(), Some(started_tx), Some(Arc::clone(&release)));
    telegram.push_update(update(60, 2001, 555, "limit"));
    telegram.push_update(update(61, 2001, 555, "badjson"));
    telegram.push_update(update(62, 2001, 555, "slow"));
    let state_path = dir.path().join("telegram-state.json");
    let mut child = spawn_gateway_binary(&dir, &telegram.base_url, &socket, &state_path, "1");
    let pid = child.id();
    tokio::time::timeout(Duration::from_secs(6), started_rx.recv())
        .await
        .expect("slow daemon request should start")
        .unwrap();
    wait_until(|| telegram.sent().len() == 2, "two prior replies").await;
    let calls_at_signal = telegram.get_update_calls();
    send_signal(pid, "-TERM");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        child.try_wait().unwrap().is_none(),
        "gateway must wait for the in-flight turn within grace"
    );
    assert_eq!(
        telegram.get_update_calls(),
        calls_at_signal,
        "gateway must stop polling for new updates during shutdown"
    );
    release.notify_one();
    let status = wait_child_exit(&mut child, Duration::from_secs(5), "gateway SIGTERM exit").await;
    let (stdout, stderr) = collect_child_output(child);
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert!(stdout.is_empty(), "stdout: {stdout}");
    let logs = parse_json_logs(&stderr);
    assert!(logs.iter().any(|log| {
        log["event"] == "daemon_error"
            && log["code"] == "session_limit_exceeded"
            && log["chat_id"] == 555
    }));
    assert!(logs.iter().any(|log| {
        log["event"] == "daemon_request_failed" && log["code"] == "daemon_malformed_response"
    }));
    assert!(logs
        .iter()
        .any(|log| log["event"] == "telegram_gateway_stopped"));
    assert!(!stderr.contains(TEST_TOKEN));
    assert!(!stdout.contains(TEST_TOKEN));
    assert!(!stderr.contains("daily turn limit exceeded"));
    assert!(!stderr.contains("TEST_TELEGRAM_TOKEN_SENTINEL"));
    let sent = telegram.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].text, safe_error_message("session_limit_exceeded"));
    assert_eq!(sent[1].text, GENERIC_FAILURE_NOTICE);
    assert_eq!(sent[2].text, "slow final");
    let state_text = fs::read_to_string(&state_path).unwrap();
    assert_eq!(
        TelegramState::load(&state_path).unwrap().last_update_id,
        Some(62)
    );
    assert!(!state_text.contains(TEST_TOKEN));
    assert_eq!(daemon.requests().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_signal_forces_prompt_exit_without_claiming_persistence() {
    let dir = TempDir::new("second_signal");
    let telegram = FakeTelegram::start(TEST_TOKEN).await;
    let socket = dir.path().join("daemon.sock");
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let _daemon = ScriptedDaemon::start(socket.clone(), Some(started_tx), Some(release));
    telegram.push_update(update(70, 2001, 555, "slow"));
    let state_path = dir.path().join("telegram-state.json");
    let mut child = spawn_gateway_binary(&dir, &telegram.base_url, &socket, &state_path, "1");
    let pid = child.id();
    tokio::time::timeout(Duration::from_secs(6), started_rx.recv())
        .await
        .expect("slow daemon request should start")
        .unwrap();
    send_signal(pid, "-TERM");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(child.try_wait().unwrap().is_none());
    send_signal(pid, "-TERM");
    let status = wait_child_exit(&mut child, Duration::from_secs(2), "forced exit").await;
    let (stdout, stderr) = collect_child_output(child);
    assert!(!status.success(), "forced shutdown must not exit 0");
    assert!(stdout.is_empty(), "stdout: {stdout}");
    let logs = parse_json_logs(&stderr);
    assert!(logs.iter().any(|log| {
        log["event"] == "telegram_shutdown_forced" && log["reason"] == "second_signal"
    }));
    assert!(logs
        .iter()
        .any(|log| { log["event"] == "gateway_failed" && log["code"] == "shutdown_forced" }));
    assert!(!stderr.contains(TEST_TOKEN));
    assert!(telegram.sent().is_empty());
    let state = TelegramState::load(&state_path).unwrap_or_default();
    assert_eq!(state.last_update_id, None);
}
