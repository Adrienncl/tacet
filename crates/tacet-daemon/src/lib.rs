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
mod scheduler;

pub use config::{
    DaemonConfig, SessionLimitKind, SessionLimits, DEFAULT_DAEMON_HEALTH_PATH,
    DEFAULT_DAEMON_SOCKET_PATH, DEFAULT_SCHEDULES_PATH, DEFAULT_SESSION_MAX_TOKENS_PER_DAY,
    DEFAULT_SESSION_MAX_TURNS_PER_DAY, DEFAULT_SHUTDOWN_GRACE, DEFAULT_SYSTEM_PROMPT,
};
pub use daemon::{Daemon, MAX_REQUEST_BYTES};
pub use error::DaemonError;
pub use health::{HealthSnapshot, HealthState, SchedulerHealth};
pub use protocol::{DaemonResponse, ErrorInfo, EventRecord, MetricsSummary, TurnRequest};
pub use scheduler::{CronSchedule, ScheduleJob};
