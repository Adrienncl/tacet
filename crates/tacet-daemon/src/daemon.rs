//! Socket server, durable turn execution, health transitions and graceful shutdown.

use std::fs;
use std::future::Future;
use std::net::SocketAddr;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard as StdMutexGuard, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::{watch, Mutex as AsyncMutex};
use tokio::task::JoinSet;

use tacet_core::engine::TacetEngine;
use tacet_core::llm::{LlmProvider, LlmResponse};
use tacet_core::memory::{ConversationMessage, ConversationRole, SessionHistory, TurnScratchpad};
use tacet_core::metrics::TurnMetrics;
use tacet_core::tool::ToolSpec;
use tacet_store::{
    CompletedTurn, MessageRole, SchedulerRunUpdate, Store, StoreError, TurnAccounting,
    TurnMetricsRecord,
};

use crate::api::{router as api_router, ApiState, EventHub};
use crate::config::{validate_api_bind, DaemonConfig, SessionLimitKind};
use crate::error::DaemonError;
use crate::health::{now_unix, HealthManager, HealthState, SchedulerHealth};
use crate::protocol::{DaemonResponse, EventRecord, MetricsSummary, TurnRequest};
use crate::scheduler::{self, utc_day_string, CronSchedule, ScheduleJob};

/// Maximum accepted request line size in bytes (excluding the trailing newline).
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShutdownPhase {
    Running,
    Graceful,
    Force,
}

pub(crate) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Headless daemon generic over its `LlmProvider`.
pub struct Daemon<P: LlmProvider> {
    config: DaemonConfig,
    provider: Arc<P>,
    clock: Clock,
    api_addr_slot: Option<Arc<OnceLock<SocketAddr>>>,
}

