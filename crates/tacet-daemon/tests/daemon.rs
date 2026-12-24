use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tacet_core::engine::EngineConfig;
use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall};
use tacet_core::memory::{ConversationMessage, ConversationRole, SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_daemon::{Daemon, DaemonConfig, DaemonError, MAX_REQUEST_BYTES};
use tacet_store::{MessageRole, RetentionPolicy, Store};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;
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
            "tacet_daemon_{label}_{}_{ts}_{seq}",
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
    config
}

type Seen = Arc<Mutex<Vec<(String, Vec<ConversationMessage>)>>>;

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
        _tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        self.seen
            .lock()
            .unwrap()
            .push((current_user_input.to_string(), history.messages().to_vec()));

        if current_user_input.starts_with("fail") {
            return Box::pin(async { Err("simulated provider failure".to_string()) });
        }
        if current_user_input == "slow" {
            let started = self.started.clone();
            let release = self.release.clone();
            return Box::pin(async move {
                if let Some(started) = started {
                    let _ = started.send(());
                }
                if let Some(release) = release {
                    release.notified().await;
                }
                Ok(final_response("slow answer", TokenUsage::default()))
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

async fn wait_for_health_state(path: &Path, expected: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(value) = serde_json::from_str::<Value>(&content) {
                if value["state"].as_str() == Some(expected) {
                    return;
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for health state {expected}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn wait_for_health_state_sync(path: &Path, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(value) = serde_json::from_str::<Value>(&content) {
                if value["state"].as_str() == Some(expected) {
                    return;
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for health state {expected}"
        );
        std::thread::sleep(Duration::from_millis(10));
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
    wait_for_health_state(&health_path, "ready").await;
    (shutdown_tx, handle)
}

async fn send_raw_on(
    writer: &mut OwnedWriteHalf,
    reader: &mut BufReader<OwnedReadHalf>,
    raw: &str,
) -> Value {
    writer.write_all(raw.as_bytes()).await.unwrap();
    writer.write_all(b"\n").await.unwrap();
    writer.flush().await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert!(
        !line.is_empty(),
        "daemon closed the connection without a response"
    );
    serde_json::from_str(&line).unwrap()
}

async fn try_request(socket: &Path, request: &Value) -> Result<Value, String> {
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|err| err.to_string())?;
    let (read_half, write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut writer = write_half;
    let raw = request.to_string();
    writer
        .write_all(raw.as_bytes())
        .await
        .map_err(|err| err.to_string())?;
    writer
        .write_all(b"\n")
        .await
        .map_err(|err| err.to_string())?;
    writer.flush().await.map_err(|err| err.to_string())?;
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .await
        .map_err(|err| err.to_string())?;
    if line.is_empty() {
        return Err("connection closed".to_string());
    }
    serde_json::from_str(&line).map_err(|err| err.to_string())
}

async fn request(socket: &Path, request: &Value) -> Value {
    try_request(socket, request).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socket_round_trip_persists_turns_archives_events_and_health() {
    let tmp = TempDir::new("roundtrip");
    let config = base_config(
        &tmp,
        EngineConfig {
            max_tool_calls: Some(1),
            ..EngineConfig::default()
        },
        Duration::from_secs(2),
    );
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)));
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    let socket_mode = fs::metadata(&config.socket_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(socket_mode, 0o600, "socket must be owner-only");

    let health = request(&config.socket_path, &json!({"op": "health"})).await;
    assert_eq!(health["ok"], true);
    assert_eq!(health["op"], "health");
    assert_eq!(health["health"]["state"], "ready");
    assert_eq!(health["health"]["turns_completed"], 0);
    assert_eq!(health["health"]["turns_failed"], 0);
    assert!(health["health"]["last_turn_at"].is_null());

    let prompt1 = "use-tool prompt-sentinel-not-echoed";
    let r1 = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "sess-1", "prompt": prompt1}),
    )
    .await;
    assert_eq!(r1["ok"], true, "response: {r1}");
    assert_eq!(r1["op"], "turn");
    assert_eq!(r1["session_id"], "sess-1");
    let answer1 = r1["answer"].as_str().unwrap().to_string();
    assert_eq!(r1["metrics"]["tool_calls_count"], 1);
    let kinds1: Vec<&str> = r1["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    for expected in [
        "turn_started",
        "tool_started",
        "tool_completed",
        "scratchpad_purged",
        "tool_budget_exhausted",
        "turn_completed",
    ] {
        assert!(
            kinds1.contains(&expected),
            "missing event {expected} in {kinds1:?}"
        );
    }
    assert_eq!(kinds1.first(), Some(&"turn_started"));
    assert_eq!(kinds1.last(), Some(&"turn_completed"));
    let turn_started = r1["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["type"] == "turn_started")
        .unwrap();
    assert!(
        turn_started.get("user_input").is_none(),
        "turn_started must not echo the raw prompt"
    );
    assert!(
        !r1.to_string().contains("prompt-sentinel-not-echoed"),
        "raw prompt must not be echoed in structured events"
    );

    let prompt2 = "second prompt";
    let r2 = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "sess-1", "prompt": prompt2}),
    )
    .await;
    assert_eq!(r2["ok"], true, "response: {r2}");
    let answer2 = r2["answer"].as_str().unwrap().to_string();
    let kinds2: Vec<&str> = r2["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert!(kinds2.contains(&"turn_started"));
    assert!(kinds2.contains(&"turn_completed"));
    assert!(!kinds2.contains(&"tool_started"));

    let health = request(&config.socket_path, &json!({"op": "health"})).await;
    assert_eq!(health["health"]["state"], "ready");
    assert_eq!(health["health"]["turns_completed"], 2);
    assert_eq!(health["health"]["turns_failed"], 0);
    assert!(health["health"]["last_turn_at"].is_number());

    let store = Store::open(&config.database_path).unwrap();
    let messages = store.load_messages("sess-1").unwrap();
    assert_eq!(
        messages.iter().map(|m| m.role).collect::<Vec<_>>(),
        vec![
            MessageRole::System,
            MessageRole::User,
            MessageRole::Assistant,
            MessageRole::User,
            MessageRole::Assistant,
        ]
    );
    assert_eq!(
        messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        vec![
            config.system_prompt.as_str(),
            prompt1,
            answer1.as_str(),
            prompt2,
            answer2.as_str(),
        ]
    );
    assert_eq!(
        messages.iter().map(|m| m.position).collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4]
    );
    assert!(messages.iter().all(|m| matches!(
        m.role,
        MessageRole::System | MessageRole::User | MessageRole::Assistant
    )));
    assert!(messages.iter().all(|m| {
        !m.content.contains("ToolRequest") && !m.content.contains("BoundedToolResult")
    }));

    let archives = store.load_archived_turns("sess-1").unwrap();
    assert_eq!(archives.len(), 1);
    assert_eq!(archives[0].turn_index, 0);
    let entries = archives[0].payload["entries"].as_array().unwrap();
    assert!(!entries.is_empty());
    assert!(archives[0].payload.to_string().contains("list_files"));
    drop(store);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
    assert!(!config.socket_path.exists());
    let disk: Value =
        serde_json::from_str(&fs::read_to_string(&config.health_path).unwrap()).unwrap();
    assert_eq!(disk["state"], "stopped");
    assert_eq!(disk["turns_completed"], 2);
    assert_eq!(disk["turns_failed"], 0);
    assert!(disk["last_turn_at"].is_number());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restarted_daemon_resumes_session_and_appends_after_last_position() {
    let tmp = TempDir::new("restart");
    let config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));

    {
        let seen1: Seen = Arc::new(Mutex::new(Vec::new()));
        let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen1)));
        let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
        let response = request(
            &config.socket_path,
            &json!({"op": "turn", "session_id": "persist-session", "prompt": "first prompt"}),
        )
        .await;
        assert_eq!(response["ok"], true, "response: {response}");
        shutdown_tx.send(()).unwrap();
        handle.await.unwrap().unwrap();
    }

    let first_answer = {
        let store = Store::open(&config.database_path).unwrap();
        let messages = store.load_messages("persist-session").unwrap();
        assert_eq!(messages.len(), 3);
        messages[2].content.clone()
    };

    let seen2: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen2)));
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
    let response = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "persist-session", "prompt": "follow up"}),
    )
    .await;
    assert_eq!(response["ok"], true, "response: {response}");
    let answer2 = response["answer"].as_str().unwrap().to_string();

    {
        let seen = seen2.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "follow up");
        assert_eq!(
            seen[0].1,
            vec![
                ConversationMessage {
                    role: ConversationRole::System,
                    content: config.system_prompt.clone(),
                },
                ConversationMessage {
                    role: ConversationRole::User,
                    content: "first prompt".to_string(),
                },
                ConversationMessage {
                    role: ConversationRole::Assistant,
                    content: first_answer,
                },
            ]
        );
    }

    let store = Store::open(&config.database_path).unwrap();
    let messages = store.load_messages("persist-session").unwrap();
    assert_eq!(messages.len(), 5);
    assert_eq!(
        messages.iter().map(|m| m.position).collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4]
    );
    assert_eq!(messages[3].content, "follow up");
    assert_eq!(messages[4].content, answer2);
    assert!(store
        .load_archived_turns("persist-session")
        .unwrap()
        .is_empty());
    drop(store);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_restored_history_is_compacted_before_first_prompt() {
    let tmp = TempDir::new("compaction");
    let config = base_config(
        &tmp,
        EngineConfig {
            history_max_chars: 1800,
            history_keep_recent_turns: 2,
            ..EngineConfig::default()
        },
        Duration::from_secs(2),
    );
    let recent = [
        ("recent-user-1", "recent-answer-1"),
        ("recent-user-2", "recent-answer-2"),
    ];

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
        for (user, answer) in recent {
            store
                .append_message("long-session", MessageRole::User, user)
                .unwrap();
            store
                .append_message("long-session", MessageRole::Assistant, answer)
                .unwrap();
        }
        let raw_chars: usize = store
            .load_messages("long-session")
            .unwrap()
            .iter()
            .map(|message| message.content.chars().count())
            .sum();
        assert!(raw_chars > 1500);
    }

    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)));
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
    let response = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "long-session", "prompt": "follow-up"}),
    )
    .await;
    assert_eq!(response["ok"], true, "response: {response}");
    let events = response["events"].as_array().unwrap();
    let compaction_event = events
        .iter()
        .find(|event| event["type"] == "history_compacted")
        .expect("resume compaction must emit a history_compacted event");
    assert!(compaction_event["removed"].as_u64().unwrap() > 0);

    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "follow-up");
        let history = &seen[0].1;
        let total_chars: usize = history
            .iter()
            .map(|message| message.content.chars().count())
            .sum();
        assert!(
            total_chars <= 1800,
            "first prompt history has {total_chars} chars"
        );
        assert_eq!(history.len(), 6);
        assert_eq!(history[0].role, ConversationRole::System);
        assert_eq!(history[0].content, config.system_prompt);
        assert_eq!(history[1].role, ConversationRole::Assistant);
        assert!(history[1].content.starts_with("[Mémoire compactée :"));
        assert_eq!(history[2].content, recent[0].0);
        assert_eq!(history[3].content, recent[0].1);
        assert_eq!(history[4].content, recent[1].0);
        assert_eq!(history[5].content, recent[1].1);
    }

    let store = Store::open(&config.database_path).unwrap();
    let messages = store.load_messages("long-session").unwrap();
    assert_eq!(
        messages.len(),
        13,
        "raw stored transcript keeps old rows and appends the new pair"
    );
    assert!(messages[1].content.starts_with("old-user-0 "));
    assert_eq!(
        messages[1].content.chars().count(),
        "old-user-0 ".len() + 500
    );
    assert_eq!(messages[11].content, "follow-up");
    assert!(store
        .load_archived_turns("long-session")
        .unwrap()
        .is_empty());
    drop(store);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn protocol_errors_and_provider_failure_keep_daemon_alive() {
    let tmp = TempDir::new("errors");
    let config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)));
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    let stream = UnixStream::connect(&config.socket_path).await.unwrap();
    let (read_half, write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut writer = write_half;

    let health_only = send_raw_on(
        &mut writer,
        &mut reader,
        r#"{"op":"health","session_id":"ghost-health"}"#,
    )
    .await;
    assert_eq!(health_only["ok"], true);
    assert_eq!(health_only["health"]["state"], "ready");
    let db_bytes = fs::read(&config.database_path).unwrap();
    assert!(!db_bytes
        .windows(b"ghost-health".len())
        .any(|window| window == b"ghost-health"));

    let invalid = send_raw_on(&mut writer, &mut reader, "{not json").await;
    assert_eq!(invalid["ok"], false);
    assert_eq!(invalid["error"]["code"], "invalid_json");

    let unknown = send_raw_on(&mut writer, &mut reader, r#"{"op":"unknown"}"#).await;
    assert_eq!(unknown["ok"], false);
    assert_eq!(unknown["error"]["code"], "unknown_op");

    let missing = send_raw_on(
        &mut writer,
        &mut reader,
        r#"{"op":"turn","session_id":"x"}"#,
    )
    .await;
    assert_eq!(missing["ok"], false);
    assert_eq!(missing["error"]["code"], "invalid_request");

    let empty = send_raw_on(
        &mut writer,
        &mut reader,
        r#"{"op":"turn","session_id":"x","prompt":"   "}"#,
    )
    .await;
    assert_eq!(empty["ok"], false);
    assert_eq!(empty["error"]["code"], "invalid_request");

    let sentinel = "provider-failure-prompt-sentinel";
    let failure_request = json!({
        "op": "turn",
        "session_id": "new-failed",
        "prompt": format!("fail {sentinel}"),
    });
    let failed = send_raw_on(&mut writer, &mut reader, &failure_request.to_string()).await;
    assert_eq!(failed["ok"], false, "response: {failed}");
    assert_eq!(failed["error"]["code"], "provider_error");
    assert_eq!(failed["session_id"], "new-failed");
    assert!(!failed.to_string().contains(sentinel));
    let failed_kinds: Vec<&str> = failed["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert!(failed_kinds.contains(&"turn_started"));
    assert!(!failed_kinds.contains(&"turn_completed"));

    let health = send_raw_on(&mut writer, &mut reader, r#"{"op":"health"}"#).await;
    assert_eq!(health["ok"], true);
    assert_eq!(health["health"]["state"], "ready");
    assert_eq!(health["health"]["turns_completed"], 0);
    assert_eq!(health["health"]["turns_failed"], 1);
    drop(writer);
    drop(reader);

    let store = Store::open(&config.database_path).unwrap();
    assert!(store.load_messages("new-failed").unwrap().is_empty());
    assert!(store.load_archived_turns("new-failed").unwrap().is_empty());
    drop(store);

    let recovered = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "healthy", "prompt": "hello"}),
    )
    .await;
    assert_eq!(recovered["ok"], true, "response: {recovered}");
    let health = request(&config.socket_path, &json!({"op": "health"})).await;
    assert_eq!(health["health"]["state"], "ready");
    assert_eq!(health["health"]["turns_completed"], 1);
    assert_eq!(health["health"]["turns_failed"], 1);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_archive_rolls_back_turn_and_new_session() {
    let tmp = TempDir::new("archive_too_large");
    let mut config = base_config(
        &tmp,
        EngineConfig {
            max_tool_calls: Some(1),
            ..EngineConfig::default()
        },
        Duration::from_secs(2),
    );
    config.retention_policy = RetentionPolicy::new(1, 32, 64).unwrap();
    {
        let mut store =
            Store::open_with_retention(&config.database_path, config.retention_policy).unwrap();
        store.create_session("existing-big").unwrap();
        store
            .append_message("existing-big", MessageRole::System, &config.system_prompt)
            .unwrap();
    }

    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)));
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    for session_id in ["existing-big", "new-big"] {
        let response = request(
            &config.socket_path,
            &json!({"op": "turn", "session_id": session_id, "prompt": "use-tool"}),
        )
        .await;
        assert_eq!(response["ok"], false, "response: {response}");
        assert_eq!(
            response["error"]["code"], "archive_too_large",
            "response: {response}"
        );
        assert!(response.get("answer").is_none());
        assert!(response["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == "turn_completed"));
    }

    let health = request(&config.socket_path, &json!({"op": "health"})).await;
    assert_eq!(health["health"]["state"], "ready");
    assert_eq!(health["health"]["turns_completed"], 0);
    assert_eq!(health["health"]["turns_failed"], 2);

    let store = Store::open_with_retention(&config.database_path, config.retention_policy).unwrap();
    let existing = store.load_messages("existing-big").unwrap();
    assert_eq!(
        existing.len(),
        1,
        "existing session must survive a failed new session at full capacity"
    );
    assert_eq!(existing[0].content, config.system_prompt);
    assert!(store.load_messages("new-big").unwrap().is_empty());
    assert!(store
        .load_archived_turns("existing-big")
        .unwrap()
        .is_empty());
    assert!(store.load_archived_turns("new-big").unwrap().is_empty());
    drop(store);

    let recovered = request(
        &config.socket_path,
        &json!({
            "op": "turn",
            "session_id": "existing-big",
            "prompt": "plain after failure",
        }),
    )
    .await;
    assert_eq!(recovered["ok"], true, "response: {recovered}");
    let store = Store::open_with_retention(&config.database_path, config.retention_policy).unwrap();
    let messages = store.load_messages("existing-big").unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(
        messages.iter().map(|m| m.role).collect::<Vec<_>>(),
        vec![
            MessageRole::System,
            MessageRole::User,
            MessageRole::Assistant
        ]
    );
    assert!(store
        .load_archived_turns("existing-big")
        .unwrap()
        .is_empty());
    drop(store);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_request_line_returns_structured_error_and_keeps_connection_usable() {
    let tmp = TempDir::new("oversized_line");
    let config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)));
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    let stream = UnixStream::connect(&config.socket_path).await.unwrap();
    let (read_half, write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut writer = write_half;

    let oversized = format!(
        "{{\"op\":\"turn\",\"session_id\":\"too-big\",\"prompt\":\"{}\"}}",
        "x".repeat(MAX_REQUEST_BYTES)
    );
    assert!(oversized.len() > MAX_REQUEST_BYTES);
    let response = send_raw_on(&mut writer, &mut reader, &oversized).await;
    assert_eq!(response["ok"], false, "response: {response}");
    assert_eq!(response["error"]["code"], "request_too_large");
    assert!(response.get("session_id").is_none());

    let health = send_raw_on(&mut writer, &mut reader, r#"{"op":"health"}"#).await;
    assert_eq!(health["ok"], true);
    assert_eq!(health["health"]["state"], "ready");
    assert_eq!(health["health"]["turns_failed"], 0);
    assert!(seen.lock().unwrap().is_empty());
    drop(writer);
    drop(reader);

    let store = Store::open(&config.database_path).unwrap();
    assert!(store.load_messages("too-big").unwrap().is_empty());
    assert!(store.load_archived_turns("too-big").unwrap().is_empty());
    drop(store);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graceful_shutdown_waits_for_in_flight_turn_and_persists() {
    let tmp = TempDir::new("graceful");
    let config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(3));
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::slow(started_tx, Arc::clone(&release)),
    );
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    let socket = config.socket_path.clone();
    let turn_task = tokio::spawn(async move {
        request(
            &socket,
            &json!({"op": "turn", "session_id": "slow-session", "prompt": "slow"}),
        )
        .await
    });
    started_rx.recv().await.unwrap();

    let busy = request(&config.socket_path, &json!({"op": "health"})).await;
    assert_eq!(busy["health"]["state"], "busy");
    assert_eq!(busy["health"]["turns_completed"], 0);

    shutdown_tx.send(()).unwrap();
    wait_for_health_state(&config.health_path, "shutting_down").await;
    assert!(
        !handle.is_finished(),
        "graceful shutdown must wait for the in-flight turn"
    );
    assert!(
        UnixStream::connect(&config.socket_path).await.is_err(),
        "daemon must stop accepting new connections during shutdown"
    );

    release.notify_one();
    let response = turn_task.await.unwrap();
    assert_eq!(response["ok"], true, "response: {response}");
    assert_eq!(response["answer"], "slow answer");
    handle.await.unwrap().unwrap();

    assert!(!config.socket_path.exists());
    let disk: Value =
        serde_json::from_str(&fs::read_to_string(&config.health_path).unwrap()).unwrap();
    assert_eq!(disk["state"], "stopped");
    assert_eq!(disk["turns_completed"], 1);
    assert_eq!(disk["turns_failed"], 0);
    assert!(disk["last_turn_at"].is_number());

    let store = Store::open(&config.database_path).unwrap();
    let messages = store.load_messages("slow-session").unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(
        messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        vec![config.system_prompt.as_str(), "slow", "slow answer"]
    );
    assert!(store
        .load_archived_turns("slow-session")
        .unwrap()
        .is_empty());
    drop(store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_grace_timeout_aborts_without_claiming_persistence() {
    let tmp = TempDir::new("timeout");
    let config = base_config(&tmp, EngineConfig::default(), Duration::from_millis(120));
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(config.clone(), StubProvider::slow(started_tx, release));
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    let socket = config.socket_path.clone();
    let turn_task = tokio::spawn(async move {
        let _ = try_request(
            &socket,
            &json!({"op": "turn", "session_id": "slow-timeout", "prompt": "slow"}),
        )
        .await;
    });
    started_rx.recv().await.unwrap();

    shutdown_tx.send(()).unwrap();
    let result = handle.await.unwrap();
    assert!(
        matches!(result, Err(DaemonError::ShutdownTimedOut)),
        "result: {result:?}"
    );
    turn_task.abort();
    assert!(!config.socket_path.exists());

    let disk: Value =
        serde_json::from_str(&fs::read_to_string(&config.health_path).unwrap()).unwrap();
    assert_eq!(disk["state"], "stopped");
    assert_eq!(disk["turns_completed"], 0);
    assert_eq!(disk["turns_failed"], 0);
    assert!(disk["last_turn_at"].is_null());

    let store = Store::open(&config.database_path).unwrap();
    assert!(store.load_messages("slow-timeout").unwrap().is_empty());
    assert!(store
        .load_archived_turns("slow-timeout")
        .unwrap()
        .is_empty());
}

#[test]
fn sigterm_shuts_down_cleanly_and_never_leaks_secrets() {
    use std::io::{BufRead, BufReader as StdBufReader, Read, Write};

    let tmp = TempDir::new("sigterm");
    let socket = tmp.path().join("daemon.sock");
    let health = tmp.path().join("daemon-health.json");
    let database = tmp.path().join("sessions.sqlite");
    let secret = "synthetic-secret-token-daemon-test";

    let mut child = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"))
        .env("TACET_DAEMON_SOCKET", &socket)
        .env("TACET_DAEMON_HEALTH", &health)
        .env("TACET_DB_PATH", &database)
        .env("TACET_API_KEY", secret)
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("TACET_MODEL", "stub-model")
        .env("TACET_DAEMON_SHUTDOWN_GRACE_SECS", "2")
        .env_remove("TACET_MAX_TOOL_CALLS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(tmp.path())
        .spawn()
        .unwrap();

    wait_for_health_state_sync(&health, "ready");
    assert_eq!(
        fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let mut stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream.write_all(b"{\"op\":\"health\"}\n").unwrap();
    stream.flush().unwrap();
    let mut std_reader = StdBufReader::new(stream);
    let mut health_line = String::new();
    std_reader.read_line(&mut health_line).unwrap();
    let health_response: Value = serde_json::from_str(&health_line).unwrap();
    assert_eq!(health_response["ok"], true);
    assert_eq!(health_response["health"]["state"], "ready");
    assert_eq!(
        health_response["health"]["pid"].as_u64(),
        Some(u64::from(child.id()))
    );

    let kill_status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill_status.success(), "kill -TERM failed");

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("daemon did not exit after SIGTERM");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };

    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_string(&mut stdout).unwrap();
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_string(&mut stderr).unwrap();
    }

    assert_eq!(status.code(), Some(0), "daemon stderr: {stderr}");
    assert!(
        stdout.is_empty(),
        "daemon logs must stay on stderr, stdout was: {stdout}"
    );
    for line in stderr.lines() {
        let entry: Value = serde_json::from_str(line)
            .unwrap_or_else(|_| panic!("non-JSON log line on stderr: {line}"));
        assert!(entry.get("level").and_then(Value::as_str).is_some());
        assert!(entry.get("event").and_then(Value::as_str).is_some());
    }
    assert!(stderr.contains("daemon_ready"));
    assert!(stderr.contains("daemon_stopped"));
    assert!(
        stderr.contains("\"event\":\"effective_config\""),
        "startup logs must include the effective config summary: {stderr}"
    );
    assert!(
        stderr.contains("model=stub-model (TACET_MODEL)")
            && stderr.contains("context_token_budget=")
            && stderr.contains("max_tool_calls=unset (default)"),
        "startup config summary must report effective limits and sources: {stderr}"
    );
    assert!(!socket.exists());

    let health_text = fs::read_to_string(&health).unwrap();
    let disk: Value = serde_json::from_str(&health_text).unwrap();
    assert_eq!(disk["state"], "stopped");
    assert_eq!(disk["pid"].as_u64(), Some(u64::from(child.id())));
    assert!(!health_text.contains(secret));
    assert!(!stdout.contains(secret));
    assert!(!stderr.contains(secret));
    assert!(!health_response.to_string().contains(secret));

    let db_bytes = fs::read(&database).unwrap();
    assert!(
        !db_bytes
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()),
        "API key must never reach the database"
    );
}

