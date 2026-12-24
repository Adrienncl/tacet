//! Headless Chromium Chrome DevTools Protocol (CDP) backend and simulated
//! fallback for [`crate::browser::BrowserManager`].
//!
//! `CdpBrowserBackend` launches a local Chromium/Chrome/Brave binary headless
//! in its own process group (`configure_process_group`), isolated with an
//! owner-only `--user-data-dir` and loopback-only `--remote-debugging-port=0`.
//! Every process handle is guarded by [`ProcessGroupGuard`] so teardown,
//! emergency stop, daemon shutdown, panics, or drops never leave orphan browser
//! processes behind. Typed form text is never logged or echoed in errors.

use std::collections::HashMap;
use std::future::Future;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tacet_tools::process::{configure_process_group, ProcessGroupGuard};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::Mutex as AsyncMutex;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use crate::browser::{BrowserError, MAX_PREVIEW_FRAME_BYTES};
use crate::daemon::log_event;

const CDP_LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);
const CDP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CDP_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const CDP_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const CHROMIUM_CANDIDATES: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome",
    "brave-browser",
];
const FRAME_WIDTH: u32 = 960;
const FRAME_HEIGHT: u32 = 600;
const PNG_BASE64_PREFIX: &str = "iVBORw0KGgo";

/// Boxed future returned by [`BrowserBackend`] operations.
pub(crate) type BackendFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Active browser engine reported to the API and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserBackendMode {
    Cdp,
    Simulated,
}

impl BrowserBackendMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Cdp => "cdp",
            Self::Simulated => "simulated",
        }
    }
}

/// Preferred backend mode configured for [`crate::browser::BrowserManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserBackendPreference {
    /// Use real headless Chromium CDP when a local binary is available,
    /// otherwise fall back transparently to [`BrowserBackendMode::Simulated`].
    #[default]
    Auto,
    /// Require real headless Chromium CDP (fail session start if unavailable).
    Cdp,
    /// Always use the deterministic in-memory simulated backend.
    Simulated,
}

impl BrowserBackendPreference {
    /// Parses an optional environment variable value (`auto`, `cdp`, `simulated`).
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("cdp") => Self::Cdp,
            Some("simulated") => Self::Simulated,
            _ => Self::Auto,
        }
    }
}

/// Navigation metadata returned by a browser backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BackendNavInfo {
    pub url: String,
    pub title: Option<String>,
}

/// Bounded raster screenshot captured from a live browser tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapturedFrame {
    pub mime: String,
    pub data_uri: String,
    pub width: u32,
    pub height: u32,
}

/// Backend contract driving either a real headless Chromium CDP session or the
/// deterministic simulated fallback.
pub(crate) trait BrowserBackend: Send + Sync {
    fn mode(&self) -> BrowserBackendMode;

    fn navigate<'a>(
        &'a self,
        tab_id: &'a str,
        url: &'a str,
    ) -> BackendFuture<'a, Result<BackendNavInfo, BrowserError>>;

    fn click<'a>(
        &'a self,
        tab_id: &'a str,
        selector: Option<&'a str>,
        x: Option<i64>,
        y: Option<i64>,
    ) -> BackendFuture<'a, Result<(), BrowserError>>;

    fn type_text<'a>(
        &'a self,
        tab_id: &'a str,
        selector: Option<&'a str>,
        text: &'a str,
    ) -> BackendFuture<'a, Result<(), BrowserError>>;

    fn new_tab<'a>(
        &'a self,
        tab_id: &'a str,
        url: &'a str,
    ) -> BackendFuture<'a, Result<BackendNavInfo, BrowserError>>;

    fn close_tab<'a>(&'a self, tab_id: &'a str) -> BackendFuture<'a, Result<(), BrowserError>>;

    fn switch_tab<'a>(&'a self, tab_id: &'a str) -> BackendFuture<'a, Result<(), BrowserError>>;

    fn capture_screenshot<'a>(
        &'a self,
        tab_id: &'a str,
    ) -> BackendFuture<'a, Result<Option<CapturedFrame>, BrowserError>>;

    fn shutdown(&self) -> BackendFuture<'_, ()>;
}

