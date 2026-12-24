use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tacet_core::engine::EngineConfig;
use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall};
use tacet_core::memory::{ConversationMessage, ConversationRole, SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_daemon::{Daemon, DaemonConfig, DaemonError, SessionLimits};
use tacet_store::{MessageRole, RetentionPolicy, Store};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
            "tacet_scheduler_{label}_{}_{ts}_{seq}",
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

#[derive(Clone)]
struct TestClock(Arc<AtomicI64>);

impl TestClock {
    fn new(timestamp: i64) -> Self {
        Self(Arc::new(AtomicI64::new(timestamp)))
    }

    fn set(&self, timestamp: i64) {
        self.0.store(timestamp, Ordering::SeqCst);
    }

    fn advance(&self, seconds: i64) {
        self.0.fetch_add(seconds, Ordering::SeqCst);
    }

    fn source(&self) -> Arc<dyn Fn() -> i64 + Send + Sync> {
        let inner = Arc::clone(&self.0);
        Arc::new(move || inner.load(Ordering::SeqCst))
    }
}

async fn advance_time(clock: &TestClock, seconds: u64) {
    clock.advance(seconds as i64);
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::task::yield_now().await;
}

async fn wait_until(mut condition: impl FnMut() -> bool, label: &str) {
    for _ in 0..20_000 {
        if condition() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("timed out waiting for {label}");
}

fn read_health(path: &Path) -> Option<Value> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

async fn wait_for_health_state(path: &Path, expected: &str) {
    wait_until(
        || {
            read_health(path)
                .and_then(|value| value["state"].as_str().map(str::to_string))
                .as_deref()
                == Some(expected)
        },
        &format!("health state {expected}"),
    )
    .await;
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

fn base_config(
    dir: &TempDir,
    schedules: Option<Value>,
    limits: SessionLimits,
    retention: RetentionPolicy,
) -> DaemonConfig {
    let mut config = DaemonConfig::new(
        dir.path().join("daemon.sock"),
        dir.path().join("daemon-health.json"),
        dir.path().join("sessions.sqlite"),
    );
    config.schedules_path = dir.path().join("schedules.json");
    if let Some(schedules) = schedules {
        fs::write(
            &config.schedules_path,
            serde_json::to_string_pretty(&schedules).unwrap(),
        )
        .unwrap();
    }
    config.session_limits = limits;
    config.retention_policy = retention;
    config.shutdown_grace = Duration::from_secs(3);
    config
}

fn unlimited_limits() -> SessionLimits {
    SessionLimits {
        max_turns_per_day: 0,
        max_tokens_per_day: 0,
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

async fn request(socket: &Path, request: &Value) -> Value {
    let stream = UnixStream::connect(socket).await.unwrap();
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let raw = request.to_string();
    write_half.write_all(raw.as_bytes()).await.unwrap();
    write_half.write_all(b"\n").await.unwrap();
    write_half.flush().await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert!(
        !line.is_empty(),
        "daemon closed connection without response"
    );
    serde_json::from_str(&line).unwrap()
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn utc_ts(year: i64, month: u32, day: u32, hour: i64, minute: i64, second: i64) -> i64 {
    days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second
}

fn messages_len(db_path: &Path, session_id: &str) -> usize {
    let store = Store::open(db_path).unwrap();
    store.load_messages(session_id).unwrap().len()
}

fn scheduler_runs_len(db_path: &Path) -> usize {
    let store = Store::open(db_path).unwrap();
    store.load_scheduler_runs().unwrap().len()
}

#[tokio::test]
async fn startup_rejects_malformed_duplicate_and_invalid_cron_configs() {
    let cases = [
        ("malformed", "{not json", "invalid schedule JSON"),
        (
            "duplicate",
            r#"{"schedules":[
                {"id":"dup","schedule":"* * * * *","session_id":"s","prompt":"p"},
                {"id":"dup","schedule":"* * * * *","session_id":"s2","prompt":"p2"}
            ]}"#,
            "duplicate schedule id",
        ),
        (
            "invalid-cron",
            r#"{"schedules":[
                {"id":"bad","schedule":"61 * * * *","session_id":"s","prompt":"p"}
            ]}"#,
            "invalid cron expression",
        ),
    ];

    for (label, content, expected) in cases {
        let tmp = TempDir::new(label);
        let config = base_config(&tmp, None, unlimited_limits(), RetentionPolicy::default());
        fs::write(&config.schedules_path, content).unwrap();
        let daemon = Daemon::new(
            config.clone(),
            StubProvider::new(Arc::new(Mutex::new(Vec::new()))),
        );
        let err = daemon
            .run_with_shutdown(std::future::pending())
            .await
            .unwrap_err();
        match err {
            DaemonError::ScheduleConfig(reason) => {
                assert!(
                    reason.contains(expected),
                    "unexpected schedule error: {reason}"
                );
            }
            other => panic!("expected ScheduleConfig, got {other:?}"),
        }
        assert!(!config.socket_path.exists());
        assert!(!config.health_path.exists());
        assert!(!config.database_path.exists());
    }
}

#[tokio::test(start_paused = true)]
async fn due_job_runs_once_persists_archive_and_advances_next_run() {
    let tmp = TempDir::new("due_once");
    let clock = TestClock::new(utc_ts(2026, 1, 1, 12, 0, 30));
    let schedules = json!({"schedules": [
        {
            "id": "job-tool",
            "schedule": "* * * * *",
            "session_id": "sched-sess",
            "prompt": "use-tool scheduled prompt sentinel"
        },
        {
            "id": "job-disabled",
            "schedule": "* * * * *",
            "session_id": "disabled-sess",
            "prompt": "disabled prompt",
            "enabled": false
        }
    ]});
    let mut config = base_config(
        &tmp,
        Some(schedules),
        unlimited_limits(),
        RetentionPolicy::default(),
    );
    config.engine_config = EngineConfig {
        max_tool_calls: Some(1),
        ..EngineConfig::default()
    };
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)))
        .with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    let initial_health = read_health(&config.health_path).unwrap();
    assert_eq!(initial_health["scheduler"]["enabled_jobs"], 1);
    assert_eq!(
        initial_health["scheduler"]["next_due_at"],
        json!(utc_ts(2026, 1, 1, 12, 1, 0))
    );
    assert_eq!(initial_health["scheduler"]["max_turns_per_day"], 0);
    assert_eq!(initial_health["scheduler"]["max_tokens_per_day"], 0);

    advance_time(&clock, 30).await;
    wait_until(
        || {
            read_health(&config.health_path)
                .and_then(|h| {
                    h["scheduler"]["last_run_job_id"]
                        .as_str()
                        .map(str::to_string)
                })
                .as_deref()
                == Some("job-tool")
        },
        "scheduled job completion",
    )
    .await;

    {
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            2,
            "one tool-call round trip plus the final answer, and the disabled job never runs"
        );
        assert!(seen
            .iter()
            .all(|(prompt, _)| prompt == "use-tool scheduled prompt sentinel"));
    }
    let answer = {
        let store = Store::open(&config.database_path).unwrap();
        let messages = store.load_messages("sched-sess").unwrap();
        assert_eq!(
            messages.iter().map(|m| m.role).collect::<Vec<_>>(),
            vec![
                MessageRole::System,
                MessageRole::User,
                MessageRole::Assistant
            ],
            "scheduled turn must persist only system/user/assistant messages"
        );
        assert_eq!(messages[0].content, config.system_prompt);
        assert_eq!(messages[1].content, "use-tool scheduled prompt sentinel");
        assert!(messages.iter().all(
            |m| !m.content.contains("ToolRequest") && !m.content.contains("BoundedToolResult")
        ));
        let archives = store.load_archived_turns("sched-sess").unwrap();
        assert_eq!(archives.len(), 1);
        assert_eq!(archives[0].turn_index, 0);
        assert!(archives[0].payload.to_string().contains("list_files"));
        let usage = store
            .load_daily_usage("sched-sess", "2026-01-01")
            .unwrap()
            .unwrap();
        assert_eq!(usage.turns, 1);
        assert!(usage.tokens > 0);
        let state = store.load_scheduler_job("job-tool").unwrap().unwrap();
        assert_eq!(state.next_run_at, utc_ts(2026, 1, 1, 12, 2, 0));
        assert_eq!(state.last_outcome.as_deref(), Some("success"));
        assert!(state.last_run_at.is_some());
        let runs = store.load_scheduler_runs().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].job_id, "job-tool");
        assert_eq!(runs[0].session_id, "sched-sess");
        assert_eq!(runs[0].due_at, utc_ts(2026, 1, 1, 12, 1, 0));
        assert_eq!(runs[0].outcome, "success");
        assert_eq!(runs[0].tokens, usage.tokens);
        assert!(store.load_scheduler_job("job-disabled").unwrap().is_none());
        assert!(store.load_messages("disabled-sess").unwrap().is_empty());
        messages[2].content.clone()
    };
    assert_eq!(
        answer,
        format!(
            "answer for {} chars",
            "use-tool scheduled prompt sentinel".len()
        )
    );

    // Still inside the same minute period: the job must not run twice.
    advance_time(&clock, 30).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(messages_len(&config.database_path, "sched-sess"), 3);

    let health_via_socket = request(&config.socket_path, &json!({"op": "health"})).await;
    assert_eq!(health_via_socket["health"]["state"], "ready");
    assert_eq!(health_via_socket["health"]["scheduler"]["enabled_jobs"], 1);
    assert_eq!(
        health_via_socket["health"]["scheduler"]["next_due_at"],
        json!(utc_ts(2026, 1, 1, 12, 2, 0))
    );
    assert_eq!(
        health_via_socket["health"]["scheduler"]["last_run_job_id"],
        "job-tool"
    );
    assert_eq!(
        health_via_socket["health"]["scheduler"]["last_run_outcome"],
        "success"
    );
    assert!(
        health_via_socket["health"]["scheduler"]["last_run_tokens"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(!health_via_socket
        .to_string()
        .contains("scheduled prompt sentinel"));
    let health_file = fs::read_to_string(&config.health_path).unwrap();
    assert!(!health_file.contains("scheduled prompt sentinel"));
    assert!(health_file.contains("\"scheduler\""));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn scheduled_job_compacts_long_restored_history_before_first_prompt() {
    let tmp = TempDir::new("sched_compaction");
    let clock = TestClock::new(utc_ts(2026, 1, 1, 12, 0, 30));
    let schedules = json!({"schedules": [{
        "id": "compact-job",
        "schedule": "* * * * *",
        "session_id": "long-session",
        "prompt": "follow-up"
    }]});
    let mut config = base_config(
        &tmp,
        Some(schedules),
        unlimited_limits(),
        RetentionPolicy::default(),
    );
    config.engine_config = EngineConfig {
        history_max_chars: 1800,
        history_keep_recent_turns: 2,
        ..EngineConfig::default()
    };
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store.create_session("long-session").unwrap();
        store
            .append_message("long-session", MessageRole::System, &config.system_prompt)
            .unwrap();
        for index in 0..3 {
            store
                .append_message(
                    "long-session",
                    MessageRole::User,
                    &format!("old-user-{index} {}", "u".repeat(500)),
                )
                .unwrap();
            store
                .append_message(
                    "long-session",
                    MessageRole::Assistant,
                    &format!("old-answer-{index} {}", "a".repeat(500)),
                )
                .unwrap();
        }
        for index in 1..=2 {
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
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)))
        .with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
    advance_time(&clock, 30).await;
    wait_until(
        || {
            read_health(&config.health_path)
                .and_then(|h| {
                    h["scheduler"]["last_run_job_id"]
                        .as_str()
                        .map(str::to_string)
                })
                .as_deref()
                == Some("compact-job")
        },
        "scheduled compaction run",
    )
    .await;

    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "follow-up");
        let history = &seen[0].1;
        let total_chars: usize = history
            .iter()
            .map(|message| message.content.chars().count())
            .sum();
        assert!(total_chars <= 1800, "history has {total_chars} chars");
        assert_eq!(history.len(), 6);
        assert_eq!(history[0].role, ConversationRole::System);
        assert_eq!(history[1].role, ConversationRole::Assistant);
        assert!(history[1].content.starts_with("[Mémoire compactée :"));
        assert_eq!(history[2].content, "recent-user-1");
        assert_eq!(history[5].content, "recent-answer-2");
    }
    let store = Store::open(&config.database_path).unwrap();
    let messages = store.load_messages("long-session").unwrap();
    assert_eq!(messages.len(), 13);
    assert_eq!(messages[11].content, "follow-up");
    assert_eq!(messages[11].position, 11);
    drop(store);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn daily_turn_limit_refuses_socket_and_scheduled_turns_and_resets_on_utc_rollover() {
    let tmp = TempDir::new("turn_limit");
    let clock = TestClock::new(utc_ts(2026, 1, 1, 12, 0, 30));
    let schedules = json!({"schedules": [{
        "id": "limit-job",
        "schedule": "* * * * *",
        "session_id": "turn-limited",
        "prompt": "scheduled prompt"
    }]});
    let config = base_config(
        &tmp,
        Some(schedules),
        SessionLimits {
            max_turns_per_day: 1,
            max_tokens_per_day: 0,
        },
        RetentionPolicy::default(),
    );
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)))
        .with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    let first = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "turn-limited", "prompt": "first"}),
    )
    .await;
    assert_eq!(first["ok"], true, "response: {first}");
    let limited = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "turn-limited", "prompt": "second"}),
    )
    .await;
    assert_eq!(limited["ok"], false);
    assert_eq!(limited["error"]["code"], "session_limit_exceeded");
    let message = limited["error"]["message"].as_str().unwrap();
    assert!(message.contains("turn"), "message: {message}");
    assert!(message.contains("limit: 1"), "message: {message}");

    let other = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "other-session", "prompt": "hello"}),
    )
    .await;
    assert_eq!(
        other["ok"], true,
        "limited session must not block another one: {other}"
    );
    assert_eq!(seen.lock().unwrap().len(), 2);

    // Advance to the scheduled due time: the capped session must refuse the job too.
    advance_time(&clock, 30).await;
    wait_until(
        || {
            read_health(&config.health_path)
                .and_then(|h| {
                    h["scheduler"]["last_run_outcome"]
                        .as_str()
                        .map(str::to_string)
                })
                .as_deref()
                == Some("session_limit_exceeded")
        },
        "scheduled session limit failure",
    )
    .await;
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(messages_len(&config.database_path, "turn-limited"), 3);
    {
        let store = Store::open(&config.database_path).unwrap();
        let runs = store.load_scheduler_runs().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].outcome, "failed");
        assert_eq!(
            runs[0].error_code.as_deref(),
            Some("session_limit_exceeded")
        );
        let state = store.load_scheduler_job("limit-job").unwrap().unwrap();
        assert_eq!(state.next_run_at, utc_ts(2026, 1, 1, 12, 2, 0));
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();

    // Reopen with the same database and same day: the persisted counter still blocks.
    let seen2: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen2)))
        .with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
    let still_limited = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "turn-limited", "prompt": "third"}),
    )
    .await;
    assert_eq!(still_limited["ok"], false);
    assert_eq!(still_limited["error"]["code"], "session_limit_exceeded");
    assert!(seen2.lock().unwrap().is_empty());
    assert_eq!(messages_len(&config.database_path, "turn-limited"), 3);

    // UTC day rollover resets usage for the same session.
    clock.set(utc_ts(2026, 1, 2, 0, 0, 5));
    tokio::time::advance(Duration::from_secs(1)).await;
    let next_day = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "turn-limited", "prompt": "new day"}),
    )
    .await;
    assert_eq!(next_day["ok"], true, "response: {next_day}");
    assert_eq!(seen2.lock().unwrap().len(), 1);
    {
        let store = Store::open(&config.database_path).unwrap();
        assert!(store
            .load_daily_usage("turn-limited", "2026-01-01")
            .unwrap()
            .is_none());
        let usage = store
            .load_daily_usage("turn-limited", "2026-01-02")
            .unwrap()
            .unwrap();
        assert_eq!(usage.turns, 1);
        assert_eq!(store.load_messages("turn-limited").unwrap().len(), 5);
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn daily_token_limit_refuses_turns_isolates_sessions_and_survives_reopen() {
    let tmp = TempDir::new("token_limit");
    let clock = TestClock::new(utc_ts(2026, 3, 10, 10, 0, 0));
    let config = base_config(
        &tmp,
        None,
        SessionLimits {
            max_turns_per_day: 0,
            max_tokens_per_day: 16,
        },
        RetentionPolicy::default(),
    );
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)))
        .with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    let first = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "token-limited", "prompt": "first"}),
    )
    .await;
    assert_eq!(first["ok"], true, "response: {first}");
    let limited = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "token-limited", "prompt": "second"}),
    )
    .await;
    assert_eq!(limited["ok"], false);
    assert_eq!(limited["error"]["code"], "session_limit_exceeded");
    let message = limited["error"]["message"].as_str().unwrap();
    assert!(message.contains("token"), "message: {message}");
    assert!(message.contains("limit: 16"), "message: {message}");
    let other = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "other", "prompt": "hello"}),
    )
    .await;
    assert_eq!(other["ok"], true, "response: {other}");
    let usage = {
        let store = Store::open(&config.database_path).unwrap();
        store
            .load_daily_usage("token-limited", "2026-03-10")
            .unwrap()
            .unwrap()
    };
    assert_eq!((usage.turns, usage.tokens), (1, 16));
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();

    let seen2: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen2)))
        .with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
    let still_limited = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "token-limited", "prompt": "third"}),
    )
    .await;
    assert_eq!(still_limited["ok"], false);
    assert_eq!(still_limited["error"]["code"], "session_limit_exceeded");
    assert!(seen2.lock().unwrap().is_empty());
    let fresh_session = request(
        &config.socket_path,
        &json!({"op": "turn", "session_id": "fresh", "prompt": "hello"}),
    )
    .await;
    assert_eq!(fresh_session["ok"], true, "response: {fresh_session}");
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn restart_catches_up_overdue_job_at_most_once_and_never_replays_backlog() {
    let tmp = TempDir::new("restart_recovery");
    let clock = TestClock::new(utc_ts(2026, 1, 1, 12, 0, 30));
    let schedules = json!({"schedules": [
        {
            "id": "recover-job",
            "schedule": "* * * * *",
            "session_id": "recover-sess",
            "prompt": "recover prompt"
        },
        {
            "id": "disabled-job",
            "schedule": "* * * * *",
            "session_id": "disabled-sess",
            "prompt": "disabled",
            "enabled": false
        }
    ]});
    let config = base_config(
        &tmp,
        Some(schedules.clone()),
        unlimited_limits(),
        RetentionPolicy::default(),
    );

    {
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)))
            .with_clock(clock.source());
        let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
        advance_time(&clock, 30).await;
        wait_until(
            || messages_len(&config.database_path, "recover-sess") == 3,
            "first scheduled turn",
        )
        .await;
        assert_eq!(seen.lock().unwrap().len(), 1);
        let state = {
            let store = Store::open(&config.database_path).unwrap();
            store.load_scheduler_job("recover-job").unwrap().unwrap()
        };
        assert_eq!(state.next_run_at, utc_ts(2026, 1, 1, 12, 2, 0));
        shutdown_tx.send(()).unwrap();
        handle.await.unwrap().unwrap();
    }

    // Several periods are missed while the daemon is down: catch up at most once.
    clock.set(utc_ts(2026, 1, 1, 12, 5, 30));
    let seen2: Seen = Arc::new(Mutex::new(Vec::new()));
    {
        let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen2)))
            .with_clock(clock.source());
        let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
        wait_until(
            || messages_len(&config.database_path, "recover-sess") == 5,
            "catch-up scheduled turn",
        )
        .await;
        assert_eq!(seen2.lock().unwrap().len(), 1);
        {
            let seen = seen2.lock().unwrap();
            assert_eq!(seen[0].0, "recover prompt");
            assert_eq!(
                seen[0]
                    .1
                    .iter()
                    .map(|message| message.role)
                    .collect::<Vec<_>>(),
                vec![
                    ConversationRole::System,
                    ConversationRole::User,
                    ConversationRole::Assistant,
                ],
                "resumed history must contain the prior completed turn"
            );
        }

        let store = Store::open(&config.database_path).unwrap();
        let runs = store.load_scheduler_runs().unwrap();
        assert_eq!(
            runs.len(),
            2,
            "one run per due catch-up, not a backlog replay"
        );
        assert_eq!(runs[0].due_at, utc_ts(2026, 1, 1, 12, 1, 0));
        assert_eq!(runs[1].due_at, utc_ts(2026, 1, 1, 12, 2, 0));
        let state = store.load_scheduler_job("recover-job").unwrap().unwrap();
        assert_eq!(
            state.next_run_at,
            utc_ts(2026, 1, 1, 12, 6, 0),
            "missed 12:03..12:05 occurrences must be skipped"
        );
        assert!(store.load_scheduler_job("disabled-job").unwrap().is_none());
        let messages = store.load_messages("recover-sess").unwrap();
        assert_eq!(messages.len(), 5);
        assert_eq!(
            messages
                .iter()
                .map(|message| message.position)
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4]
        );
        drop(store);
        shutdown_tx.send(()).unwrap();
        handle.await.unwrap().unwrap();
    }

    // Restarting again before the next due time does not execute the completed run twice.
    clock.set(utc_ts(2026, 1, 1, 12, 5, 45));
    let seen3: Seen = Arc::new(Mutex::new(Vec::new()));
    {
        let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen3)))
            .with_clock(clock.source());
        let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(seen3.lock().unwrap().is_empty());
        assert_eq!(messages_len(&config.database_path, "recover-sess"), 5);
        assert_eq!(scheduler_runs_len(&config.database_path), 2);
        shutdown_tx.send(()).unwrap();
        handle.await.unwrap().unwrap();
    }

    // A job removed from config is skipped and its stale state is pruned.
    fs::write(
        &config.schedules_path,
        serde_json::to_string_pretty(&json!({"schedules": [{
            "id": "disabled-job",
            "schedule": "* * * * *",
            "session_id": "disabled-sess",
            "prompt": "disabled",
            "enabled": false
        }]}))
        .unwrap(),
    )
    .unwrap();
    clock.set(utc_ts(2026, 1, 1, 12, 10, 0));
    let seen4: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen4)))
        .with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert!(seen4.lock().unwrap().is_empty());
    let store = Store::open(&config.database_path).unwrap();
    assert!(store.load_scheduler_job("recover-job").unwrap().is_none());
    assert_eq!(store.load_scheduler_runs().unwrap().len(), 2);
    drop(store);
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn provider_failure_and_oversized_archive_are_isolated_and_recorded() {
    let tmp = TempDir::new("sched_failures");
    let clock = TestClock::new(utc_ts(2026, 1, 1, 12, 0, 30));
    let schedules = json!({"schedules": [
        {
            "id": "a-provider-fail",
            "schedule": "* * * * *",
            "session_id": "fail-sess",
            "prompt": "fail provider prompt"
        },
        {
            "id": "b-archive-fail",
            "schedule": "* * * * *",
            "session_id": "archive-sess",
            "prompt": "use-tool archive prompt"
        },
        {
            "id": "c-ok",
            "schedule": "* * * * *",
            "session_id": "existing",
            "prompt": "plain prompt"
        }
    ]});
    let mut config = base_config(
        &tmp,
        Some(schedules),
        unlimited_limits(),
        RetentionPolicy::new(1, 32, 64).unwrap(),
    );
    config.engine_config = EngineConfig {
        max_tool_calls: Some(1),
        ..EngineConfig::default()
    };
    {
        let mut store =
            Store::open_with_retention(&config.database_path, config.retention_policy).unwrap();
        store.create_session("existing").unwrap();
        store
            .append_message("existing", MessageRole::System, &config.system_prompt)
            .unwrap();
    }
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::new(config.clone(), StubProvider::new(Arc::clone(&seen)))
        .with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
    advance_time(&clock, 30).await;
    wait_until(
        || {
            read_health(&config.health_path)
                .and_then(|h| {
                    h["scheduler"]["last_run_job_id"]
                        .as_str()
                        .map(str::to_string)
                })
                .as_deref()
                == Some("c-ok")
        },
        "other scheduled jobs after failures",
    )
    .await;

    let store = Store::open_with_retention(&config.database_path, config.retention_policy).unwrap();
    assert!(store.load_messages("fail-sess").unwrap().is_empty());
    assert!(store.load_archived_turns("fail-sess").unwrap().is_empty());
    assert!(store
        .load_daily_usage("fail-sess", "2026-01-01")
        .unwrap()
        .is_none());
    assert!(store.load_messages("archive-sess").unwrap().is_empty());
    assert!(store
        .load_archived_turns("archive-sess")
        .unwrap()
        .is_empty());
    assert!(store
        .load_daily_usage("archive-sess", "2026-01-01")
        .unwrap()
        .is_none());
    let existing = store.load_messages("existing").unwrap();
    assert_eq!(
        existing.len(),
        3,
        "existing session must survive failed new sessions"
    );
    assert_eq!(existing[0].content, config.system_prompt);
    assert_eq!(existing[1].content, "plain prompt");
    let runs = store.load_scheduler_runs().unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].job_id, "a-provider-fail");
    assert_eq!(runs[0].outcome, "failed");
    assert_eq!(runs[0].error_code.as_deref(), Some("provider_error"));
    assert_eq!(runs[0].tokens, 0);
    assert_eq!(runs[1].job_id, "b-archive-fail");
    assert_eq!(runs[1].outcome, "failed");
    assert_eq!(runs[1].error_code.as_deref(), Some("archive_too_large"));
    assert_eq!(runs[2].job_id, "c-ok");
    assert_eq!(runs[2].outcome, "success");
    for job in ["a-provider-fail", "b-archive-fail", "c-ok"] {
        let state = store.load_scheduler_job(job).unwrap().unwrap();
        assert_eq!(
            state.next_run_at,
            utc_ts(2026, 1, 1, 12, 2, 0),
            "failed and successful jobs both advance to the next period"
        );
    }
    assert_eq!(
        store
            .load_scheduler_job("a-provider-fail")
            .unwrap()
            .unwrap()
            .last_outcome
            .as_deref(),
        Some("provider_error")
    );
    assert_eq!(
        store
            .load_scheduler_job("b-archive-fail")
            .unwrap()
            .unwrap()
            .last_outcome
            .as_deref(),
        Some("archive_too_large")
    );
    drop(store);

    let health = request(&config.socket_path, &json!({"op": "health"})).await;
    assert_eq!(health["health"]["state"], "ready");
    assert_eq!(health["health"]["turns_completed"], 1);
    assert_eq!(health["health"]["turns_failed"], 2);
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn graceful_shutdown_waits_for_in_flight_scheduled_turn_and_persists() {
    let tmp = TempDir::new("sched_shutdown");
    let clock = TestClock::new(utc_ts(2026, 1, 1, 12, 0, 30));
    let schedules = json!({"schedules": [{
        "id": "slow-job",
        "schedule": "* * * * *",
        "session_id": "slow-session",
        "prompt": "slow"
    }]});
    let config = base_config(
        &tmp,
        Some(schedules),
        unlimited_limits(),
        RetentionPolicy::default(),
    );
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::slow(started_tx, Arc::clone(&release)),
    )
    .with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    advance_time(&clock, 30).await;
    started_rx.recv().await.unwrap();
    wait_for_health_state(&config.health_path, "busy").await;
    let socket_path = config.socket_path.clone();
    let busy = read_health(&config.health_path).unwrap();
    assert_eq!(busy["state"], "busy");

    shutdown_tx.send(()).unwrap();
    wait_for_health_state(&config.health_path, "shutting_down").await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(
        !handle.is_finished(),
        "graceful shutdown must wait for the scheduled turn"
    );
    assert!(
        UnixStream::connect(&socket_path).await.is_err(),
        "daemon must stop accepting connections during shutdown"
    );

    release.notify_one();
    handle.await.unwrap().unwrap();
    assert!(!socket_path.exists());
    let disk = read_health(&config.health_path).unwrap();
    assert_eq!(disk["state"], "stopped");
    assert_eq!(disk["turns_completed"], 1);
    assert_eq!(disk["scheduler"]["enabled_jobs"], 1);
    assert_eq!(disk["scheduler"]["last_run_job_id"], "slow-job");
    assert_eq!(disk["scheduler"]["last_run_outcome"], "success");

    let store = Store::open(&config.database_path).unwrap();
    let messages = store.load_messages("slow-session").unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        vec![config.system_prompt.as_str(), "slow", "slow answer"]
    );
    let runs = store.load_scheduler_runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].outcome, "success");
    drop(store);
}

