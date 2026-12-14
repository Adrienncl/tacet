//! Configuration loaded from environment variables, with secret-safe validation.

use std::collections::HashSet;
use std::env;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use crate::error::DiscordError;

/// Default Discord REST API base URL (version 10).
pub const DEFAULT_DISCORD_API_BASE_URL: &str = "https://discord.com/api/v10";
/// Default daemon Unix socket path.
pub const DEFAULT_DAEMON_SOCKET_PATH: &str = ".tacet/daemon.sock";
/// Default gateway state file, covered by the git-ignored `.tacet/` directory.
pub const DEFAULT_DISCORD_STATE_PATH: &str = ".tacet/discord-state.json";
/// Default initial retry backoff in milliseconds.
pub const DEFAULT_RETRY_BACKOFF_MS: u64 = 500;
/// Default bounded wait for the current turn during graceful shutdown.
pub const DEFAULT_SHUTDOWN_GRACE_SECS: u64 = 10;
/// Maximum accepted retry backoff and reconnect delay.
pub const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(30);
const MIN_BOT_TOKEN_LEN: usize = 8;

/// Validated gateway settings. The token is redacted from `Debug` output.
#[derive(Clone)]
pub struct DiscordConfig {
    pub token: String,
    pub allowed_user_ids: HashSet<u64>,
    pub daemon_socket_path: PathBuf,
    pub api_base_url: String,
    pub gateway_url: Option<String>,
    pub state_path: PathBuf,
    pub retry_backoff: Duration,
    pub shutdown_grace: Duration,
}

impl fmt::Debug for DiscordConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscordConfig")
            .field("token", &"<redacted>")
            .field("allowed_user_ids_count", &self.allowed_user_ids.len())
            .field("daemon_socket_path", &self.daemon_socket_path)
            .field("api_base_url", &"<redacted>")
            .field("gateway_url", &"<redacted>")
            .field("state_path", &self.state_path)
            .field("retry_backoff", &self.retry_backoff)
            .field("shutdown_grace", &self.shutdown_grace)
            .finish()
    }
}

