use std::collections::{HashSet, VecDeque};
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

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tacet_core::engine::EngineConfig;
use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage};
use tacet_core::memory::{ConversationMessage, ConversationRole, SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_daemon::{Daemon, DaemonConfig};
use tacet_discord::{
    safe_error_message, session_id_for_channel, split_message, DiscordConfig, DiscordGateway,
    DiscordState, DISCORD_INTENTS, GENERIC_FAILURE_NOTICE, MAX_DAEMON_RESPONSE_BYTES,
    MAX_DISCORD_MESSAGE_UTF16_UNITS,
};
use tacet_store::{MessageRole, Store};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{Message, Utf8Bytes};
use tokio_tungstenite::{accept_hdr_async, WebSocketStream};

const TEST_TOKEN: &str = "TEST_DISCORD_TOKEN_SENTINEL_123";
const OTHER_TOKEN: &str = "OTHER_DISCORD_TOKEN_SENTINEL_456";
const ALLOWED_USERS: &str = "100000000000000001,100000000000000002";
const BOT_USER_ID: &str = "900000000000000001";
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
            "tacet_discord_{label}_{}_{ts}_{seq}",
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

async fn wait_until<F: FnMut() -> bool>(mut condition: F, label: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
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

fn utf16_units(text: &str) -> usize {
    text.encode_utf16().count()
}

#[derive(Clone)]
struct FakeFault {
    status: u16,
    body: Value,
}

#[derive(Clone)]
struct SentMessage {
    channel_id: String,
    content: String,
    body: Value,
    authorization: Option<String>,
}

struct FakeDiscordRestState {
    token: String,
    gateway_ws_url: String,
    gateway_calls: usize,
    gateway_authorizations: Vec<Option<String>>,
    gateway_faults: VecDeque<FakeFault>,
    send_attempts: usize,
    sent: Vec<SentMessage>,
    send_faults: VecDeque<FakeFault>,
}

struct FakeDiscordRest {
    base_url: String,
    state: Arc<Mutex<FakeDiscordRestState>>,
    handle: tokio::task::JoinHandle<()>,
}

impl FakeDiscordRest {
    async fn start(token: &str, gateway_ws_url: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(FakeDiscordRestState {
            token: token.to_string(),
            gateway_ws_url: gateway_ws_url.to_string(),
            gateway_calls: 0,
            gateway_authorizations: Vec::new(),
            gateway_faults: VecDeque::new(),
            send_attempts: 0,
            sent: Vec::new(),
            send_faults: VecDeque::new(),
        }));
        let server_state = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let connection_state = Arc::clone(&server_state);
                tokio::spawn(async move {
                    let _ = handle_rest_connection(stream, connection_state).await;
                });
            }
        });
        Self {
            base_url: format!("http://{addr}/api/v10"),
            state,
            handle,
        }
    }

    fn set_gateway_faults(&self, faults: Vec<FakeFault>) {
        self.state.lock().unwrap().gateway_faults = faults.into_iter().collect();
    }

    fn set_send_faults(&self, faults: Vec<FakeFault>) {
        self.state.lock().unwrap().send_faults = faults.into_iter().collect();
    }

    fn sent(&self) -> Vec<SentMessage> {
        self.state.lock().unwrap().sent.clone()
    }

    fn send_attempts(&self) -> usize {
        self.state.lock().unwrap().send_attempts
    }

    fn gateway_calls(&self) -> usize {
        self.state.lock().unwrap().gateway_calls
    }

    fn gateway_authorizations(&self) -> Vec<Option<String>> {
        self.state.lock().unwrap().gateway_authorizations.clone()
    }
}

impl Drop for FakeDiscordRest {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn handle_rest_connection(
    mut stream: TcpStream,
    state: Arc<Mutex<FakeDiscordRestState>>,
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
    let mut authorization = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().unwrap_or(0);
            }
            if name.eq_ignore_ascii_case("authorization") {
                authorization = Some(value.to_string());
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
    let path = target.split('?').next().unwrap_or(target);

    let mut response_status = 200u16;
    let mut response_body = json!({});
    let token = state.lock().unwrap().token.clone();
    let expected_auth = format!("Bot {token}");
    let authorized = authorization.as_deref() == Some(expected_auth.as_str());
    if path == "/api/v10/gateway/bot" && method == "GET" {
        let mut guard = state.lock().unwrap();
        guard.gateway_calls += 1;
        guard.gateway_authorizations.push(authorization.clone());
        if let Some(fault) = guard.gateway_faults.pop_front() {
            response_status = fault.status;
            response_body = fault.body;
        } else if !authorized {
            response_status = 401;
            response_body = json!({"message": "401: Unauthorized"});
        } else {
            response_body = json!({"url": guard.gateway_ws_url});
        }
    } else if method == "POST"
        && path.starts_with("/api/v10/channels/")
        && path.ends_with("/messages")
    {
        let channel_id = path
            .trim_start_matches("/api/v10/channels/")
            .trim_end_matches("/messages")
            .to_string();
        let request_body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let content = request_body["content"].as_str().unwrap_or("").to_string();
        let mut guard = state.lock().unwrap();
        guard.send_attempts += 1;
        if let Some(fault) = guard.send_faults.pop_front() {
            response_status = fault.status;
            response_body = fault.body;
        } else if !authorized {
            response_status = 401;
            response_body = json!({"message": "401: Unauthorized"});
        } else {
            guard.sent.push(SentMessage {
                channel_id: channel_id.clone(),
                content: content.clone(),
                body: request_body,
                authorization,
            });
            response_status = 200;
            response_body = json!({
                "id": guard.send_attempts.to_string(),
                "channel_id": channel_id,
                "content": content,
            });
        }
    } else {
        response_status = 404;
        response_body = json!({"message": "404: Not Found"});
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
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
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

#[derive(Clone)]
struct GatewayScript {
    heartbeat_interval_ms: u64,
    ack_heartbeats: bool,
    resume_gateway_path: String,
    accept_resume: bool,
}

impl Default for GatewayScript {
    fn default() -> Self {
        Self {
            heartbeat_interval_ms: 5000,
            ack_heartbeats: true,
            resume_gateway_path: "/resume".to_string(),
            accept_resume: true,
        }
    }
}

enum ServerAction {
    Dispatch {
        event: &'static str,
        seq: u64,
        data: Value,
    },
    Reconnect,
    InvalidSession(bool),
    Close(u16),
}

struct FakeGatewayState {
    scripts: VecDeque<GatewayScript>,
    identifies: Vec<Value>,
    resumes: Vec<Value>,
    heartbeats: Vec<Value>,
    connection_uris: Vec<String>,
    accepted_connections: usize,
    ready_sent: usize,
    resumed_sent: usize,
    dispatches_sent: usize,
    dispatched_messages: Vec<(u64, Value)>,
    client_closes: Vec<Option<u16>>,
    current_actions: Option<mpsc::UnboundedSender<ServerAction>>,
}

struct FakeGateway {
    ws_url: String,
    state: Arc<Mutex<FakeGatewayState>>,
    handle: tokio::task::JoinHandle<()>,
}

impl FakeGateway {
    async fn start(token: &str, scripts: Vec<GatewayScript>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}");
        let state = Arc::new(Mutex::new(FakeGatewayState {
            scripts: scripts.into_iter().collect(),
            identifies: Vec::new(),
            resumes: Vec::new(),
            heartbeats: Vec::new(),
            connection_uris: Vec::new(),
            accepted_connections: 0,
            ready_sent: 0,
            resumed_sent: 0,
            dispatches_sent: 0,
            dispatched_messages: Vec::new(),
            client_closes: Vec::new(),
            current_actions: None,
        }));
        let server_state = Arc::clone(&state);
        let server_ws_url = ws_url.clone();
        let token = token.to_string();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let connection_state = Arc::clone(&server_state);
                let connection_ws_url = server_ws_url.clone();
                let connection_token = token.clone();
                tokio::spawn(async move {
                    handle_gateway_connection(
                        stream,
                        connection_state,
                        connection_ws_url,
                        connection_token,
                    )
                    .await;
                });
            }
        });
        Self {
            ws_url,
            state,
            handle,
        }
    }

    fn push_action(&self, action: ServerAction) {
        let tx = self
            .state
            .lock()
            .unwrap()
            .current_actions
            .clone()
            .expect("gateway connection should be active");
        tx.send(action).unwrap();
    }

    fn push_message(&self, seq: u64, message: Value) {
        self.state
            .lock()
            .unwrap()
            .dispatched_messages
            .push((seq, message.clone()));
        self.push_action(ServerAction::Dispatch {
            event: "MESSAGE_CREATE",
            seq,
            data: message,
        });
    }

    fn identifies(&self) -> Vec<Value> {
        self.state.lock().unwrap().identifies.clone()
    }

    fn resumes(&self) -> Vec<Value> {
        self.state.lock().unwrap().resumes.clone()
    }

    fn heartbeats(&self) -> Vec<Value> {
        self.state.lock().unwrap().heartbeats.clone()
    }

    fn connection_uris(&self) -> Vec<String> {
        self.state.lock().unwrap().connection_uris.clone()
    }

    fn accepted_connections(&self) -> usize {
        self.state.lock().unwrap().accepted_connections
    }

    fn ready_sent(&self) -> usize {
        self.state.lock().unwrap().ready_sent
    }

    fn resumed_sent(&self) -> usize {
        self.state.lock().unwrap().resumed_sent
    }

    fn dispatches_sent(&self) -> usize {
        self.state.lock().unwrap().dispatches_sent
    }

    fn client_closes(&self) -> Vec<Option<u16>> {
        self.state.lock().unwrap().client_closes.clone()
    }
}

