//! Bounded newline-delimited JSON client for the local Tacet daemon socket.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Maximum accepted daemon response line size, matching the daemon request cap.
pub const MAX_DAEMON_RESPONSE_BYTES: usize = 1024 * 1024;
/// Default timeout for a complete daemon turn.
pub const DEFAULT_DAEMON_TURN_TIMEOUT: Duration = Duration::from_secs(300);

/// Result of a daemon `turn` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonOutcome {
    Answer(String),
    StructuredError { code: String },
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
    answer: Option<String>,
    #[serde(default)]
    error: Option<RawDaemonError>,
}

#[derive(Debug, Deserialize)]
struct RawDaemonError {
    code: String,
}

/// Sends one `turn` request over a fresh Unix socket and parses the single-line reply.
pub async fn send_turn(
    socket_path: &Path,
    session_id: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<DaemonOutcome, DaemonClientError> {
    let io = async {
        let mut stream = UnixStream::connect(socket_path)
            .await
            .map_err(|_| DaemonClientError::Unavailable)?;
        let mut request = serde_json::to_vec(&json!({
            "op": "turn",
            "session_id": session_id,
            "prompt": prompt,
        }))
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
        parse_response(&bytes)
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

fn parse_response(bytes: &[u8]) -> Result<DaemonOutcome, DaemonClientError> {
    let text = std::str::from_utf8(bytes).map_err(|_| DaemonClientError::MalformedResponse)?;
    if text.trim().is_empty() {
        return Err(DaemonClientError::EmptyResponse);
    }
    let response: RawDaemonResponse =
        serde_json::from_str(text).map_err(|_| DaemonClientError::MalformedResponse)?;
    if response.ok {
        response
            .answer
            .map(DaemonOutcome::Answer)
            .ok_or(DaemonClientError::MalformedResponse)
    } else {
        let error = response
            .error
            .filter(|error| !error.code.trim().is_empty())
            .ok_or(DaemonClientError::MalformedResponse)?;
        Ok(DaemonOutcome::StructuredError { code: error.code })
    }
}
