//! Configuration for the headless daemon.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use tacet_core::engine::EngineConfig;
use tacet_store::RetentionPolicy;

use crate::error::DaemonError;

/// Default Unix socket path, covered by the git-ignored `.tacet/` directory.
pub const DEFAULT_DAEMON_SOCKET_PATH: &str = ".tacet/daemon.sock";
/// Default health snapshot path, covered by the git-ignored `.tacet/` directory.
pub const DEFAULT_DAEMON_HEALTH_PATH: &str = ".tacet/daemon-health.json";
/// Default schedule config path, covered by the git-ignored `.tacet/` directory.
pub const DEFAULT_SCHEDULES_PATH: &str = ".tacet/schedules.json";
/// Default loopback bind address for the read-only local HTTP API.
pub const DEFAULT_DAEMON_API_BIND: &str = "127.0.0.1:7878";
/// Default bounded per-subscriber event queue capacity for the SSE stream.
pub const DEFAULT_API_EVENT_QUEUE_CAPACITY: usize = 256;
/// Default idle SSE keepalive comment interval.
pub const DEFAULT_API_SSE_KEEPALIVE: Duration = Duration::from_secs(15);
/// Default bounded wait for an in-flight turn during shutdown.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
/// Default maximum completed turns per session and UTC day (`0` disables the cap).
pub const DEFAULT_SESSION_MAX_TURNS_PER_DAY: u64 = 100;
/// Default maximum completed tokens per session and UTC day (`0` disables the cap).
pub const DEFAULT_SESSION_MAX_TOKENS_PER_DAY: u64 = 1_000_000;

/// Daily per-session caps; a zero value means that cap is unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLimits {
    pub max_turns_per_day: u64,
    pub max_tokens_per_day: u64,
}

impl Default for SessionLimits {
    fn default() -> Self {
        Self {
            max_turns_per_day: DEFAULT_SESSION_MAX_TURNS_PER_DAY,
            max_tokens_per_day: DEFAULT_SESSION_MAX_TOKENS_PER_DAY,
        }
    }
}

/// Which daily cap refused a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionLimitKind {
    Turns,
    Tokens,
}

impl SessionLimits {
    /// Returns the first exceeded cap for the current UTC-day usage, if any.
    pub fn exceeded(&self, turns_used: u64, tokens_used: u64) -> Option<SessionLimitKind> {
        if self.max_turns_per_day != 0 && turns_used >= self.max_turns_per_day {
            Some(SessionLimitKind::Turns)
        } else if self.max_tokens_per_day != 0 && tokens_used >= self.max_tokens_per_day {
            Some(SessionLimitKind::Tokens)
        } else {
            None
        }
    }

    /// Returns the cap value associated with a hit kind.
    pub fn limit_value(&self, kind: SessionLimitKind) -> u64 {
        match kind {
            SessionLimitKind::Turns => self.max_turns_per_day,
            SessionLimitKind::Tokens => self.max_tokens_per_day,
        }
    }
}
/// Default system prompt for newly created daemon sessions.
pub const DEFAULT_SYSTEM_PROMPT: &str = "Tu es Tacet, assistant autonome rapide et sobre en tokens. \
Les fichiers du projet sont dans le dossier courant ('.'). \
Si un nom de fichier est connu, appelle `read_file` directement ; pour un symbole ou une version, utilise `search_text` ; n'utilise `run_shell` que si aucun outil fichier/recherche/web ne suffit. \
Réponds de façon concise.";

/// Parses `TACET_DAEMON_API_BIND` and fails closed on non-loopback addresses.
pub fn parse_api_bind(value: &str) -> Result<SocketAddr, DaemonError> {
    let addr: SocketAddr = value.trim().parse().map_err(|_| {
        DaemonError::InvalidApiBind(
            "expected an IP:port socket address such as 127.0.0.1:7878".to_string(),
        )
    })?;
    validate_api_bind(addr)?;
    Ok(addr)
}

/// Rejects any bind address that is not loopback (IPv4 127/8 or IPv6 ::1).
pub fn validate_api_bind(addr: SocketAddr) -> Result<(), DaemonError> {
    if !addr.ip().is_loopback() {
        return Err(DaemonError::NonLoopbackApiBind(addr));
    }
    Ok(())
}

/// Paths, engine settings, retention and shutdown bounds for a [`crate::Daemon`].
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub socket_path: PathBuf,
    pub health_path: PathBuf,
    pub database_path: PathBuf,
    pub schedules_path: PathBuf,
    pub engine_config: EngineConfig,
    pub retention_policy: RetentionPolicy,
    pub session_limits: SessionLimits,
    pub system_prompt: String,
    pub shutdown_grace: Duration,
    pub api_bind: SocketAddr,
    pub api_event_queue_capacity: usize,
    pub api_sse_keepalive: Duration,
}

impl DaemonConfig {
    /// Builds a config with default engine, retention, prompt and shutdown settings.
    pub fn new(
        socket_path: impl Into<PathBuf>,
        health_path: impl Into<PathBuf>,
        database_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            socket_path: socket_path.into(),
            health_path: health_path.into(),
            database_path: database_path.into(),
            schedules_path: PathBuf::from(DEFAULT_SCHEDULES_PATH),
            engine_config: EngineConfig::default(),
            retention_policy: RetentionPolicy::default(),
            session_limits: SessionLimits::default(),
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
            // Embedded/test configs default to an ephemeral loopback port so
            // parallel daemons never collide; the binary reads
            // TACET_DAEMON_API_BIND with the documented 127.0.0.1:7878 default.
            api_bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            api_event_queue_capacity: DEFAULT_API_EVENT_QUEUE_CAPACITY,
            api_sse_keepalive: DEFAULT_API_SSE_KEEPALIVE,
        }
    }
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self::new(
            DEFAULT_DAEMON_SOCKET_PATH,
            DEFAULT_DAEMON_HEALTH_PATH,
            tacet_store::default_path(),
        )
    }
}
