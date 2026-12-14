//! Socket server, durable turn execution, health transitions and graceful shutdown.

use std::fs;
use std::future::Future;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard as StdMutexGuard};

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio::task::JoinSet;

use tacet_core::engine::TacetEngine;
use tacet_core::llm::{LlmProvider, LlmResponse};
use tacet_core::memory::{ConversationMessage, ConversationRole, SessionHistory, TurnScratchpad};
use tacet_core::metrics::TurnMetrics;
use tacet_core::tool::ToolSpec;
use tacet_store::{MessageRole, Store, StoreError};

use crate::config::DaemonConfig;
use crate::error::DaemonError;
use crate::health::{now_unix, HealthManager, HealthState};
use crate::protocol::{DaemonResponse, EventRecord, MetricsSummary, TurnRequest};

/// Maximum accepted request line size in bytes (excluding the trailing newline).
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownPhase {
    Running,
    Graceful,
    Force,
}

/// Headless daemon generic over its `LlmProvider`.
pub struct Daemon<P: LlmProvider> {
    config: DaemonConfig,
    provider: Arc<P>,
}

impl<P: LlmProvider + 'static> Daemon<P> {
    /// Creates a daemon from explicit paths, engine settings and a provider.
    pub fn new(config: DaemonConfig, provider: P) -> Self {
        Self {
            config,
            provider: Arc::new(provider),
        }
    }

    /// Runs the daemon until SIGTERM or SIGINT, then shuts down gracefully.
    ///
    /// A second signal forces shutdown without claiming the in-flight turn was
    /// persisted. An expired grace period does the same with a typed error.
    pub async fn run(self) -> Result<(), DaemonError> {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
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

    /// Runs the daemon until `shutdown` resolves, then applies the same graceful
    /// shutdown path (bounded by `shutdown_grace`). Useful for embedding and tests.
    pub async fn run_with_shutdown<F>(self, shutdown: F) -> Result<(), DaemonError>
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
    ) -> Result<(), DaemonError> {
        let Daemon { config, provider } = self;
        let listener = bind_listener(&config.socket_path)?;
        let store = match Store::open_with_retention(&config.database_path, config.retention_policy)
        {
            Ok(store) => store,
            Err(err) => {
                remove_socket(&config.socket_path);
                return Err(err.into());
            }
        };
        let health = Arc::new(StdMutex::new(HealthManager::new(
            config.health_path.clone(),
        )));
        if let Err(err) = initialize_health(&health) {
            remove_socket(&config.socket_path);
            return Err(err);
        }

        let shutdown_grace = config.shutdown_grace;
        let socket_path = config.socket_path.clone();
        let state = Arc::new(State {
            config: config.clone(),
            provider,
            store: AsyncMutex::new(store),
            health: Arc::clone(&health),
            shutting_down: AtomicBool::new(false),
        });
        log_event("info", "daemon_ready", json!({"pid": std::process::id()}));

        let mut connections = JoinSet::new();
        let mut watch_open = true;
        let forced_phase = loop {
            if let Some(phase) = current_shutdown_phase(&shutdown_rx) {
                break phase == ShutdownPhase::Force;
            }
            tokio::select! {
                biased;
                changed = shutdown_rx.changed(), if watch_open => {
                    match changed {
                        Ok(()) => {
                            if let Some(phase) = current_shutdown_phase(&shutdown_rx) {
                                break phase == ShutdownPhase::Force;
                            }
                        }
                        Err(_) => watch_open = false,
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _)) => {
                            let connection_state = Arc::clone(&state);
                            let mut connection_shutdown = shutdown_rx.clone();
                            connections.spawn(async move {
                                handle_connection(stream, connection_state, &mut connection_shutdown)
                                    .await;
                            });
                        }
                        Err(_) => {
                            log_event("warn", "accept_failed", json!({}));
                        }
                    }
                }
                joined = connections.join_next(), if !connections.is_empty() => {
                    if let Some(Err(_)) = joined {
                        log_event("warn", "connection_task_failed", json!({}));
                    }
                }
            }
        };

        state.shutting_down.store(true, Ordering::SeqCst);
        drop(listener);

        if forced_phase {
            connections.abort_all();
            while connections.join_next().await.is_some() {}
            write_final_health(&health, HealthState::Stopped);
            remove_socket(&socket_path);
            log_event(
                "warn",
                "daemon_shutdown_forced",
                json!({"reason": "second_signal"}),
            );
            return Err(DaemonError::ShutdownForced);
        }

        if let Err(err) = lock_health(&health).set_state(HealthState::ShuttingDown) {
            log_event("error", "health_write_failed", json!({"kind": err.code()}));
        }
        log_event("info", "daemon_shutting_down", json!({}));

        let deadline = tokio::time::Instant::now() + shutdown_grace;
        let mut forced_reason: Option<&'static str> = None;
        while !connections.is_empty() {
            tokio::select! {
                biased;
                changed = shutdown_rx.changed(), if watch_open => {
                    match changed {
                        Ok(()) => {
                            if current_shutdown_phase(&shutdown_rx) == Some(ShutdownPhase::Force) {
                                forced_reason = Some("second_signal");
                                break;
                            }
                        }
                        Err(_) => watch_open = false,
                    }
                }
                joined = tokio::time::timeout_at(deadline, connections.join_next()) => {
                    match joined {
                        Ok(Some(Ok(()))) => {}
                        Ok(Some(Err(_))) => {
                            log_event("warn", "connection_task_failed", json!({}));
                        }
                        Ok(None) => break,
                        Err(_) => {
                            forced_reason = Some("grace_expired");
                            break;
                        }
                    }
                }
            }
        }

        if let Some(reason) = forced_reason {
            connections.abort_all();
            while connections.join_next().await.is_some() {}
            write_final_health(&health, HealthState::Stopped);
            remove_socket(&socket_path);
            log_event("warn", "daemon_shutdown_forced", json!({"reason": reason}));
            return Err(if reason == "grace_expired" {
                DaemonError::ShutdownTimedOut
            } else {
                DaemonError::ShutdownForced
            });
        }

        if let Err(err) = lock_health(&health).set_state(HealthState::Stopped) {
            remove_socket(&socket_path);
            log_event("error", "health_write_failed", json!({"kind": err.code()}));
            return Err(err);
        }
        remove_socket(&socket_path);
        log_event("info", "daemon_stopped", json!({}));
        Ok(())
    }
}

