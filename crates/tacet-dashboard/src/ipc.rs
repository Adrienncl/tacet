//! Bounded HTTP/1.1 transport over local OS IPC (Unix domain sockets / Windows named pipes).
//!
//! Security invariants:
//! - Never sends `Authorization` or `Cookie` headers.
//! - Rejects request paths containing CR/LF or NUL bytes.
//! - Enforces connect timeout, total request timeout, header size cap, and body size cap.

use std::time::Duration;

use reqwest::StatusCode;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::config::LocalIpcEndpoint;
use crate::error::{DashboardError, ErrorKind};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const READ_CHUNK_BYTES: usize = 8 * 1024;

/// Parsed response returned by a bounded local IPC HTTP/1.1 request.
#[derive(Debug, Clone)]
pub(crate) struct IpcResponse {
    pub status: StatusCode,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Sends a single HTTP/1.1 request over the given local OS IPC endpoint.
///
/// The caller cannot pass `Authorization` or `Cookie` headers; this transport
/// relies strictly on OS-level peer/ACL isolation.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_ipc_request(
    endpoint: &LocalIpcEndpoint,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    accept: &str,
    timeout: Duration,
    connect_timeout: Duration,
    max_bytes: usize,
) -> Result<IpcResponse, DashboardError> {
    if !is_safe_request_target(path) {
        return Err(DashboardError::new(
            ErrorKind::Protocol,
            "Chemin de requête IPC invalide.",
        ));
    }
    let label = endpoint.display_target();
    #[cfg_attr(not(unix), allow(unused_variables))]
    let effective_connect = if timeout.is_zero() {
        connect_timeout
    } else {
        connect_timeout.min(timeout)
    };
    let request_bytes = build_http1_request(method, path, accept, body);

    tokio::time::timeout(timeout, async {
        match endpoint {
            #[cfg(unix)]
            LocalIpcEndpoint::UnixSocket(socket_path) => {
                let mut stream = tokio::time::timeout(
                    effective_connect,
                    tokio::net::UnixStream::connect(socket_path),
                )
                .await
                .map_err(|_| timeout_error(&label))?
                .map_err(|err| map_io_error(&label, &err))?;
                execute_http1(&mut stream, &request_bytes, &label, max_bytes).await
            }
            #[cfg(not(unix))]
            LocalIpcEndpoint::UnixSocket(_) => Err(DashboardError::invalid_config(
                "Les sockets Unix ne sont pas pris en charge sur cette plateforme.",
            )),
            #[cfg(windows)]
            LocalIpcEndpoint::NamedPipe(pipe_name) => {
                let deadline = tokio::time::Instant::now() + effective_connect;
                let mut stream = loop {
                    match tokio::net::windows::named_pipe::ClientOptions::new().open(pipe_name) {
                        Ok(stream) => break stream,
                        Err(err) if is_transient_named_pipe_open_error(&err) => {
                            if tokio::time::Instant::now() >= deadline {
                                return Err(map_io_error(&label, &err));
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                        Err(err) => return Err(map_io_error(&label, &err)),
                    }
                };
                execute_http1(&mut stream, &request_bytes, &label, max_bytes).await
            }
        }
    })
    .await
    .map_err(|_| timeout_error(&label))?
}

fn is_safe_request_target(path: &str) -> bool {
    path.starts_with('/')
        && !path
            .bytes()
            .any(|b| b == b'\r' || b == b'\n' || b == b'\0' || b == b' ')
}

fn build_http1_request(method: &str, path: &str, accept: &str, body: Option<&[u8]>) -> Vec<u8> {
    let mut raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAccept: {accept}\r\nConnection: close\r\n"
    );
    if let Some(payload) = body {
        raw.push_str("Content-Type: application/json\r\n");
        raw.push_str(&format!("Content-Length: {}\r\n", payload.len()));
        raw.push_str("\r\n");
        let mut bytes = raw.into_bytes();
        bytes.extend_from_slice(payload);
        bytes
    } else {
        raw.push_str("\r\n");
        raw.into_bytes()
    }
}

async fn execute_http1<S>(
    stream: &mut S,
    request_bytes: &[u8],
    label: &str,
    max_bytes: usize,
) -> Result<IpcResponse, DashboardError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream
        .write_all(request_bytes)
        .await
        .map_err(|err| map_io_error(label, &err))?;
    stream
        .flush()
        .await
        .map_err(|err| map_io_error(label, &err))?;

    let mut buffer = Vec::with_capacity(1024);
    let mut temp = [0u8; READ_CHUNK_BYTES];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buffer) {
            break pos;
        }
        if buffer.len() >= MAX_HEADER_BYTES {
            return Err(DashboardError::invalid_response(
                "Réponse invalide du daemon IPC : en-têtes trop volumineux.",
            ));
        }
        let n = stream
            .read(&mut temp)
            .await
            .map_err(|err| map_io_error(label, &err))?;
        if n == 0 {
            return Err(DashboardError::invalid_response(
                "Réponse invalide du daemon IPC : connexion fermée avant la fin des en-têtes.",
            ));
        }
        buffer.extend_from_slice(&temp[..n]);
    };

    let (status, headers) = parse_status_and_headers(&buffer[..header_end])?;
    let body_start = header_end + 4;
    let initial_body = &buffer[body_start..];

    let is_chunked = headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
    });
    let content_length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok());

    if let Some(len) = content_length {
        if len > max_bytes {
            return Err(response_too_large(max_bytes));
        }
    }

    let body = if is_chunked {
        read_chunked_body(stream, initial_body, label, max_bytes).await?
    } else if let Some(expected_len) = content_length {
        read_fixed_body(stream, initial_body, expected_len, label).await?
    } else {
        read_eof_body(stream, initial_body, label, max_bytes).await?
    };

    Ok(IpcResponse {
        status,
        headers,
        body,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_status_and_headers(
    header_bytes: &[u8],
) -> Result<(StatusCode, Vec<(String, String)>), DashboardError> {
    let text = std::str::from_utf8(header_bytes).map_err(|_| {
        DashboardError::invalid_response("Réponse invalide du daemon IPC : en-têtes non UTF-8.")
    })?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or_else(|| {
        DashboardError::invalid_response(
            "Réponse invalide du daemon IPC : ligne de statut absente.",
        )
    })?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") {
        return Err(DashboardError::invalid_response(
            "Réponse invalide du daemon IPC : version HTTP non prise en charge.",
        ));
    }
    let code_str = parts.next().ok_or_else(|| {
        DashboardError::invalid_response("Réponse invalide du daemon IPC : code HTTP manquant.")
    })?;
    let code: u16 = code_str.parse().map_err(|_| {
        DashboardError::invalid_response("Réponse invalide du daemon IPC : code HTTP illisible.")
    })?;
    let status = StatusCode::from_u16(code).map_err(|_| {
        DashboardError::invalid_response("Réponse invalide du daemon IPC : code HTTP invalide.")
    })?;

    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    Ok((status, headers))
}

async fn read_fixed_body<S: AsyncRead + Unpin>(
    stream: &mut S,
    initial: &[u8],
    expected_len: usize,
    label: &str,
) -> Result<Vec<u8>, DashboardError> {
    let mut body = Vec::with_capacity(expected_len.min(64 * 1024));
    let take = initial.len().min(expected_len);
    body.extend_from_slice(&initial[..take]);
    let mut temp = [0u8; READ_CHUNK_BYTES];
    while body.len() < expected_len {
        let remaining = expected_len - body.len();
        let to_read = remaining.min(temp.len());
        let n = stream
            .read(&mut temp[..to_read])
            .await
            .map_err(|err| map_io_error(label, &err))?;
        if n == 0 {
            return Err(DashboardError::invalid_response(
                "Réponse invalide du daemon IPC : corps HTTP tronqué.",
            ));
        }
        body.extend_from_slice(&temp[..n]);
    }
    Ok(body)
}

async fn read_eof_body<S: AsyncRead + Unpin>(
    stream: &mut S,
    initial: &[u8],
    label: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, DashboardError> {
    if initial.len() > max_bytes {
        return Err(response_too_large(max_bytes));
    }
    let mut body = Vec::from(initial);
    let mut temp = [0u8; READ_CHUNK_BYTES];
    loop {
        let n = stream
            .read(&mut temp)
            .await
            .map_err(|err| map_io_error(label, &err))?;
        if n == 0 {
            break;
        }
        if body.len().saturating_add(n) > max_bytes {
            return Err(response_too_large(max_bytes));
        }
        body.extend_from_slice(&temp[..n]);
    }
    Ok(body)
}

async fn read_chunked_body<S: AsyncRead + Unpin>(
    stream: &mut S,
    initial: &[u8],
    label: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, DashboardError> {
    let mut pending = Vec::from(initial);
    let mut decoded = Vec::new();
    let mut temp = [0u8; READ_CHUNK_BYTES];

    loop {
        let line_end = loop {
            if let Some(pos) = pending.windows(2).position(|w| w == b"\r\n") {
                break pos;
            }
            if pending.len() > MAX_HEADER_BYTES {
                return Err(DashboardError::invalid_response(
                    "Réponse invalide du daemon IPC : taille de chunk illisible.",
                ));
            }
            let n = stream
                .read(&mut temp)
                .await
                .map_err(|err| map_io_error(label, &err))?;
            if n == 0 {
                return Err(DashboardError::invalid_response(
                    "Réponse invalide du daemon IPC : fin de flux chunked inattendue.",
                ));
            }
            pending.extend_from_slice(&temp[..n]);
        };

        let size_line = std::str::from_utf8(&pending[..line_end]).map_err(|_| {
            DashboardError::invalid_response(
                "Réponse invalide du daemon IPC : en-tête de chunk non UTF-8.",
            )
        })?;
        let hex_size = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(hex_size, 16).map_err(|_| {
            DashboardError::invalid_response(
                "Réponse invalide du daemon IPC : taille hexadécimale invalide.",
            )
        })?;
        pending.drain(..line_end + 2);

        if chunk_size == 0 {
            break;
        }
        if decoded.len().saturating_add(chunk_size) > max_bytes {
            return Err(response_too_large(max_bytes));
        }

        let needed = chunk_size + 2;
        while pending.len() < needed {
            let n = stream
                .read(&mut temp)
                .await
                .map_err(|err| map_io_error(label, &err))?;
            if n == 0 {
                return Err(DashboardError::invalid_response(
                    "Réponse invalide du daemon IPC : chunk tronqué.",
                ));
            }
            pending.extend_from_slice(&temp[..n]);
        }
        decoded.extend_from_slice(&pending[..chunk_size]);
        pending.drain(..needed);
    }

    Ok(decoded)
}

fn response_too_large(max_bytes: usize) -> DashboardError {
    DashboardError::new(
        ErrorKind::ResponseTooLarge,
        format!("Réponse trop volumineuse pour le dashboard ({max_bytes} octets maximum)."),
    )
}

#[cfg(windows)]
fn is_transient_named_pipe_open_error(err: &std::io::Error) -> bool {
    // ERROR_FILE_NOT_FOUND (daemon still creating the pipe) and
    // ERROR_PIPE_BUSY (all listening instances momentarily occupied).
    matches!(err.raw_os_error(), Some(2) | Some(231))
}

fn timeout_error(label: &str) -> DashboardError {
    DashboardError::new(
        ErrorKind::Timeout,
        format!("Le daemon local ne répond pas à temps ({label}). Vérifiez qu'il est démarré."),
    )
}

fn map_io_error(label: &str, err: &std::io::Error) -> DashboardError {
    match err.kind() {
        std::io::ErrorKind::NotFound
        | std::io::ErrorKind::ConnectionRefused
        | std::io::ErrorKind::BrokenPipe => DashboardError::new(
            ErrorKind::Offline,
            format!(
                "Impossible de joindre le daemon local via IPC ({label}). Vérifiez qu'il est démarré."
            ),
        ),
        std::io::ErrorKind::TimedOut => timeout_error(label),
        _ if err.raw_os_error() == Some(231) => DashboardError::new(
            ErrorKind::Offline,
            format!("Le daemon local via IPC ({label}) est temporairement occupé. Réessayez."),
        ),
        _ => DashboardError::new(
            ErrorKind::Transport,
            format!("Erreur IPC avec le daemon local ({label})."),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_request_never_includes_auth_or_cookie_headers() {
        let req = String::from_utf8(build_http1_request(
            "POST",
            "/v1/health",
            "application/json",
            Some(br#"{"ok":true}"#),
        ))
        .unwrap();
        let lower = req.to_ascii_lowercase();
        assert!(req.starts_with("POST /v1/health HTTP/1.1\r\n"));
        assert!(!lower.contains("authorization:"));
        assert!(!lower.contains("cookie:"));
        assert!(lower.contains("host: localhost\r\n"));
        assert!(lower.contains("content-length: 11\r\n"));
    }

    #[test]
    fn rejects_unsafe_request_targets() {
        assert!(is_safe_request_target("/v1/health"));
        assert!(is_safe_request_target("/v1/sessions?limit=50"));
        assert!(!is_safe_request_target("v1/health"));
        assert!(!is_safe_request_target("/v1/health\r\nX-Injected: 1"));
        assert!(!is_safe_request_target("/v1/health HTTP/1.1"));
        assert!(!is_safe_request_target("/v1/\0bad"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_socket_handles_chunked_and_fixed_responses_without_auth_headers() {
        use tokio::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("tacet-ipc-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("api.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            for step in 0..2 {
                let (mut conn, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = conn.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                assert!(!req.contains("authorization:"));
                assert!(!req.contains("cookie:"));

                let resp = if step == 0 {
                    let body = r#"{"status":"ok"}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n8\r\n{\"chunk\"\r\n6\r\n:true}\r\n0\r\n\r\n"
                        .to_string()
                };
                conn.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let endpoint = LocalIpcEndpoint::UnixSocket(sock.clone());
        let r1 = send_ipc_request(
            &endpoint,
            "GET",
            "/v1/health",
            None,
            "application/json",
            Duration::from_secs(5),
            Duration::from_secs(2),
            16 * 1024,
        )
        .await
        .unwrap();
        assert_eq!(r1.status, StatusCode::OK);
        assert_eq!(r1.body, br#"{"status":"ok"}"#);

        let r2 = send_ipc_request(
            &endpoint,
            "POST",
            "/v1/echo",
            Some(br#"{}"#),
            "application/json",
            Duration::from_secs(5),
            Duration::from_secs(2),
            16 * 1024,
        )
        .await
        .unwrap();
        assert_eq!(r2.status, StatusCode::OK);
        assert_eq!(r2.body, br#"{"chunk":true}"#);

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