#[tokio::test]
async fn bot_profile_description_and_scoped_memory_are_injected_without_mutating_sqlite() {
    let tmp = TempDir::new("scoped-memory-injection");
    let agents_dir = tmp.path().join("agents");
    fs::create_dir_all(&agents_dir).unwrap();
    fs::write(
        agents_dir.join("alpha.json"),
        serde_json::json!({
            "name": "alpha",
            "role": "reviewer",
            "driver": "opencode",
            "description": "Always answer like a meticulous research analyst.",
            "memory_scope": "alpha-private"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        agents_dir.join("beta.json"),
        serde_json::json!({
            "name": "beta",
            "role": "dev",
            "driver": "opencode",
            "description": "Pragmatic builder focused on shipping.",
            "memory_scope": "beta-private"
        })
        .to_string(),
    )
    .unwrap();

    let mut config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    config.agents_dir = agents_dir;

    {
        let mut store = Store::open(&config.database_path).unwrap();
        store
            .insert_memory_scoped(
                tacet_store::MemoryCategory::Fact,
                "alpha-secret-note-123",
                "user",
                "alpha-private",
            )
            .unwrap();
        store
            .insert_memory_scoped(
                tacet_store::MemoryCategory::Fact,
                "beta-secret-note-456",
                "user",
                "beta-private",
            )
            .unwrap();
        store
            .insert_memory_scoped(
                tacet_store::MemoryCategory::Rule,
                "shared-general-rule-789",
                "user",
                tacet_store::DEFAULT_MEMORY_SCOPE,
            )
            .unwrap();
    }

    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)));
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    let alpha_reply = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "sess-alpha", "agent": "alpha", "prompt": "Hello"}),
    )
    .await;
    assert_eq!(alpha_reply["ok"], true, "alpha reply: {alpha_reply}");

    let beta_reply = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "sess-beta", "agent": "beta", "prompt": "Hello"}),
    )
    .await;
    assert_eq!(beta_reply["ok"], true, "beta reply: {beta_reply}");

    let mention_reply = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "sess-mention", "prompt": "@alpha check this"}),
    )
    .await;
    assert_eq!(mention_reply["ok"], true, "mention reply: {mention_reply}");

    {
        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 3);

        let alpha_sys = calls[0]
            .1
            .iter()
            .find(|m| m.role == ConversationRole::System)
            .expect("alpha system message")
            .content
            .clone();
        assert!(alpha_sys.contains("Always answer like a meticulous research analyst."));
        assert!(alpha_sys.contains("alpha-secret-note-123"));
        assert!(alpha_sys.contains("shared-general-rule-789"));
        assert!(
            !alpha_sys.contains("beta-secret-note-456"),
            "alpha must never see beta private memory"
        );

        let beta_sys = calls[1]
            .1
            .iter()
            .find(|m| m.role == ConversationRole::System)
            .expect("beta system message")
            .content
            .clone();
        assert!(beta_sys.contains("Pragmatic builder focused on shipping."));
        assert!(beta_sys.contains("beta-secret-note-456"));
        assert!(beta_sys.contains("shared-general-rule-789"));
        assert!(
            !beta_sys.contains("alpha-secret-note-123"),
            "beta must never see alpha private memory"
        );

        let mention_sys = calls[2]
            .1
            .iter()
            .find(|m| m.role == ConversationRole::System)
            .expect("mention system message")
            .content
            .clone();
        assert!(mention_sys.contains("alpha-secret-note-123"));
        assert!(!mention_sys.contains("beta-secret-note-456"));
    }

    // Persisted SQLite history must remain clean (no injected profile/memory snapshot).
    let store = Store::open(&config.database_path).unwrap();
    let stored = store.load_messages("sess-alpha").unwrap();
    assert_eq!(stored.len(), 3);
    let stored_sys = stored
        .iter()
        .find(|m| m.role == MessageRole::System)
        .expect("stored system message");
    assert!(!stored_sys.content.contains("alpha-secret-note-123"));
    assert!(!stored_sys
        .content
        .contains("Always answer like a meticulous research analyst."));

    let _ = shutdown_tx.send(());
    handle.await.unwrap().unwrap();
}

