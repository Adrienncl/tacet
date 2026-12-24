//! Best-effort Telegram and Discord state notifications for daemon events.
//!
//! Configuration comes from the environment. Invalid or partial platform
//! configuration disables the dispatcher as a whole with a safe log code;
//! tokens and request details are never logged or stored in errors.

use std::fmt;
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::Client;
use serde_json::{json, Value};

use crate::daemon::log_event;
use crate::protocol::EventRecord;

/// Default Telegram Bot API base URL.
pub const DEFAULT_TELEGRAM_API_BASE_URL: &str = "https://api.telegram.org";
/// Default Discord REST API base URL.
pub const DEFAULT_DISCORD_API_BASE_URL: &str = "https://discord.com/api/v10";
/// Default bounded timeout for one notification request attempt.
pub const DEFAULT_NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(5);
/// Safe log code emitted when no notification target is configured.
pub const NOTIFICATION_CONFIG_DISABLED_CODE: &str = "disabled";
/// Safe log code emitted when notification configuration is partial or invalid.
pub const NOTIFICATION_CONFIG_INVALID_CODE: &str = "invalid_config";

const MAX_TOKEN_BYTES: usize = 512;
const MAX_BASE_URL_BYTES: usize = 512;
const MAX_LABEL_CHARS: usize = 128;
const MAX_ERROR_CODE_CHARS: usize = 64;
const MAX_ACTOR_CHARS: usize = 32;
const MAX_URL_CHARS: usize = 512;
const MAX_TEXT_CHARS: usize = 1500;

/// Secret notification token that redacts itself in `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct NotificationToken(String);

impl NotificationToken {
    fn parse(raw: &str) -> Option<Self> {
        if raw.is_empty()
            || raw.len() > MAX_TOKEN_BYTES
            || !raw
                .bytes()
                .all(|byte| byte > b' ' && byte < 0x7f && !matches!(byte, b'/' | b'?' | b'#'))
        {
            return None;
        }
        Some(Self(raw.to_string()))
    }

    fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for NotificationToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Validated Telegram notification target configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramNotificationConfig {
    token: NotificationToken,
    chat_ids: Vec<i64>,
    api_base_url: String,
}

/// Validated Discord notification target configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordNotificationConfig {
    token: NotificationToken,
    channel_ids: Vec<i64>,
    api_base_url: String,
}

/// Environment-derived notification settings. Empty targets disable delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationConfig {
    pub telegram: Option<TelegramNotificationConfig>,
    pub discord: Option<DiscordNotificationConfig>,
    pub timeout: Duration,
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            telegram: None,
            discord: None,
            timeout: DEFAULT_NOTIFICATION_TIMEOUT,
        }
    }
}

impl NotificationConfig {
    /// Returns true when neither Telegram nor Discord has a target configured.
    pub fn is_disabled(&self) -> bool {
        self.telegram.is_none() && self.discord.is_none()
    }

    /// Resolves configuration from an environment-style name lookup.
    pub fn from_lookup<F>(lookup: F) -> (Self, NotificationConfigStatus)
    where
        F: Fn(&str) -> Option<String>,
    {
        resolve_notification_config(lookup)
    }

    /// Resolves configuration from the process environment.
    pub fn from_env() -> (Self, NotificationConfigStatus) {
        resolve_notification_config(|name| std::env::var(name).ok())
    }
}

/// Outcome of reading notification configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationConfigStatus {
    Disabled,
    Configured,
    Invalid,
}

impl NotificationConfigStatus {
    /// Safe log code for startup logs, or `None` when targets are configured.
    pub fn log_code(self) -> Option<&'static str> {
        match self {
            Self::Configured => None,
            Self::Disabled => Some(NOTIFICATION_CONFIG_DISABLED_CODE),
            Self::Invalid => Some(NOTIFICATION_CONFIG_INVALID_CODE),
        }
    }
}