struct State<P: LlmProvider> {
    config: DaemonConfig,
    provider: Arc<P>,
    store: AsyncMutex<Store>,
    health: Arc<StdMutex<HealthManager>>,
    shutting_down: AtomicBool,
}

impl<P: LlmProvider + 'static> State<P> {
    async fn handle_line(&self, line: &str) -> DaemonResponse {
        let value: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => {
                return DaemonResponse::error(None, "invalid_json", "request is not valid JSON")
            }
        };
        let op = match value.get("op").and_then(Value::as_str) {
            Some(op) => op.to_string(),
            None => {
                return DaemonResponse::error(
                    None,
                    "invalid_request",
                    "missing or invalid 'op' string",
                )
            }
        };

        match op.as_str() {
            "health" => {
                let snapshot = lock_health(&self.health).snapshot();
                DaemonResponse::health(snapshot)
            }
            "turn" => {
                let request: TurnRequest = match serde_json::from_value(value) {
                    Ok(request) => request,
                    Err(_) => {
                        return DaemonResponse::error(
                            Some("turn"),
                            "invalid_request",
                            "turn request requires string fields 'session_id' and 'prompt'",
                        )
                    }
                };
                if let Err(message) = request.validate() {
                    return DaemonResponse::error(Some("turn"), "invalid_request", message);
                }
                self.handle_turn(request).await
            }
            _ => DaemonResponse::error(None, "unknown_op", "unknown operation"),
        }
    }

    async fn handle_turn(&self, request: TurnRequest) -> DaemonResponse {
        if self.shutting_down.load(Ordering::SeqCst) {
            return DaemonResponse::error(Some("turn"), "shutting_down", "daemon is shutting down");
        }

        let mut store = self.store.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return DaemonResponse::error(Some("turn"), "shutting_down", "daemon is shutting down");
        }
        match lock_health(&self.health).begin_turn() {
            Ok(true) => {}
            Ok(false) => {
                return DaemonResponse::error(
                    Some("turn"),
                    "shutting_down",
                    "daemon is shutting down",
                )
            }
            Err(err) => {
                log_event("error", "health_write_failed", json!({"kind": err.code()}));
                return DaemonResponse::error(
                    Some("turn"),
                    "internal_error",
                    "could not update health state",
                );
            }
        }

        log_event(
            "info",
            "turn_started",
            json!({"session_id": request.session_id}),
        );
        let mut events = Vec::new();
        let outcome = self.execute_turn(&mut store, &request, &mut events).await;
        let response = match outcome {
            Ok((answer, metrics)) => {
                let summary = MetricsSummary::from(&metrics);
                if let Err(err) = lock_health(&self.health).finish_turn(true) {
                    log_event("warn", "health_write_failed", json!({"kind": err.code()}));
                }
                log_event(
                    "info",
                    "turn_completed",
                    json!({"session_id": request.session_id}),
                );
                DaemonResponse::turn_success(&request.session_id, answer, summary, events)
            }
            Err(failure) => {
                if let Err(err) = lock_health(&self.health).finish_turn(false) {
                    log_event("warn", "health_write_failed", json!({"kind": err.code()}));
                }
                log_event(
                    "warn",
                    "turn_failed",
                    json!({"session_id": request.session_id, "code": failure.code}),
                );
                DaemonResponse::turn_error(
                    &request.session_id,
                    failure.code,
                    failure.message,
                    events,
                )
            }
        };
        response
    }

    async fn execute_turn(
        &self,
        store: &mut Store,
        request: &TurnRequest,
        events: &mut Vec<EventRecord>,
    ) -> Result<(String, TurnMetrics), TurnFailure> {
        let stored_messages = store
            .load_messages(&request.session_id)
            .map_err(|err| TurnFailure::new("persistence_error", format!("load failed: {err}")))?;
        let is_new_session = stored_messages.is_empty();

        let (history, next_turn_index) = if is_new_session {
            let history = SessionHistory::from_messages(vec![ConversationMessage {
                role: ConversationRole::System,
                content: self.config.system_prompt.clone(),
            }])
            .map_err(|err| {
                TurnFailure::new(
                    "history_invalid",
                    format!("could not build initial history: {err}"),
                )
            })?;
            (history, 0u32)
        } else {
            let next_turn_index = u32::try_from(
                stored_messages
                    .iter()
                    .filter(|message| message.role == MessageRole::User)
                    .count(),
            )
            .map_err(|_| {
                TurnFailure::new("session_overflow", "too many stored turns for this session")
            })?;
            let messages = stored_messages
                .into_iter()
                .map(|message| ConversationMessage {
                    role: match message.role {
                        MessageRole::System => ConversationRole::System,
                        MessageRole::User => ConversationRole::User,
                        MessageRole::Assistant => ConversationRole::Assistant,
                    },
                    content: message.content,
                })
                .collect();
            let mut history = SessionHistory::from_messages(messages).map_err(|err| {
                TurnFailure::new(
                    "history_invalid",
                    format!("stored history is invalid: {err}"),
                )
            })?;
            if let Some(report) = history.compact_to_budget(
                self.config.engine_config.history_max_chars,
                self.config.engine_config.history_keep_recent_turns,
            ) {
                events.push(EventRecord::HistoryCompacted {
                    removed: report.removed,
                    kept: report.kept,
                });
            }
            (history, next_turn_index)
        };

        let mut engine = TacetEngine::with_history(
            SharedProvider(Arc::clone(&self.provider)),
            history,
            tacet_tools::default_tools(),
            self.config.engine_config.clone(),
        )
        .map_err(|err| {
            TurnFailure::new(
                "history_invalid",
                format!("could not restore engine history: {err}"),
            )
        })?;

        let (answer, metrics) = engine
            .run_turn(&request.prompt, |event| {
                events.push(EventRecord::from(event));
            })
            .await
            .map_err(|err| TurnFailure::new("provider_error", err))?;

        let archived_payload = match if metrics.tool_calls_count > 0 {
            engine.archived_turns().last()
        } else {
            None
        } {
            Some(turn) => Some((
                next_turn_index,
                serde_json::to_value(turn).map_err(|err| {
                    TurnFailure::new(
                        "persistence_error",
                        format!("could not serialize archived turn: {err}"),
                    )
                })?,
            )),
            None => None,
        };

        // All store writes happen after the engine succeeded, synchronously and
        // in a single store transaction, so a forced task abort cannot leave a
        // partial new session or partial turn behind.
        let archived = archived_payload
            .as_ref()
            .map(|(index, payload)| (*index, payload));
        if is_new_session {
            store
                .create_session_with_turn(
                    &request.session_id,
                    &self.config.system_prompt,
                    &request.prompt,
                    &answer,
                    archived,
                )
                .map_err(|err| persistence_failure(err, "turn"))?;
        } else {
            store
                .append_turn(&request.session_id, &request.prompt, &answer, archived)
                .map_err(|err| persistence_failure(err, "turn"))?;
        }

        Ok((answer, metrics))
    }
}

