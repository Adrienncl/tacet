//! `tacet-discord` — Discord Gateway gateway for the local Tacet daemon.
//!
//! The gateway connects to the Discord Gateway over WebSocket v10, forwards
//! allowlisted users' plain-text messages as `turn` requests over the daemon
//! Unix socket, posts replies through Discord REST, persists handled message
//! ids atomically and shuts down gracefully on SIGTERM/SIGINT. It contains no
//! engine, database or Discord SDK dependency.

mod config;
mod daemon_client;
mod discord;
mod error;
mod gateway;
mod message;
mod state;

pub use config::{
    parse_allowed_user_ids, validate_token, DiscordConfig, DEFAULT_DAEMON_SOCKET_PATH,
    DEFAULT_DISCORD_API_BASE_URL, DEFAULT_DISCORD_STATE_PATH, DEFAULT_RETRY_BACKOFF_MS,
    DEFAULT_SHUTDOWN_GRACE_SECS, MAX_RETRY_BACKOFF,
};
pub use daemon_client::{
    DaemonClientError, DaemonOutcome, DEFAULT_DAEMON_TURN_TIMEOUT, MAX_DAEMON_RESPONSE_BYTES,
};
pub use discord::DiscordApiError;
pub use error::DiscordError;
pub use gateway::{
    safe_error_message, session_id_for_channel, DiscordGateway, DISCORD_INTENTS,
    GENERIC_FAILURE_NOTICE,
};
pub use message::{split_message, MAX_DISCORD_MESSAGE_UTF16_UNITS};
pub use state::{DiscordState, MAX_STATE_CHANNELS, MAX_STATE_MESSAGES_PER_CHANNEL};