/// Parses notification environment variables. Any partial or invalid platform
/// configuration rejects the whole configuration so no request can be issued.
pub fn resolve_notification_config<F>(lookup: F) -> (NotificationConfig, NotificationConfigStatus)
where
    F: Fn(&str) -> Option<String>,
{
    let read = |name: &str| {
        lookup(name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let telegram = match parse_telegram(&read) {
        Ok(value) => value,
        Err(()) => {
            return (
                NotificationConfig::default(),
                NotificationConfigStatus::Invalid,
            )
        }
    };
    let discord = match parse_discord(&read) {
        Ok(value) => value,
        Err(()) => {
            return (
                NotificationConfig::default(),
                NotificationConfigStatus::Invalid,
            )
        }
    };
    if telegram.is_none() && discord.is_none() {
        return (
            NotificationConfig::default(),
            NotificationConfigStatus::Disabled,
        );
    }
    (
        NotificationConfig {
            telegram,
            discord,
            timeout: DEFAULT_NOTIFICATION_TIMEOUT,
        },
        NotificationConfigStatus::Configured,
    )
}

fn parse_telegram(
    read: &impl Fn(&str) -> Option<String>,
) -> Result<Option<TelegramNotificationConfig>, ()> {
    let token = read("TACET_TELEGRAM_BOT_TOKEN");
    let chat_ids = read("TACET_TELEGRAM_NOTIFY_CHAT_IDS");
    if token.is_none() && chat_ids.is_none() {
        return Ok(None);
    }
    let token = NotificationToken::parse(&token.ok_or(())?).ok_or(())?;
    let chat_ids = parse_positive_ids(&chat_ids.ok_or(())?).ok_or(())?;
    let api_base_url = parse_base_url(
        read("TACET_TELEGRAM_API_BASE_URL"),
        DEFAULT_TELEGRAM_API_BASE_URL,
    )
    .ok_or(())?;
    Ok(Some(TelegramNotificationConfig {
        token,
        chat_ids,
        api_base_url,
    }))
}

fn parse_discord(
    read: &impl Fn(&str) -> Option<String>,
) -> Result<Option<DiscordNotificationConfig>, ()> {
    let token = read("TACET_DISCORD_BOT_TOKEN");
    let channel_ids = read("TACET_DISCORD_NOTIFY_CHANNEL_IDS");
    if token.is_none() && channel_ids.is_none() {
        return Ok(None);
    }
    let token = NotificationToken::parse(&token.ok_or(())?).ok_or(())?;
    let channel_ids = parse_positive_ids(&channel_ids.ok_or(())?).ok_or(())?;
    let api_base_url = parse_base_url(
        read("TACET_DISCORD_API_BASE_URL"),
        DEFAULT_DISCORD_API_BASE_URL,
    )
    .ok_or(())?;
    Ok(Some(DiscordNotificationConfig {
        token,
        channel_ids,
        api_base_url,
    }))
}

fn parse_positive_ids(raw: &str) -> Option<Vec<i64>> {
    let mut ids = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let id = part.parse::<i64>().ok().filter(|&id| id > 0)?;
        ids.push(id);
    }
    if ids.is_empty() {
        None
    } else {
        Some(ids)
    }
}

fn parse_base_url(raw: Option<String>, default: &str) -> Option<String> {
    let value = raw.unwrap_or_else(|| default.to_string());
    let value = value.trim().trim_end_matches('/').to_string();
    if value.is_empty() || value.len() > MAX_BASE_URL_BYTES {
        return None;
    }
    if value
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let url = reqwest::Url::parse(&value).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(value)
}

fn sanitize_label(value: &str, max_chars: usize) -> String {
    if value.is_empty()
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':'))
    {
        return "unknown".to_string();
    }
    value.chars().take(max_chars).collect()
}

fn sanitize_error_code(value: Option<&str>) -> String {
    value
        .map(|code| sanitize_label(code, MAX_ERROR_CODE_CHARS))
        .unwrap_or_else(|| "unknown".to_string())
}

