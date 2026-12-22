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
use tacet_core::engine::EngineConfig;
use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall};
use tacet_core::memory::{SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_daemon::{ApiToken, Daemon, DaemonConfig, DaemonError};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, Notify};

const TEST_TOKEN: &str = "synthetic-web-panel-token-for-tests";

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
            "tacet_web_{label}_{}_{ts}_{seq}",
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

fn base_config(dir: &TempDir) -> DaemonConfig {
    let mut config = DaemonConfig::new(
        dir.path().join("daemon.sock"),
        dir.path().join("daemon-health.json"),
        dir.path().join("sessions.sqlite"),
    );
    config.engine_config = EngineConfig::default();
    config.shutdown_grace = Duration::from_secs(2);
    config.schedules_path = dir.path().join("schedules.json");
    config.api_bind = "127.0.0.1:0".parse().unwrap();
    config.api_token = Some(ApiToken::new(TEST_TOKEN).unwrap());
    config
}

struct StubProvider {
    started: Option<mpsc::UnboundedSender<String>>,
    release: Option<Arc<Notify>>,
}

impl StubProvider {
    fn simple() -> Self {
        Self {
            started: None,
            release: None,
        }
    }

    fn slow(started: mpsc::UnboundedSender<String>, release: Arc<Notify>) -> Self {
        Self {
            started: Some(started),
            release: Some(release),
        }
    }
}

impl LlmProvider for StubProvider {
    fn complete<'a>(
        &'a self,
        _history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        _tools: &'a [ToolSpec],
        _nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        if current_user_input.starts_with("slow") {
            let started = self.started.clone();
            let release = self.release.clone();
            return Box::pin(async move {
                if let Some(started) = started {
                    let _ = started.send("started".to_string());
                }
                if let Some(release) = release {
                    release.notified().await;
                }
                Ok(final_response("slow answer"))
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
                        cached_tokens: 1,
                    },
                })
            });
        }
        if current_user_input.starts_with("fail-provider") {
            return Box::pin(async { Err("simulated provider failure".to_string()) });
        }
        let answer = if current_user_input.starts_with("xss")
            || current_user_input.starts_with("use-tool")
        {
            "answer <script>alert('xss')</script> <img src=x onerror=alert(2)>".to_string()
        } else {
            format!("answer for {} chars", current_user_input.chars().count())
        };
        Box::pin(async move { Ok(final_response(&answer)) })
    }
}

fn final_response(answer: &str) -> LlmResponse {
    LlmResponse {
        output: LlmTurnOutput::FinalAnswer(answer.to_string()),
        usage: TokenUsage {
            prompt_tokens: 12,
            completion_tokens: 4,
            cached_tokens: 2,
        },
    }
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

async fn start_api_daemon(
    config: DaemonConfig,
    daemon: Daemon<StubProvider>,
) -> (
    SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), DaemonError>>,
) {
    let slot = Arc::new(OnceLock::new());
    let daemon = daemon.with_api_addr_slot(Arc::clone(&slot));
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let health_path = config.health_path.clone();
    let handle = tokio::spawn(async move {
        daemon
            .run_with_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
    });
    wait_for_health(&health_path).await;
    let addr = *slot.get().expect("API bind address must be published");
    assert!(addr.ip().is_loopback());
    (addr, shutdown_tx, handle)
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

fn assert_static_asset(response: &HttpResponse, content_type: &str, cache_control: &str) {
    assert_eq!(response.status, 200);
    assert_eq!(response.header("content-type"), Some(content_type));
    assert_eq!(response.header("cache-control"), Some(cache_control));
}

fn assert_png_dimensions(response: &HttpResponse, width: u32, height: u32) {
    assert_static_asset(response, "image/png", "no-cache");
    assert!(
        response.body.starts_with(b"\x89PNG\r\n\x1a\n"),
        "asset is not a PNG"
    );
    assert_eq!(&response.body[12..16], b"IHDR");
    let actual_width = u32::from_be_bytes(response.body[16..20].try_into().unwrap());
    let actual_height = u32::from_be_bytes(response.body[20..24].try_into().unwrap());
    assert_eq!((actual_width, actual_height), (width, height));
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

async fn http_get(addr: SocketAddr, path: &str) -> HttpResponse {
    let raw = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    send_raw_http(addr, raw.as_bytes()).await.unwrap()
}

async fn http_get_with_host(addr: SocketAddr, path: &str, host: &str) -> HttpResponse {
    let raw = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    send_raw_http(addr, raw.as_bytes()).await.unwrap()
}

async fn http_post_json(
    addr: SocketAddr,
    path: &str,
    token: Option<&str>,
    origin: Option<&str>,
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
    if let Some(origin) = origin {
        raw.push_str(&format!("Origin: {origin}\r\n"));
    }
    raw.push_str("\r\n");
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(&body);
    send_raw_http(addr, &bytes).await.unwrap()
}

async fn http_put_json(
    addr: SocketAddr,
    path: &str,
    token: Option<&str>,
    origin: Option<&str>,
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
    if let Some(origin) = origin {
        raw.push_str(&format!("Origin: {origin}\r\n"));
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
    origin: Option<&str>,
) -> HttpResponse {
    let mut raw = format!(
        "DELETE {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 2\r\n"
    );
    if let Some(token) = token {
        raw.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if let Some(origin) = origin {
        raw.push_str(&format!("Origin: {origin}\r\n"));
    }
    raw.push_str("\r\n{}");
    send_raw_http(addr, raw.as_bytes()).await.unwrap()
}

async fn http_patch_or_other(addr: SocketAddr, method: &str, path: &str) -> HttpResponse {
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    send_raw_http(addr, raw.as_bytes()).await.unwrap()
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
            for line in frame.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    let value: Value = serde_json::from_str(data.trim()).map_err(|err| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!("invalid SSE JSON ({err}): {data}"),
                        )
                    })?;
                    if value.get("error").is_some() {
                        return Err(std::io::Error::other(format!(
                            "unexpected SSE error frame: {value}"
                        )));
                    }
                    return Ok(Some(value));
                }
            }
        }
    }

    async fn read_handshake(&mut self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let frame = tokio::time::timeout_at(deadline, self.next_frame())
                .await
                .expect("timed out waiting for SSE handshake")
                .unwrap()
                .expect("SSE stream closed before handshake");
            if frame.contains("connected") {
                return;
            }
        }
    }
}

