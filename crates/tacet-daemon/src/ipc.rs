//! OS-native local IPC listener for the daemon HTTP/JSON API.
//!
//! This transport is strictly dedicated to the local HTTP API (`api.sock` on
//! Unix, a user-scoped Named Pipe on Windows) and is separate from the CLI
//! control socket (`daemon.sock`).
//!
//! - On Unix, the parent directory is ensured to have mode `0700` and the
//!   bound socket file is restricted to mode `0600` (owner-only).
//! - On Windows, the Named Pipe is created with `first_pipe_instance(true)` on
//!   the initial instance and `reject_remote_clients(true)` on every instance
//!   so remote SMB clients and squatting processes are refused.

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
#[cfg(any(unix, windows))]
use std::time::Duration;

#[cfg(any(unix, windows))]
use axum::Router;
#[cfg(unix)]
use tokio::net::UnixListener;
#[cfg(any(unix, windows))]
use tokio::sync::watch;
#[cfg(any(unix, windows))]
use tokio::task::JoinSet;

#[cfg(any(unix, windows))]
use crate::api::serve_connection;
#[cfg(any(unix, windows))]
use crate::daemon::{current_shutdown_phase, log_event, ShutdownPhase};
#[cfg(any(unix, windows))]
use crate::error::DaemonError;

/// Default relative Unix socket path for the local HTTP API.
pub const DEFAULT_DAEMON_API_SOCKET_PATH: &str = ".tacet/api.sock";

/// Computes the default local API IPC endpoint derived from `database_path`.
///
/// On Unix this returns a sibling `api.sock` next to the database file.
/// On Windows this returns a user-scoped Named Pipe path.
pub fn default_api_ipc_path(database_path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let _ = database_path;
        default_api_pipe_name()
    }
    #[cfg(not(windows))]
    {
        database_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("api.sock")
    }
}

/// Returns the deterministic user-scoped Windows Named Pipe path for the local
/// daemon API. The username is hashed so no raw PII appears in pipe paths or logs.
#[cfg(any(windows, test))]
pub fn pipe_name_for_identity(identity: &str) -> PathBuf {
    let hash = fnv1a_64(identity.as_bytes());
    PathBuf::from(format!(r"\\.\pipe\tacet-daemon-api-{hash:016x}"))
}

#[cfg(windows)]
pub fn default_api_pipe_name() -> PathBuf {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    let identity = if user.is_empty() && domain.is_empty() {
        "default".to_string()
    } else if domain.is_empty() {
        user
    } else {
        format!("{domain}\\{user}")
    };
    pipe_name_for_identity(&identity)
}

#[cfg(any(windows, test))]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Bound local OS IPC listener ready to serve the axum API router.
#[cfg(unix)]
pub(crate) struct ApiIpcListener {
    listener: UnixListener,
    path: PathBuf,
}

#[cfg(windows)]
pub(crate) struct ApiIpcListener {
    servers: Vec<tokio::net::windows::named_pipe::NamedPipeServer>,
    path: PathBuf,
}

/// Number of pre-created Named Pipe server instances. Windows rejects clients
/// with `ERROR_PIPE_BUSY` when every listening instance is occupied; keeping a
/// bounded pool lets concurrent dashboard reads (drivers, settings, sessions)
/// connect without transient failures.
#[cfg(windows)]
const API_IPC_PIPE_INSTANCES: usize = 16;

#[cfg(not(any(unix, windows)))]
pub(crate) struct ApiIpcListener {
    path: PathBuf,
}

impl ApiIpcListener {
    /// Returns the filesystem socket path (Unix) or Named Pipe name (Windows).
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// Binds the owner-only local OS IPC listener for the daemon HTTP/JSON API.
#[cfg(unix)]
pub(crate) fn bind_api_ipc_listener(path: &Path) -> Result<ApiIpcListener, DaemonError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        }
    }
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if !metadata.file_type().is_socket() {
            return Err(DaemonError::InvalidSocketPath(path.to_path_buf()));
        }
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(DaemonError::DaemonAlreadyRunning(path.to_path_buf()));
        }
        fs::remove_file(path)?;
    }

    let listener = UnixListener::bind(path).map_err(DaemonError::ApiBind)?;
    if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_file(path);
        return Err(err.into());
    }
    Ok(ApiIpcListener {
        listener,
        path: path.to_path_buf(),
    })
}