/// Deterministic in-memory fallback backend used when no Chromium binary is
/// available or in offline tests.
pub(crate) struct SimulatedBrowserBackend;

impl BrowserBackend for SimulatedBrowserBackend {
    fn mode(&self) -> BrowserBackendMode {
        BrowserBackendMode::Simulated
    }

    fn navigate<'a>(
        &'a self,
        _tab_id: &'a str,
        url: &'a str,
    ) -> BackendFuture<'a, Result<BackendNavInfo, BrowserError>> {
        let url = url.to_string();
        Box::pin(async move { Ok(BackendNavInfo { url, title: None }) })
    }

    fn click<'a>(
        &'a self,
        _tab_id: &'a str,
        _selector: Option<&'a str>,
        _x: Option<i64>,
        _y: Option<i64>,
    ) -> BackendFuture<'a, Result<(), BrowserError>> {
        Box::pin(async { Ok(()) })
    }

    fn type_text<'a>(
        &'a self,
        _tab_id: &'a str,
        _selector: Option<&'a str>,
        _text: &'a str,
    ) -> BackendFuture<'a, Result<(), BrowserError>> {
        Box::pin(async { Ok(()) })
    }

    fn new_tab<'a>(
        &'a self,
        _tab_id: &'a str,
        url: &'a str,
    ) -> BackendFuture<'a, Result<BackendNavInfo, BrowserError>> {
        let url = url.to_string();
        Box::pin(async move { Ok(BackendNavInfo { url, title: None }) })
    }

    fn close_tab<'a>(&'a self, _tab_id: &'a str) -> BackendFuture<'a, Result<(), BrowserError>> {
        Box::pin(async { Ok(()) })
    }

    fn switch_tab<'a>(&'a self, _tab_id: &'a str) -> BackendFuture<'a, Result<(), BrowserError>> {
        Box::pin(async { Ok(()) })
    }

    fn capture_screenshot<'a>(
        &'a self,
        _tab_id: &'a str,
    ) -> BackendFuture<'a, Result<Option<CapturedFrame>, BrowserError>> {
        Box::pin(async { Ok(None) })
    }

    fn shutdown(&self) -> BackendFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// Discovers a local Chromium-compatible binary, honoring `TACET_BROWSER_BIN`
/// first and falling back to common binary names on `PATH`.
pub(crate) fn discover_chromium_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("TACET_BROWSER_BIN") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
            return None;
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in CHROMIUM_CANDIDATES {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Parses a `DevTools listening on ws://127.0.0.1:<port>/...` line from
/// Chromium stderr and verifies it points to loopback.
pub(crate) fn parse_devtools_ws_url(line: &str) -> Option<String> {
    const MARKER: &str = "DevTools listening on ";
    let idx = line.find(MARKER)?;
    let candidate = line[idx + MARKER.len()..].trim();
    if is_loopback_ws_url(candidate) {
        Some(candidate.to_string())
    } else {
        None
    }
}

fn is_loopback_ws_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "ws" {
        return false;
    }
    matches!(url.host_str(), Some("127.0.0.1" | "::1" | "localhost"))
}

struct TabCdpTarget {
    target_id: String,
    session_id: String,
}

struct CdpState {
    ws: Option<WebSocketStream<MaybeTlsStream<TcpStream>>>,
    next_id: u64,
    tabs: HashMap<String, TabCdpTarget>,
    child: Option<Child>,
    guard: ProcessGroupGuard,
}

