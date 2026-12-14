//! Typed errors raised by the daemon runtime.

use std::fmt;
use std::path::PathBuf;

use tacet_store::StoreError;

/// Errors returned while starting or serving the daemon.
#[derive(Debug)]
pub enum DaemonError {
    Io(std::io::Error),
    Store(StoreError),
    Json(serde_json::Error),
    SocketInUse(PathBuf),
    InvalidSocketPath(PathBuf),
    ScheduleConfig(String),
    ShutdownForced,
    ShutdownTimedOut,
}

impl DaemonError {
    /// Stable, path-free error code suitable for structured logs.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "io_error",
            Self::Store(_) => "store_error",
            Self::Json(_) => "json_error",
            Self::SocketInUse(_) => "socket_in_use",
            Self::InvalidSocketPath(_) => "invalid_socket_path",
            Self::ScheduleConfig(_) => "invalid_schedule_config",
            Self::ShutdownForced => "shutdown_forced",
            Self::ShutdownTimedOut => "shutdown_grace_expired",
        }
    }
}

impl fmt::Display for DaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Store(err) => write!(f, "store error: {err}"),
            Self::Json(err) => write!(f, "JSON error: {err}"),
            Self::SocketInUse(path) => {
                write!(f, "socket is already in use: {}", path.display())
            }
            Self::InvalidSocketPath(path) => {
                write!(f, "socket path is not a Unix socket: {}", path.display())
            }
            Self::ScheduleConfig(reason) => write!(f, "invalid schedule config: {reason}"),
            Self::ShutdownForced => write!(f, "shutdown forced before the grace period ended"),
            Self::ShutdownTimedOut => write!(f, "shutdown grace period expired"),
        }
    }
}

impl std::error::Error for DaemonError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Store(err) => Some(err),
            Self::Json(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for DaemonError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<StoreError> for DaemonError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

impl From<serde_json::Error> for DaemonError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}
