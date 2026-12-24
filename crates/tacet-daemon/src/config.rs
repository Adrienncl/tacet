//! Configuration for the headless daemon.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tacet_core::engine::EngineConfig;
use tacet_store::RetentionPolicy;

use crate::error::DaemonError;
use crate::notifications::NotificationConfig;

/// Default Unix socket path, covered by the git-ignored `.tacet/` directory.
pub const DEFAULT_DAEMON_SOCKET_PATH: &str = ".tacet/daemon.sock";
/// Default health snapshot path, covered by the git-ignored `.tacet/` directory.
pub const DEFAULT_DAEMON_HEALTH_PATH: &str = ".tacet/daemon-health.json";
/// Default schedule config path, covered by the git-ignored `.tacet/` directory.
pub const DEFAULT_SCHEDULES_PATH: &str = ".tacet/schedules.json";
/// Default workspace permission rules path, read and updated by the API/panel.
pub const DEFAULT_PERMISSIONS_PATH: &str = ".tacet/permissions.json";
/// Default directory holding optional per-agent JSON profiles.
pub const DEFAULT_AGENTS_DIR: &str = ".tacet/agents";
pub const DEFAULT_DRIVERS_CONFIG_PATH: &str = ".tacet/drivers.json";
/// Default root directory holding isolated browser profiles per agent.
pub const DEFAULT_BROWSER_PROFILES_DIR: &str = ".tacet/browser-profiles";
/// Default browser sandbox network policy file.
pub const DEFAULT_BROWSER_NETWORK_POLICY_PATH: &str = ".tacet/browser-network.json";
/// Default workspace MCP config shared by unattributed and named turns.
pub const DEFAULT_MCP_CONFIG_PATH: &str = ".tacet/mcp.json";
/// Default directory holding isolated per-agent connector configurations.
pub const DEFAULT_CONNECTORS_DIR: &str = ".tacet/connectors";
/// Default trigger rules/sources document read by read-only daemon status.
pub const DEFAULT_TRIGGERS_RULES_PATH: &str = ".tacet/triggers.json";
/// Default trigger state file read by read-only daemon status.
pub const DEFAULT_TRIGGERS_STATE_PATH: &str = ".tacet/triggers-state.json";
/// Maximum UTF-8 byte length of a trimmed agent name or attribution value.
pub const MAX_AGENT_NAME_BYTES: usize = 128;
/// Default local write API bearer token file (owner-only, generated on first start).
pub const DEFAULT_DAEMON_API_TOKEN_PATH: &str = ".tacet/api-token";
/// Default loopback bind address for the local HTTP API.
pub const DEFAULT_DAEMON_API_BIND: &str = "127.0.0.1:7878";
/// Default bounded per-subscriber event queue capacity for the SSE stream.
pub const DEFAULT_API_EVENT_QUEUE_CAPACITY: usize = 256;
/// Default idle SSE keepalive comment interval.
pub const DEFAULT_API_SSE_KEEPALIVE: Duration = Duration::from_secs(15);
/// Default maximum concurrent active turns across the daemon.
pub const DEFAULT_API_MAX_ACTIVE_TURNS: usize = 4;
/// Default maximum concurrent API-launched task processes.
pub const DEFAULT_API_MAX_TASK_PROCESSES: usize = 2;
/// Default wall-clock timeout for one API-launched `tacet task` child process.
pub const DEFAULT_API_TASK_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Default bounded wait for an in-flight turn during shutdown.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
/// Default time-to-live for a single-use panel pairing code.
pub const DEFAULT_API_PAIRING_CODE_TTL_SECS: u64 = 10 * 60;
/// Upper bound applied to an env-configured pairing code TTL.
pub const MAX_API_PAIRING_CODE_TTL_SECS: u64 = 60 * 60;
/// Default maximum number of outstanding in-memory pairing codes.
pub const DEFAULT_API_PAIRING_MAX_OUTSTANDING: usize = 16;
/// Upper bound applied to an env-configured outstanding pairing code count.
pub const MAX_API_PAIRING_MAX_OUTSTANDING: usize = 64;
/// Maximum accepted HTTP request body size on authenticated write routes.
pub const MAX_API_BODY_BYTES: usize = 64 * 1024;
/// Maximum UTF-8 byte length of a prompt sent through HTTP turns or task runs.
pub const MAX_API_PROMPT_BYTES: usize = 32 * 1024;
/// Maximum UTF-8 byte length of an optional session title.
pub const MAX_API_SESSION_TITLE_BYTES: usize = 256;
/// Maximum stdout bytes retained from one API-launched task process.
pub const MAX_API_TASK_STDOUT_BYTES: usize = 512 * 1024;
/// Maximum stderr bytes drained and discarded from one API-launched task process.
pub const MAX_API_TASK_STDERR_BYTES: usize = 64 * 1024;
/// Default maximum completed turns per session and UTC day (`0` disables the cap).
pub const DEFAULT_SESSION_MAX_TURNS_PER_DAY: u64 = 100;
/// Default maximum completed tokens per session and UTC day (`0` disables the cap).
pub const DEFAULT_SESSION_MAX_TOKENS_PER_DAY: u64 = 1_000_000;
/// Default maximum `tacet task` runs per UTC day (`0` disables the cap).
pub const DEFAULT_TASK_MAX_RUNS_PER_DAY: u64 = tacet_store::DEFAULT_TASK_MAX_RUNS_PER_DAY;
/// Default maximum `tacet task` tokens per UTC day (`0` disables the cap).
pub const DEFAULT_TASK_MAX_TOKENS_PER_DAY: u64 = tacet_store::DEFAULT_TASK_MAX_TOKENS_PER_DAY;
/// Default maximum `tacet task` tokens per single task run (`0` disables the cap).
pub const DEFAULT_TASK_MAX_TOKENS_PER_TASK: u64 = tacet_store::DEFAULT_TASK_MAX_TOKENS_PER_TASK;
/// Default timeout for interactive daemon tool approvals from the web panel.
pub const DEFAULT_APPROVAL_TIMEOUT_SECS: u64 = 120;
/// Upper bound applied to an env-configured interactive approval timeout.
pub const MAX_APPROVAL_TIMEOUT_SECS: u64 = 3600;
/// Default sliding time-to-live for persisted panel session cookies (30 days).
pub const DEFAULT_API_SESSION_TTL_SECS: u64 = 30 * 24 * 60 * 60;
/// Upper bound applied to an env-configured panel session TTL (1 year).
pub const MAX_API_SESSION_TTL_SECS: u64 = 365 * 24 * 60 * 60;
/// Upper bound applied to `TACET_TRIGGERS_POLL_INTERVAL_SECS` (24 hours).
pub const MAX_TRIGGERS_POLL_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// Parses `TACET_TRIGGERS_POLL_INTERVAL_SECS`: absent/empty/invalid/`0`
/// disables background trigger polling; positive values are capped at 24h.
pub fn parse_triggers_poll_interval(raw: Option<&str>) -> Option<Duration> {
    let raw = raw.map(str::trim).filter(|value| !value.is_empty())?;
    match raw.parse::<u64>() {
        Ok(secs) if secs > 0 => Some(Duration::from_secs(
            secs.min(MAX_TRIGGERS_POLL_INTERVAL_SECS),
        )),
        _ => None,
    }
}

