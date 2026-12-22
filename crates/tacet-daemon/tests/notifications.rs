use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tacet_core::engine::EngineConfig;
use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage};
use tacet_core::memory::{SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_daemon::{
    resolve_notification_config, ApiToken, Daemon, DaemonConfig, EventRecord, NotificationConfig,
    NotificationConfigStatus, NotificationDispatcher, DEFAULT_NOTIFICATION_TIMEOUT,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
const TEST_API_TOKEN: &str = "synthetic-notification-api-token";
const TELEGRAM_TOKEN: &str = "synthetic-telegram-bot-token";
const DISCORD_TOKEN: &str = "synthetic-discord-bot-token";

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tacet_notifications_{label}_{}_{ts}_{seq}",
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

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|err| {
            panic!(
                "invalid request JSON ({err}): {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

#[derive(Clone, Copy)]
enum MockMode {
    Reply(u16),
    Hang,
}

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl MockServer {
    async fn start(mode: MockMode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_requests = Arc::clone(&requests);
        let handle = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let connection_requests = Arc::clone(&server_requests);
                tokio::spawn(async move {
                    let _ = handle_mock_connection(stream, connection_requests, mode).await;
                });
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            requests,
            handle,
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    async fn wait_for_count(&self, expected: usize) -> Vec<RecordedRequest> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let requests = self.requests();
            if requests.len() >= expected {
                return requests;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {expected} requests; got {}",
                requests.len()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn handle_mock_connection(
    mut stream: tokio::net::TcpStream,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    mode: MockMode,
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
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "content-length" {
                content_length = value.parse().unwrap_or(0);
            }
            headers.insert(name, value);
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
    let body = buffer[body_start..buffer.len().min(body_start + content_length)].to_vec();
    requests.lock().unwrap().push(RecordedRequest {
        method,
        path,
        headers,
        body,
    });
    match mode {
        MockMode::Reply(status) => {
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{{\"ok\":true}}"
            );
            stream.write_all(response.as_bytes()).await?;
            stream.flush().await?;
        }
        MockMode::Hang => {
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    }
    Ok(())
}

fn notification_config(values: &[(&str, &str)]) -> NotificationConfig {
    let map: HashMap<String, String> = values
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect();
    let (config, status) = resolve_notification_config(|name| map.get(name).cloned());
    assert_eq!(status, NotificationConfigStatus::Configured);
    config
}

fn telegram_and_discord_config(server: &MockServer) -> NotificationConfig {
    notification_config(&[
        ("TACET_TELEGRAM_BOT_TOKEN", TELEGRAM_TOKEN),
        ("TACET_TELEGRAM_NOTIFY_CHAT_IDS", "1001,1002"),
        ("TACET_TELEGRAM_API_BASE_URL", &server.base_url),
        ("TACET_DISCORD_BOT_TOKEN", DISCORD_TOKEN),
        ("TACET_DISCORD_NOTIFY_CHANNEL_IDS", "2001"),
        ("TACET_DISCORD_API_BASE_URL", &server.base_url),
    ])
}

#[tokio::test]
async fn telegram_and_discord_send_expected_json_paths_and_auth_headers() {
    let server = MockServer::start(MockMode::Reply(200)).await;
    let config = telegram_and_discord_config(&server);
    let dispatcher = NotificationDispatcher::new(config).unwrap();

    let stop = EventRecord::EmergencyStopChanged {
        stopped: true,
        stopped_at: Some(42),
        actor: "ui".to_string(),
    };
    dispatcher.notify_event(&stop, None).await;
    let reset = EventRecord::EmergencyStopChanged {
        stopped: false,
        stopped_at: None,
        actor: "ui".to_string(),
    };
    dispatcher.notify_event(&reset, None).await;

    let requests = server.wait_for_count(6).await;
    let telegram_prefix = format!("/bot{TELEGRAM_TOKEN}/sendMessage");
    let telegram_chats: Vec<i64> = requests
        .iter()
        .filter(|request| request.path == telegram_prefix)
        .map(|request| {
            assert_eq!(request.method, "POST");
            let body = request.json();
            assert!(request
                .header("content-type")
                .is_some_and(|value| value.starts_with("application/json")));
            body["chat_id"].as_i64().unwrap()
        })
        .collect();
    assert_eq!(telegram_chats, vec![1001, 1002, 1001, 1002]);
    let telegram_texts: Vec<String> = requests
        .iter()
        .filter(|request| request.path == telegram_prefix)
        .map(|request| request.json()["text"].as_str().unwrap().to_string())
        .collect();
    assert!(telegram_texts[0].contains("Emergency stop activated"));
    assert!(telegram_texts[2].contains("Emergency stop reset"));

    let discord: Vec<&RecordedRequest> = requests
        .iter()
        .filter(|request| request.path == "/channels/2001/messages")
        .collect();
    assert_eq!(discord.len(), 2);
    for request in discord {
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bot {DISCORD_TOKEN}").as_str())
        );
        assert!(request
            .header("content-type")
            .is_some_and(|value| value.starts_with("application/json")));
        let content = request.json()["content"].as_str().unwrap().to_string();
        assert!(!content.is_empty());
    }
}

#[tokio::test]
async fn disabled_and_invalid_config_sends_nothing_and_redacts_tokens() {
    let server = MockServer::start(MockMode::Reply(200)).await;
    let (disabled, status) = resolve_notification_config(|_| None);
    assert_eq!(status, NotificationConfigStatus::Disabled);
    assert_eq!(status.log_code(), Some("disabled"));
    assert_eq!(disabled.timeout, DEFAULT_NOTIFICATION_TIMEOUT);
    let dispatcher = NotificationDispatcher::new(disabled).unwrap();
    assert!(!dispatcher.is_enabled());
    let failed = EventRecord::TaskStatusChanged {
        task_id: "task-1".to_string(),
        status: "failed".to_string(),
        error_code: Some("quota_exhausted".to_string()),
    };
    dispatcher.notify_event(&failed, None).await;

    let values = [
        ("TACET_TELEGRAM_BOT_TOKEN", "synthetic-partial-secret"),
        ("TACET_TELEGRAM_API_BASE_URL", server.base_url.as_str()),
    ];
    let map: HashMap<&str, &str> = values.into_iter().collect();
    let (invalid, status) =
        resolve_notification_config(|name| map.get(name).map(|v| v.to_string()));
    assert_eq!(status, NotificationConfigStatus::Invalid);
    assert_eq!(status.log_code(), Some("invalid_config"));
    assert!(invalid.is_disabled());
    assert!(!format!("{invalid:?}").contains("synthetic-partial-secret"));
    let dispatcher = NotificationDispatcher::new(invalid).unwrap();
    dispatcher.notify_event(&failed, None).await;

    let valid = notification_config(&[
        ("TACET_DISCORD_BOT_TOKEN", DISCORD_TOKEN),
        ("TACET_DISCORD_NOTIFY_CHANNEL_IDS", "2001"),
        ("TACET_DISCORD_API_BASE_URL", &server.base_url),
    ]);
    let rendered = format!("{valid:?}");
    assert!(!rendered.contains(DISCORD_TOKEN));
    assert!(rendered.contains("[redacted]"));

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn task_success_includes_pr_url_and_failure_includes_bounded_error_code() {
    let server = MockServer::start(MockMode::Reply(200)).await;
    let config = notification_config(&[
        ("TACET_TELEGRAM_BOT_TOKEN", TELEGRAM_TOKEN),
        ("TACET_TELEGRAM_NOTIFY_CHAT_IDS", "1001"),
        ("TACET_TELEGRAM_API_BASE_URL", &server.base_url),
    ]);
    let dispatcher = NotificationDispatcher::new(config).unwrap();

    let report = json!({
        "pr": {"url": "https://github.com/example/repo/pull/218"},
        "error": "raw provider payload with a local path synthetic/private/secret"
    });
    let success = EventRecord::TaskStatusChanged {
        task_id: "task-1".to_string(),
        status: "success".to_string(),
        error_code: None,
    };
    dispatcher.notify_event(&success, Some(&report)).await;

    let failure = EventRecord::TaskStatusChanged {
        task_id: "task-2".to_string(),
        status: "failed".to_string(),
        error_code: Some("quota_exhausted".to_string()),
    };
    dispatcher.notify_event(&failure, None).await;

    let budget = EventRecord::TaskStatusChanged {
        task_id: "task-3".to_string(),
        status: "failed".to_string(),
        error_code: Some("x".repeat(200)),
    };
    dispatcher.notify_event(&budget, None).await;

    let unsafe_code = EventRecord::TaskStatusChanged {
        task_id: "task-4".to_string(),
        status: "failed".to_string(),
        error_code: Some("synthetic/private/secret".to_string()),
    };
    dispatcher.notify_event(&unsafe_code, None).await;

    let requests = server.wait_for_count(4).await;
    let texts: Vec<String> = requests
        .iter()
        .map(|request| request.json()["text"].as_str().unwrap().to_string())
        .collect();
    assert!(texts[0].contains("PR ready to validate https://github.com/example/repo/pull/218"));
    assert!(!texts[0].contains("raw provider payload"));
    assert_eq!(texts[1], "Task task-2 failed: quota_exhausted");
    assert!(texts[2].starts_with("Task task-3 failed: "));
    assert!(texts[2].chars().count() < 120);
    assert_eq!(texts[3], "Task task-4 failed: unknown");
}

#[tokio::test]
async fn hanging_endpoint_is_bounded_to_one_timeout_attempt() {
    let server = MockServer::start(MockMode::Hang).await;
    let mut config = notification_config(&[
        ("TACET_TELEGRAM_BOT_TOKEN", TELEGRAM_TOKEN),
        ("TACET_TELEGRAM_NOTIFY_CHAT_IDS", "1001"),
        ("TACET_TELEGRAM_API_BASE_URL", &server.base_url),
    ]);
    config.timeout = Duration::from_millis(120);
    let dispatcher = NotificationDispatcher::new(config).unwrap();
    let started = Instant::now();
    dispatcher
        .notify_event(
            &EventRecord::TaskStatusChanged {
                task_id: "task-1".to_string(),
                status: "failed".to_string(),
                error_code: Some("task_timeout".to_string()),
            },
            None,
        )
        .await;
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(80), "elapsed: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "elapsed: {elapsed:?}");
    server.wait_for_count(1).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(server.requests().len(), 1, "must not retry");

    let zero_timeout = NotificationConfig {
        timeout: Duration::ZERO,
        ..NotificationConfig::default()
    };
    assert_eq!(
        NotificationDispatcher::new(zero_timeout).unwrap_err(),
        "invalid_timeout"
    );
}

struct DummyProvider;

impl LlmProvider for DummyProvider {
    fn complete<'a>(
        &'a self,
        _history: &'a SessionHistory,
        _current_user_input: &'a str,
        _scratchpad: &'a TurnScratchpad,
        _tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        Box::pin(async {
            Ok(LlmResponse {
                output: LlmTurnOutput::FinalAnswer("ok".to_string()),
                usage: TokenUsage::default(),
            })
        })
    }
}

fn write_test_script(dir: &Path, name: &str, content: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, content).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn base_config(tmp: &TempDir) -> DaemonConfig {
    let mut config = DaemonConfig::new(
        tmp.path().join("daemon.sock"),
        tmp.path().join("daemon-health.json"),
        tmp.path().join("sessions.sqlite"),
    );
    config.engine_config = EngineConfig::default();
    config.shutdown_grace = Duration::from_secs(2);
    config.schedules_path = tmp.path().join("schedules.json");
    config.api_bind = "127.0.0.1:0".parse().unwrap();
    config.api_token = Some(ApiToken::new(TEST_API_TOKEN).unwrap());
    config
}

async fn wait_for_health(path: &Path) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(value) = serde_json::from_str::<Value>(&content) {
                if value["state"] == "ready" {
                    return;
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for daemon health"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn start_daemon(
    config: DaemonConfig,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), tacet_daemon::DaemonError>>,
) {
    let slot = Arc::new(OnceLock::new());
    let health_path = config.health_path.clone();
    let daemon = Daemon::new(config, DummyProvider).with_api_addr_slot(Arc::clone(&slot));
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        daemon
            .run_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    wait_for_health(&health_path).await;
    let addr = *slot.get().expect("API bind address must be published");
    (addr, shutdown_tx, handle)
}

async fn post_json(addr: SocketAddr, path: &str, body: &Value) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!("http://{addr}{path}"))
        .header("Authorization", format!("Bearer {TEST_API_TOKEN}"))
        .json(body)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let value = response.json::<Value>().await.unwrap_or(Value::Null);
    (status, value)
}

async fn wait_for_task_status(addr: SocketAddr, task_id: &str, expected: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let response = reqwest::Client::new()
            .get(format!("http://{addr}/v1/tasks/{task_id}"))
            .send()
            .await
            .unwrap();
        let value = response.json::<Value>().await.unwrap_or(Value::Null);
        if value["task"]["status"] == expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for task {task_id} status {expected}: {value}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_live_events_notify_task_pr_failure_and_emergency_stop() {
    let tmp = TempDir::new("daemon_live");
    let server = MockServer::start(MockMode::Reply(200)).await;
    let mut config = base_config(&tmp);
    config.notifications = notification_config(&[
        ("TACET_TELEGRAM_BOT_TOKEN", TELEGRAM_TOKEN),
        ("TACET_TELEGRAM_NOTIFY_CHAT_IDS", "1001"),
        ("TACET_TELEGRAM_API_BASE_URL", &server.base_url),
    ]);
    let script = write_test_script(
        tmp.path(),
        "fake-tacet.sh",
        "#!/bin/sh\n\
         if [ \"$4\" = \"fail\" ]; then\n\
           printf '{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"task-session\",\"status\":\"failed\",\"error_code\":\"quota_exhausted\"}\\n' \"$TACET_TASK_ID\"\n\
           exit 1\n\
         fi\n\
         printf '{\"schema_version\":1,\"task_id\":\"%s\",\"session_id\":\"task-session\",\"status\":\"success\",\"pr\":{\"url\":\"https://github.com/example/repo/pull/218\"}}\\n' \"$TACET_TASK_ID\"\n",
    );
    config.task_cli_path = Some(script);
    let (addr, shutdown_tx, handle) = start_daemon(config).await;

    let (status, launched) = post_json(addr, "/v1/tasks", &json!({"input": "ok"})).await;
    assert_eq!(status, 202, "launch: {launched}");
    let task_id = launched["task"]["task_id"].as_str().unwrap().to_string();
    wait_for_task_status(addr, &task_id, "success").await;
    let requests = server.wait_for_count(1).await;
    let text = requests[0].json()["text"].as_str().unwrap().to_string();
    assert!(
        text.contains("PR ready to validate https://github.com/example/repo/pull/218"),
        "text: {text}"
    );

    let (status, failed) = post_json(addr, "/v1/tasks", &json!({"input": "fail"})).await;
    assert_eq!(status, 202, "launch: {failed}");
    let failed_id = failed["task"]["task_id"].as_str().unwrap().to_string();
    wait_for_task_status(addr, &failed_id, "failed").await;
    let requests = server.wait_for_count(2).await;
    let text = requests[1].json()["text"].as_str().unwrap().to_string();
    assert_eq!(text, format!("Task {failed_id} failed: quota_exhausted"));

    let (status, stopped) = post_json(addr, "/v1/emergency-stop", &json!({"source": "ui"})).await;
    assert_eq!(status, 200, "stop: {stopped}");
    let (status, reset) =
        post_json(addr, "/v1/emergency-stop/reset", &json!({"source": "ui"})).await;
    assert_eq!(status, 200, "reset: {reset}");
    let requests = server.wait_for_count(4).await;
    let stopped_text = requests[2].json()["text"].as_str().unwrap().to_string();
    let reset_text = requests[3].json()["text"].as_str().unwrap().to_string();
    assert!(stopped_text.contains("Emergency stop activated"));
    assert!(reset_text.contains("Emergency stop reset"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}
