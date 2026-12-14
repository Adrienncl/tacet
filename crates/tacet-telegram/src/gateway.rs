//! Polling loop, allowlist filtering, daemon turn forwarding and graceful shutdown.

use std::future::Future;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::watch;

use crate::config::TelegramConfig;
use crate::daemon_client::{self, DaemonClientError, DaemonOutcome, DEFAULT_DAEMON_TURN_TIMEOUT};
use crate::error::TelegramError;
use crate::message::{split_message, MAX_TELEGRAM_MESSAGE_UTF16_UNITS};
use crate::state::TelegramState;
use crate::telegram::{ApiCallError, TelegramApi};

const MAX_SEND_ATTEMPTS: u32 = 4;
const EMPTY_POLL_DELAY: Duration = Duration::from_millis(50);

/// Safe user-facing notice when the daemon socket, framing or response is invalid.
pub const GENERIC_FAILURE_NOTICE: &str =
    "Tacet is temporarily unavailable. Please try again later.";

/// Maps a structured daemon error code to a short, user-safe message.
pub fn safe_error_message(code: &str) -> &'static str {
    match code {
        "session_limit_exceeded" => {
            "Daily limit reached for this session. Please try again tomorrow (UTC)."
        }
        "shutting_down" => "Tacet is shutting down. Please retry shortly.",
        "provider_error" => {
            "Tacet could not complete the request right now. Please try again later."
        }
        _ => "Tacet could not complete the request. Please try again later.",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownPhase {
    Running,
    Graceful,
    Force,
}

/// Telegram long-polling gateway configured for one bot and one daemon socket.
pub struct TelegramGateway {
    config: TelegramConfig,
    api: TelegramApi,
}

impl TelegramGateway {
    /// Builds a gateway, including its HTTP client. Fails with a structured error on bad config.
    pub fn new(config: TelegramConfig) -> Result<Self, TelegramError> {
        let api = TelegramApi::new(&config)?;
        Ok(Self { config, api })
    }

    /// Runs until SIGTERM or SIGINT, then shuts down gracefully within the configured grace.
    pub async fn run(self) -> Result<(), TelegramError> {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|_| TelegramError::SignalSetupFailed)?;
        let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
            .map_err(|_| TelegramError::SignalSetupFailed)?;
        let (shutdown_tx, shutdown_rx) = watch::channel(ShutdownPhase::Running);
        let signal_task = tokio::spawn(async move {
            tokio::select! {
                _ = sigterm.recv() => {}
                _ = sigint.recv() => {}
            }
            let _ = shutdown_tx.send(ShutdownPhase::Graceful);
            tokio::select! {
                _ = sigterm.recv() => {}
                _ = sigint.recv() => {}
            }
            let _ = shutdown_tx.send(ShutdownPhase::Force);
        });
        let result = self.serve(shutdown_rx).await;
        signal_task.abort();
        result
    }

    /// Runs until `shutdown` resolves, then applies the same graceful shutdown path.
    pub async fn run_with_shutdown<F>(self, shutdown: F) -> Result<(), TelegramError>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let (shutdown_tx, shutdown_rx) = watch::channel(ShutdownPhase::Running);
        let bridge = tokio::spawn(async move {
            shutdown.await;
            let _ = shutdown_tx.send(ShutdownPhase::Graceful);
            std::future::pending::<()>().await;
        });
        let result = self.serve(shutdown_rx).await;
        bridge.abort();
        result
    }

    async fn serve(
        self,
        mut shutdown_rx: watch::Receiver<ShutdownPhase>,
    ) -> Result<(), TelegramError> {
        let mut state = TelegramState::load(&self.config.state_path)?;
        log_event(
            "info",
            "telegram_gateway_ready",
            json!({"pid": std::process::id()}),
        );
        let max_backoff = max_backoff_for(self.config.retry_backoff);
        'outer: loop {
            if shutdown_requested(&mut shutdown_rx)? {
                break;
            }
            let updates = match self
                .fetch_updates_with_retry(&mut shutdown_rx, &state, max_backoff)
                .await?
            {
                Some(updates) => updates,
                None => break,
            };
            if updates.is_empty() {
                if !sleep_interruptible(&mut shutdown_rx, EMPTY_POLL_DELAY).await {
                    break;
                }
                continue;
            }
            for update in updates {
                if shutdown_requested(&mut shutdown_rx)? {
                    break 'outer;
                }
                self.process_update_with_shutdown(update, &mut state, &mut shutdown_rx)
                    .await?;
            }
        }
        state.save_atomic(&self.config.state_path)?;
        log_event(
            "info",
            "telegram_gateway_stopped",
            json!({"last_update_id": state.last_update_id}),
        );
        Ok(())
    }

    async fn fetch_updates_with_retry(
        &self,
        shutdown_rx: &mut watch::Receiver<ShutdownPhase>,
        state: &TelegramState,
        max_backoff: Duration,
    ) -> Result<Option<Vec<Value>>, TelegramError> {
        let offset = state.last_update_id.map(|id| id.saturating_add(1));
        let mut attempt = 0u32;
        loop {
            if shutdown_requested(shutdown_rx)? {
                return Ok(None);
            }
            let fetch = self.api.get_updates(offset, self.config.poll_timeout);
            let result = tokio::select! {
                biased;
                _ = wait_for_new_shutdown(shutdown_rx) => return Ok(None),
                result = fetch => result,
            };
            match result {
                Ok(updates) => return Ok(Some(updates)),
                Err(err) => {
                    log_api_error("telegram_poll_failed", &err, attempt);
                    let delay = retry_delay(&err, attempt, self.config.retry_backoff, max_backoff);
                    attempt = attempt.saturating_add(1);
                    if !sleep_interruptible(shutdown_rx, delay).await {
                        return Ok(None);
                    }
                }
            }
        }
    }

    async fn process_update_with_shutdown(
        &self,
        update: Value,
        state: &mut TelegramState,
        shutdown_rx: &mut watch::Receiver<ShutdownPhase>,
    ) -> Result<(), TelegramError> {
        let handler = self.handle_update(update, state);
        tokio::pin!(handler);
        tokio::select! {
            biased;
            result = &mut handler => result,
            phase = wait_for_new_shutdown(shutdown_rx) => {
                if phase == ShutdownPhase::Force {
                    log_event("warn", "telegram_shutdown_forced", json!({"reason": "second_signal"}));
                    return Err(TelegramError::ShutdownForced);
                }
                let deadline = tokio::time::sleep(self.config.shutdown_grace);
                tokio::pin!(deadline);
                tokio::select! {
                    biased;
                    result = &mut handler => result,
                    _ = wait_for_force(shutdown_rx) => {
                        log_event("warn", "telegram_shutdown_forced", json!({"reason": "second_signal"}));
                        Err(TelegramError::ShutdownForced)
                    }
                    _ = &mut deadline => {
                        log_event("warn", "telegram_shutdown_grace_expired", json!({}));
                        Err(TelegramError::ShutdownTimedOut)
                    }
                }
            }
        }
    }

    async fn handle_update(
        &self,
        update: Value,
        state: &mut TelegramState,
    ) -> Result<(), TelegramError> {
        let Some(update_id) = update.get("update_id").and_then(Value::as_i64) else {
            log_event(
                "warn",
                "update_ignored",
                json!({"reason": "missing_update_id"}),
            );
            return Ok(());
        };
        if state.last_update_id.is_some_and(|last| update_id <= last) {
            log_event(
                "info",
                "update_already_handled",
                json!({"update_id": update_id}),
            );
            return Ok(());
        }
        let Some(message) = update.get("message").and_then(Value::as_object) else {
            return self.ignore_and_advance(state, update_id, "non_message_update");
        };
        let sender_id = message
            .get("from")
            .and_then(|from| from.get("id"))
            .and_then(Value::as_i64);
        let chat_id = message
            .get("chat")
            .and_then(|chat| chat.get("id"))
            .and_then(Value::as_i64);
        let (Some(sender_id), Some(chat_id)) = (sender_id, chat_id) else {
            return self.ignore_and_advance(state, update_id, "malformed_message");
        };
        if !self.config.allowed_user_ids.contains(&sender_id) {
            log_event(
                "info",
                "update_ignored",
                json!({
                    "reason": "not_allowed",
                    "update_id": update_id,
                    "user_id": sender_id,
                }),
            );
            state.record_and_save(&self.config.state_path, update_id)?;
            return Ok(());
        }
        let Some(text) = message.get("text").and_then(Value::as_str) else {
            return self.ignore_and_advance(state, update_id, "non_text");
        };
        if is_command(message, text) {
            return self.ignore_and_advance(state, update_id, "command");
        }
        if text.trim().is_empty() {
            return self.ignore_and_advance(state, update_id, "empty_text");
        }

        let session_id = format!("telegram-{chat_id}");
        log_event(
            "info",
            "turn_requested",
            json!({
                "update_id": update_id,
                "chat_id": chat_id,
                "session_id": session_id,
            }),
        );
        match daemon_client::send_turn(
            &self.config.daemon_socket_path,
            &session_id,
            text,
            DEFAULT_DAEMON_TURN_TIMEOUT,
        )
        .await
        {
            Ok(DaemonOutcome::Answer(answer)) => {
                if answer.trim().is_empty() {
                    log_event(
                        "info",
                        "empty_answer",
                        json!({"update_id": update_id, "chat_id": chat_id}),
                    );
                } else {
                    let chunks = split_message(&answer, MAX_TELEGRAM_MESSAGE_UTF16_UNITS);
                    let total = chunks.len();
                    let mut delivered = 0usize;
                    let mut failed = None;
                    for chunk in &chunks {
                        match self.send_text(chat_id, chunk).await {
                            Ok(()) => delivered += 1,
                            Err(err) => {
                                failed = Some(err);
                                break;
                            }
                        }
                    }
                    if let Some(err) = failed {
                        log_reply_failure(update_id, chat_id, &err);
                        log_event(
                            "warn",
                            "reply_dropped",
                            json!({
                                "update_id": update_id,
                                "chat_id": chat_id,
                                "chunks_delivered": delivered,
                                "chunks_total": total,
                            }),
                        );
                    } else {
                        log_event(
                            "info",
                            "reply_sent",
                            json!({
                                "update_id": update_id,
                                "chat_id": chat_id,
                                "chunks": total,
                            }),
                        );
                    }
                }
            }
            Ok(DaemonOutcome::StructuredError { code }) => {
                log_event(
                    "warn",
                    "daemon_error",
                    json!({
                        "update_id": update_id,
                        "chat_id": chat_id,
                        "code": code,
                    }),
                );
                if let Err(err) = self.send_text(chat_id, safe_error_message(&code)).await {
                    log_reply_failure(update_id, chat_id, &err);
                    log_event(
                        "warn",
                        "reply_dropped",
                        json!({
                            "update_id": update_id,
                            "chat_id": chat_id,
                            "chunks_delivered": 0,
                            "chunks_total": 1,
                        }),
                    );
                } else {
                    log_event(
                        "info",
                        "error_reply_sent",
                        json!({"update_id": update_id, "chat_id": chat_id, "code": code}),
                    );
                }
            }
            Err(err) => {
                log_daemon_error("daemon_request_failed", &err, update_id, chat_id);
                if let Err(api_err) = self.send_text(chat_id, GENERIC_FAILURE_NOTICE).await {
                    log_reply_failure(update_id, chat_id, &api_err);
                    log_event(
                        "warn",
                        "reply_dropped",
                        json!({
                            "update_id": update_id,
                            "chat_id": chat_id,
                            "chunks_delivered": 0,
                            "chunks_total": 1,
                        }),
                    );
                } else {
                    log_event(
                        "info",
                        "failure_reply_sent",
                        json!({
                            "update_id": update_id,
                            "chat_id": chat_id,
                            "code": err.code(),
                        }),
                    );
                }
            }
        }
        state.record_and_save(&self.config.state_path, update_id)?;
        Ok(())
    }

    fn ignore_and_advance(
        &self,
        state: &mut TelegramState,
        update_id: i64,
        reason: &'static str,
    ) -> Result<(), TelegramError> {
        log_event(
            "info",
            "update_ignored",
            json!({"reason": reason, "update_id": update_id}),
        );
        state.record_and_save(&self.config.state_path, update_id)?;
        Ok(())
    }

    async fn send_text(&self, chat_id: i64, text: &str) -> Result<(), ApiCallError> {
        let max_backoff = max_backoff_for(self.config.retry_backoff);
        let mut attempt = 0u32;
        loop {
            match self.api.send_message(chat_id, text).await {
                Ok(()) => return Ok(()),
                Err(err) => {
                    if !err.is_retryable() || attempt.saturating_add(1) >= MAX_SEND_ATTEMPTS {
                        return Err(err);
                    }
                    log_api_error("telegram_send_retry", &err, attempt);
                    let delay = retry_delay(&err, attempt, self.config.retry_backoff, max_backoff);
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }
}

fn is_command(message: &serde_json::Map<String, Value>, text: &str) -> bool {
    if text.starts_with('/') {
        return true;
    }
    message
        .get("entities")
        .and_then(Value::as_array)
        .is_some_and(|entities| {
            entities
                .iter()
                .any(|entity| entity.get("type").and_then(Value::as_str) == Some("bot_command"))
        })
}

fn current_shutdown_phase(rx: &watch::Receiver<ShutdownPhase>) -> Option<ShutdownPhase> {
    let phase = *rx.borrow();
    (phase != ShutdownPhase::Running).then_some(phase)
}

fn shutdown_requested(rx: &mut watch::Receiver<ShutdownPhase>) -> Result<bool, TelegramError> {
    match current_shutdown_phase(rx) {
        None => Ok(false),
        Some(ShutdownPhase::Graceful) => Ok(true),
        Some(ShutdownPhase::Force) => Err(TelegramError::ShutdownForced),
        Some(ShutdownPhase::Running) => Ok(false),
    }
}

async fn wait_for_new_shutdown(rx: &mut watch::Receiver<ShutdownPhase>) -> ShutdownPhase {
    loop {
        if let Some(phase) = current_shutdown_phase(rx) {
            return phase;
        }
        if rx.changed().await.is_err() {
            return ShutdownPhase::Force;
        }
    }
}

async fn wait_for_force(rx: &mut watch::Receiver<ShutdownPhase>) {
    loop {
        if current_shutdown_phase(rx) == Some(ShutdownPhase::Force) {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn sleep_interruptible(rx: &mut watch::Receiver<ShutdownPhase>, duration: Duration) -> bool {
    tokio::select! {
        biased;
        phase = wait_for_new_shutdown(rx) => phase == ShutdownPhase::Running,
        _ = tokio::time::sleep(duration) => true,
    }
}

fn max_backoff_for(base: Duration) -> Duration {
    base.saturating_mul(60).min(Duration::from_secs(30))
}

fn retry_delay(
    err: &ApiCallError,
    attempt: u32,
    base: Duration,
    max_backoff: Duration,
) -> Duration {
    let factor = 1u32.checked_shl(attempt.min(10)).unwrap_or(u32::MAX);
    let exponential = base.saturating_mul(factor).min(max_backoff);
    let retry_after = match err {
        ApiCallError::RateLimited {
            retry_after: Some(duration),
        } => (*duration).min(max_backoff),
        _ => Duration::ZERO,
    };
    exponential.max(retry_after)
}

fn log_api_error(event: &str, err: &ApiCallError, attempt: u32) {
    let mut fields = json!({
        "attempt": attempt,
        "code": err.code(),
    });
    match err {
        ApiCallError::Http { status } => {
            fields["status"] = json!(status);
        }
        ApiCallError::RateLimited {
            retry_after: Some(duration),
        } => {
            fields["retry_after_secs"] = json!(duration.as_secs());
        }
        _ => {}
    }
    log_event("warn", event, fields);
}

fn log_reply_failure(update_id: i64, chat_id: i64, err: &ApiCallError) {
    let mut fields = json!({
        "update_id": update_id,
        "chat_id": chat_id,
        "code": err.code(),
    });
    match err {
        ApiCallError::Http { status } => {
            fields["status"] = json!(status);
        }
        ApiCallError::RateLimited {
            retry_after: Some(duration),
        } => {
            fields["retry_after_secs"] = json!(duration.as_secs());
        }
        _ => {}
    }
    log_event("error", "telegram_reply_failed", fields);
}

fn log_daemon_error(event: &str, err: &DaemonClientError, update_id: i64, chat_id: i64) {
    log_event(
        "warn",
        event,
        json!({
            "update_id": update_id,
            "chat_id": chat_id,
            "code": err.code(),
        }),
    );
}

pub(crate) fn log_event(level: &str, event: &str, mut fields: Value) {
    if let Value::Object(map) = &mut fields {
        map.insert("level".to_string(), json!(level));
        map.insert("event".to_string(), json!(event));
    }
    eprintln!("{}", fields);
}