/// Parses `TACET_DAEMON_SESSION_TTL_SECS`: absent/empty/invalid/zero falls back
/// to the default 30-day TTL, and positive values are capped at 1 year.
pub fn parse_session_ttl_secs(raw: Option<&str>) -> Duration {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Duration::from_secs(DEFAULT_API_SESSION_TTL_SECS);
    };
    match raw.parse::<u64>() {
        Ok(secs) if secs > 0 => Duration::from_secs(secs.min(MAX_API_SESSION_TTL_SECS)),
        _ => Duration::from_secs(DEFAULT_API_SESSION_TTL_SECS),
    }
}

/// Parses `TACET_DAEMON_APPROVAL_TIMEOUT_SECS`: absent/invalid falls back to
/// the default enabled timeout, `0` disables interactive approvals for
/// automation/tests, and positive values are capped at the hard maximum.
pub fn parse_approval_timeout(raw: Option<&str>) -> Option<Duration> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Some(Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS));
    };
    match raw.parse::<u64>() {
        Ok(0) => None,
        Ok(secs) => Some(Duration::from_secs(secs.min(MAX_APPROVAL_TIMEOUT_SECS))),
        Err(_) => Some(Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS)),
    }
}

/// Task caps shared by CLI and API-launched task runs; zero disables a cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskLimits {
    pub max_runs_per_day: u64,
    pub max_tokens_per_day: u64,
    pub max_tokens_per_task: u64,
}