fn sanitize_display_name(value: &str, fallback: &str, max_chars: usize) -> String {
    let redacted = tacet_core::redact::redact_secrets(value);
    let cleaned: String = redacted
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

fn sanitize_pr_url(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_CHARS {
        return None;
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let url = reqwest::Url::parse(trimmed).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn bound_text(text: String) -> String {
    if text.chars().count() <= MAX_TEXT_CHARS {
        text
    } else {
        text.chars().take(MAX_TEXT_CHARS).collect()
    }
}

/// Builds the bounded plain-text notification for an event, if it is one of
/// the task, safety or scheduler states that should notify humans.
pub fn notification_text(event: &EventRecord, task_report: Option<&Value>) -> Option<String> {
    let text = match event {
        EventRecord::TaskStatusChanged {
            task_id,
            status,
            error_code,
        } => {
            let task = sanitize_label(task_id, MAX_LABEL_CHARS);
            match status.as_str() {
                "success" => {
                    let pr_url = task_report
                        .and_then(|report| report.pointer("/pr/url"))
                        .and_then(Value::as_str)
                        .and_then(sanitize_pr_url);
                    match pr_url {
                        Some(url) => {
                            format!("Task {task} succeeded: PR ready to validate {url}")
                        }
                        None => format!("Task {task} succeeded"),
                    }
                }
                "failed" => format!(
                    "Task {task} failed: {}",
                    sanitize_error_code(error_code.as_deref())
                ),
                "interrupted" => format!(
                    "Task {task} interrupted: {}",
                    sanitize_error_code(error_code.as_deref())
                ),
                _ => return None,
            }
        }
        EventRecord::EmergencyStopChanged { stopped, actor, .. } => {
            let actor = sanitize_label(actor, MAX_ACTOR_CHARS);
            if *stopped {
                format!("Emergency stop activated (actor: {actor})")
            } else {
                format!("Emergency stop reset (actor: {actor})")
            }
        }
        EventRecord::SchedulerRunFinished {
            job_id,
            outcome,
            error_code,
            ..
        } if outcome == "failed" => format!(
            "Scheduled job {} failed: {}",
            sanitize_label(job_id, MAX_LABEL_CHARS),
            sanitize_error_code(error_code.as_deref())
        ),
        EventRecord::ToolApprovalRequested {
            tool_name,
            created_at,
            expires_at,
            ..
        } => {
            // Never include raw tool arguments or approval payloads in notifications.
            let tool = sanitize_label(tool_name, MAX_LABEL_CHARS);
            let ttl_secs = expires_at.saturating_sub(*created_at);
            if ttl_secs > 0 {
                format!("Approval required for tool {tool} (expires in {ttl_secs}s)")
            } else {
                format!("Approval required for tool {tool}")
            }
        }
        EventRecord::RoutineRunFinished {
            routine_id,
            routine_name,
            status,
            error_code,
            ..
        } => {
            let safe_id = sanitize_label(routine_id, MAX_LABEL_CHARS);
            let label = sanitize_display_name(routine_name, &safe_id, MAX_LABEL_CHARS);
            match status.as_str() {
                "success" => format!("Routine {label} succeeded"),
                "denied" => format!(
                    "Routine {label} denied: {}",
                    sanitize_error_code(error_code.as_deref())
                ),
                other => format!(
                    "Routine {label} {}: {}",
                    sanitize_label(other, MAX_ACTOR_CHARS),
                    sanitize_error_code(error_code.as_deref())
                ),
            }
        }
        _ => return None,
    };
    Some(bound_text(text))
}

/// Dispatches notifications with single best-effort attempts and short timeouts.
pub struct NotificationDispatcher {
    config: NotificationConfig,
    client: Client,
}

impl fmt::Debug for NotificationDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotificationDispatcher")
            .field("config", &self.config)
            .finish()
    }
}

impl NotificationDispatcher {
    /// Builds a dispatcher. A disabled configuration still succeeds and sends nothing.
    pub fn new(config: NotificationConfig) -> Result<Self, &'static str> {
        let timeout = if config.timeout.is_zero() {
            return Err("invalid_timeout");
        } else {
            config.timeout
        };
        let client = Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout)
            .redirect(Policy::none())
            .build()
            .map_err(|_| "client_build_failed")?;
        Ok(Self { config, client })
    }

    /// True when at least one target is configured.
    pub fn is_enabled(&self) -> bool {
        !self.config.is_disabled()
    }

    /// Sends one notification for a qualifying event to every configured target.
    pub async fn notify_event(&self, event: &EventRecord, task_report: Option<&Value>) {
        if self.config.is_disabled() {
            return;
        }
        let Some(text) = notification_text(event, task_report) else {
            return;
        };
        if let Some(telegram) = &self.config.telegram {
            for chat_id in &telegram.chat_ids {
                if let Err(code) = self.send_telegram(telegram, *chat_id, &text).await {
                    log_failure("telegram", code);
                }
            }
        }
        if let Some(discord) = &self.config.discord {
            for channel_id in &discord.channel_ids {
                if let Err(code) = self.send_discord(discord, *channel_id, &text).await {
                    log_failure("discord", code);
                }
            }
        }
    }

    async fn send_telegram(
        &self,
        target: &TelegramNotificationConfig,
        chat_id: i64,
        text: &str,
    ) -> Result<(), &'static str> {
        let url = format!(
            "{}/bot{}/sendMessage",
            target.api_base_url,
            target.token.expose()
        );
        let request = self
            .client
            .post(url)
            .json(&json!({"chat_id": chat_id, "text": text}));
        self.execute(request).await
    }

    async fn send_discord(
        &self,
        target: &DiscordNotificationConfig,
        channel_id: i64,
        text: &str,
    ) -> Result<(), &'static str> {
        let url = format!("{}/channels/{}/messages", target.api_base_url, channel_id);
        let request = self
            .client
            .post(url)
            .header("Authorization", format!("Bot {}", target.token.expose()))
            .json(&json!({"content": text}));
        self.execute(request).await
    }

    async fn execute(&self, request: reqwest::RequestBuilder) -> Result<(), &'static str> {
        match tokio::time::timeout(self.config.timeout, request.send()).await {
            Err(_) => Err("timeout"),
            Ok(Err(err)) if err.is_timeout() => Err("timeout"),
            Ok(Err(_)) => Err("network_error"),
            Ok(Ok(response)) => {
                if response.status().is_success() {
                    Ok(())
                } else {
                    Err("http_error")
                }
            }
        }
    }
}