#[test]
fn malformed_schedule_file_exits_nonzero_without_panicking() {
    let tmp = TempDir::new("binary_bad_schedule");
    let socket = tmp.path().join("daemon.sock");
    let health = tmp.path().join("daemon-health.json");
    let database = tmp.path().join("sessions.sqlite");
    let schedules = tmp.path().join("schedules.json");
    fs::write(
        &schedules,
        r#"{"schedules":[{"id":"bad","schedule":"not-a-cron","session_id":"s","prompt":"p"}]}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"))
        .env("TACET_DAEMON_SOCKET", &socket)
        .env("TACET_DAEMON_HEALTH", &health)
        .env("TACET_DB_PATH", &database)
        .env("TACET_SCHEDULES_PATH", &schedules)
        .env("TACET_API_KEY", "synthetic-secret-token-scheduler-test")
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("TACET_MODEL", "stub-model")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid_schedule_config"),
        "stderr: {stderr}"
    );
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
    assert!(!socket.exists());
    assert!(!health.exists());
    assert!(!database.exists());
    assert!(output.stdout.is_empty());
}

#[test]
fn binary_health_and_logs_expose_scheduler_summary_without_prompt_or_secret() {
    let tmp = TempDir::new("binary_privacy");
    let socket = tmp.path().join("daemon.sock");
    let health = tmp.path().join("daemon-health.json");
    let database = tmp.path().join("sessions.sqlite");
    let schedules = tmp.path().join("schedules.json");
    let prompt_sentinel = "prompt-sentinel-scheduler-do-not-log";
    let secret = "synthetic-secret-token-scheduler-privacy";
    fs::write(
        &schedules,
        serde_json::to_string_pretty(&json!({"schedules": [{
            "id": "disabled-job",
            "schedule": "* * * * *",
            "session_id": "disabled-session",
            "prompt": prompt_sentinel,
            "enabled": false
        }]}))
        .unwrap(),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"))
        .env("TACET_DAEMON_SOCKET", &socket)
        .env("TACET_DAEMON_HEALTH", &health)
        .env("TACET_DB_PATH", &database)
        .env("TACET_SCHEDULES_PATH", &schedules)
        .env("TACET_API_KEY", secret)
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("TACET_MODEL", "stub-model")
        .env_remove("TACET_SESSION_MAX_TURNS_PER_DAY")
        .env_remove("TACET_SESSION_MAX_TOKENS_PER_DAY")
        .env("TACET_TASK_MAX_TOKENS_PER_TASK", "4321")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(tmp.path())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if read_health(&health)
            .and_then(|value| value["state"].as_str().map(str::to_string))
            .as_deref()
            == Some("ready")
        {
            break;
        }
        assert!(Instant::now() < deadline, "daemon did not become ready");
        std::thread::sleep(Duration::from_millis(10));
    }

    let health_text = fs::read_to_string(&health).unwrap();
    let disk: Value = serde_json::from_str(&health_text).unwrap();
    assert_eq!(disk["scheduler"]["enabled_jobs"], 0);
    assert_eq!(disk["scheduler"]["max_turns_per_day"], 100);
    assert_eq!(disk["scheduler"]["max_tokens_per_day"], 1_000_000);
    assert_eq!(disk["task_budget"]["tokens_per_task_limit"], 4321);
    assert!(!health_text.contains(prompt_sentinel));
    assert!(!health_text.contains(secret));

    {
        use std::io::{BufRead, BufReader as StdBufReader, Write};
        let mut stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(b"{\"op\":\"health\"}\n").unwrap();
        stream.flush().unwrap();
        let mut reader = StdBufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["health"]["state"], "ready");
        assert_eq!(response["health"]["scheduler"]["enabled_jobs"], 0);
        assert!(!line.contains(prompt_sentinel));
        assert!(!line.contains(secret));
    }

    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let deadline = Instant::now() + Duration::from_secs(5);
    let exit = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("daemon did not exit after SIGTERM");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    assert_eq!(exit.code(), Some(0));
    let mut stdout = String::new();
    let mut stderr = String::new();
    use std::io::Read;
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_string(&mut stdout).unwrap();
    }
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_string(&mut stderr).unwrap();
    }
    assert!(stdout.is_empty());
    assert!(!stderr.contains(prompt_sentinel), "stderr: {stderr}");
    assert!(!stderr.contains(secret), "stderr: {stderr}");
    let db_bytes = fs::read(&database).unwrap();
    assert!(!db_bytes
        .windows(prompt_sentinel.len())
        .any(|window| window == prompt_sentinel.as_bytes()));
    assert!(!db_bytes
        .windows(secret.len())
        .any(|window| window == secret.as_bytes()));
}

