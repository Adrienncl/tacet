//! Bounded newline-delimited JSON client for read-only daemon socket operations.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Maximum accepted daemon response line size, matching the daemon request cap.
pub const MAX_DAEMON_RESPONSE_BYTES: usize = 1024 * 1024;
/// Default timeout for a read-only daemon health request.
pub const DEFAULT_DAEMON_HEALTH_TIMEOUT: Duration = Duration::from_secs(5);

/// Secret-free daemon lifecycle state reported by `{"op":"health"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonHealthState {
    Starting,
    Ready,
    Busy,
    ShuttingDown,
    Stopped,
}

impl DaemonHealthState {
    /// Short human-readable label safe to include in a bounded bot notice.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Busy => "busy",
            Self::ShuttingDown => "shutting down",
            Self::Stopped => "stopped",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "starting" => Some(Self::Starting),
            "ready" => Some(Self::Ready),
            "busy" => Some(Self::Busy),
            "shutting_down" => Some(Self::ShuttingDown),
            "stopped" => Some(Self::Stopped),
            _ => None,
        }
    }
}

/// Socket, framing or malformed-response failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonClientError {
    Unavailable,
    Timeout,
    EmptyResponse,
    ResponseTooLarge,
    MalformedResponse,
}

impl DaemonClientError {
    /// Stable, secret-free log code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable => "daemon_unavailable",
            Self::Timeout => "daemon_timeout",
            Self::EmptyResponse => "daemon_empty_response",
            Self::ResponseTooLarge => "daemon_response_too_large",
            Self::MalformedResponse => "daemon_malformed_response",
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawDaemonResponse {
    ok: bool,
    #[serde(default)]
    health: Option<RawHealthSnapshot>,
}

#[derive(Debug, Deserialize)]
struct RawHealthSnapshot {
    state: String,
}

/// Fetches the daemon health snapshot over a fresh Unix socket using only `{"op":"health"}`.
pub async fn fetch_health(
    socket_path: &Path,
    timeout: Duration,
) -> Result<DaemonHealthState, DaemonClientError> {
    let io = async {
        let mut stream = UnixStream::connect(socket_path)
            .await
            .map_err(|_| DaemonClientError::Unavailable)?;
        let mut request = serde_json::to_vec(&json!({"op": "health"}))
            .map_err(|_| DaemonClientError::MalformedResponse)?;
        request.push(b'\n');
        stream
            .write_all(&request)
            .await
            .map_err(|_| DaemonClientError::Unavailable)?;
        stream
            .flush()
            .await
            .map_err(|_| DaemonClientError::Unavailable)?;
        let bytes = read_bounded_line(&mut stream).await?;
        parse_health_response(&bytes)
    };
    tokio::time::timeout(timeout, io)
        .await
        .map_err(|_| DaemonClientError::Timeout)?
}

async fn read_bounded_line(stream: &mut UnixStream) -> Result<Vec<u8>, DaemonClientError> {
    let mut line = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|_| DaemonClientError::Unavailable)?;
        if read == 0 {
            if line.is_empty() {
                return Err(DaemonClientError::EmptyResponse);
            }
            break;
        }
        for &byte in &chunk[..read] {
            if byte == b'\n' {
                while line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.is_empty() {
                    return Err(DaemonClientError::EmptyResponse);
                }
                return Ok(line);
            }
            if line.len() >= MAX_DAEMON_RESPONSE_BYTES {
                return Err(DaemonClientError::ResponseTooLarge);
            }
            line.push(byte);
        }
    }
    while line.last() == Some(&b'\r') {
        line.pop();
    }
    if line.is_empty() {
        return Err(DaemonClientError::EmptyResponse);
    }
    Ok(line)
}

fn parse_health_response(bytes: &[u8]) -> Result<DaemonHealthState, DaemonClientError> {
    let text = std::str::from_utf8(bytes).map_err(|_| DaemonClientError::MalformedResponse)?;
    if text.trim().is_empty() {
        return Err(DaemonClientError::EmptyResponse);
    }
    let response: RawDaemonResponse =
        serde_json::from_str(text).map_err(|_| DaemonClientError::MalformedResponse)?;
    if !response.ok {
        return Err(DaemonClientError::MalformedResponse);
    }
    let health = response
        .health
        .ok_or(DaemonClientError::MalformedResponse)?;
    DaemonHealthState::parse(health.state.trim()).ok_or(DaemonClientError::MalformedResponse)
}