struct SaveMemoryCallingProvider {
    called: AtomicU64,
}

impl LlmProvider for SaveMemoryCallingProvider {
    fn complete<'a>(
        &'a self,
        _history: &'a SessionHistory,
        _current_user_input: &'a str,
        _scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        let step = self.called.fetch_add(1, Ordering::SeqCst);
        let has_save = tools.iter().any(|t| t.name == "save_memory");
        let has_recall = tools.iter().any(|t| t.name == "recall_memory");
        Box::pin(async move {
            assert!(has_save, "save_memory tool must be registered");
            assert!(has_recall, "recall_memory tool must be registered");
            if step == 0 {
                let fake_token = ["sk-", "1234567890", "abcdefghijklmnop"].concat();
                let args = json!({
                    "content": format!("Remember token {fake_token} for staging"),
                    "category": "rule"
                })
                .to_string();
                Ok(LlmResponse {
                    output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                        id: "call-save-1".to_string(),
                        name: "save_memory".to_string(),
                        arguments_json: args,
                    }]),
                    usage: TokenUsage::default(),
                })
            } else {
                Ok(LlmResponse {
                    output: LlmTurnOutput::FinalAnswer("Saved safely.".to_string()),
                    usage: TokenUsage::default(),
                })
            }
        })
    }
}