impl Default for TaskLimits {
    fn default() -> Self {
        Self {
            max_runs_per_day: DEFAULT_TASK_MAX_RUNS_PER_DAY,
            max_tokens_per_day: DEFAULT_TASK_MAX_TOKENS_PER_DAY,
            max_tokens_per_task: DEFAULT_TASK_MAX_TOKENS_PER_TASK,
        }
    }
}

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
Inspecte seulement ce qui est nécessaire, puis utilise `write_file` dès que la modification est claire ; garde du budget pour l'écriture et la vérification au lieu de relire plusieurs fois. \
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiPublicUrl {
    pub(crate) https: bool,
    host: String,
    port: u16,
}

impl ApiPublicUrl {
    pub(crate) fn matches_host(&self, authority: &str) -> bool {
        let authority = authority.to_ascii_lowercase();
        (authority == self.host && self.port == if self.https { 443 } else { 80 })
            || authority == format!("{}:{}", self.host, self.port)
    }

    pub(crate) fn matches_origin(&self, origin: &str) -> bool {
        origin.split_once("://").is_some_and(|(scheme, authority)| {
            scheme.eq_ignore_ascii_case(if self.https { "https" } else { "http" })
                && self.matches_host(authority)
        })
    }

    /// Returns the normalized origin string (`scheme://host[:port]`) without a trailing slash.
    pub fn origin_url(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        let default_port = if self.https { 443 } else { 80 };
        if self.port == default_port {
            format!("{scheme}://{}", self.host)
        } else {
            format!("{scheme}://{}:{}", self.host, self.port)
        }
    }
}

pub fn parse_api_public_url(value: &str) -> Result<ApiPublicUrl, DaemonError> {
    let invalid = || DaemonError::InvalidApiConfig("invalid public API origin".into());
    let (scheme, rest) = value.trim().split_once("://").ok_or_else(invalid)?;
    let https = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        _ => return Err(invalid()),
    };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (host, raw_port) = rest
        .split_once(':')
        .map_or((rest, None), |(h, p)| (h, Some(p)));
    let port = match raw_port {
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => Some(
            p.parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(invalid)?,
        ),
        Some(_) => return Err(invalid()),
        None => None,
    };
    let host = host.to_ascii_lowercase();
    let valid_host = !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'));
    if !valid_host {
        return Err(invalid());
    }
    Ok(ApiPublicUrl {
        https,
        host,
        port: port.unwrap_or(if https { 443 } else { 80 }),
    })
}

/// Local bearer token for authenticated write routes. Never rendered by `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiToken(String);