async fn collect_sse_until(
    sse: &mut SseConnection,
    predicate: impl Fn(&[Value]) -> bool,
) -> Vec<Value> {
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let next = tokio::time::timeout_at(deadline, sse.next_data())
            .await
            .expect("timed out waiting for SSE event");
        match next.unwrap() {
            Some(event) => {
                events.push(event);
                if predicate(&events) {
                    return events;
                }
            }
            None => panic!("SSE stream ended before the expected event"),
        }
    }
}

async fn wait_for_task_status(addr: SocketAddr, task_id: &str, expected: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let response = http_get(addr, &format!("/v1/tasks/{task_id}")).await;
        if response.status == 200 {
            let value = response.json();
            if value["task"]["status"] == expected {
                return value;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for task {task_id} status {expected}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn write_test_script(dir: &Path, name: &str, content: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, content).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_panel_serves_static_assets_and_refuses_traversal() {
    let tmp = TempDir::new("static");
    let config = base_config(&tmp);
    let daemon = Daemon::new(config.clone(), StubProvider::simple());
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let index = http_get(addr, "/").await;
    assert_eq!(index.status, 200);
    assert_eq!(
        index.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(index.header("cache-control"), Some("no-store"));
    assert_eq!(index.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(index.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(index.header("x-frame-options"), Some("DENY"));
    let csp = index.header("content-security-policy").unwrap();
    assert!(csp.contains("default-src 'self'"));
    assert!(csp.contains("script-src 'self'"));
    assert!(csp.contains("frame-ancestors 'none'"));
    assert!(csp.contains("form-action 'none'"));
    let html = index.text();
    assert!(html.contains("<title>Tacet"));
    assert!(html.contains("rel=\"manifest\""));
    assert!(html.contains("/manifest.webmanifest"));
    assert!(html.contains("/icon.svg"));
    assert!(html.contains("rel=\"apple-touch-icon\""));
    assert!(html.contains("/apple-touch-icon.png"));
    assert!(html.contains("viewport-fit=cover"));
    assert!(html.contains("name=\"mobile-web-app-capable\" content=\"yes\""));
    assert!(html.contains("name=\"apple-mobile-web-app-capable\" content=\"yes\""));
    assert!(html.contains("name=\"apple-mobile-web-app-title\" content=\"Tacet\""));
    assert!(html.contains("id=\"quick-task\""));
    assert!(html.contains("aria-label=\"Nouvelle tâche"));
    assert!(html.contains("/app/styles.css"));
    assert!(html.contains("/app/app.js"));
    assert!(html.contains("validate-pr-form"));
    assert!(!html.contains(TEST_TOKEN));
    assert!(!html.contains("sessionStorage"));
    assert!(!html.contains("localStorage"));
    assert!(!html.contains("Authorization"));
    assert!(!html.contains("Bearer"));
    assert!(!html.contains("http://"));
    assert!(!html.contains("https://"));
    assert!(!html.contains("onclick="));
    assert!(!html.contains("onerror="));
    assert!(!html.contains("style="));
    for expected in [
        "id=\"emergency-stop\"",
        "id=\"emergency-reset\"",
        "emergency-badge",
        "audit-list",
        "audit-export",
        "audit-verify",
        "audit-integrity",
        "audit-notice",
        "Exporter l'audit",
        "Vérifier l'intégrité",
        "Arrêt d'urgence",
        "Journal d'audit",
        "view-memory",
        "memory-form",
        "memory-filter-form",
        "memory-purge",
        "Mémoire",
        "pair-dialog",
        "pair-form",
        "pair-code-input",
        "auth-badge",
        "auth-open",
        "auth-logout",
        "auth-sessions-list",
        "auth-sessions-revoke-all",
        "S'appairer",
    ] {
        assert!(html.contains(expected), "missing panel control: {expected}");
    }

    for path in ["/app", "/app/", "/app/index.html"] {
        let response = http_get(addr, path).await;
        assert_eq!(response.status, 200, "GET {path}");
        assert_eq!(
            response.header("content-type"),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(response.text(), html);
    }

    let css = http_get(addr, "/app/styles.css").await;
    assert_eq!(css.status, 200);
    assert_eq!(css.header("content-type"), Some("text/css; charset=utf-8"));
    assert_eq!(css.header("cache-control"), Some("no-cache"));
    let css_text = css.text();
    assert!(css_text.contains(":focus-visible"));
    assert!(!css_text.contains("@import"));
    assert!(!css_text.contains("url("));
    assert!(!css_text.contains("http://"));
    assert!(!css_text.contains("https://"));
    assert!(!css_text.contains(TEST_TOKEN));
    assert!(css_text.contains("env(safe-area-inset-top)"));
    assert!(css_text.contains("min-height: 2.75rem"));
    assert!(css_text.contains("overflow-x: auto"));
    assert!(css_text.contains("@media (max-width: 420px)"));

    let manifest = http_get(addr, "/manifest.webmanifest").await;
    assert_static_asset(
        &manifest,
        "application/manifest+json; charset=utf-8",
        "no-cache",
    );
    let manifest_json = manifest.json();
    assert_eq!(manifest_json["id"], "/");
    assert_eq!(manifest_json["display"], "standalone");
    assert_eq!(manifest_json["display_override"][0], "standalone");
    assert_eq!(manifest_json["orientation"], "any");
    assert_eq!(manifest_json["lang"], "fr");
    assert_eq!(manifest_json["start_url"], "/");
    assert_eq!(manifest_json["scope"], "/");
    assert_eq!(manifest_json["theme_color"], "#171511");
    assert_eq!(manifest_json["background_color"], "#171511");
    assert!(manifest_json["categories"].as_array().unwrap().len() >= 2);
    assert!(!manifest_json["shortcuts"].as_array().unwrap().is_empty());
    let icons = manifest_json["icons"].as_array().unwrap();
    assert!(icons
        .iter()
        .any(|icon| icon["src"] == "/icon.svg" && icon["type"] == "image/svg+xml"));
    for (src, sizes, purpose) in [
        ("/icon-192.png", "192x192", "any"),
        ("/icon-512.png", "512x512", "any"),
        ("/icon-maskable-512.png", "512x512", "maskable"),
    ] {
        assert!(
            icons.iter().any(|icon| icon["src"] == src
                && icon["sizes"] == sizes
                && icon["type"] == "image/png"
                && icon["purpose"] == purpose),
            "missing manifest icon {src}"
        );
    }

    let icon = http_get(addr, "/icon.svg").await;
    assert_static_asset(&icon, "image/svg+xml", "no-cache");
    assert!(icon.text().contains("<svg") && icon.text().contains("#171511"));

    for (path, width, height) in [
        ("/icon-192.png", 192, 192),
        ("/icon-512.png", 512, 512),
        ("/icon-maskable-512.png", 512, 512),
        ("/apple-touch-icon.png", 180, 180),
    ] {
        let response = http_get(addr, path).await;
        assert_png_dimensions(&response, width, height);
    }

    let sw = http_get(addr, "/sw.js").await;
    assert_static_asset(&sw, "text/javascript; charset=utf-8", "no-cache");
    let sw_text = sw.text();
    assert!(sw_text.contains("SHELL_ASSETS") && sw_text.contains("text/event-stream"));
    assert!(sw_text.contains("tacet-shell-v3"));
    assert!(sw_text.contains("url.pathname.indexOf(\"/v1/\") === 0"));
    for asset in [
        "/",
        "/app/styles.css",
        "/app/app.js",
        "/manifest.webmanifest",
        "/icon.svg",
        "/icon-192.png",
        "/icon-512.png",
        "/icon-maskable-512.png",
        "/apple-touch-icon.png",
    ] {
        assert!(
            sw_text.contains(&format!("\"{asset}\"")),
            "service worker shell cache missing {asset}"
        );
    }
    assert!(!sw_text.contains("/v1/events") && !sw_text.contains("/v1/health"));
    assert!(!sw_text.contains("cache.put(request") && !sw_text.contains(TEST_TOKEN));

    let js = http_get(addr, "/app/app.js").await;
    assert_eq!(js.status, 200);
    assert_eq!(
        js.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(js.header("cache-control"), Some("no-cache"));
    let js_text = js.text();
    assert!(!js_text.contains(TEST_TOKEN));
    assert!(!js_text.contains("http://"));
    assert!(!js_text.contains("https://"));
    assert!(!js_text.contains("sessionStorage"));
    assert!(!js_text.contains("localStorage"));
    assert!(!js_text.contains("Authorization"));
    assert!(!js_text.contains("Bearer"));
    for sink in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "new Function",
        "URLSearchParams",
        "onclick=",
    ] {
        assert!(!js_text.contains(sink), "unexpected JS sink: {sink}");
    }
    for expected in [
        "textContent",
        "credentials: \"same-origin\"",
        "/v1/auth/pair",
        "/v1/auth/logout",
        "/v1/auth/sessions",
        "/v1/auth/sessions/revoke",
        "pair-form",
        "pair-code-input",
        "auth-badge",
        "auth-sessions-list",
        "EventSource",
        "serviceWorker",
        "/sw.js",
        "/v1/prs/",
        "validate-pr-form",
        "/v1/events",
        "/v1/sessions",
        "/v1/tasks",
        "/v1/audit",
        "/v1/audit/export",
        "/v1/audit/integrity",
        "audit-export",
        "audit-verify",
        "audit-integrity",
        "createObjectURL",
        "/v1/emergency-stop",
        "/v1/emergency-stop/reset",
        "/v1/memory",
        "/v1/memory/purge",
        "window.confirm",
        "source: \"ui\"",
        "emergency_stop_changed",
        "requestSubmit",
        "quick-task",
        "openTaskLaunch",
        "action=new-task",
        "taskForm.scrollIntoView",
        "taskInput.focus",
    ] {
        assert!(
            js_text.contains(expected),
            "missing JS behavior: {expected}"
        );
    }

    for path in ["/app/missing.js", "/app/nested/app.js", "/app/"] {
        if path == "/app/" {
            assert_eq!(http_get(addr, path).await.status, 200);
            continue;
        }
        let response = http_get(addr, path).await;
        assert_eq!(response.status, 404, "GET {path}");
        assert_eq!(response.header("content-type"), Some("application/json"));
        assert_eq!(response.json()["error"]["code"], "not_found", "GET {path}");
    }
    for path in [
        "/app/../Cargo.toml",
        "/app/..%2fCargo.toml",
        "/app/%2e%2e/Cargo.toml",
        "/app/%2e%2e%2fCargo.toml",
        "/app/styles%5c.css",
        "/app/%ZZ",
    ] {
        let response = http_get(addr, path).await;
        assert_eq!(response.status, 400, "GET {path}");
        assert_eq!(response.header("content-type"), Some("application/json"));
        assert_eq!(
            response.json()["error"]["code"],
            "invalid_path",
            "GET {path}"
        );
    }

    for path in ["/", "/app/app.js", "/app/styles.css"] {
        let response = http_patch_or_other(addr, "POST", path).await;
        assert_eq!(response.status, 405, "POST {path}");
        assert_eq!(response.header("allow"), Some("GET"));
        assert_eq!(response.json()["error"]["code"], "method_not_allowed");
        let response = http_patch_or_other(addr, "PUT", path).await;
        assert_eq!(response.status, 405, "PUT {path}");
    }

    let bad_host = http_get_with_host(addr, "/", "evil.example").await;
    assert_eq!(bad_host.status, 403);
    assert_eq!(bad_host.json()["error"]["code"], "forbidden_host");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pr_validation_requires_bearer_and_runs_mock_merge_only_explicitly() {
    let tmp = TempDir::new("validate");
    let mut config = base_config(&tmp);
    let record = tmp.path().join("merge-pr.txt");
    let script_body = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"{}\"\n",
        record.display()
    );
    let script = write_test_script(tmp.path(), "fake-merge.sh", &script_body);
    config.merge_command = Some(script);
    let daemon = Daemon::new(config.clone(), StubProvider::simple());
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
    let origin = format!("http://{addr}");
    macro_rules! post {
        ($num:expr, $token:expr, $origin:expr) => {
            http_post_json(
                addr,
                &format!("/v1/prs/{}/validate", $num),
                $token,
                $origin,
                &json!({}),
            )
            .await
        };
    }

    for token in [None, Some("wrong-token")] {
        let response = post!(181, token, Some(&origin));
        assert_eq!(response.status, 401);
        assert_eq!(response.json()["error"]["code"], "unauthorized");
    }
    let foreign = post!(181, Some(TEST_TOKEN), Some("https://evil.example"));
    assert_eq!(foreign.status, 403);
    assert_eq!(foreign.json()["error"]["code"], "forbidden_origin");
    assert!(!record.exists());

    let validated = post!(181, Some(TEST_TOKEN), Some(&origin));
    assert_eq!(validated.status, 200);
    let body = validated.json();
    assert_eq!(body["ok"], true);
    assert_eq!(body["number"], 181);
    assert_eq!(body["audited"], true);
    assert_eq!(body["merged"], true);
    assert_eq!(body["merge_status"], "success");
    assert_eq!(fs::read_to_string(&record).unwrap(), "181\n");
    let audit = http_get(addr, "/v1/audit?limit=10").await.json();
    assert!(audit["events"].as_array().unwrap().iter().any(|event| {
        event["actor"] == "ui"
            && event["action"] == "pr_validate"
            && event["outcome"] == "success"
            && event["summary"].as_str().unwrap_or("").contains("pr=#181")
    }));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_panel_read_views_need_no_token_but_writes_require_loopback_bearer() {
    let tmp = TempDir::new("auth");
    let config = base_config(&tmp);
    let daemon = Daemon::new(config.clone(), StubProvider::simple());
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
    let origin = format!("http://{addr}");

    let no_token = http_post_json(addr, "/v1/sessions", None, Some(&origin), &json!({})).await;
    assert_eq!(no_token.status, 401);
    assert_eq!(no_token.json()["error"]["code"], "unauthorized");
    let wrong_token = http_post_json(
        addr,
        "/v1/sessions",
        Some("wrong-token"),
        Some(&origin),
        &json!({}),
    )
    .await;
    assert_eq!(wrong_token.status, 401);
    assert_eq!(wrong_token.json()["error"]["code"], "unauthorized");
    let foreign_origin = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_TOKEN),
        Some("https://evil.example"),
        &json!({}),
    )
    .await;
    assert_eq!(foreign_origin.status, 403);
    assert_eq!(foreign_origin.json()["error"]["code"], "forbidden_origin");

    let created = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"title": "Browser flow"}),
    )
    .await;
    assert_eq!(created.status, 201);
    let session_id = created.json()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let turn = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"prompt": "hello without token on reads"}),
    )
    .await;
    assert_eq!(turn.status, 200);

    for path in [
        "/".to_string(),
        "/app/app.js".to_string(),
        "/v1/health".to_string(),
        "/v1/sessions".to_string(),
        format!("/v1/sessions/{session_id}"),
        format!("/v1/sessions/{session_id}/archive"),
        format!("/v1/sessions/{session_id}/metrics"),
        "/v1/tasks".to_string(),
        "/v1/audit".to_string(),
        "/v1/audit/export".to_string(),
        "/v1/audit/integrity".to_string(),
        "/v1/memory".to_string(),
    ] {
        let response = http_get(addr, &path).await;
        assert_eq!(response.status, 200, "GET {path} without token");
        assert!(
            response.header("authorization").is_none(),
            "server never echoes auth headers"
        );
    }

    let query_token = http_post_json(
        addr,
        "/v1/sessions?token=leak",
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({}),
    )
    .await;
    assert_eq!(query_token.status, 400);
    assert_eq!(query_token.json()["error"]["code"], "query_not_allowed");

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_panel_memory_view_crud_filter_auth_and_purge() {
    let tmp = TempDir::new("memory_panel");
    let config = base_config(&tmp);
    let daemon = Daemon::new(config.clone(), StubProvider::simple());
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
    let origin = format!("http://{addr}");

    assert_eq!(http_get(addr, "/v1/memory").await.status, 200);
    let payload = json!({
        "category": "fact",
        "content": "memory panel fact",
        "source": "web-test"
    });
    let unauth = http_post_json(addr, "/v1/memory", None, Some(&origin), &payload).await;
    assert_eq!(unauth.status, 401);
    assert_eq!(unauth.json()["error"]["code"], "unauthorized");
    let created = http_post_json(
        addr,
        "/v1/memory",
        Some(TEST_TOKEN),
        Some(&origin),
        &payload,
    )
    .await;
    assert_eq!(created.status, 201);
    let id = created.json()["entry"]["id"].as_i64().unwrap();
    let second = http_post_json(
        addr,
        "/v1/memory",
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"category": "rule", "content": "memory panel rule", "source": "web-test"}),
    )
    .await;
    assert_eq!(second.status, 201);

    let filtered = http_get(addr, "/v1/memory?category=fact&query=panel")
        .await
        .json();
    assert_eq!(filtered["entries"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["entries"][0]["id"], id);

    let updated = http_put_json(
        addr,
        &format!("/v1/memory/{id}"),
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"category": "lesson", "content": "edited from panel", "source": "web-test-2"}),
    )
    .await;
    assert_eq!(updated.status, 200);
    assert_eq!(updated.json()["entry"]["category"], "lesson");

    let delete_unauth =
        http_delete_json(addr, &format!("/v1/memory/{id}"), None, Some(&origin)).await;
    assert_eq!(delete_unauth.status, 401);
    let deleted = http_delete_json(
        addr,
        &format!("/v1/memory/{id}"),
        Some(TEST_TOKEN),
        Some(&origin),
    )
    .await;
    assert_eq!(deleted.status, 200);
    assert_eq!(deleted.json()["deleted"], true);

    let purge_unauth =
        http_post_json(addr, "/v1/memory/purge", None, Some(&origin), &json!({})).await;
    assert_eq!(purge_unauth.status, 401);
    let purged = http_post_json(
        addr,
        "/v1/memory/purge",
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({}),
    )
    .await;
    assert_eq!(purged.status, 200);
    assert_eq!(purged.json()["deleted"], 1);

    let audit = http_get(addr, "/v1/audit?limit=20").await.json();
    let actions: Vec<&str> = audit["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["action"].as_str().unwrap_or(""))
        .collect();
    for expected in [
        "memory_create",
        "memory_update",
        "memory_delete",
        "memory_purge",
    ] {
        assert!(
            actions.contains(&expected),
            "missing audit action {expected}"
        );
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_panel_chat_flow_streams_sse_interrupts_and_keeps_xss_out_of_html() {
    let tmp = TempDir::new("chat");
    let config = base_config(&tmp);
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let daemon = Daemon::new(
        config.clone(),
        StubProvider::slow(started_tx, Arc::clone(&release)),
    );
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
    let origin = format!("http://{addr}");

    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;
    assert_eq!(sse.status, 200);
    assert_eq!(sse.header("content-type"), Some("text/event-stream"));

    let malicious_title = r#"<img src=x onerror="alert('title')"> <script>alert(1)</script>"#;
    let created = http_post_json(
        addr,
        "/v1/sessions",
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"title": malicious_title}),
    )
    .await;
    assert_eq!(created.status, 201);
    let session_id = created.json()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(created.json()["session"]["title"], malicious_title);

    // Create session event is streamed to the UI.
    let events = collect_sse_until(&mut sse, |events| {
        events.iter().any(|event| {
            event["type"] == "session_created" && event["session_id"] == session_id.as_str()
        })
    })
    .await;
    assert!(events
        .iter()
        .any(|event| event["type"] == "session_created" && event["title"] == malicious_title));

    // Start a slow turn, confirm SSE turn_started, then interrupt via the Stop route.
    let turn_addr = addr;
    let turn_session = session_id.clone();
    let turn_origin = origin.clone();
    let turn_task = tokio::spawn(async move {
        http_post_json(
            turn_addr,
            &format!("/v1/sessions/{turn_session}/turns"),
            Some(TEST_TOKEN),
            Some(&turn_origin),
            &json!({"prompt": "slow turn"}),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx.recv())
        .await
        .expect("timed out waiting for slow turn")
        .unwrap();
    let events = collect_sse_until(&mut sse, |events| {
        events.iter().any(|event| {
            event["type"] == "turn_started" && event["session_id"] == session_id.as_str()
        })
    })
    .await;
    assert!(events.iter().any(|event| event["type"] == "turn_started"));

    let interrupt = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/interrupt"),
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({}),
    )
    .await;
    assert_eq!(interrupt.status, 200);
    assert_eq!(interrupt.json()["interrupted"], true);
    let turn_response = tokio::time::timeout(Duration::from_secs(2), turn_task)
        .await
        .expect("interrupted turn did not return")
        .unwrap();
    assert_eq!(turn_response.status, 409);
    assert_eq!(turn_response.json()["error"]["code"], "interrupted");
    let events = collect_sse_until(&mut sse, |events| {
        events.iter().any(|event| {
            event["type"] == "turn_interrupted" && event["session_id"] == session_id.as_str()
        })
    })
    .await;
    assert!(events
        .iter()
        .any(|event| event["type"] == "turn_interrupted"));

    // Idle interrupt is a no-op reported as interrupted:false.
    let idle = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/interrupt"),
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({}),
    )
    .await;
    assert_eq!(idle.status, 200);
    assert_eq!(idle.json()["interrupted"], false);

    // Send a turn that uses a tool and returns malicious markup in its answer.
    let turn = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"prompt": "use-tool xss"}),
    )
    .await;
    assert_eq!(turn.status, 200);
    let turn_json = turn.json();
    assert!(turn_json["answer"]
        .as_str()
        .unwrap()
        .contains("<script>alert('xss')</script>"));
    assert_eq!(turn_json["events"][0]["type"], "turn_started");
    let events = collect_sse_until(&mut sse, |events| {
        events.iter().any(|event| {
            event["type"] == "turn_completed" && event["session_id"] == session_id.as_str()
        })
    })
    .await;
    assert!(events.iter().any(|event| event["type"] == "tool_started"));
    assert!(events.iter().any(|event| event["type"] == "tool_completed"));
    let completed = events
        .iter()
        .find(|event| event["type"] == "turn_completed")
        .unwrap();
    assert!(completed["final_answer"]
        .as_str()
        .unwrap()
        .contains("<img src=x onerror=alert(2)>"));
    assert!(events.last().unwrap()["cursor"].as_u64().is_some());

    // Read views return untrusted content only as JSON, never as HTML.
    let detail = http_get(addr, &format!("/v1/sessions/{session_id}")).await;
    assert_eq!(detail.status, 200);
    assert_eq!(detail.header("content-type"), Some("application/json"));
    assert_eq!(detail.header("x-content-type-options"), None);
    let detail_json = detail.json();
    assert_eq!(detail_json["session"]["title"], malicious_title);
    assert!(detail_json["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|message| message["content"]
            .as_str()
            .unwrap_or("")
            .contains("<script>alert('xss')</script>")));

    let archive = http_get(addr, &format!("/v1/sessions/{session_id}/archive")).await;
    assert_eq!(archive.status, 200);
    assert_eq!(archive.header("content-type"), Some("application/json"));
    assert!(!archive.json()["archived_turns"]
        .as_array()
        .unwrap()
        .is_empty());

    let metrics = http_get(addr, &format!("/v1/sessions/{session_id}/metrics")).await;
    assert_eq!(metrics.status, 200);
    assert_eq!(metrics.header("content-type"), Some("application/json"));
    let metric_rows = metrics.json()["metrics"].as_array().unwrap().clone();
    assert_eq!(metric_rows.len(), 1);
    assert_eq!(metric_rows[0]["summary"]["prompt_tokens"], 22);
    assert_eq!(metric_rows[0]["summary"]["completion_tokens"], 6);
    assert_eq!(metric_rows[0]["summary"]["total_tokens"], 28);
    assert_eq!(metric_rows[0]["summary"]["cached_tokens"], 3);

    // Provider failure is surfaced as a structured error and not hidden.
    let failed = http_post_json(
        addr,
        &format!("/v1/sessions/{session_id}/turns"),
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"prompt": "fail-provider"}),
    )
    .await;
    assert_eq!(failed.status, 502);
    assert_eq!(failed.json()["error"]["code"], "provider_error");
    assert!(failed.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("simulated provider failure"));

    // Served UI assets still contain no token and no untrusted payload sink.
    for path in ["/", "/app/app.js", "/app/styles.css"] {
        let response = http_get(addr, path).await;
        assert_eq!(response.status, 200);
        let body = response.text();
        assert!(!body.contains(TEST_TOKEN));
        assert!(!body.contains("innerHTML"));
        assert!(!body.contains("<script>alert('xss')</script>"));
    }

    release.notify_waiters();
    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_panel_tasks_launch_follow_checks_failures_and_limits() {
    let tmp = TempDir::new("tasks");
    let mut config = base_config(&tmp);
    config.api_max_task_processes = 1;
    let script = write_test_script(
        tmp.path(),
        "fake-tacet.sh",
        r##"#!/bin/sh
input=""
for arg in "$@"; do input="$arg"; done
case "$input" in
  "#slow")
    sleep 5
    ;;
  "#fail")
    printf '%s\n' '{"schema_version":1,"task_id":"ignored","session_id":"task-session-fail","status":"failed","steps":[{"name":"agent","status":"success","detail":"ok"},{"name":"checks","status":"failed","detail":"cargo test"}],"tokens":{"prompt":3,"completion":1,"cached":0,"total":4},"duration_ms":42,"changed_files":["crates/demo.rs"],"diff_summary":{"files_changed":1,"insertions":2,"deletions":1},"checks":[{"name":"cargo test","command":"cargo test --workspace","status":"failed","exit_code":101,"duration_ms":42,"output":"<script>alert(\"check\")</script> failed"}],"commit":null,"pr":null,"error_step":"checks","error":"cargo test failed in checks"}'
    exit 1
    ;;
  *)
    printf '%s\n' '{"schema_version":1,"task_id":"ignored","session_id":"task-session-web","status":"success","steps":[{"name":"agent","status":"success","detail":"implemented"},{"name":"checks","status":"success","detail":"all green"},{"name":"commit","status":"success","detail":"committed"},{"name":"push","status":"skipped","detail":null},{"name":"pr","status":"skipped","detail":null}],"tokens":{"prompt":10,"completion":5,"cached":2,"total":15},"duration_ms":123,"changed_files":["crates/tacet-daemon/src/web.rs"],"diff_summary":{"files_changed":1,"insertions":200,"deletions":0},"checks":[{"name":"cargo test","command":"cargo test --workspace","status":"success","exit_code":0,"duration_ms":100,"output":"all tests passed"}],"commit":{"sha":"abc123","branch":"feat/issue-77","message":"feat: web panel"},"pr":{"url":"https://example.com/pr/77"},"error_step":null,"error":null}'
    ;;
