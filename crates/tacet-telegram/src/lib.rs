//! `tacet-telegram` — Telegram long-polling gateway for the local Tacet daemon.
//!
//! The gateway polls Telegram for allowed users' text messages, answers each
//! one with a short bounded read-only notice (plus a read-only daemon health
//! probe), persists the last handled update id atomically and shuts down
//! gracefully on SIGTERM/SIGINT. It never creates sessions, turns or tasks and
//! contains no engine, database or Telegram SDK dependency.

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
    DaemonClientError, DaemonHealthState, DEFAULT_DAEMON_HEALTH_TIMEOUT, MAX_DAEMON_RESPONSE_BYTES,
};
pub use error::TelegramError;
pub use gateway::{
    read_only_notice, TelegramGateway, MAX_READ_ONLY_NOTICE_UTF16_UNITS, READ_ONLY_NOTICE,
};
pub use message::{split_message, MAX_TELEGRAM_MESSAGE_UTF16_UNITS};
pub use state::TelegramState;
