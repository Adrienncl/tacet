//! `tacet-telegram` — Telegram long-polling gateway for the local Tacet daemon.
//!
//! The gateway polls Telegram for allowed users' text messages, forwards each
//! message as a `turn` request over the daemon Unix socket, persists the last
//! handled update id atomically and shuts down gracefully on SIGTERM/SIGINT.
//! It contains no engine, database or Telegram SDK dependency.

mod config;
mod daemon_client;
mod error;
mod gateway;
mod message;
mod state;
mod telegram;

pub use config::{
    parse_allowed_user_ids, validate_token, TelegramConfig, DEFAULT_DAEMON_SOCKET_PATH,
    DEFAULT_POLL_TIMEOUT_SECS, DEFAULT_RETRY_BACKOFF_MS, DEFAULT_SHUTDOWN_GRACE_SECS,
    DEFAULT_TELEGRAM_API_BASE_URL, DEFAULT_TELEGRAM_STATE_PATH,
};
pub use daemon_client::{
    DaemonClientError, DaemonOutcome, DEFAULT_DAEMON_TURN_TIMEOUT, MAX_DAEMON_RESPONSE_BYTES,
};
pub use error::TelegramError;
pub use gateway::{safe_error_message, TelegramGateway, GENERIC_FAILURE_NOTICE};
pub use message::{split_message, MAX_TELEGRAM_MESSAGE_UTF16_UNITS};
pub use state::TelegramState;