impl Drop for FakeGateway {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn handle_gateway_connection(
    stream: TcpStream,
    state: Arc<Mutex<FakeGatewayState>>,
    ws_url: String,
    token: String,
) {
    let header_state = Arc::clone(&state);
    let mut ws: WebSocketStream<TcpStream> =
        match accept_hdr_async(stream, move |request: &Request, response: Response| {
            header_state
                .lock()
                .unwrap()
                .connection_uris
                .push(request.uri().to_string());
            Ok(response)
        })
        .await
        {
            Ok(ws) => ws,
            Err(_) => return,
        };
    let script = {
        let mut guard = state.lock().unwrap();
        guard.accepted_connections += 1;
        guard.scripts.pop_front().unwrap_or_default()
    };
    let (action_tx, mut action_rx) = mpsc::unbounded_channel();
    state.lock().unwrap().current_actions = Some(action_tx);
    let hello = json!({
        "op": 10,
        "d": {"heartbeat_interval": script.heartbeat_interval_ms}
    });
    if send_ws_payload(&mut ws, &hello).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            action = action_rx.recv() => {
                let Some(action) = action else { break; };
                match action {
                    ServerAction::Dispatch { event, seq, data } => {
                        let payload = json!({"op": 0, "s": seq, "t": event, "d": data});
                        if send_ws_payload(&mut ws, &payload).await.is_err() {
                            break;
                        }
                        state.lock().unwrap().dispatches_sent += 1;
                    }
                    ServerAction::Reconnect => {
                        if send_ws_payload(&mut ws, &json!({"op": 7})).await.is_err() {
                            break;
                        }
                    }
                    ServerAction::InvalidSession(resumable) => {
                        if send_ws_payload(&mut ws, &json!({"op": 9, "d": resumable})).await.is_err() {
                            break;
                        }
                    }
                    ServerAction::Close(code) => {
                        let frame = CloseFrame {
                            code: CloseCode::from(code),
                            reason: Utf8Bytes::from_static(""),
                        };
                        let _ = ws.send(Message::Close(Some(frame))).await;
                        let _ = tokio::time::timeout(Duration::from_millis(250), ws.next()).await;
                        break;
                    }
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(client) = serde_json::from_str::<Value>(text.as_str()) else {
                            continue;
                        };
                        let op = client.get("op").and_then(Value::as_u64);
                        match op {
                            Some(1) => {
                                let seq = client.get("d").cloned().unwrap_or(Value::Null);
                                state.lock().unwrap().heartbeats.push(seq);
                                if script.ack_heartbeats {
                                    let ack = json!({"op": 11});
                                    if send_ws_payload(&mut ws, &ack).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Some(2) => {
                                let identify = client.get("d").cloned().unwrap_or(Value::Null);
                                state.lock().unwrap().identifies.push(identify);
                                let ready = json!({
                                    "op": 0,
                                    "s": 1,
                                    "t": "READY",
                                    "d": {
                                        "v": 10,
                                        "user": {
                                            "id": BOT_USER_ID,
                                            "username": "tacet-bot",
                                            "bot": true,
                                        },
                                        "session_id": "session-1",
                                        "resume_gateway_url": format!("{ws_url}{}", script.resume_gateway_path),
                                        "guilds": [],
                                    }
                                });
                                if send_ws_payload(&mut ws, &ready).await.is_err() {
                                    break;
                                }
                                state.lock().unwrap().ready_sent += 1;
                            }
                            Some(6) => {
                                let resume = client.get("d").cloned().unwrap_or(Value::Null);
                                let resume_seq = resume.get("seq").and_then(Value::as_u64);
                                state.lock().unwrap().resumes.push(resume);
                                if script.accept_resume {
                                    let resumed = json!({"op": 0, "t": "RESUMED", "d": {}});
                                    if send_ws_payload(&mut ws, &resumed).await.is_err() {
                                        break;
                                    }
                                    state.lock().unwrap().resumed_sent += 1;
                                    let replay: Vec<(u64, Value)> = state
                                        .lock()
                                        .unwrap()
                                        .dispatched_messages
                                        .iter()
                                        .filter(|(seq, _)| Some(*seq) > resume_seq)
                                        .cloned()
                                        .collect();
                                    let mut replay_failed = false;
                                    for (seq, data) in replay {
                                        let payload =
                                            json!({"op": 0, "s": seq, "t": "MESSAGE_CREATE", "d": data});
                                        if send_ws_payload(&mut ws, &payload).await.is_err() {
                                            replay_failed = true;
                                            break;
                                        }
                                    }
                                    if replay_failed {
                                        break;
                                    }
                                } else {
                                    if send_ws_payload(&mut ws, &json!({"op": 9, "d": false})).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            _ => {
                                let _ = &token;
                            }
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let code = frame.as_ref().map(|frame| u16::from(frame.code));
                        state.lock().unwrap().client_closes.push(code);
                        let _ = ws.close(None).await;
                        break;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break,
                }
            }
        }
    }
}

async fn send_ws_payload(ws: &mut WebSocketStream<TcpStream>, payload: &Value) -> Result<(), ()> {
    ws.send(Message::Text(payload.to_string().into()))
        .await
        .map_err(|_| ())
}

fn message_event(message_id: &str, channel_id: &str, author_id: &str, content: &str) -> Value {
    json!({
        "id": message_id,
        "channel_id": channel_id,
        "author": {
            "id": author_id,
            "username": "tester",
            "bot": false,
        },
        "content": content,
        "timestamp": "2026-01-01T00:00:00.000000+00:00",
        "edited_timestamp": null,
        "tts": false,
        "mention_everyone": false,
        "mentions": [],
        "mention_roles": [],
        "attachments": [],
        "embeds": [],
        "pinned": false,
        "type": 0,
    })
}

fn test_config(
    dir: &TempDir,
    rest: &FakeDiscordRest,
    gateway_url: Option<String>,
    daemon_socket: PathBuf,
) -> DiscordConfig {
    DiscordConfig::from_raw(
        Some(TEST_TOKEN),
        Some(ALLOWED_USERS),
        daemon_socket,
        rest.base_url.clone(),
        gateway_url,
        dir.path().join("discord-state.json"),
        Duration::from_millis(5),
        Duration::from_secs(2),
    )
    .unwrap()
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
    if reader.read_line(&mut line).await.is_err() {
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
        "long" => json!({"ok": true, "answer": long_test_answer()}),
        "emptyanswer" => json!({"ok": true, "answer": ""}),
        prompt if prompt.starts_with("slow") => {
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
        "😀".repeat(1500),
        "B".repeat(1500),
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
        let answer = format!("ack#{}:{current_user_input}", previous_users + 1);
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
    handle: tokio::task::JoinHandle<Result<(), tacet_discord::DiscordError>>,
}

impl RunningGateway {
    fn start(config: DiscordConfig) -> Self {
        let gateway = DiscordGateway::new(config).unwrap();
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

struct EnvCase<'a> {
    label: &'a str,
    overrides: &'a [(&'a str, Option<&'a str>)],
    expected_code: &'a str,
    forbidden: &'a [&'a str],
}

#[test]
fn startup_validation_fails_closed_with_structured_errors_without_leaking_token() {
    let dir = TempDir::new("config_errors");
    let workdir = binary_workdir(&dir);
    let cases = vec![
        EnvCase {
            label: "missing token",
            overrides: &[("TACET_DISCORD_BOT_TOKEN", None)],
            expected_code: "missing_bot_token",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "empty token",
            overrides: &[("TACET_DISCORD_BOT_TOKEN", Some("  "))],
            expected_code: "missing_bot_token",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "placeholder token",
            overrides: &[(
                "TACET_DISCORD_BOT_TOKEN",
                Some("your_discord_bot_token_here"),
            )],
            expected_code: "placeholder_bot_token",
            forbidden: &["your_discord_bot_token_here"],
        },
        EnvCase {
            label: "malformed token with whitespace",
            overrides: &[("TACET_DISCORD_BOT_TOKEN", Some("token with spaces"))],
            expected_code: "invalid_bot_token",
            forbidden: &["token with spaces"],
        },
        EnvCase {
            label: "short token",
            overrides: &[("TACET_DISCORD_BOT_TOKEN", Some("short"))],
            expected_code: "invalid_bot_token",
            forbidden: &["short"],
        },
        EnvCase {
            label: "missing allowed ids",
            overrides: &[("TACET_DISCORD_ALLOWED_USER_IDS", None)],
            expected_code: "missing_allowed_user_ids",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "empty allowed ids",
            overrides: &[("TACET_DISCORD_ALLOWED_USER_IDS", Some(""))],
            expected_code: "missing_allowed_user_ids",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "non numeric allowed id",
            overrides: &[("TACET_DISCORD_ALLOWED_USER_IDS", Some("100,abc"))],
            expected_code: "invalid_allowed_user_ids",
            forbidden: &[TEST_TOKEN, "100,abc"],
        },
        EnvCase {
            label: "zero allowed id",
            overrides: &[("TACET_DISCORD_ALLOWED_USER_IDS", Some("100,0"))],
            expected_code: "invalid_allowed_user_ids",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "empty item in allowed ids",
            overrides: &[("TACET_DISCORD_ALLOWED_USER_IDS", Some("100,,200"))],
            expected_code: "invalid_allowed_user_ids",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "overflowing allowed id",
            overrides: &[(
                "TACET_DISCORD_ALLOWED_USER_IDS",
                Some("999999999999999999999999"),
            )],
            expected_code: "invalid_allowed_user_ids",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "invalid api base url",
            overrides: &[("TACET_DISCORD_API_BASE_URL", Some("ftp://example.test"))],
            expected_code: "invalid_api_base_url",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "invalid gateway url",
            overrides: &[("TACET_DISCORD_GATEWAY_URL", Some("http://example.test"))],
            expected_code: "invalid_gateway_url",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "zero backoff",
            overrides: &[("TACET_DISCORD_RETRY_BACKOFF_MS", Some("0"))],
            expected_code: "invalid_retry_backoff",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "too large backoff",
            overrides: &[("TACET_DISCORD_RETRY_BACKOFF_MS", Some("30001"))],
            expected_code: "invalid_retry_backoff",
            forbidden: &[TEST_TOKEN],
        },
        EnvCase {
            label: "zero shutdown grace",
            overrides: &[("TACET_DISCORD_SHUTDOWN_GRACE_SECS", Some("0"))],
            expected_code: "invalid_shutdown_grace",
            forbidden: &[TEST_TOKEN],
        },
    ];
    for case in cases {
        run_invalid_config_case(&workdir, &case);
    }
}

fn run_invalid_config_case(workdir: &Path, case: &EnvCase<'_>) {
    let mut envs: Vec<(&str, String)> = vec![
        ("TACET_DISCORD_BOT_TOKEN", TEST_TOKEN.to_string()),
        ("TACET_DISCORD_ALLOWED_USER_IDS", ALLOWED_USERS.to_string()),
        (
            "TACET_DAEMON_SOCKET",
            workdir.join("daemon.sock").to_string_lossy().into_owned(),
        ),
        (
            "TACET_DISCORD_API_BASE_URL",
            "http://127.0.0.1:1".to_string(),
        ),
        (
            "TACET_DISCORD_STATE_PATH",
            workdir.join("state.json").to_string_lossy().into_owned(),
        ),
        ("TACET_DISCORD_RETRY_BACKOFF_MS", "5".to_string()),
        ("TACET_DISCORD_SHUTDOWN_GRACE_SECS", "2".to_string()),
    ];
    for (key, value) in case.overrides {
        match value {
            Some(value) => {
                if let Some(entry) = envs.iter_mut().find(|(name, _)| name == key) {
                    entry.1 = (*value).to_string();
                } else {
                    envs.push((key, (*value).to_string()));
                }
            }
            None => envs.retain(|(name, _)| name != key),
        }
    }
    let output = Command::new(env!("CARGO_BIN_EXE_tacet-discord"))
        .env_clear()
        .envs(envs.iter().map(|(key, value)| (*key, value.as_str())))
        .current_dir(workdir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "{}: expected non-zero exit",
        case.label
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.is_empty(),
        "{}: unexpected stdout {stdout}",
        case.label
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = stderr.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(lines.len(), 1, "{}: stderr {stderr}", case.label);
    let log: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(log["level"], "error", "{}", case.label);
    assert_eq!(log["event"], "config_error", "{}", case.label);
    assert_eq!(log["code"], case.expected_code, "{}", case.label);
    for secret in case.forbidden {
        assert!(
            !stderr.contains(secret),
            "{}: leaked forbidden value",
            case.label
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_handshake_forwards_allowed_messages_and_persists_state() {
    let dir = TempDir::new("forward");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    rest.set_gateway_faults(vec![
        FakeFault {
            status: 500,
            body: json!({"message": "internal error"}),
        },
        FakeFault {
            status: 429,
            body: json!({"message": "rate limited", "retry_after": 0.01}),
        },
    ]);
    let socket = dir.path().join("daemon.sock");
    let daemon = ScriptedDaemon::start(socket.clone(), None, None);
    let config = test_config(&dir, &rest, None, socket);
    let state_path = config.state_path.clone();
    let running = RunningGateway::start(config);
    wait_until(|| gateway.ready_sent() == 1, "gateway READY").await;

    let identifies = gateway.identifies();
    assert_eq!(identifies.len(), 1);
    let identify = &identifies[0];
    assert_eq!(identify["token"], json!(TEST_TOKEN));
    assert_eq!(identify["intents"], json!(DISCORD_INTENTS));
    assert_eq!(DISCORD_INTENTS, 37376);
    assert!(identify["properties"]["os"].is_string());
    assert_eq!(rest.gateway_calls(), 3);
    assert_eq!(
        rest.gateway_authorizations(),
        vec![Some(format!("Bot {TEST_TOKEN}")); 3]
    );
    wait_until(|| !gateway.heartbeats().is_empty(), "heartbeat sent").await;
    assert_eq!(gateway.heartbeats()[0], json!(1));
    assert_eq!(gateway.accepted_connections(), 1);

    gateway.push_message(
        2,
        message_event(
            "700000000000000101",
            "555000000000000001",
            "100000000000000001",
            "hello one",
        ),
    );
    gateway.push_message(
        3,
        message_event(
            "700000000000000102",
            "555000000000000001",
            "100000000000000001",
            "hello two",
        ),
    );
    gateway.push_message(
        4,
        message_event(
            "700000000000000103",
            "555000000000000002",
            "100000000000000002",
            "hello other",
        ),
    );
    wait_until(
        || {
            rest.sent().len() == 3
                && DiscordState::load(&state_path).is_ok_and(|state| {
                    state.is_processed("555000000000000001", "700000000000000101")
                        && state.is_processed("555000000000000001", "700000000000000102")
                        && state.is_processed("555000000000000002", "700000000000000103")
                })
        },
        "three Discord replies and persisted state",
    )
    .await;

    let sent = rest.sent();
    assert_eq!(sent[0].channel_id, "555000000000000001");
    assert_eq!(sent[0].content, "reply:hello one");
    assert_eq!(sent[1].channel_id, "555000000000000001");
    assert_eq!(sent[1].content, "reply:hello two");
    assert_eq!(sent[2].channel_id, "555000000000000002");
    assert_eq!(sent[2].content, "reply:hello other");
    for message in &sent {
        assert_eq!(message.authorization, Some(format!("Bot {TEST_TOKEN}")));
        assert_eq!(message.body["allowed_mentions"], json!({"parse": []}));
        assert_eq!(message.body["content"], json!(message.content));
        assert!(!message.body.to_string().contains("parse\": [\"everyone"));
    }
    let requests = daemon.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0]["op"], "turn");
    assert_eq!(requests[0]["session_id"], "discord-555000000000000001");
    assert_eq!(requests[0]["prompt"], "hello one");
    assert_eq!(requests[1]["session_id"], "discord-555000000000000001");
    assert_eq!(requests[1]["prompt"], "hello two");
    assert_eq!(requests[2]["session_id"], "discord-555000000000000002");
    assert_eq!(
        requests[2]["session_id"],
        session_id_for_channel("555000000000000002")
    );
    assert_eq!(gateway.identifies().len(), 1);
    assert_eq!(gateway.accepted_connections(), 1);

    running.stop().await;
    wait_until(
        || !gateway.client_closes().is_empty(),
        "clean WebSocket close",
    )
    .await;
    let state_text = fs::read_to_string(&state_path).unwrap();
    let state = DiscordState::load(&state_path).unwrap();
    assert!(state.is_processed("555000000000000001", "700000000000000102"));
    assert!(!state_text.contains(TEST_TOKEN));
    assert!(!state_text.contains("hello one"));
    assert!(!state_text.contains("reply:"));
    assert_eq!(
        fs::metadata(&state_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filters_unauthorized_bots_webhooks_self_system_and_non_text_messages() {
    let dir = TempDir::new("filters");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let daemon = ScriptedDaemon::start(socket.clone(), None, None);
    let config = test_config(&dir, &rest, Some(gateway.ws_url.clone()), socket);
    let state_path = config.state_path.clone();
    let running = RunningGateway::start(config);
    wait_until(|| gateway.ready_sent() == 1, "gateway READY").await;

    gateway.push_message(
        2,
        message_event(
            "710000000000000001",
            "555000000000000010",
            "100000000000000003",
            "unauthorized",
        ),
    );
    let mut bot_message = message_event(
        "710000000000000002",
        "555000000000000010",
        "100000000000000001",
        "bot",
    );
    bot_message["author"]["bot"] = json!(true);
    gateway.push_message(3, bot_message);
    let mut webhook_message = message_event(
        "710000000000000003",
        "555000000000000010",
        "100000000000000001",
        "webhook",
    );
    webhook_message["webhook_id"] = json!("800000000000000001");
    gateway.push_message(4, webhook_message);
    gateway.push_message(
        5,
        message_event(
            "710000000000000004",
            "555000000000000010",
            BOT_USER_ID,
            "self",
        ),
    );
    gateway.push_message(
        6,
        message_event(
            "710000000000000005",
            "555000000000000010",
            "100000000000000001",
            "   ",
        ),
    );
    let mut attachment_only = message_event(
        "710000000000000006",
        "555000000000000010",
        "100000000000000001",
        "",
    );
    attachment_only["attachments"] = json!([{"id": "1", "filename": "a.txt"}]);
    gateway.push_message(7, attachment_only);
    let mut embeds_only = message_event(
        "710000000000000007",
        "555000000000000010",
        "100000000000000001",
        "",
    );
    embeds_only["embeds"] = json!([{"title": "embed"}]);
    gateway.push_message(8, embeds_only);
    let mut system_message = message_event(
        "710000000000000008",
        "555000000000000010",
        "100000000000000001",
        "system join",
    );
    system_message["type"] = json!(1);
    gateway.push_message(9, system_message);
    let mut no_content = message_event(
        "710000000000000009",
        "555000000000000010",
        "100000000000000001",
        "",
    );
    no_content.as_object_mut().unwrap().remove("content");
    gateway.push_message(10, no_content);
    gateway.push_message(
        11,
        message_event(
            "710000000000000010",
            "555000000000000010",
            "100000000000000002",
            "allowed text",
        ),
    );
    wait_until(
        || {
            rest.sent().len() == 1
                && DiscordState::load(&state_path).is_ok_and(|state| {
                    state.is_processed("555000000000000010", "710000000000000010")
                })
        },
        "allowed message replied",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let requests = daemon.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["prompt"], "allowed text");
    assert_eq!(requests[0]["session_id"], "discord-555000000000000010");
    let sent = rest.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].content, "reply:allowed text");
    let state = DiscordState::load(&state_path).unwrap();
    for ignored in [
        "710000000000000001",
        "710000000000000002",
        "710000000000000003",
        "710000000000000004",
        "710000000000000005",
        "710000000000000006",
        "710000000000000007",
        "710000000000000008",
        "710000000000000009",
    ] {
        assert!(!state.is_processed("555000000000000010", ignored));
    }
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_errors_malformed_oversized_empty_and_chunked_answers() {
    let dir = TempDir::new("daemon_errors");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let config = test_config(&dir, &rest, Some(gateway.ws_url.clone()), socket.clone());
    let state_path = config.state_path.clone();
    let running = RunningGateway::start(config);
    wait_until(|| gateway.ready_sent() == 1, "gateway READY").await;
    let channel = "555000000000000020";

    let mut seq = 2u64;
    let mut send = |message_id: &str, prompt: &str| {
        gateway.push_message(
            seq,
            message_event(message_id, channel, "100000000000000001", prompt),
        );
        seq += 1;
    };

    send("720000000000000001", "normal");
    wait_until(
        || {
            rest.sent().len() == 1
                && DiscordState::load(&state_path)
                    .is_ok_and(|state| state.is_processed(channel, "720000000000000001"))
        },
        "unavailable daemon generic notice",
    )
    .await;
    assert_eq!(rest.sent()[0].content, GENERIC_FAILURE_NOTICE);

    let _daemon = ScriptedDaemon::start(socket.clone(), None, None);
    send("720000000000000002", "limit");
    wait_until(
        || {
            rest.sent().len() == 2
                && DiscordState::load(&state_path)
                    .is_ok_and(|state| state.is_processed(channel, "720000000000000002"))
        },
        "limit reply",
    )
    .await;
    assert_eq!(
        rest.sent()[1].content,
        safe_error_message("session_limit_exceeded")
    );

    send("720000000000000003", "provider");
    wait_until(
        || {
            rest.sent().len() == 3
                && DiscordState::load(&state_path)
                    .is_ok_and(|state| state.is_processed(channel, "720000000000000003"))
        },
        "provider reply",
    )
    .await;
    assert_eq!(rest.sent()[2].content, safe_error_message("provider_error"));

    for (index, (message_id, prompt)) in [
        ("720000000000000004", "badjson"),
        ("720000000000000005", "emptyline"),
        ("720000000000000006", "oversized"),
        ("720000000000000007", "close"),
    ]
    .into_iter()
    .enumerate()
    {
        send(message_id, prompt);
        let expected = 4 + index;
        wait_until(
            || {
                rest.sent().len() == expected
                    && DiscordState::load(&state_path)
                        .is_ok_and(|state| state.is_processed(channel, message_id))
            },
            "generic daemon failure notice",
        )
        .await;
        assert_eq!(rest.sent()[expected - 1].content, GENERIC_FAILURE_NOTICE);
    }

    send("720000000000000008", "emptyanswer");
    wait_until(
        || {
            DiscordState::load(&state_path)
                .is_ok_and(|state| state.is_processed(channel, "720000000000000008"))
        },
        "empty answer handled",
    )
    .await;
    assert_eq!(rest.sent().len(), 7);

    send("720000000000000009", "long");
    let expected_answer = long_test_answer();
    let expected_chunks = split_message(&expected_answer, MAX_DISCORD_MESSAGE_UTF16_UNITS);
    assert!(expected_chunks.len() >= 3);
    wait_until(
        || {
            rest.sent().len() == 7 + expected_chunks.len()
                && DiscordState::load(&state_path)
                    .is_ok_and(|state| state.is_processed(channel, "720000000000000009"))
        },
        "chunked long answer",
    )
    .await;
    let sent = rest.sent();
    let chunk_messages = &sent[7..];
    for message in chunk_messages {
        assert_eq!(message.channel_id, channel);
        assert_eq!(message.body["allowed_mentions"], json!({"parse": []}));
        assert!(utf16_units(&message.content) <= MAX_DISCORD_MESSAGE_UTF16_UNITS);
    }
    let joined: String = chunk_messages
        .iter()
        .map(|message| message.content.as_str())
        .collect();
    assert_eq!(joined, expected_answer);
    assert!(joined.chars().any(|ch| ch == '😀'));
    let requests = _daemon.requests();
    assert_eq!(requests.len(), 8);
    assert_eq!(
        requests
            .iter()
            .filter(|request| request["prompt"] == "long")
            .count(),
        1
    );
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rest_delivery_retries_429_and_5xx_bounded_without_replaying_turns() {
    let dir = TempDir::new("delivery");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let daemon = ScriptedDaemon::start(socket.clone(), None, None);
    let config = test_config(&dir, &rest, Some(gateway.ws_url.clone()), socket);
    let state_path = config.state_path.clone();
    let running = RunningGateway::start(config);
    wait_until(|| gateway.ready_sent() == 1, "gateway READY").await;
    let channel = "555000000000000030";

    let mut seq = 2u64;
    let mut send = |message_id: &str, prompt: &str| {
        gateway.push_message(
            seq,
            message_event(message_id, channel, "100000000000000001", prompt),
        );
        seq += 1;
    };

    rest.set_send_faults(vec![
        FakeFault {
            status: 429,
            body: json!({"message": "rate limited", "retry_after": 0.02, "global": false}),
        },
        FakeFault {
            status: 500,
            body: json!({"message": "internal error"}),
        },
    ]);
    let started = Instant::now();
    send("730000000000000001", "normal");
    wait_state_processed(&state_path, channel, "730000000000000001").await;
    assert!(started.elapsed() >= Duration::from_millis(15));
    assert_eq!(rest.send_attempts(), 3);
    assert_eq!(rest.sent().len(), 1);
    assert_eq!(rest.sent()[0].content, "safe reply");

    rest.set_send_faults(vec![FakeFault {
        status: 400,
        body: json!({"message": "bad request"}),
    }]);
    send("730000000000000002", "normal");
    wait_state_processed(&state_path, channel, "730000000000000002").await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(rest.send_attempts(), 4, "permanent 4xx must not retry");
    assert_eq!(rest.sent().len(), 1);
    assert_eq!(daemon.requests().len(), 2);

    rest.set_send_faults(vec![FakeFault {
        status: 429,
        body: json!({"message": "rate limited", "retry_after": 3600.0, "global": true}),
    }]);
    let started = Instant::now();
    send("730000000000000003", "normal");
    wait_state_processed(&state_path, channel, "730000000000000003").await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(rest.send_attempts(), 6);
    assert_eq!(rest.sent().len(), 2);

    rest.set_send_faults(vec![
        FakeFault {
            status: 500,
            body: json!({"message": "down"}),
        };
        4
    ]);
    send("730000000000000004", "normal");
    wait_state_processed(&state_path, channel, "730000000000000004").await;
    assert_eq!(rest.send_attempts(), 10);
    assert_eq!(rest.sent().len(), 2);

    send("730000000000000005", "normal");
    wait_known_sent(&rest, 3).await;
    wait_state_processed(&state_path, channel, "730000000000000005").await;
    assert_eq!(rest.send_attempts(), 11);
    let sent = rest.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].content, "safe reply");
    assert_eq!(daemon.requests().len(), 5);
    assert_eq!(
        daemon
            .requests()
            .iter()
            .filter(|request| request["prompt"] == "normal")
            .count(),
        5
    );
    let state = DiscordState::load(&state_path).unwrap();
    for index in 1..=5 {
        assert!(state.is_processed(channel, &format!("73000000000000000{index}")));
    }
    running.stop().await;
}

async fn wait_state_processed(state_path: &Path, channel: &str, message_id: &str) {
    wait_until(
        || {
            DiscordState::load(state_path)
                .is_ok_and(|state| state.is_processed(channel, message_id))
        },
        "message processed",
    )
    .await;
}

async fn wait_known_sent(rest: &FakeDiscordRest, expected: usize) {
    wait_until(|| rest.sent().len() == expected, "REST messages sent").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_uses_resume_url_session_and_sequence() {
    let dir = TempDir::new("resume");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let daemon = ScriptedDaemon::start(socket.clone(), None, None);
    let config = test_config(&dir, &rest, Some(gateway.ws_url.clone()), socket);
    let state_path = config.state_path.clone();
    let running = RunningGateway::start(config);
    wait_until(|| gateway.ready_sent() == 1, "gateway READY").await;
    let channel = "555000000000000040";
    gateway.push_message(
        2,
        message_event("740000000000000001", channel, "100000000000000001", "first"),
    );
    wait_until(
        || {
            rest.sent().len() == 1
                && DiscordState::load(&state_path)
                    .is_ok_and(|state| state.is_processed(channel, "740000000000000001"))
        },
        "first reply",
    )
    .await;
    assert_eq!(rest.sent()[0].content, "reply:first");

    gateway.push_action(ServerAction::Reconnect);
    wait_until(
        || {
            gateway.accepted_connections() == 2
                && gateway.resumes().len() == 1
                && gateway.resumed_sent() == 1
        },
        "resume handshake",
    )
    .await;
    assert_eq!(gateway.identifies().len(), 1);
    let resumes = gateway.resumes();
    assert_eq!(resumes[0]["token"], json!(TEST_TOKEN));
    assert_eq!(resumes[0]["session_id"], json!("session-1"));
    assert_eq!(resumes[0]["seq"], json!(2));
    let uris = gateway.connection_uris();
    assert_eq!(uris.len(), 2);
    assert!(uris[1].starts_with("/resume"), "resume URI was {uris:?}");
    assert!(uris[1].contains("v=10"));
    assert!(uris[1].contains("encoding=json"));

    gateway.push_message(
        3,
        message_event(
            "740000000000000002",
            channel,
            "100000000000000001",
            "second",
        ),
    );
    wait_until(
        || {
            rest.sent().len() == 2
                && DiscordState::load(&state_path)
                    .is_ok_and(|state| state.is_processed(channel, "740000000000000002"))
        },
        "second reply after resume",
    )
    .await;
    assert_eq!(rest.sent()[1].content, "reply:second");
    assert_eq!(gateway.accepted_connections(), 2);
    let requests = daemon.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["session_id"], format!("discord-{channel}"));
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_event_queue_reconnects_without_advancing_sequence_and_replays_messages() {
    let dir = TempDir::new("queue_backpressure");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon =
        ScriptedDaemon::start(socket.clone(), Some(started_tx), Some(Arc::clone(&release)));
    let config = test_config(&dir, &rest, Some(gateway.ws_url.clone()), socket);
    let state_path = config.state_path.clone();
    let running = RunningGateway::start(config);
    wait_until(|| gateway.ready_sent() == 1, "gateway READY").await;
    let channel = "555000000000000070";
    gateway.push_message(
        2,
        message_event(
            "770000000000000000",
            channel,
            "100000000000000001",
            "slow first",
        ),
    );
    tokio::time::timeout(Duration::from_secs(6), started_rx.recv())
        .await
        .expect("slow daemon request should start")
        .unwrap();

    // One in-flight message plus the 256-slot worker queue; the 258th
    // message overflows and must trigger a resumable reconnect.
    for index in 0..257usize {
        gateway.push_message(
            3 + index as u64,
            message_event(
                &format!("77000000000001{index:04}"),
                channel,
                "100000000000000001",
                &format!("queued-{index}"),
            ),
        );
    }
    wait_until(
        || !gateway.resumes().is_empty() && gateway.accepted_connections() >= 2,
        "backpressure reconnect",
    )
    .await;
    assert_eq!(gateway.identifies().len(), 1);
    assert_eq!(gateway.resumes()[0]["seq"], json!(258));

    release.notify_one();
    wait_until(
        || rest.sent().len() == 258 && daemon.requests().len() == 258,
        "all queued replies after replay",
    )
    .await;
    let replies: HashSet<String> = rest.sent().into_iter().map(|sent| sent.content).collect();
    assert_eq!(replies.len(), 258);
    assert!(replies.contains("slow final"));
    for index in 0..257usize {
        assert!(
            replies.contains(&format!("reply:queued-{index}")),
            "missing reply for queued message {index}"
        );
    }
    let prompts: HashSet<String> = daemon
        .requests()
        .into_iter()
        .filter_map(|request| request["prompt"].as_str().map(str::to_string))
        .collect();
    assert_eq!(prompts.len(), 258);
    assert!(prompts.contains("slow first"));
    for index in 0..257usize {
        assert!(prompts.contains(&format!("queued-{index}")));
    }
    wait_until(
        || {
            DiscordState::load(&state_path)
                .is_ok_and(|state| state.is_processed(channel, "770000000000010256"))
        },
        "last replayed message persisted",
    )
    .await;
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_session_and_close_codes_backoff_and_fall_back_to_identify() {
    let dir = TempDir::new("close_codes");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let _daemon = ScriptedDaemon::start(socket.clone(), None, None);
    let config = test_config(&dir, &rest, Some(gateway.ws_url.clone()), socket);
    let running = RunningGateway::start(config);
    wait_until(|| gateway.ready_sent() == 1, "first READY").await;

    gateway.push_action(ServerAction::InvalidSession(false));
    wait_until(
        || gateway.accepted_connections() >= 2 && gateway.ready_sent() >= 2,
        "fresh identify after invalid session",
    )
    .await;
    assert_eq!(gateway.identifies().len(), 2);
    assert_eq!(gateway.resumes().len(), 0);

    gateway.push_action(ServerAction::Close(4009));
    wait_until(
        || gateway.accepted_connections() >= 3 && gateway.ready_sent() >= 3,
        "fresh identify after invalid sequence close",
    )
    .await;
    assert_eq!(gateway.identifies().len(), 3);
    assert_eq!(gateway.resumes().len(), 0);

    gateway.push_action(ServerAction::Close(4000));
    wait_until(
        || {
            gateway.accepted_connections() >= 4
                && gateway.resumes().len() == 1
                && gateway.resumed_sent() >= 1
        },
        "resume after resumable close",
    )
    .await;
    assert_eq!(gateway.identifies().len(), 3);
    assert_eq!(gateway.resumes().len(), 1);
    let resumes = gateway.resumes();
    assert_eq!(resumes[0]["session_id"], json!("session-1"));
    assert_eq!(resumes[0]["seq"], json!(1));

    let channel = "555000000000000050";
    gateway.push_message(
        2,
        message_event(
            "750000000000000001",
            channel,
            "100000000000000001",
            "after closes",
        ),
    );
    wait_until(
        || rest.sent().len() == 1,
        "reply after close-code reconnects",
    )
    .await;
    assert_eq!(rest.sent()[0].content, "reply:after closes");
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_ack_timeout_reconnects_with_resume_without_busy_loop() {
    let dir = TempDir::new("heartbeat_timeout");
    let scripts = vec![
        GatewayScript {
            heartbeat_interval_ms: 40,
            ack_heartbeats: false,
            ..GatewayScript::default()
        },
        GatewayScript {
            heartbeat_interval_ms: 5000,
            ack_heartbeats: true,
            ..GatewayScript::default()
        },
    ];
    let gateway = FakeGateway::start(TEST_TOKEN, scripts).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let _daemon = ScriptedDaemon::start(socket.clone(), None, None);
    let config = test_config(&dir, &rest, Some(gateway.ws_url.clone()), socket);
    let running = RunningGateway::start(config);
    wait_until(
        || {
            gateway.accepted_connections() >= 2
                && gateway.resumes().len() == 1
                && gateway.resumed_sent() >= 1
        },
        "resume after heartbeat ACK timeout",
    )
    .await;
    assert!(!gateway.heartbeats().is_empty());
    let resumes = gateway.resumes();
    assert_eq!(resumes[0]["token"], json!(TEST_TOKEN));
    assert_eq!(resumes[0]["session_id"], json!("session-1"));
    assert_eq!(resumes[0]["seq"], json!(1));
    assert_eq!(gateway.identifies().len(), 1);
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert!(
        gateway.accepted_connections() <= 3,
        "reconnect loop must stay bounded"
    );
    let channel = "555000000000000060";
    gateway.push_message(
        2,
        message_event(
            "760000000000000001",
            channel,
            "100000000000000001",
            "healthy again",
        ),
    );
    wait_until(|| rest.sent().len() == 1, "reply after heartbeat resume").await;
    assert_eq!(rest.sent()[0].content, "reply:healthy again");
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_does_not_duplicate_messages_and_daemon_session_survives_restart() {
    let dir = TempDir::new("restart");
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

    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let config = test_config(
        &dir,
        &rest,
        Some(gateway.ws_url.clone()),
        daemon_cfg.socket_path.clone(),
    );
    let state_path = config.state_path.clone();
    let mut running = RunningGateway::start(config.clone());
    wait_until(|| gateway.ready_sent() == 1, "first gateway READY").await;
    let channel = "555000000000000070";

    gateway.push_message(
        2,
        message_event(
            "770000000000000001",
            channel,
            "100000000000000001",
            "hello one",
        ),
    );
    wait_until(
        || {
            rest.sent().len() == 1
                && DiscordState::load(&state_path)
                    .is_ok_and(|state| state.is_processed(channel, "770000000000000001"))
        },
        "first daemon reply",
    )
    .await;
    assert_eq!(rest.sent()[0].content, "ack#1:hello one");
    assert_eq!(seen.lock().unwrap().len(), 1);

    gateway.push_message(
        3,
        message_event(
            "770000000000000001",
            channel,
            "100000000000000001",
            "hello one",
        ),
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(rest.sent().len(), 1);
    assert_eq!(seen.lock().unwrap().len(), 1);

    running.stop().await;
    wait_until(
        || !gateway.client_closes().is_empty(),
        "first gateway close",
    )
    .await;
    running = RunningGateway::start(config.clone());
    wait_until(
        || gateway.ready_sent() >= 2,
        "second gateway READY after restart",
    )
    .await;
    gateway.push_message(
        4,
        message_event(
            "770000000000000001",
            channel,
            "100000000000000001",
            "hello one",
        ),
    );
    gateway.push_message(
        5,
        message_event(
            "770000000000000002",
            channel,
            "100000000000000001",
            "hello two",
        ),
    );
    wait_until(
        || {
            rest.sent().len() == 2
                && DiscordState::load(&state_path)
                    .is_ok_and(|state| state.is_processed(channel, "770000000000000002"))
        },
        "second daemon reply after gateway restart",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let sent = rest.sent();
    assert_eq!(sent[0].content, "ack#1:hello one");
    assert_eq!(sent[1].content, "ack#2:hello two");
    assert_eq!(seen.lock().unwrap().len(), 2);

    let _ = daemon_stop.send(());
    daemon_handle.await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&fs::read_to_string(&daemon_cfg.health_path).unwrap())
            .unwrap()["state"],
        "stopped"
    );
    let (stub2, seen2) = StubProvider::new();
    let daemon2 = Daemon::new(daemon_cfg.clone(), stub2);
    let (daemon_stop2, daemon_rx2) = oneshot::channel();
    let daemon_handle2 = tokio::spawn(async move {
        daemon2
            .run_with_shutdown(async move {
                let _ = daemon_rx2.await;
            })
            .await
            .unwrap();
    });
    wait_for_daemon_ready(&daemon_cfg.health_path).await;
    gateway.push_message(
        6,
        message_event(
            "770000000000000003",
            channel,
            "100000000000000001",
            "hello three",
        ),
    );
    wait_until(
        || {
            rest.sent().len() == 3
                && DiscordState::load(&state_path)
                    .is_ok_and(|state| state.is_processed(channel, "770000000000000003"))
        },
        "third daemon reply after daemon restart",
    )
    .await;
    assert_eq!(rest.sent()[2].content, "ack#3:hello three");
    {
        let seen2 = seen2.lock().unwrap();
        assert_eq!(seen2.len(), 1);
        assert_eq!(seen2[0].1.len(), 5);
        assert_eq!(seen2[0].1[1].content, "hello one");
        assert_eq!(seen2[0].1[3].content, "hello two");
    }
    {
        let store = Store::open(&daemon_cfg.database_path).unwrap();
        let messages = store.load_messages(&format!("discord-{channel}")).unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|message| message.role)
                .collect::<Vec<_>>(),
            vec![
                MessageRole::System,
                MessageRole::User,
                MessageRole::Assistant,
                MessageRole::User,
                MessageRole::Assistant,
                MessageRole::User,
                MessageRole::Assistant,
            ]
        );
        assert_eq!(messages[1].content, "hello one");
        assert_eq!(messages[3].content, "hello two");
        assert_eq!(messages[5].content, "hello three");
    }
    let state_text = fs::read_to_string(&state_path).unwrap();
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
    assert_eq!(health["turns_completed"], 1);
    assert_eq!(health["turns_failed"], 0);
    assert!(!health_text.contains(TEST_TOKEN));
    assert!(!health_text.contains("hello one"));
    assert!(!health_text.contains("ack#"));

    running.stop().await;
    let _ = daemon_stop2.send(());
    daemon_handle2.await.unwrap();
}

fn binary_workdir(dir: &TempDir) -> PathBuf {
    let path = dir.path().join("work").join("a").join("b");
    fs::create_dir_all(&path).unwrap();
    path
}

fn spawn_gateway_binary(
    dir: &TempDir,
    api_base_url: &str,
    gateway_url: Option<&str>,
    daemon_socket: &Path,
    state_path: &Path,
) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet-discord"));
    command
        .env_clear()
        .env("TACET_DISCORD_BOT_TOKEN", TEST_TOKEN)
        .env("TACET_DISCORD_ALLOWED_USER_IDS", ALLOWED_USERS)
        .env("TACET_DAEMON_SOCKET", daemon_socket)
        .env("TACET_DISCORD_API_BASE_URL", api_base_url)
        .env("TACET_DISCORD_STATE_PATH", state_path)
        .env("TACET_DISCORD_RETRY_BACKOFF_MS", "5")
        .env("TACET_DISCORD_SHUTDOWN_GRACE_SECS", "2")
        .current_dir(binary_workdir(dir))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(url) = gateway_url {
        command.env("TACET_DISCORD_GATEWAY_URL", url);
    }
    command.spawn().unwrap()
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigint_idle_shuts_down_cleanly_and_logs_only_json_to_stderr() {
    let dir = TempDir::new("sigint_idle");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let state_path = dir.path().join("discord-state.json");
    let mut child = spawn_gateway_binary(
        &dir,
        &rest.base_url,
        Some(&gateway.ws_url),
        &socket,
        &state_path,
    );
    let pid = child.id();
    wait_until(|| gateway.ready_sent() == 1, "binary gateway READY").await;
    send_signal(pid, "-INT");
    let status = wait_child_exit(&mut child, Duration::from_secs(5), "gateway SIGINT exit").await;
    let (stdout, stderr) = collect_child_output(child);
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert!(stdout.is_empty(), "stdout: {stdout}");
    let logs = parse_json_logs(&stderr);
    assert!(logs
        .iter()
        .any(|log| log["event"] == "discord_gateway_ready"));
    assert!(logs
        .iter()
        .any(|log| log["event"] == "discord_gateway_stopped"));
    assert!(!stderr.contains(TEST_TOKEN));
    assert!(!stdout.contains(TEST_TOKEN));
    assert!(!stderr.contains(OTHER_TOKEN));
    let state_text = fs::read_to_string(&state_path).unwrap();
    let state: Value = serde_json::from_str(&state_text).unwrap();
    assert_eq!(state["channels"], json!({}));
    assert!(!state_text.contains(TEST_TOKEN));
    assert_eq!(
        fs::metadata(&state_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    wait_until(
        || !gateway.client_closes().is_empty(),
        "clean WS close on SIGINT",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn binary_retries_rest_500_and_429_with_clean_structured_logs() {
    let dir = TempDir::new("binary_retry");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    rest.set_send_faults(vec![
        FakeFault {
            status: 500,
            body: json!({"message": "internal error"}),
        },
        FakeFault {
            status: 429,
            body: json!({"message": "rate limited", "retry_after": 0.01, "global": false}),
        },
    ]);
    let socket = dir.path().join("daemon.sock");
    let _daemon = ScriptedDaemon::start(socket.clone(), None, None);
    let state_path = dir.path().join("discord-state.json");
    let mut child = spawn_gateway_binary(
        &dir,
        &rest.base_url,
        Some(&gateway.ws_url),
        &socket,
        &state_path,
    );
    let pid = child.id();
    wait_until(|| gateway.ready_sent() == 1, "binary gateway READY").await;
    let channel = "555000000000000080";
    gateway.push_message(
        2,
        message_event(
            "780000000000000001",
            channel,
            "100000000000000001",
            "normal",
        ),
    );
    wait_until(
        || {
            rest.sent().len() == 1
                && DiscordState::load(&state_path)
                    .is_ok_and(|state| state.is_processed(channel, "780000000000000001"))
        },
        "retried reply delivered",
    )
    .await;
    send_signal(pid, "-TERM");
    let status = wait_child_exit(&mut child, Duration::from_secs(5), "gateway exit").await;
    let (stdout, stderr) = collect_child_output(child);
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert!(stdout.is_empty(), "stdout: {stdout}");
    let logs = parse_json_logs(&stderr);
    assert!(logs.iter().any(|log| {
        log["event"] == "discord_send_retry"
            && log["code"] == "discord_http_error"
            && log["status"] == 500
    }));
    assert!(logs.iter().any(|log| {
        log["event"] == "discord_send_retry"
            && log["code"] == "discord_rate_limited"
            && log["retry_after_ms"] == 10
    }));
    assert_eq!(rest.send_attempts(), 3);
    assert_eq!(rest.sent()[0].content, "safe reply");
    assert!(!stderr.contains(TEST_TOKEN));
    assert!(!stdout.contains(TEST_TOKEN));
    assert!(!stderr.contains("normal"));
    assert!(!stderr.contains("safe reply"));
    assert!(!stderr.contains("daemon.sock"));
    let state_text = fs::read_to_string(&state_path).unwrap();
    assert!(!state_text.contains(TEST_TOKEN));
    assert!(!state_text.contains("normal"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_during_in_flight_turn_finishes_reply_and_persists_state() {
    let dir = TempDir::new("sigterm_inflight");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon =
        ScriptedDaemon::start(socket.clone(), Some(started_tx), Some(Arc::clone(&release)));
    let state_path = dir.path().join("discord-state.json");
    let mut child = spawn_gateway_binary(
        &dir,
        &rest.base_url,
        Some(&gateway.ws_url),
        &socket,
        &state_path,
    );
    let pid = child.id();
    wait_until(|| gateway.ready_sent() == 1, "binary gateway READY").await;
    let channel = "555000000000000090";
    gateway.push_message(
        2,
        message_event(
            "790000000000000001",
            channel,
            "100000000000000001",
            "slow secret prompt payload",
        ),
    );
    tokio::time::timeout(Duration::from_secs(6), started_rx.recv())
        .await
        .expect("slow daemon request should start")
        .unwrap();
    send_signal(pid, "-TERM");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        child.try_wait().unwrap().is_none(),
        "gateway must wait for the in-flight turn within grace"
    );
    release.notify_one();
    let status = wait_child_exit(&mut child, Duration::from_secs(5), "gateway SIGTERM exit").await;
    let (stdout, stderr) = collect_child_output(child);
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert!(stdout.is_empty(), "stdout: {stdout}");
    let logs = parse_json_logs(&stderr);
    assert!(logs
        .iter()
        .any(|log| log["event"] == "discord_gateway_stopped"));
    assert!(logs.iter().any(|log| {
        log["event"] == "reply_sent" && log["channel_id"] == channel && log["chunks"] == 1
    }));
    assert!(!stderr.contains(TEST_TOKEN));
    assert!(!stdout.contains(TEST_TOKEN));
    assert!(!stderr.contains("slow secret prompt payload"));
    assert!(!stderr.contains("slow final"));
    let sent = rest.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].channel_id, channel);
    assert_eq!(sent[0].content, "slow final");
    let state_text = fs::read_to_string(&state_path).unwrap();
    let state = DiscordState::load(&state_path).unwrap();
    assert!(state.is_processed(channel, "790000000000000001"));
    assert!(!state_text.contains(TEST_TOKEN));
    assert!(!state_text.contains("slow final"));
    assert_eq!(daemon.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_drains_queued_events_within_grace() {
    let dir = TempDir::new("sigterm_queued");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon =
        ScriptedDaemon::start(socket.clone(), Some(started_tx), Some(Arc::clone(&release)));
    let state_path = dir.path().join("discord-state.json");
    let mut child = spawn_gateway_binary(
        &dir,
        &rest.base_url,
        Some(&gateway.ws_url),
        &socket,
        &state_path,
    );
    let pid = child.id();
    wait_until(|| gateway.ready_sent() == 1, "binary gateway READY").await;
    let channel = "555000000000000092";
    gateway.push_message(
        2,
        message_event(
            "790000000000000011",
            channel,
            "100000000000000001",
            "slow first",
        ),
    );
    tokio::time::timeout(Duration::from_secs(6), started_rx.recv())
        .await
        .expect("slow daemon request should start")
        .unwrap();
    gateway.push_message(
        3,
        message_event(
            "790000000000000012",
            channel,
            "100000000000000001",
            "queued one",
        ),
    );
    gateway.push_message(
        4,
        message_event(
            "790000000000000013",
            channel,
            "100000000000000001",
            "queued two",
        ),
    );
    wait_until(
        || gateway.dispatches_sent() == 3,
        "queued dispatches delivered",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    send_signal(pid, "-TERM");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        child.try_wait().unwrap().is_none(),
        "gateway must wait for queued events within grace"
    );
    release.notify_one();
    let status = wait_child_exit(
        &mut child,
        Duration::from_secs(5),
        "gateway SIGTERM drain exit",
    )
    .await;
    let (stdout, stderr) = collect_child_output(child);
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert!(stdout.is_empty(), "stdout: {stdout}");
    let logs = parse_json_logs(&stderr);
    assert!(logs
        .iter()
        .any(|log| log["event"] == "discord_gateway_stopped"));
    assert_eq!(
        logs.iter()
            .filter(|log| log["event"] == "reply_sent" && log["channel_id"] == channel)
            .count(),
        3
    );
    let sent = rest.sent();
    assert_eq!(
        sent.iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        vec!["slow final", "reply:queued one", "reply:queued two"]
    );
    let state = DiscordState::load(&state_path).unwrap();
    assert!(state.is_processed(channel, "790000000000000011"));
    assert!(state.is_processed(channel, "790000000000000012"));
    assert!(state.is_processed(channel, "790000000000000013"));
    assert_eq!(daemon.requests().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_signal_forces_prompt_exit_without_claiming_persistence() {
    let dir = TempDir::new("second_signal");
    let gateway = FakeGateway::start(TEST_TOKEN, vec![]).await;
    let rest = FakeDiscordRest::start(TEST_TOKEN, &gateway.ws_url).await;
    let socket = dir.path().join("daemon.sock");
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let _daemon = ScriptedDaemon::start(socket.clone(), Some(started_tx), Some(release));
    let state_path = dir.path().join("discord-state.json");
    let mut child = spawn_gateway_binary(
        &dir,
        &rest.base_url,
        Some(&gateway.ws_url),
        &socket,
        &state_path,
    );
    let pid = child.id();
    wait_until(|| gateway.ready_sent() == 1, "binary gateway READY").await;
    let channel = "555000000000000091";
    gateway.push_message(
        2,
        message_event(
            "790000000000000002",
            channel,
            "100000000000000001",
            "slow secret prompt payload",
        ),
    );
    tokio::time::timeout(Duration::from_secs(6), started_rx.recv())
        .await
        .expect("slow daemon request should start")
        .unwrap();
    send_signal(pid, "-TERM");
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(child.try_wait().unwrap().is_none());
    send_signal(pid, "-TERM");
    let status = wait_child_exit(&mut child, Duration::from_secs(2), "forced exit").await;
    let (stdout, stderr) = collect_child_output(child);
    assert!(!status.success(), "forced shutdown must not exit 0");
    assert!(stdout.is_empty(), "stdout: {stdout}");
    let logs = parse_json_logs(&stderr);
    assert!(logs.iter().any(|log| {
        log["event"] == "discord_shutdown_forced" && log["reason"] == "second_signal"
    }));
    assert!(logs
        .iter()
        .any(|log| log["event"] == "gateway_failed" && log["code"] == "shutdown_forced"));
    assert!(!stderr.contains(TEST_TOKEN));
    assert!(!stderr.contains("slow final"));
    assert!(rest.sent().is_empty());
    let state = DiscordState::load(&state_path).unwrap_or_default();
    assert!(!state.is_processed(channel, "790000000000000002"));
}