impl CdpState {
    async fn send_command(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, BrowserError> {
        let Some(ws) = self.ws.as_mut() else {
            return Err(BrowserError::BackendUnavailable);
        };
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(session_id) = session_id {
            payload["sessionId"] = Value::String(session_id.to_string());
        }
        let encoded = serde_json::to_string(&payload).map_err(|_| BrowserError::Internal)?;
        tokio::time::timeout(CDP_COMMAND_TIMEOUT, ws.send(Message::Text(encoded.into())))
            .await
            .map_err(|_| BrowserError::Internal)?
            .map_err(|_| BrowserError::Internal)?;

        let deadline = tokio::time::Instant::now() + CDP_COMMAND_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(BrowserError::Internal);
            }
            let message = tokio::time::timeout(remaining, ws.next())
                .await
                .map_err(|_| BrowserError::Internal)?;
            let Some(message) = message else {
                return Err(BrowserError::Internal);
            };
            let message = message.map_err(|_| BrowserError::Internal)?;
            let text = match message {
                Message::Text(text) => text.to_string(),
                Message::Binary(bytes) => match String::from_utf8(bytes.to_vec()) {
                    Ok(text) => text,
                    Err(_) => continue,
                },
                Message::Ping(payload) => {
                    let _ = ws.send(Message::Pong(payload)).await;
                    continue;
                }
                Message::Pong(_) => continue,
                Message::Close(_) => return Err(BrowserError::Internal),
                _ => continue,
            };
            let Ok(value) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) != Some(id) {
                // Skip asynchronous CDP event frames.
                continue;
            }
            if value.get("error").is_some() {
                return Err(BrowserError::Internal);
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    async fn attach_initial_tab(&mut self, tab_id: &str) -> Result<(), BrowserError> {
        let targets = self
            .send_command("Target.getTargets", json!({}), None)
            .await;
        let existing_target = targets.ok().and_then(|res| {
            res.get("targetInfos")
                .and_then(Value::as_array)
                .and_then(|items| {
                    items.iter().find(|item| {
                        item.get("type").and_then(Value::as_str) == Some("page")
                            && item.get("targetId").and_then(Value::as_str).is_some()
                    })
                })
                .and_then(|item| item.get("targetId").and_then(Value::as_str))
                .map(str::to_string)
        });
        let target_id = match existing_target {
            Some(target_id) => target_id,
            None => {
                let created = self
                    .send_command("Target.createTarget", json!({ "url": "about:blank" }), None)
                    .await?;
                created
                    .get("targetId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or(BrowserError::Internal)?
            }
        };
        let attached = self
            .send_command(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
            )
            .await?;
        let session_id = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or(BrowserError::Internal)?;
        // Best-effort enable calls; mock servers may ignore or reply cleanly.
        let _ = self
            .send_command("Page.enable", json!({}), Some(&session_id))
            .await;
        let _ = self
            .send_command("Runtime.enable", json!({}), Some(&session_id))
            .await;
        self.tabs.insert(
            tab_id.to_string(),
            TabCdpTarget {
                target_id,
                session_id,
            },
        );
        Ok(())
    }

    async fn shutdown_inner(&mut self) {
        if let Some(mut ws) = self.ws.take() {
            let _ = tokio::time::timeout(CDP_SHUTDOWN_TIMEOUT, ws.close(None)).await;
        }
        self.guard.kill();
        if let Some(mut child) = self.child.take() {
            let _ = tokio::time::timeout(CDP_SHUTDOWN_TIMEOUT, child.wait()).await;
        }
    }
}

impl Drop for CdpState {
    fn drop(&mut self) {
        self.guard.kill();
    }
}

/// Real isolated headless Chromium backend driven over CDP WebSocket.
pub(crate) struct CdpBrowserBackend {
    state: Arc<AsyncMutex<CdpState>>,
}

impl CdpBrowserBackend {
    /// Launches a local headless Chromium process with an isolated `0700`
    /// profile directory and attaches to its initial page target over loopback
    /// WebSocket.
    pub(crate) async fn launch(
        binary: &Path,
        profile_dir: &Path,
        initial_tab_id: &str,
    ) -> Result<Self, BrowserError> {
        let mut cmd = Command::new(binary);
        configure_process_group(&mut cmd);
        cmd.arg("--headless=new")
            .arg("--disable-gpu")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-extensions")
            .arg("--disable-background-networking")
            .arg("--disable-sync")
            .arg("--disable-default-apps")
            .arg("--disable-dev-shm-usage")
            .arg("--remote-debugging-address=127.0.0.1")
            .arg("--remote-debugging-port=0")
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg(format!("--window-size={FRAME_WIDTH},{FRAME_HEIGHT}"))
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        tacet_drivers::hide_console_window(&mut cmd);

        let mut child = cmd.spawn().map_err(|err| {
            log_event(
                "warn",
                "browser_cdp_spawn_failed",
                json!({"kind": err.kind().to_string()}),
            );
            BrowserError::BackendUnavailable
        })?;
        let mut guard = ProcessGroupGuard::new(child.id());

        let stderr = match child.stderr.take() {
            Some(stderr) => stderr,
            None => {
                guard.kill();
                return Err(BrowserError::BackendUnavailable);
            }
        };
        let ws_url = match read_devtools_ws_url(stderr).await {
            Ok(ws_url) => ws_url,
            Err(err) => {
                guard.kill();
                let _ = tokio::time::timeout(CDP_SHUTDOWN_TIMEOUT, child.wait()).await;
                return Err(err);
            }
        };

        let (ws, _) = match tokio::time::timeout(CDP_CONNECT_TIMEOUT, connect_async(&ws_url)).await
        {
            Ok(Ok(pair)) => pair,
            _ => {
                guard.kill();
                let _ = tokio::time::timeout(CDP_SHUTDOWN_TIMEOUT, child.wait()).await;
                return Err(BrowserError::BackendUnavailable);
            }
        };

        let mut state = CdpState {
            ws: Some(ws),
            next_id: 1,
            tabs: HashMap::new(),
            child: Some(child),
            guard,
        };
        if let Err(err) = state.attach_initial_tab(initial_tab_id).await {
            state.shutdown_inner().await;
            return Err(err);
        }
        Ok(Self {
            state: Arc::new(AsyncMutex::new(state)),
        })
    }

    /// Connects directly to an existing loopback CDP WebSocket endpoint
    /// (used by tests with a local mock CDP WebSocket server).
    #[cfg(test)]
    pub(crate) async fn connect_ws(
        ws_url: &str,
        initial_tab_id: &str,
    ) -> Result<Self, BrowserError> {
        if !is_loopback_ws_url(ws_url) {
            return Err(BrowserError::NetworkDenied);
        }
        let (ws, _) = tokio::time::timeout(CDP_CONNECT_TIMEOUT, connect_async(ws_url))
            .await
            .map_err(|_| BrowserError::BackendUnavailable)?
            .map_err(|_| BrowserError::BackendUnavailable)?;
        let mut state = CdpState {
            ws: Some(ws),
            next_id: 1,
            tabs: HashMap::new(),
            child: None,
            guard: ProcessGroupGuard::new(None),
        };
        state.attach_initial_tab(initial_tab_id).await?;
        Ok(Self {
            state: Arc::new(AsyncMutex::new(state)),
        })
    }
}

async fn read_devtools_ws_url(stderr: tokio::process::ChildStderr) -> Result<String, BrowserError> {
    let mut lines = BufReader::new(stderr).lines();
    let deadline = tokio::time::Instant::now() + CDP_LAUNCH_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(BrowserError::BackendUnavailable);
        }
        let line = tokio::time::timeout(remaining, lines.next_line())
            .await
            .map_err(|_| BrowserError::BackendUnavailable)?
            .map_err(|_| BrowserError::BackendUnavailable)?;
        let Some(line) = line else {
            return Err(BrowserError::BackendUnavailable);
        };
        if let Some(ws_url) = parse_devtools_ws_url(&line) {
            return Ok(ws_url);
        }
    }
}

