//! Integration tests for automatic multi-source trigger polling in `tacet-daemon`
//! and the authenticated `POST /v1/triggers/poll` endpoint.

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use tacet_core::engine::EngineConfig;
use tacet_core::llm::{LlmProvider, LlmResponse};
use tacet_core::memory::{SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_daemon::{
    parse_triggers_poll_interval, ApiToken, Daemon, DaemonConfig, MAX_TRIGGERS_POLL_INTERVAL_SECS,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "tacet_daemon_triggers_{label}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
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

struct NoopProvider;

impl LlmProvider for NoopProvider {
    fn complete<'a>(
        &'a self,
        _history: &'a SessionHistory,
        _current_user_input: &'a str,
        _scratchpad: &'a TurnScratchpad,
        _tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        Box::pin(async { Err("unused in trigger tests".to_string()) })
    }
}

struct HttpResp {
    status: u16,
    body: String,
}

impl HttpResp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> HttpResp {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let payload = body.unwrap_or("");
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let content_type = if body.is_some() {
        "Content-Type: application/json\r\n"
    } else {
        ""
    };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{auth}{content_type}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        addr.port(),
        payload.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    HttpResp {
        status,
        body: body.to_string(),
    }
}

const TEST_TOKEN: &str = "test-trigger-bearer-token-0123456789abcdef";

fn test_config(tmp: &TempDir, poll_interval: Option<Duration>) -> DaemonConfig {
    let mut config = DaemonConfig::new(
        tmp.path().join("daemon.sock"),
        tmp.path().join("health.json"),
        tmp.path().join("tacet.db"),
    );
    config.engine_config = EngineConfig::default();
    config.shutdown_grace = Duration::from_secs(2);
    config.schedules_path = tmp.path().join("schedules.json");
    config.api_token = Some(ApiToken::new(TEST_TOKEN).unwrap());
    config.triggers_rules_path = tmp.path().join(".tacet/triggers.json");
    config.triggers_state_path = tmp.path().join(".tacet/triggers-state.json");
    config.triggers_poll_interval = poll_interval;
    config.browser_network_policy_path = tmp.path().join("browser-network.json");
    config
}

async fn start_daemon(
    config: DaemonConfig,
    clock_ts: i64,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), tacet_daemon::DaemonError>>,
) {
    let addr_slot = Arc::new(OnceLock::new());
    let daemon = Daemon::new(config, NoopProvider)
        .with_clock(Arc::new(move || clock_ts))
        .with_api_addr_slot(Arc::clone(&addr_slot));
    let (tx, rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        daemon
            .run_with_shutdown(async {
                let _ = rx.await;
            })
            .await
    });
    for _ in 0..200 {
        if let Some(addr) = addr_slot.get() {
            return (*addr, tx, handle);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("daemon did not bind API listener in time");
}

#[test]
fn parse_triggers_poll_interval_handles_bounds_and_disabled() {
    assert_eq!(parse_triggers_poll_interval(None), None);
    assert_eq!(parse_triggers_poll_interval(Some("")), None);
    assert_eq!(parse_triggers_poll_interval(Some("0")), None);
    assert_eq!(parse_triggers_poll_interval(Some("abc")), None);
    assert_eq!(
        parse_triggers_poll_interval(Some("30")),
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        parse_triggers_poll_interval(Some("999999")),
        Some(Duration::from_secs(MAX_TRIGGERS_POLL_INTERVAL_SECS))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trigger_poll_endpoint_enforces_auth_method_and_deduplicates_sources() {
    let tmp = TempDir::new("poll_api");
    fs::create_dir_all(tmp.path().join(".tacet/triggers")).unwrap();
    fs::create_dir_all(tmp.path().join("notes")).unwrap();
    fs::write(tmp.path().join("notes/hello.txt"), "hello world").unwrap();
    fs::write(tmp.path().join(".env"), "SECRET=should_not_be_polled").unwrap();
    fs::write(
        tmp.path().join(".tacet/triggers/email.json"),
        json!({ "messages": [{ "id": "msg-1" }] }).to_string(),
    )
    .unwrap();
    fs::write(
        tmp.path().join(".tacet/triggers/calendar.json"),
        json!({ "events": [{ "id": "ev-1", "starts_at": 1_700_000_600 }] }).to_string(),
    )
    .unwrap();
    fs::write(
        tmp.path().join(".tacet/triggers/web.json"),
        json!({ "pages": [{ "url": "https://example.com/feed", "hash": "v1" }] }).to_string(),
    )
    .unwrap();
    fs::write(
        tmp.path().join(".tacet/triggers.json"),
        json!({
            "rules": [
                {"kind":"local_file_changed","agent":"notes-bot","role":"ops","allowed_action":"read_only","max_retries":0,"max_dispatches":4,"session_id":"trig-notes"},
                {"kind":"email_received","agent":"mail-bot","role":"ops","allowed_action":"read_only","max_retries":0,"max_dispatches":4},
                {"kind":"calendar_upcoming","agent":"cal-bot","role":"ops","allowed_action":"read_only","max_retries":0,"max_dispatches":4},
                {"kind":"web_page_changed","agent":"web-bot","role":"ops","allowed_action":"read_only","max_retries":0,"max_dispatches":4}
            ],
            "sources": {
                "local_files": { "paths": ["notes", "."], "extensions": ["txt"] },
                "email": { "path": ".tacet/triggers/email.json" },
                "calendar": { "path": ".tacet/triggers/calendar.json", "horizon_secs": 3600 },
                "web_watch": { "snapshot": ".tacet/triggers/web.json" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let config = test_config(&tmp, None);
    let token = TEST_TOKEN.to_string();
    let (addr, shutdown_tx, handle) = start_daemon(config.clone(), 1_700_000_000).await;

    // GET must fail with 405 Method Not Allowed.
    let wrong_method = http_request(addr, "GET", "/v1/triggers/poll", None, None).await;
    assert_eq!(wrong_method.status, 405, "{}", wrong_method.body);

    // Unauthenticated POST must fail with 401.
    let unauth = http_request(addr, "POST", "/v1/triggers/poll", None, Some("{}")).await;
    assert_eq!(unauth.status, 401, "{}", unauth.body);

    // First authenticated poll ingests all 4 read_only events and dispatches them.
    let first = http_request(addr, "POST", "/v1/triggers/poll", Some(&token), Some("{}")).await;
    assert_eq!(first.status, 200, "{}", first.body);
    let body = first.json();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["events"], 4, "{body}");
    assert_eq!(body["enqueued"], 4, "{body}");
    assert_eq!(body["duplicate"], 0, "{body}");
    assert_eq!(body["dispatched"], 4, "{body}");
    assert_eq!(body["succeeded"], 4, "{body}");
    assert_eq!(body["triggers"]["seen_count"], 4, "{body}");
    assert_eq!(body["triggers"]["observed_count"], 2, "{body}");

    // Second poll deduplicates email & calendar; local_files and web_watch stay unchanged.
    let second = http_request(addr, "POST", "/v1/triggers/poll", Some(&token), Some("{}")).await;
    assert_eq!(second.status, 200, "{}", second.body);
    let body2 = second.json();
    assert_eq!(body2["enqueued"], 0, "{body2}");
    assert_eq!(body2["duplicate"], 2, "{body2}");
    assert_eq!(body2["dispatched"], 0, "{body2}");

    // Verify SQLite audit events were written.
    let conn = Connection::open(&config.database_path).unwrap();
    let poll_audits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE action = 'trigger_poll'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let run_audits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE action = 'trigger_run'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        poll_audits >= 4,
        "expected trigger_poll audits, got {poll_audits}"
    );
    assert_eq!(
        run_audits, 4,
        "expected 4 trigger_run audits, got {run_audits}"
    );

    // Activate emergency stop -> POST /v1/triggers/poll must return 409 Conflict.
    let stop = http_request(addr, "POST", "/v1/emergency-stop", Some(&token), Some("{}")).await;
    assert_eq!(stop.status, 200, "{}", stop.body);
    let blocked = http_request(addr, "POST", "/v1/triggers/poll", Some(&token), Some("{}")).await;
    assert_eq!(blocked.status, 409, "{}", blocked.body);
    assert_eq!(blocked.json()["error"]["code"], "emergency_stop_active");

    let _ = shutdown_tx.send(());
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_poller_runs_automatically_and_pauses_on_emergency_stop() {
    let tmp = TempDir::new("auto_poll");
    fs::create_dir_all(tmp.path().join(".tacet")).unwrap();
    fs::create_dir_all(tmp.path().join("inbox")).unwrap();
    fs::write(tmp.path().join("inbox/item.txt"), "v1").unwrap();
    fs::write(
        tmp.path().join(".tacet/triggers.json"),
        json!({
            "rules": [
                {"kind":"local_file_changed","agent":"inbox-bot","role":"ops","allowed_action":"read_only","max_retries":0,"max_dispatches":4}
            ],
            "sources": {
                "local_files": { "paths": ["inbox"] }
            }
        })
        .to_string(),
    )
    .unwrap();

    let config = test_config(&tmp, Some(Duration::from_secs(1)));
    let token = TEST_TOKEN.to_string();
    let (addr, shutdown_tx, handle) = start_daemon(config.clone(), 1_700_000_000).await;

    // Wait for automatic poll to create .tacet/triggers-state.json.
    let mut seen_count = 0usize;
    for _ in 0..40 {
        if let Ok(raw) = fs::read_to_string(&config.triggers_state_path) {
            let val: Value = serde_json::from_str(&raw).unwrap();
            seen_count = val["seen"].as_array().map_or(0, Vec::len);
            if seen_count >= 1 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        seen_count, 1,
        "background poller should have detected inbox/item.txt"
    );

    // Engage emergency stop, modify file, verify background poller stays paused.
    let stop = http_request(addr, "POST", "/v1/emergency-stop", Some(&token), Some("{}")).await;
    assert_eq!(stop.status, 200, "{}", stop.body);
    fs::write(tmp.path().join("inbox/item.txt"), "v2").unwrap();
    tokio::time::sleep(Duration::from_millis(1400)).await;
    let raw = fs::read_to_string(&config.triggers_state_path).unwrap();
    let val: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        val["seen"].as_array().map_or(0, Vec::len),
        1,
        "background poller must pause during emergency stop"
    );

    let _ = shutdown_tx.send(());
    handle.await.unwrap().unwrap();
}
