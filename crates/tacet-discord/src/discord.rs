//! Minimal Discord REST client: gateway discovery and plain-text replies.

use std::time::Duration;

use reqwest::Client;
use serde_json::{json, Value};

use crate::config::DiscordConfig;
use crate::error::DiscordError;

/// Failure of a single Discord REST call. Never stores URLs, headers or response text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordApiError {
    Network,
    Timeout,
    Http { status: u16 },
    RateLimited { retry_after: Option<Duration> },
    MalformedResponse,
}

impl DiscordApiError {
    /// Only network/timeouts, 5xx, 429 and malformed responses are worth retrying.
    ///
    /// Non-429 4xx responses are permanent Discord rejections and must not loop.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Network | Self::Timeout | Self::RateLimited { .. } | Self::MalformedResponse => {
                true
            }
            Self::Http { status } => *status >= 500,
        }
    }

    /// Stable, secret-free log code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Network => "discord_network_error",
            Self::Timeout => "discord_timeout",
            Self::Http { .. } => "discord_http_error",
            Self::RateLimited { .. } => "discord_rate_limited",
            Self::MalformedResponse => "discord_malformed_response",
        }
    }
}

#[derive(Clone)]
pub(crate) struct DiscordApi {
    client: Client,
    base_url: String,
    token: String,
}

impl DiscordApi {
    pub(crate) fn new(config: &DiscordConfig) -> Result<Self, DiscordError> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| DiscordError::HttpClientBuildFailed)?;
        Ok(Self {
            client,
            base_url: config.api_base_url.clone(),
            token: config.token.clone(),
        })
    }

    /// Fetches the gateway base URL from `GET /gateway/bot`.
    pub(crate) async fn discover_gateway_url(&self) -> Result<String, DiscordApiError> {
        let url = format!("{}/gateway/bot", self.base_url);
        let response = self
            .client
            .get(url)
            .header("Authorization", format!("Bot {}", self.token))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let retry_after_header = parse_retry_after_header(response.headers());
        let body = response
            .bytes()
            .await
            .map_err(|_| DiscordApiError::Network)?;
        if status == 429 {
            return Err(DiscordApiError::RateLimited {
                retry_after: parse_retry_after_body(&body).or(retry_after_header),
            });
        }
        if !(200..300).contains(&status) {
            return Err(DiscordApiError::Http { status });
        }
        let value: Value =
            serde_json::from_slice(&body).map_err(|_| DiscordApiError::MalformedResponse)?;
        let url = value
            .get("url")
            .and_then(Value::as_str)
            .filter(|value| value.starts_with("ws://") || value.starts_with("wss://"))
            .ok_or(DiscordApiError::MalformedResponse)?;
        Ok(url.trim_end_matches('/').to_string())
    }

    /// Posts one plain-text message to a channel, disabling all mention parsing.
    pub(crate) async fn send_message(
        &self,
        channel_id: &str,
        content: &str,
    ) -> Result<(), DiscordApiError> {
        let url = format!("{}/channels/{}/messages", self.base_url, channel_id);
        let response = self
            .client
            .post(url)
            .header("Authorization", format!("Bot {}", self.token))
            .json(&json!({
                "content": content,
                "allowed_mentions": {"parse": []},
            }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let retry_after_header = parse_retry_after_header(response.headers());
        let body = response
            .bytes()
            .await
            .map_err(|_| DiscordApiError::Network)?;
        if status == 429 {
            return Err(DiscordApiError::RateLimited {
                retry_after: parse_retry_after_body(&body).or(retry_after_header),
            });
        }
        if !(200..300).contains(&status) {
            return Err(DiscordApiError::Http { status });
        }
        Ok(())
    }
}

fn map_reqwest_error(err: reqwest::Error) -> DiscordApiError {
    if err.is_timeout() {
        DiscordApiError::Timeout
    } else {
        DiscordApiError::Network
    }
}

fn parse_retry_after_header(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<f64>().ok())
        .and_then(duration_from_secs)
}

fn parse_retry_after_body(body: &[u8]) -> Option<Duration> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let seconds = value.get("retry_after")?;
    let seconds = seconds
        .as_f64()
        .or_else(|| seconds.as_str().and_then(|s| s.parse::<f64>().ok()))?;
    duration_from_secs(seconds)
}

fn duration_from_secs(seconds: f64) -> Option<Duration> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    // Clamp far-future values to one hour before converting; retry logic caps further.
    let clamped = seconds.min(3600.0);
    Some(Duration::from_secs_f64(clamped))
}
