//! Discord Gateway WebSocket loop, REST delivery, filtering and graceful shutdown.

use std::future::Future;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use crate::config::{DiscordConfig, MAX_RETRY_BACKOFF};
use crate::daemon_client::{self, DaemonClientError, DaemonOutcome, DEFAULT_DAEMON_TURN_TIMEOUT};
use crate::discord::{DiscordApi, DiscordApiError};
use crate::error::DiscordError;
use crate::message::{split_message, MAX_DISCORD_MESSAGE_UTF16_UNITS};
use crate::state::DiscordState;

/// Minimal Gateway intents for plain text messages: GUILD_MESSAGES (1 << 9),
/// DIRECT_MESSAGES (1 << 12) and the privileged MESSAGE_CONTENT (1 << 15).
/// GUILDS is not needed because only MESSAGE_CREATE dispatches are consumed.
pub const DISCORD_INTENTS: u64 = (1 << 9) | (1 << 12) | (1 << 15);

const MAX_SEND_ATTEMPTS: u32 = 4;
const MAX_QUEUED_EVENTS: usize = 256;
const GATEWAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const GATEWAY_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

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

/// Deterministic daemon session id for a Discord channel.
pub fn session_id_for_channel(channel_id: &str) -> String {
    format!("discord-{channel_id}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownPhase {
    Running,
    Graceful,
    Force,
}

enum WorkerEvent {
    SelfUserId(String),
    Message(Value),
}

#[derive(Default)]
struct ResumeState {
    session_id: Option<String>,
    resume_gateway_url: Option<String>,
    last_seq: Option<u64>,
}

impl ResumeState {
    fn can_resume(&self) -> bool {
        self.session_id.is_some()
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

enum ConnectionOutcome {
    Shutdown,
    Forced,
    WorkerClosed,
    Disconnected {
        reason: &'static str,
        close_code: Option<u16>,
        clear_resume: bool,
    },
}

/// Discord gateway configured for one bot and one daemon socket.
pub struct DiscordGateway {
    config: DiscordConfig,
    api: DiscordApi,
}

impl DiscordGateway {
    /// Builds a gateway, including its HTTP client. Fails with a structured error on bad config.
    pub fn new(config: DiscordConfig) -> Result<Self, DiscordError> {
        let api = DiscordApi::new(&config)?;
        Ok(Self { config, api })
    }

    /// Runs until SIGTERM or SIGINT, then shuts down gracefully within the configured grace.
    pub async fn run(self) -> Result<(), DiscordError> {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|_| DiscordError::SignalSetupFailed)?;
        let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
            .map_err(|_| DiscordError::SignalSetupFailed)?;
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
    pub async fn run_with_shutdown<F>(self, shutdown: F) -> Result<(), DiscordError>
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
    ) -> Result<(), DiscordError> {
        let initial_state = DiscordState::load(&self.config.state_path)?;
        log_event(
            "info",
            "discord_gateway_ready",
            json!({"pid": std::process::id()}),
        );
        let (events_tx, events_rx) = mpsc::channel::<WorkerEvent>(MAX_QUEUED_EVENTS);
        let worker_config = self.config.clone();
        let worker_api = self.api.clone();
        let mut worker = tokio::spawn(async move {
            run_worker(worker_config, worker_api, initial_state, events_rx).await
        });

        let connection_result = self.run_connection_loop(&events_tx, &mut shutdown_rx).await;
        drop(events_tx);

        match connection_result {
            Ok(()) => {}
            Err(DiscordError::ShutdownForced) => {
                worker.abort();
                log_event(
                    "warn",
                    "discord_shutdown_forced",
                    json!({"reason": "second_signal"}),
                );
                return Err(DiscordError::ShutdownForced);
            }
            Err(err) => {
                worker.abort();
                return Err(err);
            }
        }

        let deadline = tokio::time::sleep(self.config.shutdown_grace);
        tokio::pin!(deadline);
        let worker_result = tokio::select! {
            biased;
            _ = wait_for_force(&mut shutdown_rx) => {
                worker.abort();
                log_event("warn", "discord_shutdown_forced", json!({"reason": "second_signal"}));
                return Err(DiscordError::ShutdownForced);
            }
            result = &mut worker => result,
            _ = &mut deadline => {
                worker.abort();
                log_event("warn", "discord_shutdown_grace_expired", json!({}));
                return Err(DiscordError::ShutdownTimedOut);
            }
        };
        let state = match worker_result {
            Ok(Ok(state)) => state,
            Ok(Err(err)) => return Err(err),
            Err(_) => return Err(DiscordError::WorkerFailed),
        };
        log_event(
            "info",
            "discord_gateway_stopped",
            json!({"tracked_channels": state.channels.len()}),
        );
        Ok(())
    }

    async fn run_connection_loop(
        &self,
        events_tx: &mpsc::Sender<WorkerEvent>,
        shutdown_rx: &mut watch::Receiver<ShutdownPhase>,
    ) -> Result<(), DiscordError> {
        let mut resume = ResumeState::default();
        let mut base_url = self.config.gateway_url.clone();
        let mut attempt = 0u32;
        loop {
            match current_shutdown_phase(shutdown_rx) {
                None => {}
                Some(ShutdownPhase::Graceful) => return Ok(()),
                Some(ShutdownPhase::Force) => return Err(DiscordError::ShutdownForced),
                Some(ShutdownPhase::Running) => {}
            }
            if base_url.is_none() {
                match self.discover_base(shutdown_rx, &mut attempt).await? {
                    Some(url) => base_url = Some(url),
                    None => return Ok(()),
                }
            }
            let base = base_url.as_deref().unwrap_or_default();
            let target = if resume.can_resume() {
                resume.resume_gateway_url.as_deref().unwrap_or(base)
            } else {
                base
            };
            let connect_url = gateway_connect_url(target);
            let outcome = self
                .connect_and_run(
                    &connect_url,
                    &mut resume,
                    events_tx,
                    shutdown_rx,
                    &mut attempt,
                )
                .await;
            match outcome {
                ConnectionOutcome::Shutdown => return Ok(()),
                ConnectionOutcome::Forced => return Err(DiscordError::ShutdownForced),
                ConnectionOutcome::WorkerClosed => return Err(DiscordError::WorkerFailed),
                ConnectionOutcome::Disconnected {
                    reason,
                    close_code,
                    clear_resume,
                } => {
                    if clear_resume {
                        resume.clear();
                    }
                    log_event(
                        "warn",
                        "gateway_disconnected",
                        json!({
                            "reason": reason,
                            "close_code": close_code,
                            "attempt": attempt,
                        }),
                    );
                    let delay = gateway_backoff(self.config.retry_backoff, attempt);
                    attempt = attempt.saturating_add(1);
                    match wait_delay(shutdown_rx, delay).await {
                        WaitResult::Elapsed => {}
                        WaitResult::Graceful => return Ok(()),
                        WaitResult::Forced => return Err(DiscordError::ShutdownForced),
                    }
                }
            }
        }
    }

    async fn discover_base(
        &self,
        shutdown_rx: &mut watch::Receiver<ShutdownPhase>,
        attempt: &mut u32,
    ) -> Result<Option<String>, DiscordError> {
        let max_backoff = max_backoff_for(self.config.retry_backoff);
        let mut discovery_attempt = 0u32;
        loop {
            let call = self.api.discover_gateway_url();
            tokio::pin!(call);
            let result = tokio::select! {
                biased;
                phase = wait_for_new_shutdown(shutdown_rx) => {
                    return match phase {
                        ShutdownPhase::Graceful => Ok(None),
                        _ => Err(DiscordError::ShutdownForced),
                    };
                }
                result = &mut call => result,
            };
            match result {
                Ok(url) => {
                    *attempt = 0;
                    return Ok(Some(url));
                }
                Err(err) => {
                    log_api_error(
                        "gateway_discovery_failed",
                        &err,
                        discovery_attempt,
                        json!({}),
                    );
                    let delay = retry_delay(
                        &err,
                        discovery_attempt,
                        self.config.retry_backoff,
                        max_backoff,
                    );
                    discovery_attempt = discovery_attempt.saturating_add(1);
                    match wait_delay(shutdown_rx, delay).await {
                        WaitResult::Elapsed => {}
                        WaitResult::Graceful => return Ok(None),
                        WaitResult::Forced => return Err(DiscordError::ShutdownForced),
                    }
                }
            }
        }
    }

    async fn connect_and_run(
        &self,
        url: &str,
        resume: &mut ResumeState,
        events_tx: &mpsc::Sender<WorkerEvent>,
        shutdown_rx: &mut watch::Receiver<ShutdownPhase>,
        attempt: &mut u32,
    ) -> ConnectionOutcome {
        let connect = tokio::time::timeout(GATEWAY_CONNECT_TIMEOUT, connect_async(url));
        tokio::pin!(connect);
        let socket = tokio::select! {
            biased;
            phase = wait_for_new_shutdown(shutdown_rx) => {
                return if phase == ShutdownPhase::Force {
                    ConnectionOutcome::Forced
                } else {
                    ConnectionOutcome::Shutdown
                };
            }
            result = &mut connect => match result {
                Ok(Ok((socket, _))) => socket,
                _ => {
                    return ConnectionOutcome::Disconnected {
                        reason: "connect_failed",
                        close_code: None,
                        clear_resume: false,
                    };
                }
            }
        };
        log_event("info", "gateway_connected", json!({}));
        let (mut sink, mut stream) = socket.split();
        let mut heartbeat_interval: Option<Duration> = None;
        let mut next_heartbeat: Option<Instant> = None;
        let mut awaiting_ack = false;
        let mut hello_received = false;
        loop {
            let heartbeat_sleep = async {
                match next_heartbeat {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                biased;
                phase = wait_for_new_shutdown(shutdown_rx) => {
                    if phase == ShutdownPhase::Force {
                        return ConnectionOutcome::Forced;
                    }
                    let _ = tokio::time::timeout(GATEWAY_CLOSE_TIMEOUT, sink.close()).await;
                    return ConnectionOutcome::Shutdown;
                }
                frame = stream.next() => {
                    let Some(frame) = frame else {
                        return ConnectionOutcome::Disconnected {
                            reason: "stream_closed",
                            close_code: None,
                            clear_resume: false,
                        };
                    };
                    let message = match frame {
                        Ok(message) => message,
                        Err(_) => {
                            return ConnectionOutcome::Disconnected {
                                reason: "websocket_error",
                                close_code: None,
                                clear_resume: false,
                            };
                        }
                    };
                    match message {
                        Message::Text(text) => {
                            let payload: Value = match serde_json::from_str(text.as_str()) {
                                Ok(payload) => payload,
                                Err(_) => {
                                    if !hello_received {
                                        return ConnectionOutcome::Disconnected {
                                            reason: "malformed_hello",
                                            close_code: None,
                                            clear_resume: false,
                                        };
                                    }
                                    log_event("warn", "gateway_malformed_payload", json!({}));
                                    continue;
                                }
                            };
                            let op = payload.get("op").and_then(Value::as_u64);
                            match op {
                                Some(10) => {
                                    let ms = payload
                                        .pointer("/d/heartbeat_interval")
                                        .and_then(Value::as_u64)
                                        .filter(|ms| *ms > 0);
                                    let Some(ms) = ms else {
                                        return ConnectionOutcome::Disconnected {
                                            reason: "malformed_hello",
                                            close_code: None,
                                            clear_resume: false,
                                        };
                                    };
                                    hello_received = true;
                                    let interval = Duration::from_millis(ms);
                                    heartbeat_interval = Some(interval);
                                    next_heartbeat = Some(Instant::now() + interval);
                                    awaiting_ack = false;
                                    let payload = if resume.can_resume() {
                                        log_event(
                                            "info",
                                            "gateway_resume_sent",
                                            json!({"has_sequence": resume.last_seq.is_some()}),
                                        );
                                        json!({
                                            "op": 6,
                                            "d": {
                                                "token": self.config.token,
                                                "session_id": resume.session_id,
                                                "seq": resume.last_seq,
                                            }
                                        })
                                    } else {
                                        log_event(
                                            "info",
                                            "gateway_identify_sent",
                                            json!({"intents": DISCORD_INTENTS}),
                                        );
                                        json!({
                                            "op": 2,
                                            "d": {
                                                "token": self.config.token,
                                                "intents": DISCORD_INTENTS,
                                                "properties": {
                                                    "os": "linux",
                                                    "browser": "tacet",
                                                    "device": "tacet",
                                                },
                                            }
                                        })
                                    };
                                    if send_gateway_payload(&mut sink, &payload).await.is_err() {
                                        return ConnectionOutcome::Disconnected {
                                            reason: "send_failed",
                                            close_code: None,
                                            clear_resume: false,
                                        };
                                    }
                                }
                                Some(11) => {
                                    awaiting_ack = false;
                                }
                                Some(1) => {
                                    let payload = json!({"op": 1, "d": resume.last_seq});
                                    if send_gateway_payload(&mut sink, &payload).await.is_err() {
                                        return ConnectionOutcome::Disconnected {
                                            reason: "send_failed",
                                            close_code: None,
                                            clear_resume: false,
                                        };
                                    }
                                    awaiting_ack = true;
                                    let interval = heartbeat_interval.unwrap_or(Duration::from_secs(30));
                                    next_heartbeat = Some(Instant::now() + interval);
                                }
                                Some(0) => {
                                    let seq = payload.get("s").and_then(Value::as_u64);
                                    let event_type = payload.get("t").and_then(Value::as_str);
                                    match event_type {
                                        Some("READY") => {
                                            let Some(data) = payload.get("d") else {
                                                return ConnectionOutcome::Disconnected {
                                                    reason: "malformed_ready",
                                                    close_code: None,
                                                    clear_resume: true,
                                                };
                                            };
                                            let Some(session_id) = data.get("session_id").and_then(Value::as_str) else {
                                                return ConnectionOutcome::Disconnected {
                                                    reason: "malformed_ready",
                                                    close_code: None,
                                                    clear_resume: true,
                                                };
                                            };
                                            resume.session_id = Some(session_id.to_string());
                                            resume.resume_gateway_url = data
                                                .get("resume_gateway_url")
                                                .and_then(Value::as_str)
                                                .filter(|value| !value.is_empty())
                                                .map(str::to_string);
                                            *attempt = 0;
                                            if let Some(self_id) = extract_id(data.pointer("/user/id")) {
                                                match send_worker_event(events_tx, WorkerEvent::SelfUserId(self_id)) {
                                                    WorkerSend::Sent => {}
                                                    WorkerSend::Full => {
                                                        log_event(
                                                            "warn",
                                                            "gateway_event_queue_full",
                                                            json!({"reason": "self_id_reidentify", "seq": seq}),
                                                        );
                                                        return ConnectionOutcome::Disconnected {
                                                            reason: "event_queue_full",
                                                            close_code: None,
                                                            clear_resume: true,
                                                        };
                                                    }
                                                    WorkerSend::Closed => return ConnectionOutcome::WorkerClosed,
                                                }
                                            }
                                            if let Some(seq) = seq {
                                                resume.last_seq = Some(seq);
                                            }
                                            log_event("info", "gateway_ready", json!({}));
                                        }
                                        Some("RESUMED") => {
                                            if let Some(seq) = seq {
                                                resume.last_seq = Some(seq);
                                            }
                                            *attempt = 0;
                                            log_event("info", "gateway_resumed", json!({}));
                                        }
                                        Some("MESSAGE_CREATE") => {
                                            if let Some(data) = payload.get("d").cloned() {
                                                match send_worker_event(events_tx, WorkerEvent::Message(data)) {
                                                    WorkerSend::Sent => {
                                                        if let Some(seq) = seq {
                                                            resume.last_seq = Some(seq);
                                                        }
                                                    }
                                                    WorkerSend::Full => {
                                                        log_event(
                                                            "warn",
                                                            "gateway_event_queue_full",
                                                            json!({"reason": "backpressure_reconnect", "seq": seq}),
                                                        );
                                                        return ConnectionOutcome::Disconnected {
                                                            reason: "event_queue_full",
                                                            close_code: None,
                                                            clear_resume: false,
                                                        };
                                                    }
                                                    WorkerSend::Closed => return ConnectionOutcome::WorkerClosed,
                                                }
                                            } else if let Some(seq) = seq {
                                                resume.last_seq = Some(seq);
                                            }
                                        }
                                        _ => {
                                            if let Some(seq) = seq {
                                                resume.last_seq = Some(seq);
                                            }
                                        }
                                    }
                                }
                                Some(7) => {
                                    return ConnectionOutcome::Disconnected {
                                        reason: "reconnect_requested",
                                        close_code: None,
                                        clear_resume: false,
                                    };
                                }
                                Some(9) => {
                                    let resumable = payload
                                        .get("d")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false);
                                    return ConnectionOutcome::Disconnected {
                                        reason: if resumable {
                                            "invalid_session_resumable"
                                        } else {
                                            "invalid_session"
                                        },
                                        close_code: None,
                                        clear_resume: !resumable,
                                    };
                                }
                                Some(_) => {}
                                None => {
                                    log_event("warn", "gateway_malformed_payload", json!({}));
                                }
                            }
                        }
                        Message::Close(frame) => {
                            let close_code = frame
                                .as_ref()
                                .map(|frame| u16::from(frame.code));
                            return ConnectionOutcome::Disconnected {
                                reason: "closed",
                                close_code,
                                clear_resume: close_code_clears_resume(close_code),
                            };
                        }
                        Message::Ping(payload) => {
                            if sink.send(Message::Pong(payload)).await.is_err() {
                                return ConnectionOutcome::Disconnected {
                                    reason: "send_failed",
                                    close_code: None,
                                    clear_resume: false,
                                };
                            }
                        }
                        Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
                    }
                }
                _ = heartbeat_sleep => {
                    if awaiting_ack {
                        log_event("warn", "heartbeat_ack_timeout", json!({}));
                        return ConnectionOutcome::Disconnected {
                            reason: "heartbeat_ack_timeout",
                            close_code: None,
                            clear_resume: false,
                        };
                    }
                    let payload = json!({"op": 1, "d": resume.last_seq});
                    if send_gateway_payload(&mut sink, &payload).await.is_err() {
                        return ConnectionOutcome::Disconnected {
                            reason: "send_failed",
                            close_code: None,
                            clear_resume: false,
                        };
                    }
                    awaiting_ack = true;
                    let interval = heartbeat_interval.unwrap_or(Duration::from_secs(30));
                    next_heartbeat = Some(Instant::now() + interval);
                }
            }
        }
    }
}

async fn send_gateway_payload<S>(sink: &mut S, payload: &Value) -> Result<(), ()>
where
    S: futures_util::Sink<Message> + Unpin,
{
    let text = serde_json::to_string(payload).map_err(|_| ())?;
    sink.send(Message::Text(text.into())).await.map_err(|_| ())
}

enum WorkerSend {
    Sent,
    Full,
    Closed,
}

fn send_worker_event(events_tx: &mpsc::Sender<WorkerEvent>, event: WorkerEvent) -> WorkerSend {
    match events_tx.try_send(event) {
        Ok(()) => WorkerSend::Sent,
        Err(mpsc::error::TrySendError::Full(_)) => WorkerSend::Full,
        Err(mpsc::error::TrySendError::Closed(_)) => WorkerSend::Closed,
    }
}

fn close_code_clears_resume(code: Option<u16>) -> bool {
    matches!(code, Some(4003 | 4004 | 4007 | 4009..=4014))
}

fn gateway_connect_url(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.contains('?') {
        if trimmed.contains("v=") && trimmed.contains("encoding=") {
            trimmed.to_string()
        } else {
            format!("{trimmed}&v=10&encoding=json")
        }
    } else {
        format!("{trimmed}/?v=10&encoding=json")
    }
}

async fn run_worker(
    config: DiscordConfig,
    api: DiscordApi,
    mut state: DiscordState,
    mut events_rx: mpsc::Receiver<WorkerEvent>,
) -> Result<DiscordState, DiscordError> {
    let mut self_user_id: Option<String> = None;
    while let Some(event) = events_rx.recv().await {
        match event {
            WorkerEvent::SelfUserId(id) => {
                self_user_id = Some(id);
            }
            WorkerEvent::Message(payload) => {
                process_message(&config, &api, &mut state, self_user_id.as_deref(), payload)
                    .await?;
            }
        }
    }
    state.save_atomic(&config.state_path)?;
    Ok(state)
}

async fn process_message(
    config: &DiscordConfig,
    api: &DiscordApi,
    state: &mut DiscordState,
    self_user_id: Option<&str>,
    payload: Value,
) -> Result<(), DiscordError> {
    let Some(message_id) = extract_id(payload.get("id")) else {
        log_event(
            "warn",
            "message_ignored",
            json!({"reason": "malformed_message"}),
        );
        return Ok(());
    };
    let Some(channel_id) = extract_id(payload.get("channel_id")) else {
        log_event(
            "warn",
            "message_ignored",
            json!({"reason": "malformed_message", "message_id": message_id}),
        );
        return Ok(());
    };
    let Some(author_id) = extract_id(payload.pointer("/author/id")) else {
        log_event(
            "warn",
            "message_ignored",
            json!({
                "reason": "malformed_message",
                "message_id": message_id,
                "channel_id": channel_id,
            }),
        );
        return Ok(());
    };
    let ignore = |reason: &'static str, include_author: bool| {
        let mut fields = json!({
            "reason": reason,
            "message_id": message_id,
            "channel_id": channel_id,
        });
        if include_author {
            fields["author_id"] = json!(author_id);
        }
        log_event("info", "message_ignored", fields);
    };
    if self_user_id == Some(author_id.as_str()) {
        ignore("self", false);
        return Ok(());
    }
    if payload
        .get("webhook_id")
        .is_some_and(|value| !value.is_null())
    {
        ignore("webhook", false);
        return Ok(());
    }
    if payload.pointer("/author/bot").and_then(Value::as_bool) == Some(true) {
        ignore("bot", false);
        return Ok(());
    }
    if payload.pointer("/author/system").and_then(Value::as_bool) == Some(true) {
        ignore("system_author", false);
        return Ok(());
    }
    let message_type = payload.get("type").and_then(Value::as_u64).unwrap_or(0);
    if payload.get("system").and_then(Value::as_bool) == Some(true)
        || !matches!(message_type, 0 | 19)
    {
        ignore("system_message", false);
        return Ok(());
    }
    let Ok(author_numeric_id) = author_id.parse::<u64>() else {
        ignore("malformed_message", false);
        return Ok(());
    };
    if !config.allowed_user_ids.contains(&author_numeric_id) {
        ignore("not_allowed", true);
        return Ok(());
    }
    let Some(content) = payload.get("content").and_then(Value::as_str) else {
        ignore("non_text", true);
        return Ok(());
    };
    if content.trim().is_empty() {
        ignore("empty_content", true);
        return Ok(());
    }
    if state.is_processed(&channel_id, &message_id) {
        log_event(
            "info",
            "message_already_processed",
            json!({
                "message_id": message_id,
                "channel_id": channel_id,
            }),
        );
        return Ok(());
    }

    let session_id = session_id_for_channel(&channel_id);
    log_event(
        "info",
        "turn_requested",
        json!({
            "message_id": message_id,
            "channel_id": channel_id,
            "session_id": session_id,
        }),
    );
    match daemon_client::send_turn(
        &config.daemon_socket_path,
        &session_id,
        content,
        DEFAULT_DAEMON_TURN_TIMEOUT,
    )
    .await
    {
        Ok(DaemonOutcome::Answer(answer)) => {
            if answer.trim().is_empty() {
                log_event(
                    "info",
                    "empty_answer",
                    json!({"message_id": message_id, "channel_id": channel_id}),
                );
            } else {
                let chunks = split_message(&answer, MAX_DISCORD_MESSAGE_UTF16_UNITS);
                let total = chunks.len();
                let mut delivered = 0usize;
                let mut failed_code = "discord_unknown_error";
                for chunk in &chunks {
                    match send_text_with_retry(api, config, &channel_id, &message_id, chunk).await {
                        Ok(()) => delivered += 1,
                        Err(err) => {
                            failed_code = err.code();
                            break;
                        }
                    }
                }
                if delivered < total {
                    log_event(
                        "warn",
                        "reply_dead_lettered",
                        json!({
                            "message_id": message_id,
                            "channel_id": channel_id,
                            "chunks_delivered": delivered,
                            "chunks_total": total,
                            "code": failed_code,
                        }),
                    );
                } else {
                    log_event(
                        "info",
                        "reply_sent",
                        json!({
                            "message_id": message_id,
                            "channel_id": channel_id,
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
                    "message_id": message_id,
                    "channel_id": channel_id,
                    "code": code,
                }),
            );
            let notice = safe_error_message(&code);
            match send_text_with_retry(api, config, &channel_id, &message_id, notice).await {
                Ok(()) => {
                    log_event(
                        "info",
                        "error_reply_sent",
                        json!({
                            "message_id": message_id,
                            "channel_id": channel_id,
                            "code": code,
                        }),
                    );
                }
                Err(err) => {
                    log_event(
                        "warn",
                        "reply_dead_lettered",
                        json!({
                            "message_id": message_id,
                            "channel_id": channel_id,
                            "chunks_delivered": 0,
                            "chunks_total": 1,
                            "code": err.code(),
                        }),
                    );
                }
            }
        }
        Err(err) => {
            log_daemon_error("daemon_request_failed", &err, &message_id, &channel_id);
            match send_text_with_retry(
                api,
                config,
                &channel_id,
                &message_id,
                GENERIC_FAILURE_NOTICE,
            )
            .await
            {
                Ok(()) => {
                    log_event(
                        "info",
                        "failure_reply_sent",
                        json!({
                            "message_id": message_id,
                            "channel_id": channel_id,
                            "code": err.code(),
                        }),
                    );
                }
                Err(err) => {
                    log_event(
                        "warn",
                        "reply_dead_lettered",
                        json!({
                            "message_id": message_id,
                            "channel_id": channel_id,
                            "chunks_delivered": 0,
                            "chunks_total": 1,
                            "code": err.code(),
                        }),
                    );
                }
            }
        }
    }
    state.record_and_save(&config.state_path, &channel_id, &message_id)?;
    Ok(())
}

async fn send_text_with_retry(
    api: &DiscordApi,
    config: &DiscordConfig,
    channel_id: &str,
    message_id: &str,
    text: &str,
) -> Result<(), DiscordApiError> {
    let max_backoff = max_backoff_for(config.retry_backoff);
    let mut attempt = 0u32;
    loop {
        match api.send_message(channel_id, text).await {
            Ok(()) => return Ok(()),
            Err(err) => {
                if !err.is_retryable() || attempt.saturating_add(1) >= MAX_SEND_ATTEMPTS {
                    log_api_error(
                        "discord_reply_failed",
                        &err,
                        attempt,
                        json!({"message_id": message_id, "channel_id": channel_id}),
                    );
                    return Err(err);
                }
                log_api_error(
                    "discord_send_retry",
                    &err,
                    attempt,
                    json!({"message_id": message_id, "channel_id": channel_id}),
                );
                let delay = retry_delay(&err, attempt, config.retry_backoff, max_backoff);
                attempt = attempt.saturating_add(1);
                tokio::time::sleep(delay).await;
            }
        }
    }
}

fn extract_id(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text)
            if !text.is_empty()
                && text.chars().all(|ch| ch.is_ascii_digit())
                && text.parse::<u64>().is_ok() =>
        {
            Some(text.clone())
        }
        Value::Number(number) => number.as_u64().map(|value| value.to_string()),
        _ => None,
    }
}

fn max_backoff_for(base: Duration) -> Duration {
    base.saturating_mul(60).min(MAX_RETRY_BACKOFF)
}

fn gateway_backoff(base: Duration, attempt: u32) -> Duration {
    let factor = 1u32.checked_shl(attempt.min(10)).unwrap_or(u32::MAX);
    base.saturating_mul(factor).min(MAX_RETRY_BACKOFF)
}

fn retry_delay(
    err: &DiscordApiError,
    attempt: u32,
    base: Duration,
    max_backoff: Duration,
) -> Duration {
    let factor = 1u32.checked_shl(attempt.min(10)).unwrap_or(u32::MAX);
    let exponential = base.saturating_mul(factor).min(max_backoff);
    let retry_after = match err {
        DiscordApiError::RateLimited {
            retry_after: Some(duration),
        } => (*duration).min(max_backoff),
        _ => Duration::ZERO,
    };
    exponential.max(retry_after)
}

fn log_api_error(event: &str, err: &DiscordApiError, attempt: u32, mut fields: Value) {
    if let Value::Object(map) = &mut fields {
        map.insert("attempt".to_string(), json!(attempt));
        map.insert("code".to_string(), json!(err.code()));
        match err {
            DiscordApiError::Http { status } => {
                map.insert("status".to_string(), json!(status));
            }
            DiscordApiError::RateLimited {
                retry_after: Some(duration),
            } => {
                map.insert(
                    "retry_after_ms".to_string(),
                    json!(duration.as_millis() as u64),
                );
            }
            _ => {}
        }
    }
    log_event("warn", event, fields);
}

fn log_daemon_error(event: &str, err: &DaemonClientError, message_id: &str, channel_id: &str) {
    log_event(
        "warn",
        event,
        json!({
            "message_id": message_id,
            "channel_id": channel_id,
            "code": err.code(),
        }),
    );
}

fn current_shutdown_phase(rx: &watch::Receiver<ShutdownPhase>) -> Option<ShutdownPhase> {
    let phase = *rx.borrow();
    (phase != ShutdownPhase::Running).then_some(phase)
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

enum WaitResult {
    Elapsed,
    Graceful,
    Forced,
}

async fn wait_delay(rx: &mut watch::Receiver<ShutdownPhase>, duration: Duration) -> WaitResult {
    tokio::select! {
        biased;
        phase = wait_for_new_shutdown(rx) => match phase {
            ShutdownPhase::Force => WaitResult::Forced,
            _ => WaitResult::Graceful,
        },
        _ = tokio::time::sleep(duration) => WaitResult::Elapsed,
    }
}

pub(crate) fn log_event(level: &str, event: &str, mut fields: Value) {
    if let Value::Object(map) = &mut fields {
        map.insert("level".to_string(), json!(level));
        map.insert("event".to_string(), json!(event));
    }
    eprintln!("{}", fields);
}