impl ApiToken {
    /// Validates and wraps a bearer token value.
    pub fn new(value: impl Into<String>) -> Result<Self, DaemonError> {
        let value = value.into();
        if value.is_empty() || value.len() > 512 {
            return Err(DaemonError::InvalidApiConfig(
                "API token must be between 1 and 512 bytes".to_string(),
            ));
        }
        if !value.bytes().all(|byte| byte > b' ' && byte < 0x7f) {
            return Err(DaemonError::InvalidApiConfig(
                "API token must contain only printable non-whitespace ASCII characters".to_string(),
            ));
        }
        Ok(Self(value))
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Resolves the local write API token from config, `TACET_DAEMON_API_TOKEN`,
/// or a generated owner-only token file. Returns an error if an existing file
/// is too permissive or malformed; never includes the token in errors.
pub fn resolve_api_token(config: &DaemonConfig) -> Result<ApiToken, DaemonError> {
    if let Some(token) = &config.api_token {
        return Ok(token.clone());
    }
    if let Ok(value) = std::env::var("TACET_DAEMON_API_TOKEN") {
        if !value.trim().is_empty() {
            return ApiToken::new(value);
        }
    }
    load_or_generate_token_file(&config.api_token_path)
}

fn load_or_generate_token_file(path: &Path) -> Result<ApiToken, DaemonError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.file_type().is_file() {
                return Err(DaemonError::InvalidApiConfig(
                    "API token path must be a regular file".to_string(),
                ));
            }
            #[cfg(unix)]
            if metadata.mode() & 0o077 != 0 {
                return Err(DaemonError::InvalidApiConfig(
                    "API token file must be owner-only (0600)".to_string(),
                ));
            }
            let content = fs::read_to_string(path).map_err(|err| {
                DaemonError::InvalidApiConfig(format!("could not read API token file: {err}"))
            })?;
            let trimmed = content.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                return Err(DaemonError::InvalidApiConfig(
                    "API token file is empty".to_string(),
                ));
            }
            return ApiToken::new(trimmed.to_string());
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(DaemonError::InvalidApiConfig(format!(
                "could not inspect API token file: {err}"
            )));
        }
    }

    let token = generate_token()?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
            #[cfg(unix)]
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    match options.open(path) {
        Ok(mut file) => {
            let write_result = (|| -> std::io::Result<()> {
                file.write_all(token.expose().as_bytes())?;
                file.write_all(b"\n")?;
                file.sync_all()?;
                #[cfg(unix)]
                fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
                Ok(())
            })();
            if let Err(err) = write_result {
                let _ = fs::remove_file(path);
                return Err(DaemonError::Io(err));
            }
            Ok(token)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            load_or_generate_token_file(path)
        }
        Err(err) => Err(DaemonError::Io(err)),
    }
}

fn generate_token() -> Result<ApiToken, DaemonError> {
    let token = crate::random::random_hex(32).map_err(|err| {
        DaemonError::InvalidApiConfig(format!("could not generate API token: {err}"))
    })?;
    ApiToken::new(token)
}

/// Paths, engine settings, retention and shutdown bounds for a [`crate::Daemon`].
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub socket_path: PathBuf,
    pub health_path: PathBuf,
    pub database_path: PathBuf,
    pub schedules_path: PathBuf,
    pub permissions_path: PathBuf,
    /// Optional directory of `*.json` agent profiles shown by the team view.
    pub agents_dir: PathBuf,
    /// Optional driver registry config used when resolving per-agent driver/model overrides.
    pub drivers_config_path: PathBuf,
    /// Root directory holding isolated per-agent browser profiles.
    pub browser_profiles_dir: PathBuf,
    /// Allow/deny network policy applied to browser navigation and downloads.
    pub browser_network_policy_path: PathBuf,
    /// Preferred browser engine backend (`auto`, `cdp`, or `simulated`).
    pub browser_backend_preference: crate::browser_cdp::BrowserBackendPreference,
    /// Shared workspace MCP config loaded for every turn.
    pub mcp_config_path: PathBuf,
    /// Isolated per-agent connector config directory managed by the daemon API.
    pub connectors_dir: PathBuf,
    /// Trigger rules/sources document exposed read-only by `/v1/triggers`.
    pub triggers_rules_path: PathBuf,
    /// Persisted trigger queue/audit state exposed read-only by `/v1/triggers`.
    pub triggers_state_path: PathBuf,
    /// Optional background trigger polling interval (`None` disables polling).
    pub triggers_poll_interval: Option<Duration>,
    pub engine_config: EngineConfig,
    pub retention_policy: RetentionPolicy,
    pub session_limits: SessionLimits,
    pub task_limits: TaskLimits,
    pub system_prompt: String,
    pub shutdown_grace: Duration,
    pub api_bind: SocketAddr,
    /// OS-native local IPC endpoint for the HTTP/JSON API (`api.sock` on Unix,
    /// user-scoped Named Pipe on Windows). Separate from `socket_path` used by
    /// the CLI control protocol.
    pub api_socket_path: PathBuf,
    pub api_event_queue_capacity: usize,
    pub api_sse_keepalive: Duration,
    pub api_token: Option<ApiToken>,
    pub api_token_path: PathBuf,
    /// Optional public origin allowed in `Host`/`Origin` (for example Tailscale Serve).
    pub api_public_url: Option<ApiPublicUrl>,
    pub api_max_active_turns: usize,
    pub api_max_task_processes: usize,
    pub api_task_timeout: Duration,
    /// Time-to-live for single-use panel pairing codes held in memory only.
    pub api_pairing_code_ttl: Duration,
    /// Maximum outstanding single-use pairing codes held at once.
    pub api_pairing_code_max_outstanding: usize,
    /// Sliding time-to-live for persisted panel session cookies.
    pub api_session_ttl: Duration,
    /// Bounded timeout for interactive approval of gated tools; `None` disables
    /// interactive approval (automation/tests).
    pub approval_timeout: Option<Duration>,
    pub task_cli_path: Option<PathBuf>,
    /// Optional merge executable invoked only by an explicit human PR
    /// validation request; it receives the PR number as its only argument.
    pub merge_command: Option<PathBuf>,
    /// Best-effort Telegram/Discord state notifications; disabled when empty.
    pub notifications: NotificationConfig,
    /// Optional active driver label (for example `opencode` or `api`) exposed read-only.
    pub active_driver: Option<String>,
    /// Optional active model label exposed read-only by the settings view.
    pub active_model: Option<String>,
    /// Stable reason code describing why `active_driver` was selected.
    pub active_driver_reason: Option<String>,
    /// Optional one-line effective configuration summary logged once the daemon
    /// has successfully bound its sockets and opened its store at startup.
    pub effective_config_summary: Option<String>,
    /// Recognized override variable names actually loaded from an env file.
    pub effective_config_env_file_overrides: Vec<String>,
}