fn log_failure(provider: &str, code: &str) {
    log_event(
        "warn",
        "notification_failed",
        json!({"provider": provider, "code": code}),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(values: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            values
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        }
    }

    #[test]
    fn token_is_redacted_in_debug_output() {
        let token = NotificationToken::parse("synthetic-secret-token").unwrap();
        let rendered = format!("{token:?}");
        assert_eq!(rendered, "[redacted]");
        assert!(!rendered.contains("synthetic-secret-token"));
    }

    #[test]
    fn config_validation_rejects_partial_and_invalid_values() {
        let (config, status) = resolve_notification_config(lookup(&[]));
        assert_eq!(status, NotificationConfigStatus::Disabled);
        assert!(config.is_disabled());

        let (config, status) =
            resolve_notification_config(lookup(&[("TACET_TELEGRAM_BOT_TOKEN", "synthetic-token")]));
        assert_eq!(status, NotificationConfigStatus::Invalid);
        assert!(config.is_disabled());

        let (config, status) = resolve_notification_config(lookup(&[
            ("TACET_TELEGRAM_BOT_TOKEN", "synthetic-token"),
            ("TACET_TELEGRAM_NOTIFY_CHAT_IDS", "1,0"),
        ]));
        assert_eq!(status, NotificationConfigStatus::Invalid);
        assert!(config.is_disabled());

        let (config, status) = resolve_notification_config(lookup(&[
            ("TACET_DISCORD_BOT_TOKEN", "synthetic-token"),
            ("TACET_DISCORD_NOTIFY_CHANNEL_IDS", "10"),
            ("TACET_DISCORD_API_BASE_URL", "ftp://example.invalid"),
        ]));
        assert_eq!(status, NotificationConfigStatus::Invalid);
        assert!(config.is_disabled());

        let (config, status) = resolve_notification_config(lookup(&[
            (
                "TACET_TELEGRAM_BOT_TOKEN",
                "synthetic-secret-telegram-token",
            ),
            ("TACET_TELEGRAM_NOTIFY_CHAT_IDS", "1001, 1002"),
            ("TACET_TELEGRAM_API_BASE_URL", "http://127.0.0.1:9999/"),
        ]));
        assert_eq!(status, NotificationConfigStatus::Configured);
        let telegram = config.telegram.as_ref().expect("valid telegram target");
        assert_eq!(telegram.chat_ids, vec![1001, 1002]);
        assert_eq!(telegram.api_base_url, "http://127.0.0.1:9999");
        assert!(!format!("{config:?}").contains("synthetic-secret-telegram-token"));
        assert_eq!(config.timeout, DEFAULT_NOTIFICATION_TIMEOUT);
    }

    #[test]
    fn message_builder_covers_success_failure_emergency_and_scheduler() {
        let success = EventRecord::TaskStatusChanged {
            task_id: "task-1".to_string(),
            status: "success".to_string(),
            error_code: None,
        };
        let report = json!({"pr": {"url": "https://github.com/example/repo/pull/42"}});
        assert_eq!(
            notification_text(&success, Some(&report)).as_deref(),
            Some("Task task-1 succeeded: PR ready to validate https://github.com/example/repo/pull/42")
        );

        let quota = EventRecord::TaskStatusChanged {
            task_id: "task-2".to_string(),
            status: "failed".to_string(),
            error_code: Some("quota_exhausted".to_string()),
        };
        assert_eq!(
            notification_text(&quota, None).as_deref(),
            Some("Task task-2 failed: quota_exhausted")
        );

        let stop = EventRecord::EmergencyStopChanged {
            stopped: true,
            stopped_at: Some(1),
            actor: "ui".to_string(),
        };
        assert_eq!(
            notification_text(&stop, None).as_deref(),
            Some("Emergency stop activated (actor: ui)")
        );

        let scheduler = EventRecord::SchedulerRunFinished {
            job_id: "nightly".to_string(),
            outcome: "failed".to_string(),
            tokens: 0,
            error_code: Some("task_budget_exceeded".to_string()),
            next_run_at: 0,
        };
        assert_eq!(
            notification_text(&scheduler, None).as_deref(),
            Some("Scheduled job nightly failed: task_budget_exceeded")
        );
    }

    #[test]
    fn message_builder_covers_approval_and_routine_without_leaking_secrets() {
        let secret = "sk-synthetic-super-secret-value-1234567890";
        let approval = EventRecord::ToolApprovalRequested {
            approval_id: "apr-1".to_string(),
            tool_name: "run_shell".to_string(),
            arguments_json: format!(r#"{{"command":"curl -H Authorization:{secret}"}}"#),
            created_at: 100,
            expires_at: 220,
        };
        let rendered = notification_text(&approval, None).expect("approval notification");
        assert_eq!(
            rendered,
            "Approval required for tool run_shell (expires in 120s)"
        );
        assert!(!rendered.contains(secret));
        assert!(!rendered.contains("curl"));

        let approval_no_ttl = EventRecord::ToolApprovalRequested {
            approval_id: "apr-2".to_string(),
            tool_name: "write_file".to_string(),
            arguments_json: r#"{"content":"hidden"}"#.to_string(),
            created_at: 200,
            expires_at: 200,
        };
        assert_eq!(
            notification_text(&approval_no_ttl, None).as_deref(),
            Some("Approval required for tool write_file")
        );

        let routine_ok = EventRecord::RoutineRunFinished {
            routine_id: "rtn-1".to_string(),
            routine_name: "Morning digest".to_string(),
            run_id: "run-1".to_string(),
            status: "success".to_string(),
            error_code: None,
        };
        assert_eq!(
            notification_text(&routine_ok, None).as_deref(),
            Some("Routine Morning digest succeeded")
        );

        let routine_denied = EventRecord::RoutineRunFinished {
            routine_id: "rtn-2".to_string(),
            routine_name: format!("Sync {secret}"),
            run_id: "run-2".to_string(),
            status: "denied".to_string(),
            error_code: Some("approval_expired".to_string()),
        };
        let rendered_denied =
            notification_text(&routine_denied, None).expect("denied routine notification");
        assert!(rendered_denied.contains("denied: approval_expired"));
        assert!(!rendered_denied.contains(secret));

        let routine_failed = EventRecord::RoutineRunFinished {
            routine_id: "rtn-3".to_string(),
            routine_name: "".to_string(),
            run_id: "run-3".to_string(),
            status: "failed".to_string(),
            error_code: Some("emergency_stop_active".to_string()),
        };
        assert_eq!(
            notification_text(&routine_failed, None).as_deref(),
            Some("Routine rtn-3 failed: emergency_stop_active")
        );
    }
}