fn format_data_uri(encoded_base64: &str) -> Option<CapturedFrame> {
    let trimmed = encoded_base64.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mime = if trimmed.starts_with(PNG_BASE64_PREFIX) {
        "image/png"
    } else {
        "image/jpeg"
    };
    let data_uri = format!("data:{mime};base64,{trimmed}");
    if data_uri.len() > MAX_PREVIEW_FRAME_BYTES {
        return None;
    }
    Some(CapturedFrame {
        mime: mime.to_string(),
        data_uri,
        width: FRAME_WIDTH,
        height: FRAME_HEIGHT,
    })
}

fn click_selector_js(selector: &str) -> Result<String, BrowserError> {
    let encoded = serde_json::to_string(selector).map_err(|_| BrowserError::Internal)?;
    Ok(format!(
        "(() => {{ const el = document.querySelector({encoded}); if (!el) return false; el.scrollIntoView({{block: 'center', inline: 'center'}}); el.click(); return true; }})()"
    ))
}

fn focus_selector_js(selector: &str) -> Result<String, BrowserError> {
    let encoded = serde_json::to_string(selector).map_err(|_| BrowserError::Internal)?;
    Ok(format!(
        "(() => {{ const el = document.querySelector({encoded}); if (!el) return false; el.focus(); return true; }})()"
    ))
}