fn schedule_routine_step(title: &str, instruction: &str) -> tacet_store::RoutineStep {
    tacet_store::RoutineStep {
        title: title.to_string(),
        instruction: instruction.to_string(),
        requires_approval: false,
    }
}

async fn wait_for_routine_schedule(db_path: &Path, routine_id: &str) {
    wait_until(
        || {
            Store::open(db_path)
                .ok()
                .and_then(|store| store.load_routine_schedule(routine_id).ok().flatten())
                .is_some()
        },
        &format!("routine schedule for {routine_id}"),
    )
    .await;
}

async fn wait_for_routine_runs(db_path: &Path, routine_id: &str, expected: usize) {
    wait_until(
        || {
            Store::open(db_path)
                .ok()
                .and_then(|store| store.list_routine_runs(routine_id, 20).ok())
                .map(|runs| runs.len())
                .unwrap_or(0)
                >= expected
        },
        &format!("{expected} routine runs for {routine_id}"),
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn sqlite_schedule_routine_fires_automatically_and_never_double_fires_on_restart() {
    let tmp = TempDir::new("sched_routine_restart");
    let clock = TestClock::new(utc_ts(2026, 1, 1, 12, 0, 30));
    let config = base_config(&tmp, None, unlimited_limits(), RetentionPolicy::default());
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store
            .insert_routine(
                "rtn-auto",
                "Auto digest",
                "Scheduled test routine",
                &[schedule_routine_step("Step 1", "run digest")],
                tacet_store::RoutineTriggerMode::Schedule,
                "* * * * *",
                None,
            )
            .unwrap();
    }

    let daemon =
        Daemon::new(config.clone(), StubProvider::new(Seen::default())).with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;
    wait_for_routine_schedule(&config.database_path, "rtn-auto").await;

    // Advance past 12:01:00 UTC so the cron routine fires once.
    advance_time(&clock, 30).await;
    wait_for_routine_runs(&config.database_path, "rtn-auto", 1).await;

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();

    // Restart at the exact same minute (12:01:00 UTC): persisted next_run_at is 12:02:00 UTC,
    // so the routine must NOT double-fire.
    let daemon2 =
        Daemon::new(config.clone(), StubProvider::new(Seen::default())).with_clock(clock.source());
    let (shutdown_tx2, handle2) = start_daemon(daemon2, &config.health_path).await;
    advance_time(&clock, 30).await;

    let runs = Store::open(&config.database_path)
        .unwrap()
        .list_routine_runs("rtn-auto", 10)
        .unwrap();
    assert_eq!(runs.len(), 1, "routine must not double-fire after restart");
    assert_eq!(runs[0].trigger, "schedule");

    shutdown_tx2.send(()).unwrap();
    handle2.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn sqlite_schedule_routine_picks_up_new_routine_without_restart() {
    let tmp = TempDir::new("sched_routine_dynamic");
    let clock = TestClock::new(utc_ts(2026, 1, 1, 12, 0, 0));
    let config = base_config(&tmp, None, unlimited_limits(), RetentionPolicy::default());
    let daemon =
        Daemon::new(config.clone(), StubProvider::new(Seen::default())).with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    // Create a schedule routine AFTER the daemon is already running.
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store
            .insert_routine(
                "rtn-dyn",
                "Dynamic routine",
                "Created at runtime",
                &[schedule_routine_step("Step 1", "say hi")],
                tacet_store::RoutineTriggerMode::Schedule,
                "* * * * *",
                None,
            )
            .unwrap();
    }

    // Advance past the poll interval (15s) so the scheduler discovers and initializes it.
    advance_time(&clock, 20).await;
    wait_for_routine_schedule(&config.database_path, "rtn-dyn").await;

    // Advance past the next minute boundary (12:01:00 UTC).
    advance_time(&clock, 45).await;
    wait_for_routine_runs(&config.database_path, "rtn-dyn", 1).await;

    let runs = Store::open(&config.database_path)
        .unwrap()
        .list_routine_runs("rtn-dyn", 10)
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].trigger, "schedule");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn sqlite_schedule_routine_skips_when_emergency_stop_active() {
    let tmp = TempDir::new("sched_routine_estop");
    let clock = TestClock::new(utc_ts(2026, 1, 1, 12, 0, 30));
    let config = base_config(&tmp, None, unlimited_limits(), RetentionPolicy::default());
    {
        let mut store = Store::open(&config.database_path).unwrap();
        store
            .set_emergency_stop(true, clock.0.load(Ordering::SeqCst))
            .unwrap();
        store
            .insert_routine(
                "rtn-stop",
                "Stopped routine",
                "Must not run while emergency stop is active",
                &[schedule_routine_step("Step 1", "do work")],
                tacet_store::RoutineTriggerMode::Schedule,
                "* * * * *",
                None,
            )
            .unwrap();
    }

    let daemon =
        Daemon::new(config.clone(), StubProvider::new(Seen::default())).with_clock(clock.source());
    let (shutdown_tx, handle) = start_daemon(daemon, &config.health_path).await;

    advance_time(&clock, 30).await;
    advance_time(&clock, 60).await;

    let runs = Store::open(&config.database_path)
        .unwrap()
        .list_routine_runs("rtn-stop", 10)
        .unwrap();
    assert!(
        runs.is_empty(),
        "scheduled routine must not launch while emergency stop is active"
    );

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}