impl DaemonConfig {
    /// Builds a config with default engine, retention, prompt and shutdown settings.
    pub fn new(
        socket_path: impl Into<PathBuf>,
        health_path: impl Into<PathBuf>,
        database_path: impl Into<PathBuf>,
    ) -> Self {
        let database_path = database_path.into();
        let api_socket_path = crate::ipc::default_api_ipc_path(&database_path);
        let api_token_path = database_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("api-token");
        Self {
            socket_path: socket_path.into(),
            health_path: health_path.into(),
            database_path,
            schedules_path: PathBuf::from(DEFAULT_SCHEDULES_PATH),
            permissions_path: PathBuf::from(DEFAULT_PERMISSIONS_PATH),
            agents_dir: PathBuf::from(DEFAULT_AGENTS_DIR),
            drivers_config_path: PathBuf::from(DEFAULT_DRIVERS_CONFIG_PATH),
            browser_profiles_dir: PathBuf::from(DEFAULT_BROWSER_PROFILES_DIR),
            browser_network_policy_path: PathBuf::from(DEFAULT_BROWSER_NETWORK_POLICY_PATH),
            browser_backend_preference: crate::browser_cdp::BrowserBackendPreference::Auto,
            mcp_config_path: PathBuf::from(DEFAULT_MCP_CONFIG_PATH),
            connectors_dir: PathBuf::from(DEFAULT_CONNECTORS_DIR),
            triggers_rules_path: PathBuf::from(DEFAULT_TRIGGERS_RULES_PATH),
            triggers_state_path: PathBuf::from(DEFAULT_TRIGGERS_STATE_PATH),
            triggers_poll_interval: None,
            engine_config: EngineConfig::default(),
            retention_policy: RetentionPolicy::default(),
            session_limits: SessionLimits::default(),
            task_limits: TaskLimits::default(),
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
            // Embedded/test configs default to an ephemeral loopback port so
            // parallel daemons never collide; the binary reads
            // TACET_DAEMON_API_BIND with the documented 127.0.0.1:7878 default.
            api_bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            api_socket_path,
            api_event_queue_capacity: DEFAULT_API_EVENT_QUEUE_CAPACITY,
            api_sse_keepalive: DEFAULT_API_SSE_KEEPALIVE,
            api_token: None,
            api_token_path,
            api_public_url: None,
            api_max_active_turns: DEFAULT_API_MAX_ACTIVE_TURNS,
            api_max_task_processes: DEFAULT_API_MAX_TASK_PROCESSES,
            api_task_timeout: DEFAULT_API_TASK_TIMEOUT,
            api_pairing_code_ttl: Duration::from_secs(DEFAULT_API_PAIRING_CODE_TTL_SECS),
            api_pairing_code_max_outstanding: DEFAULT_API_PAIRING_MAX_OUTSTANDING,
            api_session_ttl: Duration::from_secs(DEFAULT_API_SESSION_TTL_SECS),
            approval_timeout: Some(Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS)),
            task_cli_path: None,
            merge_command: None,
            notifications: NotificationConfig::default(),
            active_driver: None,
            active_model: None,
            active_driver_reason: None,
            effective_config_summary: None,
            effective_config_env_file_overrides: Vec::new(),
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

#[cfg(test)]
mod tests {
    use super::{
        parse_approval_timeout, parse_session_ttl_secs, TaskLimits, DEFAULT_API_SESSION_TTL_SECS,
        DEFAULT_APPROVAL_TIMEOUT_SECS, DEFAULT_SYSTEM_PROMPT, MAX_API_SESSION_TTL_SECS,
        MAX_APPROVAL_TIMEOUT_SECS,
    };
    use std::time::Duration;

    #[test]
    fn default_system_prompt_steers_early_write_and_budget_reservation() {
        assert!(DEFAULT_SYSTEM_PROMPT.contains("write_file"));
        assert!(DEFAULT_SYSTEM_PROMPT.contains("dès que la modification est claire"));
        assert!(DEFAULT_SYSTEM_PROMPT.contains("au lieu de relire"));
    }

    #[test]
    fn task_limits_default_includes_per_task_token_cap() {
        let limits = TaskLimits::default();
        assert_eq!(
            limits.max_tokens_per_task,
            tacet_store::DEFAULT_TASK_MAX_TOKENS_PER_TASK
        );
        assert!(limits.max_tokens_per_task > 0);
    }

    #[test]
    fn approval_timeout_env_is_bounded_and_zero_disables() {
        assert_eq!(
            parse_approval_timeout(None),
            Some(Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS))
        );
        assert_eq!(
            parse_approval_timeout(Some("")),
            Some(Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS))
        );
        assert_eq!(parse_approval_timeout(Some("0")), None);
        assert_eq!(
            parse_approval_timeout(Some("45")),
            Some(Duration::from_secs(45))
        );
        assert_eq!(
            parse_approval_timeout(Some("999999")),
            Some(Duration::from_secs(MAX_APPROVAL_TIMEOUT_SECS))
        );
        assert_eq!(
            parse_approval_timeout(Some("not-a-number")),
            Some(Duration::from_secs(DEFAULT_APPROVAL_TIMEOUT_SECS))
        );
    }