impl BrowserBackend for CdpBrowserBackend {
    fn mode(&self) -> BrowserBackendMode {
        BrowserBackendMode::Cdp
    }

    fn navigate<'a>(
        &'a self,
        tab_id: &'a str,
        url: &'a str,
    ) -> BackendFuture<'a, Result<BackendNavInfo, BrowserError>> {
        let tab_id = tab_id.to_string();
        let url = url.to_string();
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let session_id = state
                .tabs
                .get(&tab_id)
                .map(|target| target.session_id.clone())
                .ok_or(BrowserError::TabNotFound)?;
            state
                .send_command("Page.navigate", json!({ "url": url }), Some(&session_id))
                .await?;
            let title = state
                .send_command(
                    "Runtime.evaluate",
                    json!({ "expression": "document.title", "returnByValue": true }),
                    Some(&session_id),
                )
                .await
                .ok()
                .and_then(|res| {
                    res.pointer("/result/value")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                });
            Ok(BackendNavInfo { url, title })
        })
    }

    fn click<'a>(
        &'a self,
        tab_id: &'a str,
        selector: Option<&'a str>,
        x: Option<i64>,
        y: Option<i64>,
    ) -> BackendFuture<'a, Result<(), BrowserError>> {
        let tab_id = tab_id.to_string();
        let selector = selector.map(str::to_string);
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let session_id = state
                .tabs
                .get(&tab_id)
                .map(|target| target.session_id.clone())
                .ok_or(BrowserError::TabNotFound)?;
            if let Some(selector) = selector {
                let expr = click_selector_js(&selector)?;
                state
                    .send_command(
                        "Runtime.evaluate",
                        json!({ "expression": expr, "returnByValue": true }),
                        Some(&session_id),
                    )
                    .await?;
            } else if let (Some(x), Some(y)) = (x, y) {
                state
                    .send_command(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mousePressed",
                            "x": x,
                            "y": y,
                            "button": "left",
                            "clickCount": 1
                        }),
                        Some(&session_id),
                    )
                    .await?;
                state
                    .send_command(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseReleased",
                            "x": x,
                            "y": y,
                            "button": "left",
                            "clickCount": 1
                        }),
                        Some(&session_id),
                    )
                    .await?;
            }
            Ok(())
        })
    }

    fn type_text<'a>(
        &'a self,
        tab_id: &'a str,
        selector: Option<&'a str>,
        text: &'a str,
    ) -> BackendFuture<'a, Result<(), BrowserError>> {
        let tab_id = tab_id.to_string();
        let selector = selector.map(str::to_string);
        let text = text.to_string();
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let session_id = state
                .tabs
                .get(&tab_id)
                .map(|target| target.session_id.clone())
                .ok_or(BrowserError::TabNotFound)?;
            if let Some(selector) = selector {
                let expr = focus_selector_js(&selector)?;
                state
                    .send_command(
                        "Runtime.evaluate",
                        json!({ "expression": expr, "returnByValue": true }),
                        Some(&session_id),
                    )
                    .await?;
            }
            // Never log or echo typed form text.
            state
                .send_command(
                    "Input.insertText",
                    json!({ "text": text }),
                    Some(&session_id),
                )
                .await?;
            Ok(())
        })
    }

    fn new_tab<'a>(
        &'a self,
        tab_id: &'a str,
        url: &'a str,
    ) -> BackendFuture<'a, Result<BackendNavInfo, BrowserError>> {
        let tab_id = tab_id.to_string();
        let url = url.to_string();
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let created = state
                .send_command("Target.createTarget", json!({ "url": url }), None)
                .await?;
            let target_id = created
                .get("targetId")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or(BrowserError::Internal)?;
            let attached = state
                .send_command(
                    "Target.attachToTarget",
                    json!({ "targetId": target_id, "flatten": true }),
                    None,
                )
                .await?;
            let session_id = attached
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or(BrowserError::Internal)?;
            let _ = state
                .send_command("Page.enable", json!({}), Some(&session_id))
                .await;
            let _ = state
                .send_command("Runtime.enable", json!({}), Some(&session_id))
                .await;
            state.tabs.insert(
                tab_id,
                TabCdpTarget {
                    target_id,
                    session_id,
                },
            );
            Ok(BackendNavInfo { url, title: None })
        })
    }

    fn close_tab<'a>(&'a self, tab_id: &'a str) -> BackendFuture<'a, Result<(), BrowserError>> {
        let tab_id = tab_id.to_string();
        Box::pin(async move {
            let mut state = self.state.lock().await;
            if let Some(target) = state.tabs.remove(&tab_id) {
                let _ = state
                    .send_command(
                        "Target.closeTarget",
                        json!({ "targetId": target.target_id }),
                        None,
                    )
                    .await;
            }
            Ok(())
        })
    }

    fn switch_tab<'a>(&'a self, tab_id: &'a str) -> BackendFuture<'a, Result<(), BrowserError>> {
        let tab_id = tab_id.to_string();
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let target_id = state
                .tabs
                .get(&tab_id)
                .map(|target| target.target_id.clone())
                .ok_or(BrowserError::TabNotFound)?;
            state
                .send_command(
                    "Target.activateTarget",
                    json!({ "targetId": target_id }),
                    None,
                )
                .await?;
            Ok(())
        })
    }

    fn capture_screenshot<'a>(
        &'a self,
        tab_id: &'a str,
    ) -> BackendFuture<'a, Result<Option<CapturedFrame>, BrowserError>> {
        let tab_id = tab_id.to_string();
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let session_id = state
                .tabs
                .get(&tab_id)
                .map(|target| target.session_id.clone())
                .ok_or(BrowserError::TabNotFound)?;
            let first = state
                .send_command(
                    "Page.captureScreenshot",
                    json!({ "format": "jpeg", "quality": 45 }),
                    Some(&session_id),
                )
                .await?;
            if let Some(data) = first.get("data").and_then(Value::as_str) {
                if let Some(frame) = format_data_uri(data) {
                    return Ok(Some(frame));
                }
            }
            // Retry with a smaller scaled JPEG to fit strictly inside the SSE/API frame budget.
            let scaled = state
                .send_command(
                    "Page.captureScreenshot",
                    json!({
                        "format": "jpeg",
                        "quality": 25,
                        "clip": {
                            "x": 0,
                            "y": 0,
                            "width": FRAME_WIDTH,
                            "height": FRAME_HEIGHT,
                            "scale": 0.5
                        }
                    }),
                    Some(&session_id),
                )
                .await?;
            Ok(scaled
                .get("data")
                .and_then(Value::as_str)
                .and_then(format_data_uri))
        })
    }

    fn shutdown(&self) -> BackendFuture<'_, ()> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let mut guard = state.lock().await;
            guard.shutdown_inner().await;
        })
    }
}