impl DiscordConfig {
    /// Loads and validates all gateway environment variables.
    pub fn from_env() -> Result<Self, DiscordError> {
        let token = env::var("TACET_DISCORD_BOT_TOKEN").ok();
        let allowed = env::var("TACET_DISCORD_ALLOWED_USER_IDS").ok();
        let api_base_url = env::var("TACET_DISCORD_API_BASE_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_DISCORD_API_BASE_URL.to_string());
        let gateway_url = env::var("TACET_DISCORD_GATEWAY_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let daemon_socket_path = env_path("TACET_DAEMON_SOCKET", DEFAULT_DAEMON_SOCKET_PATH);
        let state_path = env_path("TACET_DISCORD_STATE_PATH", DEFAULT_DISCORD_STATE_PATH);

        let retry_backoff_ms = parse_env_u64(
            "TACET_DISCORD_RETRY_BACKOFF_MS",
            DEFAULT_RETRY_BACKOFF_MS,
            false,
            DiscordError::InvalidRetryBackoff,
        )?;
        let shutdown_grace_secs = parse_env_u64(
            "TACET_DISCORD_SHUTDOWN_GRACE_SECS",
            DEFAULT_SHUTDOWN_GRACE_SECS,
            false,
            DiscordError::InvalidShutdownGrace,
        )?;

        Self::from_raw(
            token.as_deref(),
            allowed.as_deref(),
            daemon_socket_path,
            api_base_url,
            gateway_url,
            state_path,
            Duration::from_millis(retry_backoff_ms),
            Duration::from_secs(shutdown_grace_secs),
        )
    }

    /// Builds a validated config from raw values; used by environment loading and tests.
    #[allow(clippy::too_many_arguments)]
    pub fn from_raw(
        token: Option<&str>,
        allowed_user_ids: Option<&str>,
        daemon_socket_path: PathBuf,
        api_base_url: String,
        gateway_url: Option<String>,
        state_path: PathBuf,
        retry_backoff: Duration,
        shutdown_grace: Duration,
    ) -> Result<Self, DiscordError> {
        let token = validate_token(token)?;
        let allowed_user_ids = parse_allowed_user_ids(allowed_user_ids)?;
        let api_base_url = validate_api_base_url(&api_base_url)?;
        let gateway_url = match gateway_url {
            Some(raw) => Some(validate_gateway_url(&raw)?),
            None => None,
        };
        if retry_backoff.is_zero() || retry_backoff > MAX_RETRY_BACKOFF {
            return Err(DiscordError::InvalidRetryBackoff);
        }
        if shutdown_grace.is_zero() {
            return Err(DiscordError::InvalidShutdownGrace);
        }
        Ok(Self {
            token,
            allowed_user_ids,
            daemon_socket_path,
            api_base_url,
            gateway_url,
            state_path,
            retry_backoff,
            shutdown_grace,
        })
    }
}

/// Rejects missing, placeholder or malformed Discord bot tokens.
pub fn validate_token(raw: Option<&str>) -> Result<String, DiscordError> {
    let token = raw.unwrap_or("").trim();
    if token.is_empty() {
        return Err(DiscordError::MissingBotToken);
    }
    let lower = token.to_ascii_lowercase();
    if lower.contains("your_discord_bot_token")
        || lower.contains("placeholder")
        || lower.contains("replace_me")
        || lower.contains("colle_ta")
    {
        return Err(DiscordError::PlaceholderBotToken);
    }
    if token.len() < MIN_BOT_TOKEN_LEN
        || token
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        || !token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(DiscordError::InvalidBotToken);
    }
    Ok(token.to_string())
}

/// Parses a required comma-separated list of positive numeric Discord user ids.
pub fn parse_allowed_user_ids(raw: Option<&str>) -> Result<HashSet<u64>, DiscordError> {
    let raw = raw.unwrap_or("").trim();
    if raw.is_empty() {
        return Err(DiscordError::MissingAllowedUserIds);
    }
    let mut ids = HashSet::new();
    for part in raw.split(',') {
        let item = part.trim();
        if item.is_empty() || !item.chars().all(|ch| ch.is_ascii_digit()) {
            return Err(DiscordError::InvalidAllowedUserIds);
        }
        let Ok(id) = item.parse::<u64>() else {
            return Err(DiscordError::InvalidAllowedUserIds);
        };
        if id == 0 {
            return Err(DiscordError::InvalidAllowedUserIds);
        }
        ids.insert(id);
    }
    if ids.is_empty() {
        return Err(DiscordError::MissingAllowedUserIds);
    }
    Ok(ids)
}

fn validate_api_base_url(raw: &str) -> Result<String, DiscordError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_whitespace)
        || !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
    {
        return Err(DiscordError::InvalidApiBaseUrl);
    }
    Ok(trimmed.to_string())
}

fn validate_gateway_url(raw: &str) -> Result<String, DiscordError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_whitespace)
        || !(trimmed.starts_with("ws://") || trimmed.starts_with("wss://"))
    {
        return Err(DiscordError::InvalidGatewayUrl);
    }
    Ok(trimmed.to_string())
}

fn parse_env_u64(
    name: &str,
    default: u64,
    allow_zero: bool,
    error: DiscordError,
) -> Result<u64, DiscordError> {
    match env::var(name) {
        Ok(value) => {
            let value = value.trim();
            let parsed = match value.parse::<u64>() {
                Ok(parsed) => parsed,
                Err(_) => return Err(error),
            };
            if !allow_zero && parsed == 0 {
                return Err(error);
            }
            Ok(parsed)
        }
        Err(_) => Ok(default),
    }
}

fn env_path(name: &str, default: &str) -> PathBuf {
    match env::var_os(name) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(default),
    }
}