struct TurnFailure {
    code: &'static str,
    message: String,
}

impl TurnFailure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn persistence_failure(err: StoreError, action: &str) -> TurnFailure {
    let code = if matches!(err, StoreError::ArchivedPayloadTooLarge { .. }) {
        "archive_too_large"
    } else {
        "persistence_error"
    };
    TurnFailure::new(code, format!("could not persist {action}: {err}"))
}

struct SharedProvider<P>(Arc<P>);

impl<P: LlmProvider> LlmProvider for SharedProvider<P> {
    fn complete<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        self.0
            .complete(history, current_user_input, scratchpad, tools, nudge)
    }
}

async fn handle_connection<P: LlmProvider + 'static>(
    stream: UnixStream,
    state: Arc<State<P>>,
    shutdown_rx: &mut watch::Receiver<ShutdownPhase>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut watch_open = true;

    loop {
        if current_shutdown_phase(shutdown_rx).is_some() {
            break;
        }
        let read = tokio::select! {
            biased;
            changed = shutdown_rx.changed(), if watch_open => {
                match changed {
                    Ok(()) => {
                        if current_shutdown_phase(shutdown_rx).is_some() {
                            break;
                        }
                        continue;
                    }
                    Err(_) => {
                        watch_open = false;
                        continue;
                    }
                }
            }
            read = read_bounded_line(&mut reader, MAX_REQUEST_BYTES) => read,
        };
        let response = match read {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::TooLarge) => DaemonResponse::error(
                None,
                "request_too_large",
                format!("request line exceeds {MAX_REQUEST_BYTES} bytes"),
            ),
            Ok(BoundedLine::InvalidUtf8) => {
                DaemonResponse::error(None, "invalid_json", "request is not valid UTF-8 JSON")
            }
            Ok(BoundedLine::Line(line)) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                state.handle_line(trimmed).await
            }
            Err(_) => break,
        };
        let encoded = serde_json::to_vec(&response).unwrap_or_else(|_| {
            br#"{"ok":false,"error":{"code":"internal_error","message":"response serialization failed"}}"#.to_vec()
        });
        if write_half.write_all(&encoded).await.is_err() {
            break;
        }
        if write_half.write_all(b"\n").await.is_err() {
            break;
        }
        if write_half.flush().await.is_err() {
            break;
        }
    }
}