#[tokio::test]
async fn save_memory_tool_redacts_secrets_and_writes_to_active_agent_scope() {
    let tmp = TempDir::new("save-memory-tool");
    let agents_dir = tmp.path().join("agents");
    fs::create_dir_all(&agents_dir).unwrap();
    fs::write(
        agents_dir.join("atlas.json"),
        serde_json::json!({
            "name": "atlas",
            "role": "dev",
            "driver": "opencode",
            "memory_scope": "atlas-scope",
            "permissions": {
                "allow": [
                    {"tool": "save_memory"},
                    {"tool": "recall_memory"}
                ]
            }
        })
        .to_string(),
    )
    .unwrap();

    let mut config = base_config(&tmp, EngineConfig::default(), Duration::from_secs(2));
    config.agents_dir = agents_dir;

    let daemon = Daemon::new(
        config.clone(),
        SaveMemoryCallingProvider {
            called: AtomicU64::new(0),
        },
    );
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    let reply = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "sess-save", "agent": "atlas", "prompt": "remember this"}),
    )
    .await;
    assert_eq!(reply["ok"], true, "reply: {reply}");

    let store = Store::open(&config.database_path).unwrap();
    let atlas_entries = store
        .search_memory_scoped("", None, Some("atlas-scope"), 10)
        .unwrap();
    assert_eq!(atlas_entries.len(), 1);
    assert_eq!(atlas_entries[0].category, tacet_store::MemoryCategory::Rule);
    let fake_token = ["sk-", "1234567890", "abcdefghijklmnop"].concat();
    assert!(!atlas_entries[0].content.contains(&fake_token));
    assert!(atlas_entries[0].content.contains("for staging"));

    let other_entries = store
        .search_memory_scoped("", None, Some("other-scope"), 10)
        .unwrap();
    assert!(other_entries.is_empty());

    let _ = shutdown_tx.send(());
    handle.await.unwrap().unwrap();
}
