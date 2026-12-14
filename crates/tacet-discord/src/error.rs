//! Error codes returned by the Discord gateway.

use std::fmt;

/// Errors that stop the gateway. Variants never carry tokens, URLs or prompts.
#[derive(Debug)]
pub enum DiscordError {
    MissingBotToken,
    PlaceholderBotToken,
    InvalidBotToken,
    MissingAllowedUserIds,
    InvalidAllowedUserIds,
    InvalidApiBaseUrl,
    InvalidGatewayUrl,
    InvalidRetryBackoff,
    InvalidShutdownGrace,
    StateReadFailed,
    InvalidState,
    StateWriteFailed,
    HttpClientBuildFailed,
    SignalSetupFailed,
    ShutdownForced,
    ShutdownTimedOut,
    WorkerFailed,
}

impl DiscordError {
    /// Stable, secret-free code suitable for structured logs.
    pub fn code(&self) -> &'static str {
        match self {
            Self::MissingBotToken => "missing_bot_token",
            Self::PlaceholderBotToken => "placeholder_bot_token",
            Self::InvalidBotToken => "invalid_bot_token",
            Self::MissingAllowedUserIds => "missing_allowed_user_ids",
            Self::InvalidAllowedUserIds => "invalid_allowed_user_ids",
            Self::InvalidApiBaseUrl => "invalid_api_base_url",
            Self::InvalidGatewayUrl => "invalid_gateway_url",
            Self::InvalidRetryBackoff => "invalid_retry_backoff",
            Self::InvalidShutdownGrace => "invalid_shutdown_grace",
            Self::StateReadFailed => "state_read_failed",
            Self::InvalidState => "invalid_state",
            Self::StateWriteFailed => "state_write_failed",
            Self::HttpClientBuildFailed => "http_client_error",
            Self::SignalSetupFailed => "signal_setup_failed",
            Self::ShutdownForced => "shutdown_forced",
            Self::ShutdownTimedOut => "shutdown_grace_expired",
            Self::WorkerFailed => "worker_failed",
        }
    }
}

impl fmt::Display for DiscordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for DiscordError {}