    #[test]
    fn session_ttl_env_defaults_to_thirty_days_and_caps_at_one_year() {
        assert_eq!(
            parse_session_ttl_secs(None),
            Duration::from_secs(DEFAULT_API_SESSION_TTL_SECS)
        );
        assert_eq!(
            parse_session_ttl_secs(Some("")),
            Duration::from_secs(DEFAULT_API_SESSION_TTL_SECS)
        );
        assert_eq!(
            parse_session_ttl_secs(Some("0")),
            Duration::from_secs(DEFAULT_API_SESSION_TTL_SECS)
        );
        assert_eq!(
            parse_session_ttl_secs(Some("not-a-number")),
            Duration::from_secs(DEFAULT_API_SESSION_TTL_SECS)
        );
        assert_eq!(
            parse_session_ttl_secs(Some("3600")),
            Duration::from_secs(3600)
        );
        assert_eq!(
            parse_session_ttl_secs(Some("999999999")),
            Duration::from_secs(MAX_API_SESSION_TTL_SECS)
        );
    }

    #[test]
    fn generate_token_uses_os_csprng_across_platforms() {
        let first =
            super::generate_token().expect("token generation must not depend on /dev/urandom");
        let second =
            super::generate_token().expect("token generation must not depend on /dev/urandom");
        assert_eq!(first.expose().len(), 64);
        assert!(first
            .expose()
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        assert_ne!(first.expose(), second.expose());
    }

    #[test]
    fn token_file_round_trips_across_restarts() {
        let dir =
            std::env::temp_dir().join(format!("tacet_token_file_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(".tacet").join("api-token");
        let created = super::load_or_generate_token_file(&path).expect("token file is created");
        let loaded =
            super::load_or_generate_token_file(&path).expect("token file reloads on startup");
        assert_eq!(created.expose(), loaded.expose());
        assert_eq!(created.expose().len(), 64);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