esac
"##,
    );
    config.task_cli_path = Some(script);
    let daemon = Daemon::new(config.clone(), StubProvider::simple());
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;
    let origin = format!("http://{addr}");

    let mut sse = SseConnection::open(addr, "/v1/events").await;
    sse.read_handshake().await;

    let unauthenticated = http_post_json(
        addr,
        "/v1/tasks",
        None,
        Some(&origin),
        &json!({"input": "#77"}),
    )
    .await;
    assert_eq!(unauthenticated.status, 401);

    let launched = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"input": "#77", "push": false, "pr": false}),
    )
    .await;
    assert_eq!(
        launched.status,
        202,
        "launch body: {}",
        String::from_utf8_lossy(&launched.body)
    );
    let task_id = launched.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(launched.json()["task"]["status"], "running");
    let detail = wait_for_task_status(addr, &task_id, "success").await;
    assert_eq!(detail["task"]["session_id"], "task-session-web");
    assert_eq!(detail["task"]["report"]["status"], "success");
    assert_eq!(
        detail["task"]["report"]["steps"].as_array().unwrap().len(),
        5
    );
    assert_eq!(detail["task"]["report"]["checks"][0]["name"], "cargo test");
    assert_eq!(detail["task"]["report"]["checks"][0]["status"], "success");
    assert_eq!(
        detail["task"]["report"]["pr"]["url"],
        "https://example.com/pr/77"
    );
    assert!(detail.get("error").is_none());

    let events = collect_sse_until(&mut sse, |events| {
        events.iter().any(|event| {
            event["type"] == "task_status_changed"
                && event["task_id"] == task_id.as_str()
                && event["status"] == "success"
        })
    })
    .await;
    assert!(events.iter().any(|event| {
        event["type"] == "task_status_changed"
            && event["task_id"] == task_id.as_str()
            && event["status"] == "running"
    }));

    let list = http_get(addr, "/v1/tasks?limit=50").await.json();
    assert!(list["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|task| task["task_id"] == task_id.as_str()));

    // Failure report exposes error step and error message (with untrusted markup as JSON).
    let failed_launch = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"input": "#fail", "push": false, "pr": false}),
    )
    .await;
    assert_eq!(failed_launch.status, 202);
    let failed_id = failed_launch.json()["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let failed = wait_for_task_status(addr, &failed_id, "failed").await;
    assert_eq!(failed["task"]["report"]["error_step"], "checks");
    assert_eq!(
        failed["task"]["report"]["error"],
        "cargo test failed in checks"
    );
    assert!(failed["task"]["report"]["checks"][0]["output"]
        .as_str()
        .unwrap()
        .contains("<script>alert(\"check\")</script>"));
    assert_eq!(failed["task"]["report"]["checks"][0]["exit_code"], 101);

    // Concurrency limit is enforced and surfaced with structured 429 details.
    let slow_launch = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"input": "#slow", "push": false, "pr": false}),
    )
    .await;
    assert_eq!(slow_launch.status, 202);
    let limited = http_post_json(
        addr,
        "/v1/tasks",
        Some(TEST_TOKEN),
        Some(&origin),
        &json!({"input": "#77", "push": false, "pr": false}),
    )
    .await;
    assert_eq!(limited.status, 429);
    assert_eq!(limited.json()["error"]["code"], "too_many_task_runs");
    assert!(limited.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("at most 1"));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_panel_team_view_assets_and_stop_controls_are_present() {
    let tmp = TempDir::new("team_panel");
    let config = base_config(&tmp);
    let daemon = Daemon::new(config.clone(), StubProvider::simple());
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let index = http_get(addr, "/").await;
    assert_eq!(index.status, 200);
    let html = index.text();
    for expected in [
        "id=\"tab-team\"",
        "data-view=\"team\"",
        "id=\"view-team\"",
        "aria-labelledby=\"tab-team\"",
        "Équipe",
        "id=\"team-refresh\"",
        "id=\"team-stop\"",
        "id=\"team-agents\"",
        "id=\"team-active\"",
        "confirmation requise",
        "aria-label=\"Arrêter toute l'équipe",
    ] {
        assert!(
            html.contains(expected),
            "missing team panel markup: {expected}"
        );
    }
    assert!(!html.contains("style="));
    assert!(!html.contains("onclick="));

    let js = http_get(addr, "/app/app.js").await;
    assert_eq!(js.status, 200);
    let js_text = js.text();
    for expected in [
        "/v1/team",
        "/v1/team/stop",
        "/v1/agents/",
        "loadTeam",
        "stopTeamAgent",
        "stopTeam",
        "window.confirm",
        "aria-label",
        "textContent",
        "turn_interrupted",
        "task_status_changed",
        "Consommation du jour",
        "remaining_budget",
        "used_budget",
        "usage.turns",
        "usage.tasks",
        "usage.tokens",
    ] {
        assert!(
            js_text.contains(expected),
            "missing team panel behavior: {expected}"
        );
    }
    for sink in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
    ] {
        assert!(!js_text.contains(sink), "unexpected JS sink: {sink}");
    }

    let css = http_get(addr, "/app/styles.css").await;
    assert_eq!(css.status, 200);
    let css_text = css.text();
    for expected in [
        ".team-list",
        ".team-card",
        ".team-meta",
        ".team-usage",
        ".work-list",
    ] {
        assert!(
            css_text.contains(expected),
            "missing team panel style: {expected}"
        );
    }

    let team = http_get(addr, "/v1/team").await;
    assert_eq!(team.status, 200);
    assert_eq!(team.json()["agents"], json!([]));

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_panel_planning_and_settings_views_assets_and_accessibility_are_present() {
    let tmp = TempDir::new("planning_settings_panel");
    let config = base_config(&tmp);
    let daemon = Daemon::new(config.clone(), StubProvider::simple());
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let index = http_get(addr, "/").await;
    assert_eq!(index.status, 200);
    let html = index.text();
    for expected in [
        "id=\"tab-planning\"",
        "data-view=\"planning\"",
        "aria-controls=\"view-planning\"",
        "id=\"view-planning\"",
        "aria-labelledby=\"tab-planning\"",
        "Planning",
        "id=\"planning-refresh\"",
        "aria-label=\"Actualiser le planning\"",
        "id=\"planning-summary\"",
        "role=\"status\"",
        "aria-live=\"polite\"",
        "id=\"planning-notice\"",
        "id=\"planning-content\"",
        "id=\"tab-settings\"",
        "data-view=\"settings\"",
        "aria-controls=\"view-settings\"",
        "id=\"view-settings\"",
        "aria-labelledby=\"tab-settings\"",
        "Réglages",
        "id=\"settings-refresh\"",
        "aria-label=\"Actualiser les réglages\"",
        "id=\"settings-summary\"",
        "id=\"settings-notice\"",
        "id=\"settings-content\"",
    ] {
        assert!(
            html.contains(expected),
            "missing planning/settings panel markup: {expected}"
        );
    }
    assert!(!html.contains("style="));
    assert!(!html.contains("onclick="));
    assert!(!html.contains("onerror="));

    let js = http_get(addr, "/app/app.js").await;
    assert_eq!(js.status, 200);
    let js_text = js.text();
    for expected in [
        "/v1/planning",
        "/v1/settings",
        "loadPlanning",
        "renderPlanning",
        "loadSettings",
        "renderSettings",
        "planningRefresh",
        "settingsRefresh",
        "textContent",
        "createElement",
        "aria-label",
        "role",
    ] {
        assert!(
            js_text.contains(expected),
            "missing planning/settings panel behavior: {expected}"
        );
    }
    for sink in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "new Function",
    ] {
        assert!(!js_text.contains(sink), "unexpected JS sink: {sink}");
    }

    for path in ["/v1/planning", "/v1/settings"] {
        let response = http_get(addr, path).await;
        assert_eq!(response.status, 200, "GET {path}");
        assert_eq!(
            response.header("cache-control"),
            Some("no-store"),
            "GET {path}"
        );
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_panel_archive_search_and_session_summary_assets_are_present_and_read_only() {
    let tmp = TempDir::new("archive_panel");
    let config = base_config(&tmp);
    let daemon = Daemon::new(config.clone(), StubProvider::simple());
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let index = http_get(addr, "/").await;
    assert_eq!(index.status, 200);
    let html = index.text();
    for expected in [
        "id=\"archive-tools-title\"",
        "id=\"archive-search-form\"",
        "id=\"archive-search-query\"",
        "id=\"archive-search-session\"",
        "id=\"archive-search-from\"",
        "id=\"archive-search-to\"",
        "id=\"archive-search-limit\"",
        "id=\"archive-search-submit\"",
        "id=\"archive-search-notice\"",
        "id=\"archive-search-results\"",
        "id=\"session-summary-form\"",
        "id=\"session-summary-id\"",
        "id=\"session-summary-max-chars\"",
        "id=\"session-summary-submit\"",
        "id=\"session-summary-notice\"",
        "id=\"session-summary-output\"",
        "Archives &amp; résumés",
    ] {
        assert!(
            html.contains(expected),
            "missing archive/summary panel markup: {expected}"
        );
    }
    assert!(!html.contains("style="));
    assert!(!html.contains("onclick="));
    assert!(!html.contains("onerror="));

    let js = http_get(addr, "/app/app.js").await;
    assert_eq!(js.status, 200);
    let js_text = js.text();
    for expected in [
        "/v1/archive/search",
        "/summary",
        "loadArchiveSearch",
        "renderArchiveSearch",
        "loadSessionSummary",
        "renderSessionSummary",
        "archiveSearchForm",
        "sessionSummaryForm",
        "textContent",
        "encodeURIComponent",
    ] {
        assert!(
            js_text.contains(expected),
            "missing archive/summary panel behavior: {expected}"
        );
    }
    for sink in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "new Function",
        "URLSearchParams",
    ] {
        assert!(!js_text.contains(sink), "unexpected JS sink: {sink}");
    }

    let css = http_get(addr, "/app/styles.css").await;
    assert_eq!(css.status, 200);
    let css_text = css.text();
    for expected in [".archive-panel", ".archive-grid", ".archive-result-snippet"] {
        assert!(
            css_text.contains(expected),
            "missing archive/summary panel style: {expected}"
        );
    }

    for path in [
        "/v1/archive/search",
        "/v1/archive/search?query=test&limit=5",
        "/v1/sessions/missing/summary",
    ] {
        let response = http_get(addr, path).await;
        if path.contains("missing") {
            assert_eq!(response.status, 404, "GET {path}");
        } else {
            assert_eq!(response.status, 200, "GET {path}");
            assert_eq!(
                response.header("content-type"),
                Some("application/json"),
                "GET {path}"
            );
            assert_eq!(
                response.header("cache-control"),
                Some("no-store"),
                "GET {path}"
            );
        }
        assert!(response.header("authorization").is_none());
    }

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_panel_approval_area_assets_and_handlers_are_present() {
    let tmp = TempDir::new("approval_panel");
    let config = base_config(&tmp);
    let daemon = Daemon::new(config.clone(), StubProvider::simple());
    let (addr, shutdown_tx, handle) = start_api_daemon(config, daemon).await;

    let index = http_get(addr, "/").await;
    assert_eq!(index.status, 200);
    let html = index.text();
    for expected in [
        "id=\"approvals-panel\"",
        "id=\"approvals-title\"",
        "id=\"approvals-refresh\"",
        "aria-label=\"Actualiser les approbations en attente\"",
        "id=\"approvals-summary\"",
        "role=\"status\"",
        "id=\"approvals-notice\"",
        "id=\"approvals-list\"",
        "Approbations d'outils",
        "Refus par défaut",
        "session appairée",
    ] {
        assert!(
            html.contains(expected),
            "missing approval panel markup: {expected}"
        );
    }
    assert!(!html.contains("style="));
    assert!(!html.contains("onclick="));
    assert!(!html.contains("onerror="));

    let js = http_get(addr, "/app/app.js").await;
    assert_eq!(js.status, 200);
    let js_text = js.text();
    for expected in [
        "/v1/approvals",
        "/approvals/",
        "\"approve\"",
        "\"deny\"",
        "loadApprovals",
        "renderApprovals",
        "decideApproval",
        "handleApprovalStreamEvent",
        "tool_approval_requested",
        "tool_approval_resolved",
        "approval-countdown",
        "data-expires-at",
        "Approuver",
        "Refuser",
        "approvalsRefresh",
        "approvalsSummary",
        "approvalsNotice",
        "approvalsList",
        "disabled = !state.paired",
        "updateApprovalCountdowns",
        "credentials: \"same-origin\"",
    ] {
        assert!(
            js_text.contains(expected),
            "missing approval panel behavior: {expected}"
        );
    }
    for sink in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "new Function",
    ] {
        assert!(!js_text.contains(sink), "unexpected JS sink: {sink}");
    }

    let css = http_get(addr, "/app/styles.css").await;
    assert_eq!(css.status, 200);
    let css_text = css.text();
    for expected in [
        ".approvals-panel",
        ".approval-list",
        ".approval-card",
        ".approval-args",
        ".approval-countdown",
        ".approval-actions",
    ] {
        assert!(
            css_text.contains(expected),
            "missing approval panel style: {expected}"
        );
    }

    let approvals = http_get(addr, "/v1/approvals").await;
    assert_eq!(approvals.status, 200);
    assert_eq!(approvals.header("cache-control"), Some("no-store"));
    let body = approvals.json();
    assert_eq!(body["schema_version"], 1);
    assert_eq!(body["approvals"], json!([]));
    assert!(body["max_pending"].as_u64().unwrap() >= 1);
    assert!(body["timeout_secs"].as_u64().unwrap() >= 1);

    shutdown_tx.send(()).unwrap();
    handle.await.unwrap().unwrap();
}
