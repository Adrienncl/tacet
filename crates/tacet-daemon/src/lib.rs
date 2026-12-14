//! `tacet-daemon` — headless local daemon for Tacet.
//!
//! The daemon exposes a Unix-domain socket with newline-delimited JSON requests,
//! persists interactive sessions through `tacet-store`, writes atomic health
//! snapshots, and shuts down gracefully on SIGTERM/SIGINT. `tacet-core` remains
//! transport-agnostic; this crate wires the engine and its events to the socket.

mod config;
mod daemon;
mod error;
mod health;
mod protocol;

pub use config::{
    DaemonConfig, DEFAULT_DAEMON_HEALTH_PATH, DEFAULT_DAEMON_SOCKET_PATH, DEFAULT_SHUTDOWN_GRACE,
    DEFAULT_SYSTEM_PROMPT,
};
pub use daemon::{Daemon, MAX_REQUEST_BYTES};
pub use error::DaemonError;
pub use health::{HealthSnapshot, HealthState};
pub use protocol::{DaemonResponse, ErrorInfo, EventRecord, MetricsSummary, TurnRequest};