#[cfg(windows)]
pub(crate) fn bind_api_ipc_listener(path: &Path) -> Result<ApiIpcListener, DaemonError> {
    use tokio::net::windows::named_pipe::ServerOptions;
    let first_server = ServerOptions::new()
        .max_instances(API_IPC_PIPE_INSTANCES)
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(path)
        .map_err(|err| {
            if windows_pipe_already_running(path, &err) {
                DaemonError::DaemonAlreadyRunning(path.to_path_buf())
            } else {
                DaemonError::ApiBind(err)
            }
        })?;
    let mut servers = Vec::with_capacity(API_IPC_PIPE_INSTANCES);
    servers.push(first_server);
    while servers.len() < API_IPC_PIPE_INSTANCES {
        let server = ServerOptions::new()
            .max_instances(API_IPC_PIPE_INSTANCES)
            .reject_remote_clients(true)
            .create(path)
            .map_err(DaemonError::ApiBind)?;
        servers.push(server);
    }
    Ok(ApiIpcListener {
        servers,
        path: path.to_path_buf(),
    })
}

/// Detects an existing user-scoped Named Pipe. `FIRST_PIPE_INSTANCE` fails
/// with `ERROR_ACCESS_DENIED` (5) when another daemon owns it; some Windows
/// configurations report `ERROR_INVALID_NAME` (123), so confirm ownership by
/// probing the pipe with a client open when the error is not conclusive.
#[cfg(windows)]
fn windows_pipe_already_running(path: &Path, err: &std::io::Error) -> bool {
    if matches!(err.raw_os_error(), Some(5) | Some(231)) {
        return true;
    }
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
    {
        Ok(_) => true,
        Err(probe) => matches!(probe.raw_os_error(), Some(231)),
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn bind_api_ipc_listener(path: &Path) -> Result<ApiIpcListener, DaemonError> {
    Ok(ApiIpcListener {
        path: path.to_path_buf(),
    })
}

/// Removes the Unix domain socket file if it exists. No-op on non-Unix platforms.
pub(crate) fn remove_api_ipc_socket(path: &Path) {
    #[cfg(unix)]
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_socket() {
            let _ = fs::remove_file(path);
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Serves the trusted local-IPC axum router until shutdown is signaled.
#[cfg(unix)]
pub(crate) async fn serve_api_ipc(
    ipc: ApiIpcListener,
    app: Router,
    mut shutdown: watch::Receiver<ShutdownPhase>,
) {
    let ApiIpcListener { listener, path: _ } = ipc;
    let mut connections = JoinSet::new();
    loop {
        if current_shutdown_phase(&shutdown).is_some() {
            break;
        }
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                match changed {
                    Ok(()) => {
                        if current_shutdown_phase(&shutdown).is_some() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let connection_app = app.clone();
                        let connection_shutdown = shutdown.clone();
                        connections.spawn(async move {
                            serve_connection(stream, connection_app, connection_shutdown).await;
                        });
                    }
                    Err(_) => {
                        log_event("warn", "api_ipc_accept_failed", serde_json::json!({}));
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
            joined = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(_)) = joined {
                    log_event("warn", "api_ipc_connection_task_failed", serde_json::json!({}));
                }
            }
        }
    }
    drop(listener);
    while let Some(joined) = connections.join_next().await {
        if joined.is_err() {
            log_event(
                "warn",
                "api_ipc_connection_task_failed",
                serde_json::json!({}),
            );
        }
    }
}

#[cfg(windows)]
pub(crate) async fn serve_api_ipc(
    ipc: ApiIpcListener,
    app: Router,
    mut shutdown: watch::Receiver<ShutdownPhase>,
) {
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    async fn connect_client(server: NamedPipeServer) -> (NamedPipeServer, std::io::Result<()>) {
        let result = server.connect().await;
        (server, result)
    }

    fn create_listener(path: &Path) -> std::io::Result<NamedPipeServer> {
        ServerOptions::new()
            .max_instances(API_IPC_PIPE_INSTANCES)
            .reject_remote_clients(true)
            .create(path)
    }

    fn replenish_listener(
        listeners: &mut JoinSet<(NamedPipeServer, std::io::Result<()>)>,
        path: &Path,
    ) {
        match create_listener(path) {
            Ok(replacement) => {
                listeners.spawn(connect_client(replacement));
            }
            Err(_) => {
                log_event("warn", "api_ipc_accept_failed", serde_json::json!({}));
            }
        }
    }

    let ApiIpcListener { servers, path } = ipc;
    let mut listeners: JoinSet<(NamedPipeServer, std::io::Result<()>)> = JoinSet::new();
    for server in servers {
        listeners.spawn(connect_client(server));
    }
    let mut connections = JoinSet::new();
    loop {
        if current_shutdown_phase(&shutdown).is_some() {
            break;
        }
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                match changed {
                    Ok(()) => {
                        if current_shutdown_phase(&shutdown).is_some() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            joined = listeners.join_next(), if !listeners.is_empty() => {
                let joined = match joined {
                    Some(joined) => joined,
                    None => continue,
                };
                let (server, connected) = match joined {
                    Ok(pair) => pair,
                    Err(_) => {
                        log_event("warn", "api_ipc_accept_failed", serde_json::json!({}));
                        replenish_listener(&mut listeners, &path);
                        continue;
                    }
                };
                if connected.is_err() {
                    log_event("warn", "api_ipc_accept_failed", serde_json::json!({}));
                    // Release the failed instance before refilling the pool so
                    // the process stays within the pipe `max_instances` limit.
                    drop(server);
                    replenish_listener(&mut listeners, &path);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                // A connected server still occupies one of the bounded pipe
                // instances. Serve it without creating a replacement yet; the
                // slot is refilled once its connection task finishes.
                let connection_app = app.clone();
                let connection_shutdown = shutdown.clone();
                connections.spawn(async move {
                    serve_connection(server, connection_app, connection_shutdown).await;
                });
            }
            joined = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(_)) = joined {
                    log_event("warn", "api_ipc_connection_task_failed", serde_json::json!({}));
                }
                replenish_listener(&mut listeners, &path);
            }
        }
    }
    listeners.abort_all();
    while listeners.join_next().await.is_some() {}
    while let Some(joined) = connections.join_next().await {
        if joined.is_err() {
            log_event(
                "warn",
                "api_ipc_connection_task_failed",
                serde_json::json!({}),
            );
        }
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) async fn serve_api_ipc(
    _ipc: ApiIpcListener,
    _app: axum::Router,
    mut shutdown: tokio::sync::watch::Receiver<crate::daemon::ShutdownPhase>,
) {
    let _ = shutdown.changed().await;
}

#[cfg(test)]
mod tests {
    use super::{default_api_ipc_path, pipe_name_for_identity};
    use std::path::Path;

    #[test]
    fn pipe_name_is_deterministic_and_hashed() {
        let a = pipe_name_for_identity("EXAMPLE\\alice");
        let b = pipe_name_for_identity("EXAMPLE\\alice");
        let c = pipe_name_for_identity("EXAMPLE\\bob");
        assert_eq!(a, b);
        assert_ne!(a, c);
        let text = a.to_string_lossy();
        assert!(text.starts_with(r"\\.\pipe\tacet-daemon-api-"));
        assert!(!text.to_ascii_lowercase().contains("alice"));
    }

    #[cfg(unix)]
    #[test]
    fn default_ipc_path_is_sibling_api_sock() {
        let path = default_api_ipc_path(Path::new(".tacet/tacet.db"));
        assert_eq!(path, Path::new(".tacet/api.sock"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_pool_serves_concurrent_dashboard_requests() {
        use super::{bind_api_ipc_listener, serve_api_ipc, API_IPC_PIPE_INSTANCES};
        use crate::daemon::ShutdownPhase;
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::sync::watch;

        assert!(
            API_IPC_PIPE_INSTANCES >= 8,
            "pipe pool supports concurrent reads"
        );
        let pipe_name = format!(
            r"\\.\pipe\tacet-ipc-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        );
        let listener = bind_api_ipc_listener(Path::new(&pipe_name)).expect("bind named pipe pool");
        let app = axum::Router::new().route("/v1/health", axum::routing::get(|| async { "ok" }));
        let (shutdown_tx, shutdown_rx) = watch::channel(ShutdownPhase::Running);
        let server = tokio::spawn(serve_api_ipc(listener, app, shutdown_rx));

        let mut clients = Vec::new();
        for _ in 0..8 {
            let pipe_name = pipe_name.clone();
            clients.push(tokio::spawn(async move {
                let mut stream = tokio::net::windows::named_pipe::ClientOptions::new()
                    .open(&pipe_name)
                    .expect("pooled named pipe must accept concurrent connections");
                let request =
                    "GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
                stream.write_all(request.as_bytes()).await.unwrap();
                stream.flush().await.unwrap();
                let mut response = Vec::new();
                stream.read_to_end(&mut response).await.unwrap();
                String::from_utf8_lossy(&response).into_owned()
            }));
        }
        for client in clients {
            let response = tokio::time::timeout(Duration::from_secs(5), client)
                .await
                .expect("concurrent pipe request timed out")
                .unwrap();
            assert!(
                response.starts_with("HTTP/1.1 200 OK"),
                "unexpected pipe response: {response}"
            );
            assert!(response.contains("ok"), "missing response body: {response}");
        }

        let _ = shutdown_tx.send(ShutdownPhase::Graceful);
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("pipe server shutdown timed out")
            .unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_pool_replenishes_after_concurrent_connections() {
        use super::{bind_api_ipc_listener, serve_api_ipc, API_IPC_PIPE_INSTANCES};
        use crate::daemon::ShutdownPhase;
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::sync::watch;

        let pipe_name = format!(
            r"\\.\pipe\tacet-ipc-replenish-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        );
        let listener = bind_api_ipc_listener(Path::new(&pipe_name)).expect("bind named pipe pool");
        let app = axum::Router::new().route("/v1/health", axum::routing::get(|| async { "ok" }));
        let (shutdown_tx, shutdown_rx) = watch::channel(ShutdownPhase::Running);
        let server = tokio::spawn(serve_api_ipc(listener, app, shutdown_rx));

        // Hold every pipe instance open at once so any replacement attempt
        // while connected servers still occupy their slots hits max_instances.
        let mut active_connections = Vec::with_capacity(API_IPC_PIPE_INSTANCES);
        for _ in 0..API_IPC_PIPE_INSTANCES {
            let stream = tokio::net::windows::named_pipe::ClientOptions::new()
                .open(&pipe_name)
                .expect("pool must accept every concurrent connection");
            active_connections.push(stream);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(active_connections);

        // Once the held connections close, the pool must refill its slots.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match tokio::net::windows::named_pipe::ClientOptions::new().open(&pipe_name) {
                Ok(stream) => break stream,
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(err) => panic!("pipe pool was not replenished: {err}"),
            }
        };
        let request = "GET /v1/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response))
            .await
            .expect("request after pool replenish timed out")
            .unwrap();
        let response = String::from_utf8_lossy(&response);
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "unexpected pipe response: {response}"
        );
        assert!(response.contains("ok"), "missing response body: {response}");

        let _ = shutdown_tx.send(ShutdownPhase::Graceful);
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("pipe server shutdown timed out")
            .unwrap();
    }
}
