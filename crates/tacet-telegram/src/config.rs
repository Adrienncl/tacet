//! Configuration loaded from environment variables, with secret-safe validation.

use std::collections::HashSet;
use std::env;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use crate::error::TelegramError;

/// Default Telegram Bot API base URL.
pub const DEFAULT_TELEGRAM_API_BASE_URL: &str = "https://api.telegram.org";
/// Default daemon Unix socket path.
pub const DEFAULT_DAEMON_SOCKET_PATH: &str = ".tacet/daemon.sock";
/// Default gateway state file, covered by the git-ignored `.tacet/` directory.
pub const DEFAULT_TELEGRAM_STATE_PATH: &str = ".tacet/telegram-state.json";
/// Default Telegram long-polling timeout in seconds.
pub const DEFAULT_POLL_TIMEOUT_SECS: u64 = 30;
/// Default initial retry backoff in milliseconds.
pub const DEFAULT_RETRY_BACKOFF_MS: u64 = 500;
/// Default bounded wait for the current update during graceful shutdown.
pub const DEFAULT_SHUTDOWN_GRACE_SECS: u64 = 10;
/// Maximum accepted initial retry backoff.
pub const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(30);
const MIN_BOT_TOKEN_SECRET_LEN: usize = 8;

/// Validated gateway settings. The token is redacted from `Debug` output.
#[derive(Clone)]
pub struct TelegramConfig {
    pub token: String,
    pub allowed_user_ids: HashSet<i64>,
    pub daemon_socket_path: PathBuf,
    pub api_base_url: String,
    pub state_path: PathBuf,
    pub poll_timeout: Duration,
    pub retry_backoff: Duration,
    pub shutdown_grace: Duration,
}

impl fmt::Debug for TelegramConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TelegramConfig")
            .field("token", &"<redacted>")
            .field("allowed_user_ids_count", &self.allowed_user_ids.len())
            .field("daemon_socket_path", &self.daemon_socket_path)
            .field("api_base_url", &"<redacted>")
            .field("state_path", &self.state_path)
            .field("poll_timeout", &self.poll_timeout)
            .field("retry_backoff", &self.retry_backoff)
            .field("shutdown_grace", &self.shutdown_grace)
            .finish()
    }
}

impl TelegramConfig {
    /// Loads and validates all gateway environment variables.
    pub fn from_env() -> Result<Self, TelegramError> {
        let token = env::var("TACET_TELEGRAM_BOT_TOKEN").ok();
        let allowed = env::var("TACET_TELEGRAM_ALLOWED_USER_IDS").ok();
        let api_base_url = env::var("TACET_TELEGRAM_API_BASE_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_TELEGRAM_API_BASE_URL.to_string());
        let daemon_socket_path = env_path("TACET_DAEMON_SOCKET", DEFAULT_DAEMON_SOCKET_PATH);
        let state_path = env_path("TACET_TELEGRAM_STATE_PATH", DEFAULT_TELEGRAM_STATE_PATH);

        let poll_timeout_secs = parse_env_u64(
            "TACET_TELEGRAM_POLL_TIMEOUT_SECS",
            DEFAULT_POLL_TIMEOUT_SECS,
            true,
            TelegramError::InvalidPollTimeout,
        )?;
        let retry_backoff_ms = parse_env_u64(
            "TACET_TELEGRAM_RETRY_BACKOFF_MS",
            DEFAULT_RETRY_BACKOFF_MS,
            false,
            TelegramError::InvalidRetryBackoff,
        )?;
        let shutdown_grace_secs = parse_env_u64(
            "TACET_TELEGRAM_SHUTDOWN_GRACE_SECS",
            DEFAULT_SHUTDOWN_GRACE_SECS,
            false,
            TelegramError::InvalidShutdownGrace,
        )?;

        Self::from_raw(
            token.as_deref(),
            allowed.as_deref(),
            daemon_socket_path,
            api_base_url,
            state_path,
            Duration::from_secs(poll_timeout_secs),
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
        state_path: PathBuf,
        poll_timeout: Duration,
        retry_backoff: Duration,
        shutdown_grace: Duration,
    ) -> Result<Self, TelegramError> {
        let token = validate_token(token)?;
        let allowed_user_ids = parse_allowed_user_ids(allowed_user_ids)?;
        let api_base_url = validate_api_base_url(&api_base_url)?;
        if retry_backoff.is_zero() || retry_backoff > MAX_RETRY_BACKOFF {
            return Err(TelegramError::InvalidRetryBackoff);
        }
        if shutdown_grace.is_zero() {
            return Err(TelegramError::InvalidShutdownGrace);
        }
        Ok(Self {
            token,
            allowed_user_ids,
            daemon_socket_path,
            api_base_url,
            state_path,
            poll_timeout,
            retry_backoff,
            shutdown_grace,
        })
    }
}

/// Rejects missing, placeholder or malformed Telegram bot tokens.
pub fn validate_token(raw: Option<&str>) -> Result<String, TelegramError> {
    let token = raw.unwrap_or("").trim();
    if token.is_empty() {
        return Err(TelegramError::MissingBotToken);
    }
    let lower = token.to_ascii_lowercase();
    if lower.contains("your_telegram_bot_token")
        || lower.contains("placeholder")
        || lower.contains("replace_me")
        || lower.contains("colle_ta")
    {
        return Err(TelegramError::PlaceholderBotToken);
    }
    let Some((bot_id, secret)) = token.split_once(':') else {
        return Err(TelegramError::InvalidBotToken);
    };
    if bot_id.is_empty()
        || !bot_id.chars().all(|ch| ch.is_ascii_digit())
        || secret.len() < MIN_BOT_TOKEN_SECRET_LEN
        || !secret
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(TelegramError::InvalidBotToken);
    }
    Ok(token.to_string())
}

/// Parses a required comma-separated list of positive numeric Telegram user ids.
pub fn parse_allowed_user_ids(raw: Option<&str>) -> Result<HashSet<i64>, TelegramError> {
    let raw = raw.unwrap_or("").trim();
    if raw.is_empty() {
        return Err(TelegramError::MissingAllowedUserIds);
    }
    let mut ids = HashSet::new();
    for part in raw.split(',') {
        let item = part.trim();
        if item.is_empty() {
            return Err(TelegramError::InvalidAllowedUserIds);
        }
        let Ok(id) = item.parse::<i64>() else {
            return Err(TelegramError::InvalidAllowedUserIds);
        };
        if id <= 0 {
            return Err(TelegramError::InvalidAllowedUserIds);
        }
        ids.insert(id);
    }
    if ids.is_empty() {
        return Err(TelegramError::MissingAllowedUserIds);
    }
    Ok(ids)
}

fn validate_api_base_url(raw: &str) -> Result<String, TelegramError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_whitespace)
        || !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
    {
        return Err(TelegramError::InvalidApiBaseUrl);
    }
    Ok(trimmed.to_string())
}

fn parse_env_u64(
    name: &str,
    default: u64,
    allow_zero: bool,
    error: TelegramError,
) -> Result<u64, TelegramError> {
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