enum BoundedLine {
    Eof,
    Line(String),
    InvalidUtf8,
    TooLarge,
}

/// Reads one newline-delimited request without growing memory past `max_bytes`.
/// An oversized line is drained until its newline so the connection stays usable.
async fn read_bounded_line<R>(reader: &mut R, max_bytes: usize) -> std::io::Result<BoundedLine>
where
    R: AsyncBufRead + Unpin,
{
    let mut buf = Vec::new();
    let mut too_large = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if too_large {
                return Ok(BoundedLine::TooLarge);
            }
            if buf.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            return Ok(match String::from_utf8(buf) {
                Ok(line) => BoundedLine::Line(line),
                Err(_) => BoundedLine::InvalidUtf8,
            });
        }
        if let Some(newline_index) = available.iter().position(|byte| *byte == b'\n') {
            if !too_large {
                if buf.len().saturating_add(newline_index) > max_bytes {
                    too_large = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(&available[..newline_index]);
                }
            }
            reader.consume(newline_index + 1);
            break;
        }
        let chunk_len = available.len();
        if !too_large {
            if buf.len().saturating_add(chunk_len) > max_bytes {
                too_large = true;
                buf.clear();
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(chunk_len);
    }
    if too_large {
        return Ok(BoundedLine::TooLarge);
    }
    Ok(match String::from_utf8(buf) {
        Ok(line) => BoundedLine::Line(line),
        Err(_) => BoundedLine::InvalidUtf8,
    })
}

fn current_shutdown_phase(rx: &watch::Receiver<ShutdownPhase>) -> Option<ShutdownPhase> {
    match *rx.borrow() {
        ShutdownPhase::Running => None,
        phase => Some(phase),
    }
}

fn bind_listener(path: &Path) -> Result<UnixListener, DaemonError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    if path.exists() {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.file_type().is_socket() {
            return Err(DaemonError::InvalidSocketPath(path.to_path_buf()));
        }
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(DaemonError::SocketInUse(path.to_path_buf()));
        }
        fs::remove_file(path)?;
    }

    let listener = UnixListener::bind(path)?;
    if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_file(path);
        return Err(err.into());
    }
    Ok(listener)
}

fn remove_socket(path: &Path) {
    if path.exists() {
        let _ = fs::remove_file(path);
    }
}

fn initialize_health(health: &Arc<StdMutex<HealthManager>>) -> Result<(), DaemonError> {
    let mut guard = lock_health(health);
    guard.set_state(HealthState::Starting)?;
    guard.set_state(HealthState::Ready)?;
    Ok(())
}

fn write_final_health(health: &Arc<StdMutex<HealthManager>>, state: HealthState) {
    if let Err(err) = lock_health(health).set_state(state) {
        log_event("error", "health_write_failed", json!({"kind": err.code()}));
    }
}

fn lock_health(health: &Arc<StdMutex<HealthManager>>) -> StdMutexGuard<'_, HealthManager> {
    health
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn log_event(level: &str, event: &str, fields: Value) {
    let mut record = serde_json::Map::new();
    record.insert("ts".to_string(), json!(now_unix()));
    record.insert("level".to_string(), json!(level));
    record.insert("event".to_string(), json!(event));
    if let Value::Object(fields) = fields {
        for (key, value) in fields {
            record.insert(key, value);
        }
    }
    eprintln!("{}", Value::Object(record));
}
