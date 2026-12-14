//! Minimal Telegram Bot API client using long polling and plain-text replies.

use std::time::Duration;

use reqwest::Client;
use serde_json::{json, Value};

use crate::config::TelegramConfig;
use crate::error::TelegramError;

/// Failure of a single Telegram Bot API call. Never stores URLs or response text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiCallError {
    Network,
    Timeout,
    Http { status: u16 },
    RateLimited { retry_after: Option<Duration> },
    MalformedResponse,
}

impl ApiCallError {
    /// Only network/timeouts, 5xx, 429 and malformed responses are worth retrying.
    ///
    /// Non-429 4xx responses are permanent Telegram rejections and must not loop.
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
            Self::Network => "telegram_network_error",
            Self::Timeout => "telegram_timeout",
            Self::Http { .. } => "telegram_http_error",
            Self::RateLimited { .. } => "telegram_rate_limited",
            Self::MalformedResponse => "telegram_malformed_response",
        }
    }
}

pub(crate) struct TelegramApi {
    client: Client,
    base_url: String,
    token: String,
}

impl TelegramApi {
    pub(crate) fn new(config: &TelegramConfig) -> Result<Self, TelegramError> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| TelegramError::HttpClientBuildFailed)?;
        Ok(Self {
            client,
            base_url: config.api_base_url.clone(),
            token: config.token.clone(),
        })
    }

    /// Calls `getUpdates` once; the caller handles bounded retry and backoff.
    pub(crate) async fn get_updates(
        &self,
        offset: Option<i64>,
        poll_timeout: Duration,
    ) -> Result<Vec<Value>, ApiCallError> {
        let url = format!("{}/bot{}/getUpdates", self.base_url, self.token);
        let mut request = self
            .client
            .get(url)
            .query(&[
                ("timeout", poll_timeout.as_secs().to_string()),
                ("allowed_updates", "[\"message\"]".to_string()),
            ])
            .timeout(poll_timeout.saturating_add(Duration::from_secs(10)));
        if let Some(offset) = offset {
            request = request.query(&[("offset", offset.to_string())]);
        }
        let response = request.send().await.map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(|_| ApiCallError::Network)?;
        let value: Value =
            serde_json::from_slice(&body).map_err(|_| ApiCallError::MalformedResponse)?;
        let error_code = value
            .get("error_code")
            .and_then(Value::as_u64)
            .and_then(|code| u16::try_from(code).ok());
        if status == 429 || error_code == Some(429) {
            return Err(ApiCallError::RateLimited {
                retry_after: parse_retry_after(&value),
            });
        }
        if !(200..300).contains(&status) {
            return Err(ApiCallError::Http {
                status: error_code.unwrap_or(status),
            });
        }
        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(ApiCallError::MalformedResponse);
        }
        let updates = value
            .get("result")
            .and_then(Value::as_array)
            .ok_or(ApiCallError::MalformedResponse)?;
        Ok(updates.clone())
    }

    /// Sends one plain-text message to a chat.
    pub(crate) async fn send_message(&self, chat_id: i64, text: &str) -> Result<(), ApiCallError> {
        let url = format!("{}/bot{}/sendMessage", self.base_url, self.token);
        let response = self
            .client
            .post(url)
            .json(&json!({"chat_id": chat_id, "text": text}))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(|_| ApiCallError::Network)?;
        let value: Option<Value> = serde_json::from_slice(&body).ok();
        let error_code = value
            .as_ref()
            .and_then(|value| value.get("error_code"))
            .and_then(Value::as_u64)
            .and_then(|code| u16::try_from(code).ok());
        if status == 429 || error_code == Some(429) {
            return Err(ApiCallError::RateLimited {
                retry_after: value.as_ref().and_then(parse_retry_after),
            });
        }
        if !(200..300).contains(&status) {
            return Err(ApiCallError::Http {
                status: error_code.unwrap_or(status),
            });
        }
        let value = value.ok_or(ApiCallError::MalformedResponse)?;
        if value.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(())
        } else {
            Err(ApiCallError::MalformedResponse)
        }
    }
}

fn map_reqwest_error(err: reqwest::Error) -> ApiCallError {
    if err.is_timeout() {
        ApiCallError::Timeout
    } else {
        ApiCallError::Network
    }
}

fn parse_retry_after(value: &Value) -> Option<Duration> {
    value
        .pointer("/parameters/retry_after")
        .and_then(Value::as_u64)
        .map(Duration::from_secs)
}