impl<P: LlmProvider + 'static> Daemon<P> {
    /// Creates a daemon from explicit paths, engine settings and a provider.
    pub fn new(config: DaemonConfig, provider: P) -> Self {
        Self {
            config,
            provider: Arc::new(provider),
            clock: Arc::new(now_unix),
            api_addr_slot: None,
        }
    }

    /// Overrides the UTC wall clock used for schedules and daily limits.
    /// Useful for deterministic tests with paused Tokio time.
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    /// Supplies a shared slot filled with the actual bound HTTP API address
    /// once the listener is bound (useful with ephemeral `127.0.0.1:0` ports).
    pub fn with_api_addr_slot(mut self, slot: Arc<OnceLock<SocketAddr>>) -> Self {
        self.api_addr_slot = Some(slot);
        self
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
        let Daemon {
            config,
            provider,
            clock,
            api_addr_slot,
        } = self;
        validate_api_bind(config.api_bind)?;
        if config.api_event_queue_capacity == 0 {
            return Err(DaemonError::InvalidApiConfig(
                "api_event_queue_capacity must be greater than zero".to_string(),
            ));
        }
        if config.api_sse_keepalive.is_zero() {
            return Err(DaemonError::InvalidApiConfig(
                "api_sse_keepalive must be greater than zero".to_string(),
            ));
        }
        let schedules = scheduler::load_schedules(&config.schedules_path)?;
        let listener = bind_listener(&config.socket_path)?;
        let api_listener = match TcpListener::bind(config.api_bind).await {
            Ok(listener) => listener,
            Err(err) => {
                remove_socket(&config.socket_path);
                return Err(DaemonError::ApiBind(err));
            }
        };
        let bound_api_addr = match api_listener.local_addr() {
            Ok(addr) => addr,
            Err(err) => {
                remove_socket(&config.socket_path);
                return Err(DaemonError::ApiBind(err));
            }
        };
        if let Some(slot) = api_addr_slot.as_ref() {
            let _ = slot.set(bound_api_addr);
        }
        let mut store =
            match Store::open_with_retention(&config.database_path, config.retention_policy) {
                Ok(store) => store,
                Err(err) => {
                    remove_socket(&config.socket_path);
                    return Err(err.into());
                }
            };
        let api_store = match Store::open_read_only(&config.database_path) {
            Ok(store) => store,
            Err(err) => {
                remove_socket(&config.socket_path);
                return Err(err.into());
            }
        };
        let clock_now = (clock)();
        let active_ids: Vec<String> = schedules.iter().map(|job| job.id.clone()).collect();
        if let Err(err) = store.prune_scheduler_jobs(&active_ids) {
            remove_socket(&config.socket_path);
            return Err(err.into());
        }
        for job in schedules.iter().filter(|job| job.enabled) {
            let next_run_at = match job.schedule.next_after(clock_now) {
                Some(next) => next,
                None => {
                    remove_socket(&config.socket_path);
                    return Err(DaemonError::ScheduleConfig(format!(
                        "schedule '{}' has no upcoming occurrence",
                        job.id
                    )));
                }
            };
            if let Err(err) =
                store.initialize_scheduler_job(&job.id, &job.session_id, next_run_at, clock_now)
            {
                remove_socket(&config.socket_path);
                return Err(err.into());
            }
        }
        let health = Arc::new(StdMutex::new(HealthManager::new(
            config.health_path.clone(),
        )));
        let initial_scheduler_health =
            match scheduler::health_summary(&store, &schedules, &config.session_limits) {
                Ok(summary) => summary,
                Err(err) => {
                    remove_socket(&config.socket_path);
                    return Err(err.into());
                }
            };
        if let Err(err) = initialize_health(&health, initial_scheduler_health) {
            remove_socket(&config.socket_path);
            return Err(err);
        }

        let shutdown_grace = config.shutdown_grace;
        let socket_path = config.socket_path.clone();
        let events = Arc::new(EventHub::new(
            config.api_event_queue_capacity,
            Arc::clone(&clock),
        ));
        let api_state = ApiState::new(
            Arc::new(StdMutex::new(api_store)),
            Arc::clone(&health),
            Arc::clone(&events),
            shutdown_rx.clone(),
            config.api_sse_keepalive,
        );
        let state = Arc::new(State {
            config: config.clone(),
            provider,
            store: AsyncMutex::new(store),
            health: Arc::clone(&health),
            shutting_down: AtomicBool::new(false),
            clock: Arc::clone(&clock),
            events,
        });
        let enabled_jobs = schedules.iter().filter(|job| job.enabled).count();
        log_event(
            "info",
            "daemon_ready",
            json!({
                "pid": std::process::id(),
                "scheduled_jobs": enabled_jobs,
                "api_addr": bound_api_addr.to_string(),
            }),
        );

        let mut tasks = JoinSet::new();
        {
            let scheduler_state = Arc::clone(&state);
            let scheduler_jobs = schedules.clone();
            let mut scheduler_shutdown = shutdown_rx.clone();
            tasks.spawn(async move {
                run_scheduler(scheduler_state, scheduler_jobs, &mut scheduler_shutdown).await;
            });
        }
        {
            let app = api_router(api_state);
            let mut api_shutdown = shutdown_rx.clone();
            tasks.spawn(async move {
                let shutdown_future = async move {
                    if current_shutdown_phase(&api_shutdown).is_some() {
                        return;
                    }
                    while api_shutdown.changed().await.is_ok() {
                        if current_shutdown_phase(&api_shutdown).is_some() {
                            break;
                        }
                    }
                };
                if axum::serve(api_listener, app)
                    .with_graceful_shutdown(shutdown_future)
                    .await
                    .is_err()
                {
                    log_event("error", "api_server_failed", json!({"kind": "io_error"}));
                }
                log_event("info", "api_server_stopped", json!({}));
            });
        }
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
                            tasks.spawn(async move {
                                handle_connection(stream, connection_state, &mut connection_shutdown)
                                    .await;
                            });
                        }
                        Err(_) => {
                            log_event("warn", "accept_failed", json!({}));
                        }
                    }
                }
                joined = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(Err(_)) = joined {
                        log_event("warn", "connection_task_failed", json!({}));
                    }
                }
            }
        };

        state.shutting_down.store(true, Ordering::SeqCst);
        drop(listener);

        if forced_phase {
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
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
        while !tasks.is_empty() {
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
                joined = tokio::time::timeout_at(deadline, tasks.join_next()) => {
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
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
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
    clock: Clock,
    events: Arc<EventHub>,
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
        let (outcome, events) = self.run_turn_pipeline(&request, None).await;
        match outcome {
            Ok(success) => DaemonResponse::turn_success(
                &request.session_id,
                success.answer,
                MetricsSummary::from(&success.metrics),
                events,
            ),
            Err(failure) => DaemonResponse::turn_error(
                &request.session_id,
                failure.code,
                failure.message,
                events,
            ),
        }
    }

    async fn run_turn_pipeline(
        &self,
        request: &TurnRequest,
        scheduled: Option<&ScheduledRunContext>,
    ) -> (Result<TurnSuccess, TurnFailure>, Vec<EventRecord>) {
        if self.shutting_down.load(Ordering::SeqCst) {
            return (
                Err(TurnFailure::new("shutting_down", "daemon is shutting down")),
                Vec::new(),
            );
        }

        let mut store = self.store.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return (
                Err(TurnFailure::new("shutting_down", "daemon is shutting down")),
                Vec::new(),
            );
        }

        let now = (self.clock)();
        let day = utc_day_string(now);
        let usage = match store.load_daily_usage(&request.session_id, &day) {
            Ok(usage) => usage,
            Err(err) => {
                return (
                    Err(TurnFailure::new(
                        "persistence_error",
                        format!("could not load daily usage: {err}"),
                    )),
                    Vec::new(),
                )
            }
        };
        let turns_used = usage.as_ref().map_or(0, |usage| usage.turns);
        let tokens_used = usage.as_ref().map_or(0, |usage| usage.tokens);
        if let Some(kind) = self.config.session_limits.exceeded(turns_used, tokens_used) {
            let failure = match kind {
                SessionLimitKind::Turns => TurnFailure::new(
                    "session_limit_exceeded",
                    format!(
                        "daily turn limit exceeded for this session (limit: {})",
                        self.config.session_limits.max_turns_per_day
                    ),
                ),
                SessionLimitKind::Tokens => TurnFailure::new(
                    "session_limit_exceeded",
                    format!(
                        "daily token limit exceeded for this session (limit: {})",
                        self.config.session_limits.max_tokens_per_day
                    ),
                ),
            };
            let mut fields = turn_log_fields(&request.session_id, scheduled);
            fields["code"] = json!(failure.code);
            log_event("warn", "turn_failed", fields);
            return (Err(failure), Vec::new());
        }

        match lock_health(&self.health).begin_turn() {
            Ok(true) => {}
            Ok(false) => {
                return (
                    Err(TurnFailure::new("shutting_down", "daemon is shutting down")),
                    Vec::new(),
                )
            }
            Err(err) => {
                log_event("error", "health_write_failed", json!({"kind": err.code()}));
                return (
                    Err(TurnFailure::new(
                        "internal_error",
                        "could not update health state",
                    )),
                    Vec::new(),
                );
            }
        }

        log_event(
            "info",
            "turn_started",
            turn_log_fields(&request.session_id, scheduled),
        );
        let mut events = Vec::new();
        let outcome = self
            .execute_turn(&mut store, request, &day, scheduled, &mut events)
            .await;
        match outcome {
            Ok(success) => {
                if let Err(err) = lock_health(&self.health).finish_turn(true) {
                    log_event("warn", "health_write_failed", json!({"kind": err.code()}));
                }
                let mut fields = turn_log_fields(&request.session_id, scheduled);
                fields["tokens"] = json!(success.metrics.total_tokens());
                log_event("info", "turn_completed", fields);
                (Ok(success), events)
            }
            Err(failure) => {
                if let Err(err) = lock_health(&self.health).finish_turn(false) {
                    log_event("warn", "health_write_failed", json!({"kind": err.code()}));
                }
                let mut fields = turn_log_fields(&request.session_id, scheduled);
                fields["code"] = json!(failure.code);
                log_event("warn", "turn_failed", fields);
                (Err(failure), events)
            }
        }
    }

    async fn execute_turn(
        &self,
        store: &mut Store,
        request: &TurnRequest,
        day: &str,
        scheduled: Option<&ScheduledRunContext>,
        events: &mut Vec<EventRecord>,
    ) -> Result<TurnSuccess, TurnFailure> {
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
                let record = EventRecord::HistoryCompacted {
                    removed: report.removed,
                    kept: report.kept,
                };
                self.events.publish(&request.session_id, record.clone());
                events.push(record);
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

        let event_hub = Arc::clone(&self.events);
        let event_session_id = request.session_id.clone();
        let mut completed_event: Option<EventRecord> = None;
        let (answer, metrics) = engine
            .run_turn(&request.prompt, |event| {
                let record = EventRecord::from(event);
                if matches!(record, EventRecord::TurnCompleted { .. }) {
                    // Publish `turn_completed` only after the store transaction
                    // succeeded, so a failed persistence never claims success.
                    completed_event = Some(record.clone());
                } else {
                    event_hub.publish(&event_session_id, record.clone());
                }
                events.push(record);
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

        let tokens = u64::from(metrics.total_tokens());
        let scheduler_update = scheduled.map(|context| {
            let now_after = (self.clock)();
            let next_run_at = context
                .schedule
                .next_after(now_after)
                .unwrap_or_else(|| now_after.saturating_add(60));
            SchedulerRunUpdate {
                job_id: context.job_id.as_str(),
                session_id: request.session_id.as_str(),
                due_at: context.due_at,
                next_run_at,
                outcome: "success",
                tokens,
                error_code: None,
            }
        });
        let next_run_at = scheduler_update.map(|update| update.next_run_at);
        let accounting = TurnAccounting {
            day,
            tokens,
            scheduler: scheduler_update,
        };

        let metrics_summary = serde_json::to_value(MetricsSummary::from(&metrics))
            .map_err(|err| persistence_failure(err.into(), "turn metrics"))?;

        // All store writes happen after the engine succeeded, synchronously and
        // in a single store transaction, so a forced task abort cannot leave a
        // partial new session or partial turn behind.
        let archived = archived_payload
            .as_ref()
            .map(|(index, payload)| (*index, payload));
        let completion = CompletedTurn {
            archived_turn: archived,
            accounting: &accounting,
            metrics: TurnMetricsRecord {
                turn_index: next_turn_index,
                summary: &metrics_summary,
            },
        };
        if is_new_session {
            store
                .create_session_with_completed_turn(
                    &request.session_id,
                    &self.config.system_prompt,
                    &request.prompt,
                    &answer,
                    completion,
                )
                .map_err(|err| persistence_failure(err, "turn"))?;
        } else {
            store
                .append_completed_turn(&request.session_id, &request.prompt, &answer, completion)
                .map_err(|err| persistence_failure(err, "turn"))?;
        }
        if let Some(record) = completed_event {
            self.events.publish(&request.session_id, record);
        }

        Ok(TurnSuccess {
            answer,
            metrics,
            next_run_at,
        })
    }
}

struct ScheduledRunContext {
    job_id: String,
    due_at: i64,
    schedule: CronSchedule,
}

struct TurnSuccess {
    answer: String,
    metrics: TurnMetrics,
    next_run_at: Option<i64>,
}

fn turn_log_fields(session_id: &str, scheduled: Option<&ScheduledRunContext>) -> Value {
    let mut fields = json!({"session_id": session_id});
    if let Some(context) = scheduled {
        fields["job_id"] = json!(context.job_id);
    }
    fields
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

async fn run_scheduler<P: LlmProvider + 'static>(
    state: Arc<State<P>>,
    jobs: Vec<ScheduleJob>,
    shutdown_rx: &mut watch::Receiver<ShutdownPhase>,
) {
    log_event(
        "info",
        "scheduler_started",
        json!({
            "enabled_jobs": jobs.iter().filter(|job| job.enabled).count(),
        }),
    );
    let mut watch_open = true;
    loop {
        if current_shutdown_phase(shutdown_rx).is_some() {
            break;
        }
        let now = (state.clock)();
        let selection = {
            let mut store = state.store.lock().await;
            let mut due: Option<(i64, ScheduleJob)> = None;
            let mut earliest: Option<i64> = None;
            let mut store_failed = false;
            for job in jobs.iter().filter(|job| job.enabled) {
                let state_row = match store.load_scheduler_job(&job.id) {
                    Ok(Some(row)) => row,
                    Ok(None) => {
                        let next = job
                            .schedule
                            .next_after(now)
                            .unwrap_or_else(|| now.saturating_add(60));
                        if store
                            .initialize_scheduler_job(&job.id, &job.session_id, next, now)
                            .is_err()
                        {
                            store_failed = true;
                            break;
                        }
                        match store.load_scheduler_job(&job.id) {
                            Ok(Some(row)) => row,
                            _ => {
                                store_failed = true;
                                break;
                            }
                        }
                    }
                    Err(_) => {
                        store_failed = true;
                        break;
                    }
                };
                if state_row.next_run_at <= now {
                    let replace = due.as_ref().is_none_or(|(time, selected)| {
                        state_row.next_run_at < *time
                            || (state_row.next_run_at == *time && job.id < selected.id)
                    });
                    if replace {
                        due = Some((state_row.next_run_at, job.clone()));
                    }
                } else {
                    earliest = Some(match earliest {
                        Some(current) => current.min(state_row.next_run_at),
                        None => state_row.next_run_at,
                    });
                }
            }
            if store_failed {
                Err(())
            } else {
                Ok((due, earliest))
            }
        };

        match selection {
            Err(()) => {
                log_event(
                    "error",
                    "scheduler_state_error",
                    json!({"kind": "store_error"}),
                );
                if !wait_scheduler_sleep(shutdown_rx, &mut watch_open, Some(1)).await {
                    break;
                }
            }
            Ok((Some((due_at, job)), _)) => {
                let request = TurnRequest {
                    session_id: job.session_id.clone(),
                    prompt: job.prompt.clone(),
                };
                let context = ScheduledRunContext {
                    job_id: job.id.clone(),
                    due_at,
                    schedule: job.schedule.clone(),
                };
                let (outcome, _events) = state.run_turn_pipeline(&request, Some(&context)).await;
                let now_after = (state.clock)();
                let next_run_at = job
                    .schedule
                    .next_after(now_after)
                    .unwrap_or_else(|| now_after.saturating_add(60));
                match outcome {
                    Ok(success) => {
                        let tokens = u64::from(success.metrics.total_tokens());
                        let next_run_at = success.next_run_at.unwrap_or(next_run_at);
                        log_event(
                            "info",
                            "scheduled_job_completed",
                            json!({
                                "job_id": job.id.as_str(),
                                "session_id": job.session_id.as_str(),
                                "outcome": "success",
                                "tokens": tokens,
                                "next_run_at": next_run_at,
                            }),
                        );
                        state.events.publish(
                            &job.session_id,
                            EventRecord::SchedulerRunFinished {
                                job_id: job.id.clone(),
                                outcome: "success".to_string(),
                                tokens,
                                error_code: None,
                                next_run_at,
                            },
                        );
                    }
                    Err(failure) if failure.code == "shutting_down" => break,
                    Err(failure) => {
                        let store_result = {
                            let mut store = state.store.lock().await;
                            let update = SchedulerRunUpdate {
                                job_id: job.id.as_str(),
                                session_id: job.session_id.as_str(),
                                due_at,
                                next_run_at,
                                outcome: "failed",
                                tokens: 0,
                                error_code: Some(failure.code),
                            };
                            store.record_scheduler_run(&update)
                        };
                        if store_result.is_err() {
                            log_event(
                                "error",
                                "scheduler_run_record_failed",
                                json!({
                                    "job_id": job.id.as_str(),
                                    "session_id": job.session_id.as_str(),
                                    "kind": "store_error",
                                }),
                            );
                        }
                        log_event(
                            "warn",
                            "scheduled_job_failed",
                            json!({
                                "job_id": job.id.as_str(),
                                "session_id": job.session_id.as_str(),
                                "outcome": "failed",
                                "tokens": 0,
                                "error": failure.code,
                                "next_run_at": next_run_at,
                            }),
                        );
                        state.events.publish(
                            &job.session_id,
                            EventRecord::SchedulerRunFinished {
                                job_id: job.id.clone(),
                                outcome: "failed".to_string(),
                                tokens: 0,
                                error_code: Some(failure.code.to_string()),
                                next_run_at,
                            },
                        );
                    }
                }
                refresh_scheduler_health(&state, &jobs).await;
            }
            Ok((None, earliest)) => {
                let sleep_secs = earliest.map(|time| (time - now).max(1) as u64);
                if !wait_scheduler_sleep(shutdown_rx, &mut watch_open, sleep_secs).await {
                    break;
                }
            }
        }
    }
    log_event("info", "scheduler_stopped", json!({}));
}

async fn wait_scheduler_sleep(
    shutdown_rx: &mut watch::Receiver<ShutdownPhase>,
    watch_open: &mut bool,
    sleep_secs: Option<u64>,
) -> bool {
    if current_shutdown_phase(shutdown_rx).is_some() {
        return false;
    }
    if *watch_open {
        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                match changed {
                    Ok(()) => return current_shutdown_phase(shutdown_rx).is_none(),
                    Err(_) => {
                        *watch_open = false;
                    }
                }
            }
            _ = async {
                match sleep_secs {
                    Some(secs) => tokio::time::sleep(Duration::from_secs(secs)).await,
                    None => std::future::pending::<()>().await,
                }
            } => return true,
        }
    }
    match sleep_secs {
        Some(secs) => {
            tokio::time::sleep(Duration::from_secs(secs)).await;
            current_shutdown_phase(shutdown_rx).is_none()
        }
        None => false,
    }
}

async fn refresh_scheduler_health<P: LlmProvider>(state: &State<P>, jobs: &[ScheduleJob]) {
    let summary = {
        let store = state.store.lock().await;
        scheduler::health_summary(&store, jobs, &state.config.session_limits)
    };
    match summary {
        Ok(summary) => {
            if let Err(err) = lock_health(&state.health).set_scheduler(summary) {
                log_event("warn", "health_write_failed", json!({"kind": err.code()}));
            }
        }
        Err(_) => log_event(
            "error",
            "scheduler_health_failed",
            json!({"kind": "store_error"}),
        ),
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

pub(crate) fn current_shutdown_phase(rx: &watch::Receiver<ShutdownPhase>) -> Option<ShutdownPhase> {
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

fn initialize_health(
    health: &Arc<StdMutex<HealthManager>>,
    scheduler: SchedulerHealth,
) -> Result<(), DaemonError> {
    let mut guard = lock_health(health);
    guard.set_scheduler(scheduler)?;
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

pub(crate) fn log_event(level: &str, event: &str, fields: Value) {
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
