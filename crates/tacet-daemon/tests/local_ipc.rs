#![cfg(unix)]

use std::fs;
use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage};
use tacet_core::memory::{SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_daemon::{ApiToken, Daemon, DaemonConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::oneshot;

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
            "tacet_ipc_{label}_{}_{ts}_{seq}",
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

fn test_config(dir: &TempDir) -> DaemonConfig {
    let data_dir = dir.path().join("state");
    fs::create_dir_all(&data_dir).unwrap();
    let mut config = DaemonConfig::new(
        dir.path().join("daemon.sock"),
        dir.path().join("daemon-health.json"),
        data_dir.join("sessions.sqlite"),
    );
    config.schedules_path = dir.path().join("schedules.json");
    config.api_bind = "127.0.0.1:0".parse().unwrap();
    config.api_token = Some(ApiToken::new("test-ipc-bearer-token-0123456789abcdef").unwrap());
    config.shutdown_grace = Duration::from_secs(2);
    config
}

async fn start_daemon(
    config: DaemonConfig,
) -> (
    SocketAddr,
    PathBuf,
    PathBuf,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), tacet_daemon::DaemonError>>,
) {
    let socket_path = config.socket_path.clone();
    let api_socket_path = config.api_socket_path.clone();
    let slot = Arc::new(OnceLock::new());
    let daemon = Daemon::new(config, Arc::new(DummyProvider)).with_api_addr_slot(Arc::clone(&slot));
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        daemon
            .run_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let addr = loop {
        if let Some(&addr) = slot.get() {
            break addr;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "daemon did not bind API listener in time"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    // Wait briefly for the IPC listener socket to become connectable.
    let ipc_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if UnixStream::connect(&api_socket_path).await.is_ok() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < ipc_deadline,
            "daemon did not bind IPC listener in time"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    (addr, socket_path, api_socket_path, shutdown_tx, handle)
}

async fn raw_http_request<S>(stream: &mut S, request: &str) -> (u16, String)
where
    S: AsyncReadExt + AsyncWriteExt + Unpin,
{
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    (status, body)
}

async fn ipc_request(
    path: &Path,
    method: &str,
    target: &str,
    host: &str,
    body: &str,
) -> (u16, Value) {
    let mut stream = UnixStream::connect(path).await.unwrap();
    let req = format!(
        "{method} {target} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (status, raw_body) = raw_http_request(&mut stream, &req).await;
    let json = serde_json::from_str(&raw_body).unwrap_or(Value::Null);
    (status, json)
}

async fn tcp_request(
    addr: SocketAddr,
    method: &str,
    target: &str,
    extra_headers: &str,
    body: &str,
) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {target} HTTP/1.1\r\n{extra_headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (status, raw_body) = raw_http_request(&mut stream, &req).await;
    let json = serde_json::from_str(&raw_body).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn local_ipc_allows_read_write_and_approval_without_auth_while_tcp_requires_auth() {
    let dir = TempDir::new("auth");
    let config = test_config(&dir);
    let expected_ipc = dir.path().join("state").join("api.sock");
    assert_eq!(config.api_socket_path, expected_ipc);
    assert_ne!(config.api_socket_path, config.socket_path);

    let (addr, socket_path, api_socket_path, shutdown_tx, handle) = start_daemon(config).await;

    // Socket and parent directory permissions must be owner-only.
    let dir_mode = fs::metadata(api_socket_path.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "IPC parent directory must be 0700");
    let sock_mode = fs::symlink_metadata(&api_socket_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "IPC socket must be 0600");

    // (a) Local IPC requests succeed without bearer token, pairing code, or cookie.
    let (status, health) =
        ipc_request(&api_socket_path, "GET", "/v1/health", "localhost", "").await;
    assert_eq!(status, 200, "IPC health failed: {health}");

    // Even a non-loopback Host header is permitted over owner-only IPC.
    let (status, _) = ipc_request(&api_socket_path, "GET", "/v1/sessions", "desktop.ipc", "").await;
    assert_eq!(status, 200);

    let payload = json!({"title": "ipc-created"}).to_string();
    let (status, created) = ipc_request(
        &api_socket_path,
        "POST",
        "/v1/sessions",
        "localhost",
        &payload,
    )
    .await;
    assert_eq!(status, 201, "IPC session create failed: {created}");
    let session_id = created["session"]["id"].as_str().unwrap().to_string();

    // Approval decision bypasses paired session cookie over IPC and reaches
    // approval lookup (404 approval_not_found instead of 401 unauthorized).
    let (status, approval_resp) = ipc_request(
        &api_socket_path,
        "POST",
        "/v1/approvals/deadbeef/approve",
        "localhost",
        "{}",
    )
    .await;
    assert_eq!(
        status, 404,
        "IPC approval should pass auth: {approval_resp}"
    );
    assert_eq!(approval_resp["error"]["code"], "approval_not_found");

    // Query parameters remain rejected on write routes even over IPC.
    let (status, query_resp) = ipc_request(
        &api_socket_path,
        "POST",
        "/v1/sessions?token=forbidden",
        "localhost",
        &payload,
    )
    .await;
    assert_eq!(status, 400, "expected query_not_allowed: {query_resp}");
    assert_eq!(query_resp["error"]["code"], "query_not_allowed");

    // Clean up created session via IPC DELETE.
    let (status, deleted) = ipc_request(
        &api_socket_path,
        "DELETE",
        &format!("/v1/sessions/{session_id}"),
        "localhost",
        "",
    )
    .await;
    assert_eq!(status, 200, "IPC session delete failed: {deleted}");

    // (b) TCP/HTTP requests without auth remain refused.
    let host_header = format!("Host: {addr}\r\n");
    let (status, body) = tcp_request(addr, "POST", "/v1/sessions", &host_header, &payload).await;
    assert_eq!(status, 401, "TCP write without auth must be 401: {body}");

    let (status, body) = tcp_request(
        addr,
        "POST",
        "/v1/approvals/deadbeef/approve",
        &host_header,
        "{}",
    )
    .await;
    assert_eq!(
        status, 401,
        "TCP approval without cookie must be 401: {body}"
    );

    let (status, body) =
        tcp_request(addr, "GET", "/v1/health", "Host: evil.example.com\r\n", "").await;
    assert_eq!(status, 403, "TCP bad Host must be 403: {body}");

    let bad_origin = format!("Host: {addr}\r\nOrigin: https://evil.example.com\r\n");
    let (status, body) = tcp_request(addr, "POST", "/v1/sessions", &bad_origin, &payload).await;
    assert_eq!(status, 403, "TCP bad Origin must be 403: {body}");

    // Graceful shutdown cleans up both daemon.sock and api.sock.
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
    assert!(
        !socket_path.exists(),
        "control socket should be removed on shutdown"
    );
    assert!(
        !api_socket_path.exists(),
        "IPC socket should be removed on shutdown"
    );
}

#[tokio::test]
async fn custom_api_socket_path_is_honored_and_cleaned_up() {
    let dir = TempDir::new("custom");
    let mut config = test_config(&dir);
    let custom_dir = dir.path().join("custom-ipc");
    let custom_sock = custom_dir.join("custom-api.sock");
    config.api_socket_path = custom_sock.clone();

    let (_addr, socket_path, api_socket_path, shutdown_tx, handle) = start_daemon(config).await;
    assert_eq!(api_socket_path, custom_sock);

    let (status, health) =
        ipc_request(&api_socket_path, "GET", "/v1/health", "localhost", "").await;
    assert_eq!(status, 200, "custom IPC health failed: {health}");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
    assert!(!socket_path.exists());
    assert!(!custom_sock.exists());
}
