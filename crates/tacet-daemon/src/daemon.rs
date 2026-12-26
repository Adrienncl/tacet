//! Socket server, durable turn execution, health transitions and graceful shutdown.

use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::net::SocketAddr;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard as StdMutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::sync::{broadcast, watch, Mutex as AsyncMutex};
use tokio::task::{JoinHandle, JoinSet};

use tacet_core::cancellation::CancellationToken;
use tacet_core::engine::{
    is_budget_exceeded_error, TacetEngine, BUDGET_EXCEEDED_MARKER, TURN_CANCELLED,
};
use tacet_core::instructions::{system_prompt_char_budget, SKILLS_CATALOG_HEADER};
use tacet_core::llm::{LlmProvider, LlmResponse};
use tacet_core::memory::{ConversationMessage, ConversationRole, SessionHistory, TurnScratchpad};
use tacet_core::metrics::TurnMetrics;
use tacet_core::permissions::{
    AgentPermissionGate, AllowAllGate, PermissionRulesConfig, RuleBasedPermissionGate,
    ToolPermissionGate,
};
use tacet_core::skills::discover_skills;
use tacet_core::tool::{Tool, ToolSpec};
use tacet_drivers::agents::{AgentHandoff, AgentProfile, HandoffArtifact};
use tacet_drivers::{build_driver, ApiDriver, DriverKind};
use tacet_store::{
    AuditEventInput, CompletedTurn, ConnectorBinding, MemoryCategory, MemoryEntry, MessageRole,
    Routine, RoutineRun, RoutineStep, RoutineTriggerMode, SchedulerRunUpdate, Session, Store,
    StoreError, TaskBudgetKind, TaskRunState, TurnAccounting, TurnMetricsRecord,
    DEFAULT_MEMORY_SCOPE,
};
use tacet_tools::process::{configure_process_group, ProcessGroupGuard};

use crate::agents_admin::{resolve_mention_routing, MentionRouting};
use crate::api::{
    router as api_router, router_local_ipc as api_router_local_ipc, serve as serve_api, ApiState,
    EventHub, StreamEvent,
};
use crate::approval::{
    ApprovalManager, ApprovalWaitOutcome, DaemonApprovalGate, MAX_PENDING_APPROVALS,
};
use crate::browser::{build_browser_tools, BrowserManager};
use crate::config::{
    resolve_api_token, validate_api_bind, DaemonConfig, SessionLimitKind,
    MAX_API_TASK_STDERR_BYTES, MAX_API_TASK_STDOUT_BYTES,
};
use crate::connectors::{ActivateConnectorRequest, ConnectorFailure};
use crate::driver_provider::{
    resolve_driver_config, DaemonPermissionGateSlot, DriverLlmProvider, SharedDriverState,
};
use crate::error::DaemonError;
use crate::health::{
    now_unix, EmergencyStopHealth, HealthManager, HealthState, SchedulerHealth, TaskBudgetHealth,
};
use crate::ipc::{bind_api_ipc_listener, remove_api_ipc_socket, serve_api_ipc};
use crate::memory_tools::{
    apply_system_context_addendum, format_agent_context_block, load_scoped_memory_for_turn,
    RecallMemoryTool, SaveMemoryTool,
};
use crate::notifications::NotificationDispatcher;
use crate::protocol::{DaemonResponse, EventRecord, MetricsSummary, TurnRequest};
use crate::scheduler::{self, utc_day_string, CronSchedule, ScheduleJob};
use crate::team::{driver_label, load_agent_profile, normalize_agent_name};

/// Maximum accepted request line size in bytes (excluding the trailing newline).
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// Loads optional workspace permission rules. A missing file yields `None`;
/// an unreadable or invalid file returns an error so the daemon fails closed.
pub(crate) fn load_permission_rules(path: &Path) -> Result<Option<PermissionRulesConfig>, String> {
    match fs::read_to_string(path) {
        Ok(contents) => PermissionRulesConfig::from_json(&contents)
            .map(Some)
            .map_err(|err| format!("invalid permission rules in `{}`: {err}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!(
            "failed to read permission rules `{}`: {err}",
            path.display()
        )),
    }
}

/// Builds the daemon permission gate for tests around the default allow-all
/// inner gate.
#[cfg(test)]
pub(crate) fn build_daemon_permission_gate_for_agent(
    rules: Option<PermissionRulesConfig>,
    agent: Option<(&str, Option<&str>)>,
) -> Arc<dyn ToolPermissionGate> {
    build_daemon_permission_gate_with_inner(rules, agent, Arc::new(AllowAllGate))
}

/// Builds the daemon permission gate for an optional attributed agent around a
/// caller-provided inner gate. A named agent uses strict per-agent/per-role
/// rules from `.tacet/permissions.json` and is denied explicitly when no entry
/// exists; unattributed turns keep the daemon-wide allow/deny rules. Those
/// rules always run before the inner interactive approval gate.
pub(crate) fn build_daemon_permission_gate_with_inner(
    rules: Option<PermissionRulesConfig>,
    agent: Option<(&str, Option<&str>)>,
    inner: Arc<dyn ToolPermissionGate>,
) -> Arc<dyn ToolPermissionGate> {
    match agent {
        Some((name, role)) => Arc::new(AgentPermissionGate::new(
            rules.unwrap_or_default(),
            name,
            role.map(str::to_string),
            inner,
        )),
        None => match rules {
            Some(rules) => Arc::new(RuleBasedPermissionGate::new(rules, inner)),
            None => inner,
        },
    }
}

static TASK_SEQ: AtomicU64 = AtomicU64::new(0);
static SESSION_SEQ: AtomicU64 = AtomicU64::new(0);
static ROUTINE_RUN_SEQ: AtomicU64 = AtomicU64::new(0);
const PENDING_TASK_SESSION_ID: &str = "pending";
const MAX_ROUTINE_STEP_TEXT_CHARS: usize = 2_000;

#[derive(Debug)]
pub(crate) enum TaskLaunchError {
    TooMany { max: usize },
    ShuttingDown,
    EmergencyStopped,
    Budget(TaskBudgetKind),
    Store,
    Spawn(String),
}

/// Failure modes when starting a guided routine run.
pub(crate) enum RoutineLaunchError {
    ShuttingDown,
    EmergencyStopped,
    Store,
}

/// Failure modes of an explicit human PR validation request.
pub(crate) enum PrValidationError {
    MergeFailed,
    MergeTimeout,
    Store,
}

/// Setting key prefix storing optional session titles without changing the
/// existing read-only session row schema.
pub(crate) fn session_title_setting_key(session_id: &str) -> String {
    format!("session.title.{session_id}")
}

/// Setting key storing the optional group-thread teammate roster.
pub(crate) fn session_members_setting_key(session_id: &str) -> String {
    format!("session.members.{session_id}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnStartError {
    AlreadyActive,
    TooManyActive,
}

#[derive(Debug, Clone)]
struct ActiveTurnEntry {
    token: CancellationToken,
    agent: Option<String>,
    started_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActiveTurnSnapshot {
    pub session_id: String,
    pub agent: Option<String>,
    pub started_at: i64,
}

/// Result of attempting to delete a session via the HTTP API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeleteSessionOutcome {
    Deleted,
    NotFound,
    ActiveTurn,
}

/// Registry of currently active turns keyed by session id, with one
/// cooperative cancellation token and optional agent attribution per turn.
struct ActiveTurns {
    entries: StdMutex<HashMap<String, ActiveTurnEntry>>,
}

impl ActiveTurns {
    fn new() -> Self {
        Self {
            entries: StdMutex::new(HashMap::new()),
        }
    }

    fn register(
        self: &Arc<Self>,
        session_id: &str,
        agent: Option<String>,
        started_at: i64,
        max_active: usize,
    ) -> Result<ActiveTurnGuard, TurnStartError> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if entries.contains_key(session_id) {
            return Err(TurnStartError::AlreadyActive);
        }
        if entries.len() >= max_active {
            return Err(TurnStartError::TooManyActive);
        }
        let token = CancellationToken::new();
        entries.insert(
            session_id.to_string(),
            ActiveTurnEntry {
                token: token.clone(),
                agent,
                started_at,
            },
        );
        Ok(ActiveTurnGuard {
            registry: Arc::clone(self),
            session_id: session_id.to_string(),
            token,
        })
    }

    fn is_active(&self, session_id: &str) -> bool {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.contains_key(session_id)
    }

    fn interrupt(&self, session_id: &str) -> bool {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match entries.get(session_id) {
            Some(entry) => {
                entry.token.cancel();
                true
            }
            None => false,
        }
    }

    fn interrupt_all(&self) -> Vec<String> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut cancelled = Vec::with_capacity(entries.len());
        for (session_id, entry) in entries.iter() {
            entry.token.cancel();
            cancelled.push(session_id.clone());
        }
        cancelled
    }

    fn interrupt_agent(&self, agent: &str) -> Vec<String> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut cancelled = Vec::new();
        for (session_id, entry) in entries.iter() {
            if entry.agent.as_deref() == Some(agent) {
                entry.token.cancel();
                cancelled.push(session_id.clone());
            }
        }
        cancelled
    }

    fn count_for_agent(&self, agent: &str) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|entry| entry.agent.as_deref() == Some(agent))
            .count()
    }

    fn snapshot(&self) -> Vec<ActiveTurnSnapshot> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut rows: Vec<ActiveTurnSnapshot> = entries
            .iter()
            .map(|(session_id, entry)| ActiveTurnSnapshot {
                session_id: session_id.clone(),
                agent: entry.agent.clone(),
                started_at: entry.started_at,
            })
            .collect();
        rows.sort_by(|left, right| left.session_id.cmp(&right.session_id));
        rows
    }

    fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

#[derive(Debug, Clone, Default)]
struct TaskStopSignal {
    actor: String,
    reason: String,
}

#[derive(Debug, Clone)]
struct ActiveTaskEntry {
    stop: watch::Sender<TaskStopSignal>,
    agent: Option<String>,
}

struct ActiveTaskGuard {
    tasks: Arc<StdMutex<HashMap<String, ActiveTaskEntry>>>,
    task_id: String,
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        self.tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.task_id);
    }
}

struct ActiveTurnGuard {
    registry: Arc<ActiveTurns>,
    session_id: String,
    token: CancellationToken,
}

impl ActiveTurnGuard {
    fn cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    fn token(&self) -> CancellationToken {
        self.token.clone()
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        self.registry
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.session_id);
    }
}

/// Bounded concurrency slots for API-launched task child processes.
struct TaskSlots {
    max: usize,
    active: AtomicUsize,
}

impl TaskSlots {
    fn new(max: usize) -> Self {
        Self {
            max,
            active: AtomicUsize::new(0),
        }
    }

    fn acquire(self: &Arc<Self>) -> Option<TaskSlot> {
        let mut current = self.active.load(Ordering::SeqCst);
        loop {
            if current >= self.max {
                return None;
            }
            match self.active.compare_exchange(
                current,
                current + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => {
                    return Some(TaskSlot {
                        slots: Arc::clone(self),
                    })
                }
                Err(observed) => current = observed,
            }
        }
    }
}

struct TaskSlot {
    slots: Arc<TaskSlots>,
}

impl Drop for TaskSlot {
    fn drop(&mut self) {
        self.slots.active.fetch_sub(1, Ordering::SeqCst);
    }
}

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
    permission_gate_slot: Option<DaemonPermissionGateSlot>,
    driver_state: SharedDriverState,
    dynamic_driver_switching: bool,
}

impl<P: LlmProvider + 'static> Daemon<P> {
    /// Creates a daemon from explicit paths, engine settings and a provider.
    pub fn new(config: DaemonConfig, provider: P) -> Self {
        Self {
            config,
            provider: Arc::new(provider),
            clock: Arc::new(now_unix),
            api_addr_slot: None,
            permission_gate_slot: None,
            driver_state: SharedDriverState::default(),
            dynamic_driver_switching: false,
        }
    }

    /// Enables rebuilding the active provider when `PUT /v1/settings/driver` runs.
    pub fn with_dynamic_driver_switching(mut self) -> Self {
        self.dynamic_driver_switching = true;
        self
    }

    /// Attaches a late-bound permission gate slot for ACP drivers so
    /// `session/request_permission` requests are routed through the daemon's
    /// [`ApprovalManager`] once initialized.
    pub fn with_permission_gate_slot(mut self, slot: DaemonPermissionGateSlot) -> Self {
        self.permission_gate_slot = Some(slot);
        self
    }

    /// Attaches shared driver registry and quota status exposed by
    /// `GET /v1/drivers`.
    pub fn with_driver_state(mut self, state: SharedDriverState) -> Self {
        self.driver_state = state;
        self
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
        let (shutdown_tx, shutdown_rx) = watch::channel(ShutdownPhase::Running);
        #[cfg(unix)]
        let signal_task = {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            let mut sigint =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
            tokio::spawn(async move {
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
            })
        };
        #[cfg(not(unix))]
        let signal_task = tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = shutdown_tx.send(ShutdownPhase::Graceful);
            let _ = tokio::signal::ctrl_c().await;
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
            permission_gate_slot,
            driver_state,
            dynamic_driver_switching,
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
        if config.api_max_active_turns == 0 {
            return Err(DaemonError::InvalidApiConfig(
                "api_max_active_turns must be greater than zero".to_string(),
            ));
        }
        if config.api_max_task_processes == 0 {
            return Err(DaemonError::InvalidApiConfig(
                "api_max_task_processes must be greater than zero".to_string(),
            ));
        }
        if config.api_task_timeout.is_zero() {
            return Err(DaemonError::InvalidApiConfig(
                "api_task_timeout must be greater than zero".to_string(),
            ));
        }
        let schedules = scheduler::load_schedules(&config.schedules_path)?;
        #[cfg(unix)]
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
        let api_ipc_listener = match bind_api_ipc_listener(&config.api_socket_path) {
            Ok(listener) => listener,
            Err(err) => {
                remove_socket(&config.socket_path);
                return Err(err);
            }
        };
        let api_ipc_path = api_ipc_listener.path().to_path_buf();
        let api_token = match resolve_api_token(&config) {
            Ok(token) => token,
            Err(err) => {
                remove_socket(&config.socket_path);
                remove_api_ipc_socket(&api_ipc_path);
                return Err(err);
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
                    remove_api_ipc_socket(&api_ipc_path);
                    return Err(err.into());
                }
            };
        let api_store = match Store::open_read_only(&config.database_path) {
            Ok(store) => store,
            Err(err) => {
                remove_socket(&config.socket_path);
                remove_api_ipc_socket(&api_ipc_path);
                return Err(err.into());
            }
        };
        let clock_now = (clock)();
        match store.mark_orphaned_task_runs_failed(clock_now) {
            Ok(count) if count > 0 => {
                log_event("warn", "orphaned_task_runs_failed", json!({"count": count}));
            }
            Ok(_) => {}
            Err(err) => {
                remove_socket(&config.socket_path);
                remove_api_ipc_socket(&api_ipc_path);
                return Err(err.into());
            }
        }
        match store.mark_orphaned_routine_runs_failed(clock_now) {
            Ok(count) if count > 0 => {
                log_event(
                    "warn",
                    "orphaned_routine_runs_failed",
                    json!({"count": count}),
                );
            }
            Ok(_) => {}
            Err(err) => {
                remove_socket(&config.socket_path);
                remove_api_ipc_socket(&api_ipc_path);
                return Err(err.into());
            }
        }
        let active_ids: Vec<String> = schedules.iter().map(|job| job.id.clone()).collect();
        if let Err(err) = store.prune_scheduler_jobs(&active_ids) {
            remove_socket(&config.socket_path);
            remove_api_ipc_socket(&api_ipc_path);
            return Err(err.into());
        }
        for job in schedules.iter().filter(|job| job.enabled) {
            let next_run_at = match job.schedule.next_after(clock_now) {
                Some(next) => next,
                None => {
                    remove_socket(&config.socket_path);
                    remove_api_ipc_socket(&api_ipc_path);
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
                remove_api_ipc_socket(&api_ipc_path);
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
                    remove_api_ipc_socket(&api_ipc_path);
                    return Err(err.into());
                }
            };
        let emergency_stopped_at = match store.emergency_stopped_at() {
            Ok(stopped_at) => stopped_at,
            Err(err) => {
                remove_socket(&config.socket_path);
                remove_api_ipc_socket(&api_ipc_path);
                return Err(err.into());
            }
        };
        let initial_task_budget = {
            let day = utc_day_string(clock_now);
            let usage = match store.load_task_daily_usage(&day) {
                Ok(usage) => usage,
                Err(err) => {
                    remove_socket(&config.socket_path);
                    remove_api_ipc_socket(&api_ipc_path);
                    return Err(err.into());
                }
            };
            TaskBudgetHealth {
                day,
                runs_used: usage.as_ref().map_or(0, |usage| usage.runs),
                runs_limit: config.task_limits.max_runs_per_day,
                tokens_used: usage.as_ref().map_or(0, |usage| usage.tokens),
                tokens_limit: config.task_limits.max_tokens_per_day,
                tokens_per_task_limit: config.task_limits.max_tokens_per_task,
            }
        };
        {
            let mut guard = lock_health(&health);
            guard.set_task_budget(initial_task_budget);
            guard.set_emergency_stop(EmergencyStopHealth {
                active: emergency_stopped_at.is_some(),
                stopped_at: emergency_stopped_at,
            });
        }
        if let Err(err) = initialize_health(&health, initial_scheduler_health) {
            remove_socket(&config.socket_path);
            remove_api_ipc_socket(&api_ipc_path);
            return Err(err);
        }

        let shutdown_grace = config.shutdown_grace;
        let socket_path = config.socket_path.clone();
        let events = Arc::new(EventHub::new(
            config.api_event_queue_capacity,
            Arc::clone(&clock),
        ));
        let active_tasks = Arc::new(StdMutex::new(HashMap::new()));
        let store = Arc::new(AsyncMutex::new(store));
        let approvals = Arc::new(ApprovalManager::new(
            Arc::clone(&events),
            Arc::clone(&store),
            Arc::clone(&clock),
            config.approval_timeout,
            MAX_PENDING_APPROVALS,
        ));
        let browsers = Arc::new(BrowserManager::new_with_preference(
            Arc::clone(&events),
            Arc::clone(&store),
            Arc::clone(&clock),
            config.browser_profiles_dir.clone(),
            config.browser_network_policy_path.clone(),
            config.browser_backend_preference,
        ));
        let shutdown_token = CancellationToken::new();
        if let Some(slot) = permission_gate_slot.as_ref() {
            if let Some(timeout) = config.approval_timeout {
                let rules = load_permission_rules(&config.permissions_path)
                    .ok()
                    .flatten();
                let inner: Arc<dyn ToolPermissionGate> = Arc::new(DaemonApprovalGate::new(
                    Arc::clone(&approvals),
                    "acp-driver".to_string(),
                    timeout,
                    CancellationToken::new(),
                    shutdown_token.clone(),
                    "acp".to_string(),
                ));
                let gate = build_daemon_permission_gate_with_inner(rules, None, inner);
                slot.bind(gate);
            }
        }
        let driver_permission_gate = permission_gate_slot
            .as_ref()
            .map(|slot| Arc::new(slot.clone()) as Arc<dyn ToolPermissionGate>);
        let state = Arc::new(State {
            config: config.clone(),
            active_driver_config: StdMutex::new(ActiveDriverConfig {
                active_driver: config.active_driver.clone(),
                active_model: config.active_model.clone(),
                active_reason: config.active_driver_reason.clone(),
            }),
            provider,
            store,
            health: Arc::clone(&health),
            shutting_down: AtomicBool::new(false),
            shutdown_token,
            emergency_stopped: AtomicBool::new(emergency_stopped_at.is_some()),
            emergency_stopped_at: AtomicI64::new(emergency_stopped_at.unwrap_or(0)),
            clock: Arc::clone(&clock),
            events: Arc::clone(&events),
            approvals,
            browsers,
            driver_state,
            dynamic_provider: StdMutex::new(None),
            driver_switching_enabled: dynamic_driver_switching,
            driver_permission_gate,
            active_turns: Arc::new(ActiveTurns::new()),
            task_slots: Arc::new(TaskSlots::new(config.api_max_task_processes)),
            task_handles: StdMutex::new(Vec::new()),
            active_tasks,
            launch_gate: AsyncMutex::new(()),
            trigger_poll_lock: AsyncMutex::new(()),
        });
        let api_state = ApiState::new(
            Arc::new(StdMutex::new(api_store)),
            Arc::clone(&state),
            api_token,
            shutdown_rx.clone(),
            config.api_sse_keepalive,
            config.api_public_url.clone(),
        );
        let enabled_jobs = schedules.iter().filter(|job| job.enabled).count();
        if let Some(summary) = config.effective_config_summary.as_deref() {
            log_event(
                "info",
                "effective_config",
                json!({
                    "summary": summary,
                    "env_file_overrides": config.effective_config_env_file_overrides,
                }),
            );
        }
        log_event(
            "info",
            "daemon_ready",
            json!({
                "pid": std::process::id(),
                "scheduled_jobs": enabled_jobs,
                "api_addr": bound_api_addr.to_string(),
            }),
        );
        if config.active_driver_reason.as_deref()
            == Some(crate::DriverSelectionReason::ApiKeyFallback.as_str())
        {
            let effective_path = std::env::var("PATH").unwrap_or_default();
            let display_path = if effective_path.trim().is_empty() {
                "<unset>"
            } else {
                effective_path.as_str()
            };
            log_event(
                "warn",
                "no_subscription_cli_found",
                json!({
                    "path": display_path,
                    "hint": "no subscription CLI (claude, codex, agy, opencode) was resolved on PATH; falling back to TACET_API_KEY. Under systemd, ensure Environment=\"PATH=...\" includes ~/.local/bin and ~/.opencode/bin",
                }),
            );
        }

        let mut tasks = JoinSet::new();
        if !state.config.notifications.is_disabled() {
            match NotificationDispatcher::new(state.config.notifications.clone()) {
                Ok(dispatcher) => {
                    let observer_state = Arc::clone(&state);
                    let receiver = state.events.subscribe();
                    let mut observer_shutdown = shutdown_rx.clone();
                    tasks.spawn(async move {
                        observe_notifications(
                            observer_state,
                            dispatcher,
                            receiver,
                            &mut observer_shutdown,
                        )
                        .await;
                    });
                }
                Err(code) => log_event("warn", "notification_config", json!({"code": code})),
            }
        }
        {
            let scheduler_state = Arc::clone(&state);
            let scheduler_jobs = schedules.clone();
            let mut scheduler_shutdown = shutdown_rx.clone();
            tasks.spawn(async move {
                run_scheduler(scheduler_state, scheduler_jobs, &mut scheduler_shutdown).await;
            });
        }
        if let Some(poll_interval) = state.config.triggers_poll_interval {
            let poller_state = Arc::clone(&state);
            let mut poller_shutdown = shutdown_rx.clone();
            tasks.spawn(async move {
                run_trigger_poller(poller_state, poll_interval, &mut poller_shutdown).await;
            });
        }
        {
            let ipc_app = api_router_local_ipc(api_state.clone());
            let app = api_router(api_state);
            let api_shutdown = shutdown_rx.clone();
            let ipc_shutdown = shutdown_rx.clone();
            tasks.spawn(async move {
                serve_api(api_listener, app, api_shutdown).await;
                log_event("info", "api_server_stopped", json!({}));
            });
            tasks.spawn(async move {
                serve_api_ipc(api_ipc_listener, ipc_app, ipc_shutdown).await;
                log_event("info", "api_ipc_server_stopped", json!({}));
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
                accepted = async {
                    #[cfg(unix)]
                    {
                        listener.accept().await
                    }
                    #[cfg(not(unix))]
                    {
                        std::future::pending::<std::io::Result<()>>().await
                    }
                } => {
                    #[cfg(unix)]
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
                    #[cfg(not(unix))]
                    let _ = accepted;
                }
                joined = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(Err(_)) = joined {
                        log_event("warn", "connection_task_failed", json!({}));
                    }
                }
            }
        };

        state.shutting_down.store(true, Ordering::SeqCst);
        state.shutdown_token.cancel();
        #[cfg(unix)]
        drop(listener);

        if forced_phase {
            state
                .browsers
                .teardown_all("system", "daemon_shutdown")
                .await;
            state.abort_tasks();
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            write_final_health(&health, HealthState::Stopped);
            remove_socket(&socket_path);
            remove_api_ipc_socket(&api_ipc_path);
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
            state
                .browsers
                .teardown_all("system", "daemon_shutdown")
                .await;
            state.abort_tasks();
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
            write_final_health(&health, HealthState::Stopped);
            remove_socket(&socket_path);
            remove_api_ipc_socket(&api_ipc_path);
            log_event("warn", "daemon_shutdown_forced", json!({"reason": reason}));
            return Err(if reason == "grace_expired" {
                DaemonError::ShutdownTimedOut
            } else {
                DaemonError::ShutdownForced
            });
        }

        state
            .browsers
            .teardown_all("system", "daemon_shutdown")
            .await;
        state.abort_tasks();
        if let Err(err) = lock_health(&health).set_state(HealthState::Stopped) {
            remove_socket(&socket_path);
            remove_api_ipc_socket(&api_ipc_path);
            log_event("error", "health_write_failed", json!({"kind": err.code()}));
            return Err(err);
        }
        remove_socket(&socket_path);
        remove_api_ipc_socket(&api_ipc_path);
        log_event("info", "daemon_stopped", json!({}));
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ActiveDriverConfig {
    pub(crate) active_driver: Option<String>,
    pub(crate) active_model: Option<String>,
    pub(crate) active_reason: Option<String>,
}

pub(crate) struct State<P: LlmProvider> {
    pub(crate) config: DaemonConfig,
    pub(crate) active_driver_config: StdMutex<ActiveDriverConfig>,
    pub(crate) provider: Arc<P>,
    pub(crate) store: Arc<AsyncMutex<Store>>,
    pub(crate) health: Arc<StdMutex<HealthManager>>,
    pub(crate) shutting_down: AtomicBool,
    shutdown_token: CancellationToken,
    emergency_stopped: AtomicBool,
    emergency_stopped_at: AtomicI64,
    pub(crate) clock: Clock,
    pub(crate) events: Arc<EventHub>,
    pub(crate) approvals: Arc<ApprovalManager>,
    pub(crate) browsers: Arc<BrowserManager>,
    pub(crate) driver_state: SharedDriverState,
    pub(crate) dynamic_provider: StdMutex<Option<Arc<dyn LlmProvider>>>,
    pub(crate) driver_switching_enabled: bool,
    pub(crate) driver_permission_gate: Option<Arc<dyn ToolPermissionGate>>,
    active_turns: Arc<ActiveTurns>,
    task_slots: Arc<TaskSlots>,
    task_handles: StdMutex<Vec<JoinHandle<()>>>,
    active_tasks: Arc<StdMutex<HashMap<String, ActiveTaskEntry>>>,
    launch_gate: AsyncMutex<()>,
    trigger_poll_lock: AsyncMutex<()>,
}

pub(crate) struct EmergencyStopOutcome {
    pub stopped: bool,
    pub stopped_at: Option<i64>,
    pub interrupted_turns: usize,
    pub interrupted_tasks: usize,
}

pub(crate) struct StopOutcome {
    pub interrupted_turns: usize,
    pub interrupted_tasks: usize,
}

#[derive(Clone, Copy)]
enum StopScope<'a> {
    All,
    Agent(&'a str),
}

impl<P: LlmProvider + 'static> State<P> {
    /// Returns the active driver name, optional model override and selection
    /// reason atomically.
    pub(crate) fn active_driver_snapshot(
        &self,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let guard = self
            .active_driver_config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (
            guard.active_driver.clone(),
            guard.active_model.clone(),
            guard.active_reason.clone(),
        )
    }

    /// Atomically updates the active driver name, optional model override and
    /// selection reason.
    pub(crate) fn set_active_driver(
        &self,
        driver: String,
        model: Option<String>,
        reason: Option<String>,
    ) {
        let mut guard = self
            .active_driver_config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.active_driver = Some(driver);
        guard.active_model = model;
        guard.active_reason = reason;
    }

    pub(crate) fn emergency_stop_active(&self) -> bool {
        self.emergency_stopped.load(Ordering::SeqCst)
    }

    pub(crate) async fn poll_triggers_once(
        &self,
        actor: &str,
    ) -> Result<crate::triggers::TriggerPollSummary, String> {
        let _guard = self.trigger_poll_lock.lock().await;
        let now = (self.clock)();
        if self.emergency_stop_active() || self.shutting_down.load(Ordering::SeqCst) {
            return Ok(crate::triggers::TriggerPollSummary::skipped(
                now,
                if self.emergency_stop_active() {
                    "emergency_stop_active"
                } else {
                    "shutting_down"
                },
            ));
        }
        let summary = crate::triggers::poll_all_once(
            &self.config.triggers_rules_path,
            &self.config.triggers_state_path,
            &self.config.agents_dir,
            &self.config.browser_network_policy_path,
            self.config.task_cli_path.as_deref(),
            self.config.api_task_timeout,
            now,
        )
        .await?;
        if !summary.audit_events.is_empty() {
            let mut store = self.store.lock().await;
            for event in &summary.audit_events {
                let _ = store.append_audit_event(&AuditEventInput {
                    timestamp: now,
                    actor,
                    action: event.action,
                    session_id: event.session_id.as_deref(),
                    task_id: None,
                    outcome: &event.outcome,
                    summary: &event.summary,
                });
            }
        }
        Ok(summary)
    }

    pub(crate) fn emergency_stop_timestamp(&self) -> Option<i64> {
        if !self.emergency_stop_active() {
            return None;
        }
        let timestamp = self.emergency_stopped_at.load(Ordering::SeqCst);
        (timestamp > 0).then_some(timestamp)
    }

    pub(crate) fn active_turn_snapshot(&self) -> Vec<ActiveTurnSnapshot> {
        self.active_turns.snapshot()
    }

    /// Returns `(task_id, agent)` for active task child processes, sorted by id.
    pub(crate) fn active_task_attributions(&self) -> Vec<(String, Option<String>)> {
        let tasks = self
            .active_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut rows: Vec<(String, Option<String>)> = tasks
            .iter()
            .map(|(task_id, entry)| (task_id.clone(), entry.agent.clone()))
            .collect();
        rows.sort_by(|left, right| left.0.cmp(&right.0));
        rows
    }

    pub(crate) async fn audit(
        &self,
        actor: &str,
        action: &str,
        outcome: &str,
        session_id: Option<&str>,
        task_id: Option<&str>,
        summary: &str,
    ) {
        let mut store = self.store.lock().await;
        if let Err(err) = store.append_audit_event(&AuditEventInput {
            timestamp: (self.clock)(),
            actor,
            action,
            session_id,
            task_id,
            outcome,
            summary,
        }) {
            log_event(
                "warn",
                "audit_write_failed",
                json!({"action": action, "kind": "store_error"}),
            );
            let _ = err;
        }
    }

    async fn refresh_health_controls(&self) {
        let day = utc_day_string((self.clock)());
        let usage = {
            let store = self.store.lock().await;
            store.load_task_daily_usage(&day).unwrap_or_default()
        };
        let mut health = lock_health(&self.health);
        health.set_task_budget(TaskBudgetHealth {
            day,
            runs_used: usage.as_ref().map_or(0, |usage| usage.runs),
            runs_limit: self.config.task_limits.max_runs_per_day,
            tokens_used: usage.as_ref().map_or(0, |usage| usage.tokens),
            tokens_limit: self.config.task_limits.max_tokens_per_day,
            tokens_per_task_limit: self.config.task_limits.max_tokens_per_task,
        });
        health.set_emergency_stop(EmergencyStopHealth {
            active: self.emergency_stop_active(),
            stopped_at: self.emergency_stop_timestamp(),
        });
        if let Err(err) = health.write_snapshot() {
            log_event("warn", "health_write_failed", json!({"kind": err.code()}));
        }
    }

    pub(crate) async fn trigger_emergency_stop(
        &self,
        actor: &str,
    ) -> Result<EmergencyStopOutcome, StoreError> {
        let timestamp = (self.clock)();
        let already_stopped = self.emergency_stop_active();
        let stopped_at = if already_stopped {
            self.emergency_stop_timestamp().unwrap_or(timestamp)
        } else {
            let mut store = self.store.lock().await;
            store.set_emergency_stop(true, timestamp)?;
            drop(store);
            self.emergency_stopped_at.store(timestamp, Ordering::SeqCst);
            self.emergency_stopped.store(true, Ordering::SeqCst);
            timestamp
        };

        // Wait for any launch that passed its gate check before the flag flipped,
        // so its task is registered below and receives the stop signal.
        let interrupted_turns = {
            let _gate = self.launch_gate.lock().await;
            let cancelled = self.active_turns.interrupt_all();
            let tasks = self
                .active_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for entry in tasks.values() {
                let _ = entry.stop.send(TaskStopSignal {
                    actor: actor.to_string(),
                    reason: "emergency_stop".to_string(),
                });
            }
            cancelled
        };
        let interrupted_tasks = {
            let tasks = self
                .active_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tasks.len()
        };
        // Give cancelled turns and task monitors a short bounded window to
        // persist their interrupted state before the API responds.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let remaining_tasks = self
                .active_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len();
            let remaining_turns = self.active_turns.len();
            if remaining_tasks == 0 && remaining_turns == 0 {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _ = self.browsers.teardown_all(actor, "emergency_stop").await;
        if !already_stopped {
            self.audit(
                actor,
                "emergency_stop",
                "success",
                None,
                None,
                &format!(
                    "activated; interrupted_turns={} interrupted_tasks={}",
                    interrupted_turns.len(),
                    interrupted_tasks
                ),
            )
            .await;
            self.refresh_health_controls().await;
            self.events.publish(
                "system",
                EventRecord::EmergencyStopChanged {
                    stopped: true,
                    stopped_at: Some(stopped_at),
                    actor: actor.to_string(),
                },
            );
        }
        Ok(EmergencyStopOutcome {
            stopped: true,
            stopped_at: Some(stopped_at),
            interrupted_turns: interrupted_turns.len(),
            interrupted_tasks,
        })
    }

    pub(crate) async fn reset_emergency_stop(&self, actor: &str) -> Result<(), StoreError> {
        let timestamp = (self.clock)();
        {
            let mut store = self.store.lock().await;
            store.set_emergency_stop(false, timestamp)?;
            store.append_audit_event(&AuditEventInput {
                timestamp,
                actor,
                action: "emergency_stop_reset",
                session_id: None,
                task_id: None,
                outcome: "success",
                summary: "emergency stop cleared; new turns and tasks allowed",
            })?;
        }
        self.emergency_stopped.store(false, Ordering::SeqCst);
        self.emergency_stopped_at.store(0, Ordering::SeqCst);
        self.refresh_health_controls().await;
        self.events.publish(
            "system",
            EventRecord::EmergencyStopChanged {
                stopped: false,
                stopped_at: None,
                actor: actor.to_string(),
            },
        );
        Ok(())
    }

    /// Cancels active turns and tasks attributed to one configured agent.
    /// Unattributed work and other agents keep running.
    pub(crate) async fn stop_agent(&self, actor: &str, agent: &str) -> StopOutcome {
        self.stop_work(actor, StopScope::Agent(agent)).await
    }

    /// Cancels every active turn and task without touching persistent emergency stop.
    pub(crate) async fn stop_team(&self, actor: &str) -> StopOutcome {
        self.stop_work(actor, StopScope::All).await
    }

    async fn stop_work(&self, actor: &str, scope: StopScope<'_>) -> StopOutcome {
        let reason = match scope {
            StopScope::All => "team_stop",
            StopScope::Agent(_) => "agent_stop",
        };
        // Serialize with task launches so a task accepted before this call is
        // registered and signalled instead of slipping through the stop window.
        let _gate = self.launch_gate.lock().await;
        let cancelled_turns = match scope {
            StopScope::All => self.active_turns.interrupt_all(),
            StopScope::Agent(agent) => self.active_turns.interrupt_agent(agent),
        };
        let interrupted_tasks = {
            let tasks = self
                .active_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut matched = 0;
            for entry in tasks.values() {
                let in_scope = match scope {
                    StopScope::All => true,
                    StopScope::Agent(agent) => entry.agent.as_deref() == Some(agent),
                };
                if in_scope {
                    let _ = entry.stop.send(TaskStopSignal {
                        actor: actor.to_string(),
                        reason: reason.to_string(),
                    });
                    matched += 1;
                }
            }
            matched
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let remaining_turns = match scope {
                StopScope::All => self.active_turns.len(),
                StopScope::Agent(agent) => self.active_turns.count_for_agent(agent),
            };
            let remaining_tasks = {
                let tasks = self
                    .active_tasks
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match scope {
                    StopScope::All => tasks.len(),
                    StopScope::Agent(agent) => tasks
                        .values()
                        .filter(|entry| entry.agent.as_deref() == Some(agent))
                        .count(),
                }
            };
            if remaining_turns == 0 && remaining_tasks == 0 {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let outcome = StopOutcome {
            interrupted_turns: cancelled_turns.len(),
            interrupted_tasks,
        };
        let (action, summary) = match scope {
            StopScope::All => (
                "team_stop",
                format!(
                    "interrupted_turns={} interrupted_tasks={}",
                    outcome.interrupted_turns, outcome.interrupted_tasks
                ),
            ),
            StopScope::Agent(agent) => (
                "agent_stop",
                format!(
                    "agent={agent} interrupted_turns={} interrupted_tasks={}",
                    outcome.interrupted_turns, outcome.interrupted_tasks
                ),
            ),
        };
        self.audit(actor, action, "success", None, None, &summary)
            .await;
        outcome
    }

    /// Audits one explicit human PR validation and, only when configured,
    /// runs the merge executable with the PR number as its sole argument.
    /// Returns `(merged, merge_status)` after the audit row is persisted.
    pub(crate) async fn validate_pr(
        &self,
        number: u64,
    ) -> Result<(bool, &'static str), PrValidationError> {
        let outcome: Result<(bool, &'static str), PrValidationError> =
            match &self.config.merge_command {
                None => Ok((false, "not_configured")),
                Some(program) => {
                    let mut command = Command::new(program);
                    command
                        .arg(number.to_string())
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .kill_on_drop(true);
                    tacet_drivers::hide_console_window(&mut command);
                    match tokio::time::timeout(Duration::from_secs(60), command.status()).await {
                        Ok(Ok(status)) if status.success() => Ok((true, "success")),
                        Ok(Ok(_)) | Ok(Err(_)) => Err(PrValidationError::MergeFailed),
                        Err(_) => Err(PrValidationError::MergeTimeout),
                    }
                }
            };
        let (outcome_label, merge_label) = match &outcome {
            Ok((_, status)) => ("success", *status),
            Err(PrValidationError::MergeFailed) => ("failed", "failed"),
            Err(PrValidationError::MergeTimeout) => ("failed", "timeout"),
            Err(PrValidationError::Store) => ("failed", "store_error"),
        };
        let summary = format!("human validation pr=#{number} merge={merge_label}");
        let mut store = self.store.lock().await;
        if store
            .append_audit_event(&AuditEventInput {
                timestamp: (self.clock)(),
                actor: "ui",
                action: "pr_validate",
                session_id: None,
                task_id: None,
                outcome: outcome_label,
                summary: &summary,
            })
            .is_err()
        {
            log_event(
                "warn",
                "audit_write_failed",
                json!({"action": "pr_validate"}),
            );
            return Err(PrValidationError::Store);
        }
        outcome
    }
}

/// Composes the daemon system prompt with the compact `.tacet/skills` catalog
/// when workspace skills are discovered, preserving `base_prompt` verbatim when none exist.
pub(crate) fn compose_daemon_system_prompt(
    base_prompt: &str,
    workspace_root: &Path,
    context_token_budget: usize,
) -> String {
    let skills = discover_skills(workspace_root);
    if skills.is_empty() {
        return base_prompt.to_string();
    }
    let max_chars = system_prompt_char_budget(context_token_budget);
    let mut prompt = base_prompt.to_string();
    let used = prompt
        .chars()
        .count()
        .saturating_add(SKILLS_CATALOG_HEADER.chars().count());
    let Some(mut remaining) = max_chars.checked_sub(used) else {
        return prompt;
    };
    let mut added = false;
    for skill in skills {
        let line = format!("- {}: {}\n", skill.name, skill.summary);
        let line_chars = line.chars().count();
        if line_chars > remaining {
            break;
        }
        if !added {
            prompt.push_str(SKILLS_CATALOG_HEADER);
            added = true;
        }
        prompt.push_str(&line);
        remaining -= line_chars;
    }
    prompt
}

impl<P: LlmProvider + 'static> State<P> {
    fn effective_system_prompt(&self) -> String {
        let workspace_root = std::env::current_dir().unwrap_or_default();
        compose_daemon_system_prompt(
            &self.config.system_prompt,
            &workspace_root,
            self.config.engine_config.context_token_budget,
        )
    }

    pub(crate) async fn create_api_session_with_members(
        &self,
        title: Option<String>,
        members: Vec<String>,
    ) -> Result<Session, StoreError> {
        let session_id = generate_session_id();
        let system_prompt = self.effective_system_prompt();
        let mut store = self.store.lock().await;
        let created = store.create_session(&session_id)?;
        if let Err(err) = store.append_message(&session_id, MessageRole::System, &system_prompt) {
            let _ = store.delete_session(&session_id);
            return Err(err);
        }
        if let Some(title) = title.as_ref() {
            if let Err(err) = store.set_setting(&session_title_setting_key(&session_id), title) {
                let _ = store.delete_session(&session_id);
                return Err(err);
            }
        }
        if !members.is_empty() {
            let members_json = match serde_json::to_string(&members) {
                Ok(value) => value,
                Err(_) => {
                    let _ = store.delete_session(&session_id);
                    return Err(StoreError::InvalidStoredValue(
                        "invalid session group members".to_string(),
                    ));
                }
            };
            if let Err(err) =
                store.set_setting(&session_members_setting_key(&session_id), &members_json)
            {
                let _ = store.delete_session(&session_id);
                return Err(err);
            }
        }
        let session = store.load_session(&session_id)?.unwrap_or(created);
        drop(store);
        self.audit(
            "api",
            "session_create",
            "success",
            Some(&session_id),
            None,
            "session created",
        )
        .await;
        self.events.publish(
            &session_id,
            EventRecord::SessionCreated {
                title: title.clone(),
            },
        );
        Ok(session)
    }

    pub(crate) async fn rename_api_session(
        &self,
        session_id: &str,
        title: &str,
    ) -> Result<Option<(Session, Option<Vec<String>>)>, StoreError> {
        let outcome = {
            let mut store = self.store.lock().await;
            let Some(session) = store.load_session(session_id)? else {
                return Ok(None);
            };
            store.set_setting(&session_title_setting_key(session_id), title)?;
            let members = store
                .get_setting(&session_members_setting_key(session_id))
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
                .map(|values| {
                    values
                        .into_iter()
                        .filter_map(|value| normalize_agent_name(&value).ok())
                        .take(32)
                        .collect::<Vec<_>>()
                })
                .filter(|values| !values.is_empty());
            (session, members)
        };
        self.audit(
            "api",
            "session_rename",
            "success",
            Some(session_id),
            None,
            "session renamed",
        )
        .await;
        Ok(Some(outcome))
    }

    pub(crate) async fn delete_api_session(
        &self,
        session_id: &str,
    ) -> Result<DeleteSessionOutcome, StoreError> {
        let outcome = {
            let mut store = self.store.lock().await;
            if self.active_turns.is_active(session_id) {
                DeleteSessionOutcome::ActiveTurn
            } else if store.delete_session(session_id)? {
                DeleteSessionOutcome::Deleted
            } else {
                DeleteSessionOutcome::NotFound
            }
        };
        match outcome {
            DeleteSessionOutcome::Deleted => {
                self.audit(
                    "api",
                    "session_delete",
                    "success",
                    Some(session_id),
                    None,
                    "session deleted",
                )
                .await;
            }
            DeleteSessionOutcome::ActiveTurn => {
                self.audit(
                    "api",
                    "session_delete",
                    "failure",
                    Some(session_id),
                    None,
                    "cannot delete session while a turn is active",
                )
                .await;
            }
            DeleteSessionOutcome::NotFound => {}
        }
        Ok(outcome)
    }

    pub(crate) async fn submit_api_turn(
        &self,
        session_id: &str,
        prompt: &str,
        agent: Option<String>,
    ) -> (Result<TurnSuccess, TurnFailure>, Vec<EventRecord>) {
        let request = TurnRequest {
            session_id: session_id.to_string(),
            prompt: prompt.to_string(),
            agent,
        };
        self.run_turn_pipeline(&request, None).await
    }

    pub(crate) fn interrupt_session(&self, session_id: &str) -> bool {
        self.active_turns.interrupt(session_id)
    }

    pub(crate) async fn audit_session_interrupt(&self, session_id: &str, interrupted: bool) {
        self.audit(
            "api",
            "session_interrupt",
            if interrupted { "success" } else { "noop" },
            Some(session_id),
            None,
            &format!("interrupted={interrupted}"),
        )
        .await;
    }

    pub(crate) async fn list_connector_bindings(
        &self,
    ) -> Result<Vec<ConnectorBinding>, StoreError> {
        let store = self.store.lock().await;
        store.list_connector_bindings()
    }

    pub(crate) async fn load_connector_binding(
        &self,
        id: &str,
    ) -> Result<Option<ConnectorBinding>, StoreError> {
        let store = self.store.lock().await;
        store.load_connector_binding(id)
    }

    pub(crate) fn connector_status(&self, binding: &ConnectorBinding) -> &'static str {
        crate::connectors::binding_status(&self.config.connectors_dir, binding)
    }

    pub(crate) async fn activate_connector(
        &self,
        request: &ActivateConnectorRequest,
    ) -> Result<ConnectorBinding, ConnectorFailure> {
        let binding = {
            let mut store = self.store.lock().await;
            crate::connectors::activate_connector(
                &mut store,
                &self.config.connectors_dir,
                request,
                (self.clock)(),
            )?
        };
        let credential_fields = binding.credential_fields.join(",");
        self.audit(
            "api",
            "connector_activate",
            "success",
            None,
            None,
            &format!(
                "id={} template={} name={} agent={} credentials={}",
                binding.id,
                binding.template,
                binding.name,
                binding.agent,
                if credential_fields.is_empty() {
                    "none"
                } else {
                    &credential_fields
                }
            ),
        )
        .await;
        Ok(binding)
    }

    pub(crate) async fn revoke_connector(
        &self,
        id: &str,
    ) -> Result<Option<ConnectorBinding>, ConnectorFailure> {
        let revoked = {
            let mut store = self.store.lock().await;
            crate::connectors::revoke_connector(&mut store, &self.config.connectors_dir, id)?
        };
        if let Some(binding) = revoked.as_ref() {
            self.audit(
                "api",
                "connector_revoke",
                "success",
                None,
                None,
                &format!(
                    "id={} template={} name={} agent={}",
                    binding.id, binding.template, binding.name, binding.agent
                ),
            )
            .await;
        }
        Ok(revoked)
    }

    pub(crate) async fn create_memory_scoped(
        &self,
        category: MemoryCategory,
        content: &str,
        source: &str,
        scope: &str,
    ) -> Result<MemoryEntry, StoreError> {
        let entry = {
            let mut store = self.store.lock().await;
            store.insert_memory_scoped(category, content, source, scope)?
        };
        self.audit(
            "api",
            "memory_create",
            "success",
            None,
            None,
            &format!(
                "id={} category={} scope={}",
                entry.id,
                category.as_str(),
                scope
            ),
        )
        .await;
        Ok(entry)
    }

    pub(crate) async fn update_memory(
        &self,
        id: i64,
        category: MemoryCategory,
        content: &str,
        source: &str,
    ) -> Result<Option<MemoryEntry>, StoreError> {
        let updated = {
            let mut store = self.store.lock().await;
            if store.update_memory(id, category, content, source)? {
                store.load_memory(id)?
            } else {
                None
            }
        };
        if let Some(entry) = updated.as_ref() {
            self.audit(
                "api",
                "memory_update",
                "success",
                None,
                None,
                &format!("id={} category={}", entry.id, category.as_str()),
            )
            .await;
        }
        Ok(updated)
    }

    pub(crate) async fn update_memory_scoped(
        &self,
        id: i64,
        category: MemoryCategory,
        content: &str,
        source: &str,
        scope: Option<&str>,
    ) -> Result<Option<MemoryEntry>, StoreError> {
        let Some(scope) = scope else {
            return self.update_memory(id, category, content, source).await;
        };
        let updated = {
            let mut store = self.store.lock().await;
            if store.update_memory_scoped(id, category, content, source, scope)? {
                store.load_memory(id)?
            } else {
                None
            }
        };
        if let Some(entry) = updated.as_ref() {
            self.audit(
                "api",
                "memory_update",
                "success",
                None,
                None,
                &format!(
                    "id={} category={} scope={}",
                    entry.id,
                    category.as_str(),
                    scope
                ),
            )
            .await;
        }
        Ok(updated)
    }

    pub(crate) async fn delete_memory(&self, id: i64) -> Result<bool, StoreError> {
        let deleted = {
            let mut store = self.store.lock().await;
            store.delete_memory(id)?
        };
        if deleted {
            self.audit(
                "api",
                "memory_delete",
                "success",
                None,
                None,
                &format!("id={id}"),
            )
            .await;
        }
        Ok(deleted)
    }

    pub(crate) async fn purge_memory_scoped(
        &self,
        category: Option<MemoryCategory>,
        scope: Option<&str>,
    ) -> Result<usize, StoreError> {
        let deleted = {
            let mut store = self.store.lock().await;
            store.purge_memory_scoped(category, scope)?
        };
        let category_label = category.map_or("all", MemoryCategory::as_str);
        let scope_label = scope.unwrap_or("all");
        self.audit(
            "api",
            "memory_purge",
            "success",
            None,
            None,
            &format!("category={category_label} scope={scope_label} deleted={deleted}"),
        )
        .await;
        Ok(deleted)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_routine(
        &self,
        name: &str,
        description: &str,
        steps: &[RoutineStep],
        trigger_mode: RoutineTriggerMode,
        trigger_config: &str,
        agent: Option<&str>,
    ) -> Result<Routine, StoreError> {
        let id = crate::api::generate_hex_bytes(16).map_err(|_| {
            StoreError::InvalidStoredValue("could not allocate a routine id".into())
        })?;
        let routine = {
            let mut store = self.store.lock().await;
            store.insert_routine(
                &id,
                name,
                description,
                steps,
                trigger_mode,
                trigger_config,
                agent,
            )?
        };
        self.audit(
            "api",
            "routine_create",
            "success",
            None,
            None,
            &format!(
                "id={} steps={} trigger={}",
                routine.id,
                routine.steps.len(),
                routine.trigger_mode.as_str()
            ),
        )
        .await;
        Ok(routine)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_routine(
        &self,
        id: &str,
        name: &str,
        description: &str,
        steps: &[RoutineStep],
        trigger_mode: RoutineTriggerMode,
        trigger_config: &str,
        agent: Option<&str>,
    ) -> Result<Option<Routine>, StoreError> {
        let updated = {
            let mut store = self.store.lock().await;
            store.update_routine(
                id,
                name,
                description,
                steps,
                trigger_mode,
                trigger_config,
                agent,
            )?
        };
        if let Some(routine) = updated.as_ref() {
            self.audit(
                "api",
                "routine_update",
                "success",
                None,
                None,
                &format!(
                    "id={} steps={} trigger={}",
                    routine.id,
                    routine.steps.len(),
                    routine.trigger_mode.as_str()
                ),
            )
            .await;
        }
        Ok(updated)
    }

    pub(crate) async fn delete_routine(&self, id: &str) -> Result<bool, StoreError> {
        let deleted = {
            let mut store = self.store.lock().await;
            store.delete_routine(id)?
        };
        if deleted {
            self.audit(
                "api",
                "routine_delete",
                "success",
                None,
                None,
                &format!("id={id}"),
            )
            .await;
        }
        Ok(deleted)
    }

    pub(crate) async fn start_routine_run(
        self: &Arc<Self>,
        routine_id: &str,
        trigger: &str,
    ) -> Result<Option<RoutineRun>, RoutineLaunchError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(RoutineLaunchError::ShuttingDown);
        }
        if self.emergency_stop_active() {
            return Err(RoutineLaunchError::EmergencyStopped);
        }
        let (routine, run, session_id, payload) = {
            let mut store = self.store.lock().await;
            let routine = store
                .load_routine(routine_id)
                .map_err(|_| RoutineLaunchError::Store)?;
            let Some(routine) = routine else {
                return Ok(None);
            };
            let run_id = generate_routine_run_id();
            let session_id = format!("routine-{run_id}");
            let payload = initial_routine_run_payload(&session_id, &routine, (self.clock)());
            let run = store
                .insert_routine_run(&run_id, &routine.id, "running", trigger, 0, &payload)
                .map_err(|_| RoutineLaunchError::Store)?;
            (routine, run, session_id, payload)
        };
        self.audit(
            "api",
            "routine_run_started",
            "success",
            None,
            None,
            &format!(
                "routine_id={} run_id={} trigger={trigger}",
                routine.id, run.id
            ),
        )
        .await;
        let state = Arc::clone(self);
        let run_id = run.id.clone();
        let trigger = trigger.to_string();
        tokio::spawn(async move {
            execute_routine_run(state, routine, run_id, session_id, trigger, payload).await;
        });
        Ok(Some(run))
    }

    pub(crate) fn abort_tasks(&self) {
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = self
                .task_handles
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        for handle in handles {
            handle.abort();
        }
    }

    pub(crate) async fn launch_task(
        self: &Arc<Self>,
        input: &str,
        push: bool,
        pr: bool,
        agent: Option<String>,
    ) -> Result<TaskRunState, TaskLaunchError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(TaskLaunchError::ShuttingDown);
        }
        if self.emergency_stop_active() {
            return Err(TaskLaunchError::EmergencyStopped);
        }
        let _gate = self.launch_gate.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(TaskLaunchError::ShuttingDown);
        }
        if self.emergency_stop_active() {
            return Err(TaskLaunchError::EmergencyStopped);
        }
        let slot = self.task_slots.acquire().ok_or(TaskLaunchError::TooMany {
            max: self.config.api_max_task_processes,
        })?;
        let task_id = generate_task_id();
        let initial_payload = initial_task_payload(&task_id, agent.as_deref());
        let day = utc_day_string((self.clock)());
        let state = {
            let mut store = self.store.lock().await;
            if self.emergency_stop_active() {
                return Err(TaskLaunchError::EmergencyStopped);
            }
            if let Some(kind) = store
                .reserve_task_run(
                    &day,
                    self.config.task_limits.max_runs_per_day,
                    self.config.task_limits.max_tokens_per_day,
                )
                .map_err(|_| TaskLaunchError::Store)?
            {
                return Err(TaskLaunchError::Budget(kind));
            }
            store
                .save_task_run_attributed(
                    &task_id,
                    PENDING_TASK_SESSION_ID,
                    "running",
                    &initial_payload,
                    agent.as_deref(),
                    &day,
                )
                .map_err(|_| TaskLaunchError::Store)?;
            let summary = match agent.as_deref() {
                Some(agent) => format!("push={push} pr={pr} agent={agent}"),
                None => format!("push={push} pr={pr}"),
            };
            if let Err(err) = store.append_audit_event(&AuditEventInput {
                timestamp: (self.clock)(),
                actor: "api",
                action: "task_launch",
                session_id: None,
                task_id: Some(&task_id),
                outcome: "success",
                summary: &summary,
            }) {
                let _ = err;
            }
            store
                .load_task_run(&task_id)
                .map_err(|_| TaskLaunchError::Store)?
                .ok_or(TaskLaunchError::Store)?
        };
        let cli = self.task_cli_command();
        let mut command = Command::new(&cli);
        command.arg("task").arg("--json");
        if pr {
            command.arg("--pr");
        } else if push {
            command.arg("--push");
        }
        if let Some(agent) = agent.as_deref() {
            command.arg("--agent").arg(agent);
        }
        command.arg("--").arg(input);
        command
            .env("TACET_DB_PATH", &self.config.database_path)
            .env("TACET_TASK_ID", &task_id)
            .env("TACET_TASK_BUDGET_PRE_RESERVED", "1")
            .env("TACET_TASK_ORIGIN", "daemon")
            .env(
                "TACET_TASK_MAX_RUNS_PER_DAY",
                self.config.task_limits.max_runs_per_day.to_string(),
            )
            .env(
                "TACET_TASK_MAX_TOKENS_PER_DAY",
                self.config.task_limits.max_tokens_per_day.to_string(),
            )
            .env(
                "TACET_TASK_MAX_TOKENS_PER_TASK",
                self.config.task_limits.max_tokens_per_task.to_string(),
            );
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        tacet_drivers::hide_console_window(&mut command);
        configure_process_group(&mut command);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                let message = format!("could not spawn tacet task: {err}");
                if self
                    .finalize_task_failure(&task_id, "spawn", &message, Some("spawn_failed"))
                    .await
                    .is_err()
                {
                    return Err(TaskLaunchError::Store);
                }
                return Err(TaskLaunchError::Spawn(message));
            }
        };
        let group = ProcessGroupGuard::new(child.id());
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (stop_tx, stop_rx) = watch::channel(TaskStopSignal::default());
        {
            let mut tasks = self
                .active_tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tasks.insert(
                task_id.clone(),
                ActiveTaskEntry {
                    stop: stop_tx,
                    agent,
                },
            );
        }
        let task_guard = ActiveTaskGuard {
            tasks: Arc::clone(&self.active_tasks),
            task_id: task_id.clone(),
        };
        self.events.publish(
            &task_id,
            EventRecord::TaskStatusChanged {
                task_id: task_id.clone(),
                status: "running".to_string(),
                error_code: None,
            },
        );
        let state_for_task = Arc::clone(self);
        let spawned_task_id = task_id.clone();
        drop(_gate);
        let handle = tokio::spawn(async move {
            monitor_task(
                state_for_task,
                spawned_task_id,
                slot,
                child,
                group,
                stdout,
                stderr,
                stop_rx,
                task_guard,
            )
            .await;
        });
        {
            let mut handles = self
                .task_handles
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            handles.retain(|handle| !handle.is_finished());
            handles.push(handle);
        }
        self.refresh_health_controls().await;
        Ok(state)
    }

    fn task_cli_command(&self) -> PathBuf {
        if let Some(path) = &self.config.task_cli_path {
            return path.clone();
        }
        if let Ok(path) = std::env::var("TACET_CLI_BIN") {
            if !path.trim().is_empty() {
                return PathBuf::from(path);
            }
        }
        if let Ok(current) = std::env::current_exe() {
            if let Some(parent) = current.parent() {
                let sibling = parent.join("tacet");
                if sibling.is_file() {
                    return sibling;
                }
            }
        }
        PathBuf::from("tacet")
    }

    async fn persist_task_result(
        &self,
        task_id: &str,
        status: &str,
        payload: &Value,
        report_session_id: Option<String>,
        error_code: Option<String>,
    ) -> Result<(), StoreError> {
        let session_id = {
            let mut store = self.store.lock().await;
            let existing = store.load_task_run(task_id)?;
            let mut payload = payload.clone();
            if let Some(existing_agent) = existing
                .as_ref()
                .and_then(|state| state.payload.get("agent"))
                .and_then(Value::as_str)
                .filter(|agent| !agent.trim().is_empty())
            {
                if let Some(object) = payload.as_object_mut() {
                    object.insert("agent".to_string(), json!(existing_agent));
                }
            }
            let session_id = report_session_id
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    existing
                        .as_ref()
                        .map(|state| state.session_id.clone())
                        .filter(|value| value != PENDING_TASK_SESSION_ID)
                })
                .unwrap_or_else(|| PENDING_TASK_SESSION_ID.to_string());
            let agent = task_agent_from_payload(&payload);
            let tokens = task_tokens_from_payload(&payload);
            let day = utc_day_string((self.clock)());
            store.save_task_run_attributed_tokens(
                task_id,
                &session_id,
                status,
                &payload,
                agent.as_deref(),
                &day,
                tokens,
            )?;
            if let Err(err) = store.append_audit_event(&AuditEventInput {
                timestamp: (self.clock)(),
                actor: "api",
                action: if status == "success" {
                    "task_finish"
                } else {
                    "task_fail"
                },
                session_id: (session_id != PENDING_TASK_SESSION_ID).then_some(session_id.as_str()),
                task_id: Some(task_id),
                outcome: status,
                summary: &format!(
                    "status={status} error_code={}",
                    error_code.as_deref().unwrap_or("none")
                ),
            }) {
                let _ = err;
            }
            session_id
        };
        let envelope_session = if session_id == PENDING_TASK_SESSION_ID {
            task_id
        } else {
            &session_id
        };
        self.events.publish(
            envelope_session,
            EventRecord::TaskStatusChanged {
                task_id: task_id.to_string(),
                status: status.to_string(),
                error_code,
            },
        );
        Ok(())
    }

    async fn finalize_task_failure(
        &self,
        task_id: &str,
        step: &str,
        message: &str,
        error_code: Option<&str>,
    ) -> Result<(), StoreError> {
        let mut store = self.store.lock().await;
        let existing = store.load_task_run(task_id)?;
        let (session_id, mut payload) = match existing {
            Some(state) => (state.session_id, state.payload),
            None => (
                PENDING_TASK_SESSION_ID.to_string(),
                initial_task_payload(task_id, None),
            ),
        };
        if let Some(object) = payload.as_object_mut() {
            object.insert("task_id".to_string(), json!(task_id));
            object.insert("status".to_string(), json!("failed"));
            object.insert("error_step".to_string(), json!(step));
            object.insert("error".to_string(), json!(message));
        }
        let agent = task_agent_from_payload(&payload);
        let tokens = task_tokens_from_payload(&payload);
        let day = utc_day_string((self.clock)());
        store.save_task_run_attributed_tokens(
            task_id,
            &session_id,
            "failed",
            &payload,
            agent.as_deref(),
            &day,
            tokens,
        )?;
        if let Err(err) = store.append_audit_event(&AuditEventInput {
            timestamp: (self.clock)(),
            actor: "api",
            action: "task_fail",
            session_id: (session_id != PENDING_TASK_SESSION_ID).then_some(session_id.as_str()),
            task_id: Some(task_id),
            outcome: "failed",
            summary: &format!(
                "step={step} error_code={}",
                error_code.unwrap_or("task_failed")
            ),
        }) {
            let _ = err;
        }
        drop(store);
        let envelope_session = if session_id == PENDING_TASK_SESSION_ID {
            task_id
        } else {
            &session_id
        };
        self.events.publish(
            envelope_session,
            EventRecord::TaskStatusChanged {
                task_id: task_id.to_string(),
                status: "failed".to_string(),
                error_code: error_code.map(str::to_string),
            },
        );
        Ok(())
    }

    async fn finalize_task_interrupted(
        &self,
        task_id: &str,
        actor: &str,
        reason: &str,
    ) -> Result<(), StoreError> {
        let (error_step, phrase) = match reason {
            "emergency_stop" => ("emergency_stop", "emergency stop"),
            "agent_stop" => ("agent_stop", "agent stop"),
            _ => ("team_stop", "team stop"),
        };
        let mut store = self.store.lock().await;
        let existing = store.load_task_run(task_id)?;
        let (session_id, mut payload) = match existing {
            Some(state) => (state.session_id, state.payload),
            None => (
                PENDING_TASK_SESSION_ID.to_string(),
                initial_task_payload(task_id, None),
            ),
        };
        if let Some(object) = payload.as_object_mut() {
            object.insert("task_id".to_string(), json!(task_id));
            object.insert("status".to_string(), json!("interrupted"));
            object.insert("error_step".to_string(), json!(error_step));
            object.insert(
                "error".to_string(),
                json!(format!("task interrupted by {phrase}")),
            );
            if let Some(steps) = object.get_mut("steps").and_then(Value::as_array_mut) {
                for step in steps {
                    if step.get("status").and_then(Value::as_str) == Some("running") {
                        step["status"] = json!("failed");
                        step["detail"] = json!(format!("interrupted by {phrase}"));
                    }
                }
            }
        }
        let agent = task_agent_from_payload(&payload);
        let tokens = task_tokens_from_payload(&payload);
        let day = utc_day_string((self.clock)());
        store.save_task_run_attributed_tokens(
            task_id,
            &session_id,
            "interrupted",
            &payload,
            agent.as_deref(),
            &day,
            tokens,
        )?;
        if let Err(err) = store.append_audit_event(&AuditEventInput {
            timestamp: (self.clock)(),
            actor: if actor.trim().is_empty() {
                "api"
            } else {
                actor
            },
            action: "task_interrupt",
            session_id: (session_id != PENDING_TASK_SESSION_ID).then_some(session_id.as_str()),
            task_id: Some(task_id),
            outcome: "stopped",
            summary: &format!("{phrase} cancelled task process group"),
        }) {
            let _ = err;
        }
        drop(store);
        let envelope_session = if session_id == PENDING_TASK_SESSION_ID {
            task_id
        } else {
            &session_id
        };
        self.events.publish(
            envelope_session,
            EventRecord::TaskStatusChanged {
                task_id: task_id.to_string(),
                status: "interrupted".to_string(),
                error_code: Some(error_step.to_string()),
            },
        );
        Ok(())
    }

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
        if self.emergency_stop_active() {
            return (
                Err(TurnFailure::new(
                    "emergency_stop_active",
                    "emergency stop is active; reset it before starting new work",
                )),
                Vec::new(),
            );
        }

        let routing = match resolve_mention_routing(
            &self.config.agents_dir,
            &request.prompt,
            request.agent.as_deref(),
        ) {
            Ok(routing) => routing,
            Err(message) => {
                let (code, detail) = match message.split_once(": ") {
                    Some(("unknown_agent", detail)) => ("unknown_agent", detail.to_string()),
                    Some((_, detail)) => ("invalid_agent", detail.to_string()),
                    None => ("invalid_agent", message),
                };
                return (Err(TurnFailure::new(code, detail)), Vec::new());
            }
        };
        let mut routed_request = request.clone();
        routed_request.agent = routing.effective_agent.clone();
        let request = &routed_request;

        if !routing.mentions.is_empty() {
            let summary = format!(
                "routed_agent={} from={} mentions={}",
                routing.effective_agent.as_deref().unwrap_or("default"),
                routing.from_agent,
                routing.mentions.join(",")
            );
            self.audit(
                "api",
                "mention_route",
                "success",
                Some(&request.session_id),
                None,
                &summary,
            )
            .await;
        }

        let mut active = match self.active_turns.register(
            &request.session_id,
            request
                .agent
                .as_deref()
                .map(str::trim)
                .filter(|agent| !agent.is_empty())
                .map(str::to_string),
            (self.clock)(),
            self.config.api_max_active_turns,
        ) {
            Ok(active) => active,
            Err(TurnStartError::AlreadyActive) => {
                return (
                    Err(TurnFailure::new(
                        "turn_in_progress",
                        "a turn is already active for this session",
                    )),
                    Vec::new(),
                )
            }
            Err(TurnStartError::TooManyActive) => {
                return (
                    Err(TurnFailure::new(
                        "too_many_active_turns",
                        format!(
                            "at most {} turns may run concurrently",
                            self.config.api_max_active_turns
                        ),
                    )),
                    Vec::new(),
                )
            }
        };

        if self.shutting_down.load(Ordering::SeqCst) {
            return (
                Err(TurnFailure::new("shutting_down", "daemon is shutting down")),
                Vec::new(),
            );
        }
        if self.emergency_stop_active() {
            return (
                Err(TurnFailure::new(
                    "emergency_stop_active",
                    "emergency stop is active; reset it before starting new work",
                )),
                Vec::new(),
            );
        }

        let now = (self.clock)();
        let day = utc_day_string(now);
        let usage = {
            let store = self.store.lock().await;
            match store.load_daily_usage(&request.session_id, &day) {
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

        let actor = if scheduled.is_some() {
            "scheduler"
        } else {
            "api"
        };
        self.audit(
            actor,
            "turn_submit",
            "success",
            Some(&request.session_id),
            None,
            "turn accepted",
        )
        .await;
        log_event(
            "info",
            "turn_started",
            turn_log_fields(&request.session_id, scheduled),
        );
        let mut events = Vec::new();
        let outcome = self
            .execute_turn(request, &routing, &day, scheduled, &mut events, &mut active)
            .await;
        match outcome {
            Ok(success) => {
                if let Err(err) = lock_health(&self.health).finish_turn(true) {
                    log_event("warn", "health_write_failed", json!({"kind": err.code()}));
                }
                let mut fields = turn_log_fields(&request.session_id, scheduled);
                fields["tokens"] = json!(success.metrics.total_tokens());
                log_event("info", "turn_completed", fields);
                self.audit(
                    actor,
                    "turn_finish",
                    "success",
                    Some(&request.session_id),
                    None,
                    &format!("tokens={}", success.metrics.total_tokens()),
                )
                .await;
                (Ok(success), events)
            }
            Err(failure) => {
                if let Err(err) = lock_health(&self.health).finish_turn(false) {
                    log_event("warn", "health_write_failed", json!({"kind": err.code()}));
                }
                let mut fields = turn_log_fields(&request.session_id, scheduled);
                fields["code"] = json!(failure.code);
                if failure.code == "budget_exceeded" {
                    fields["marker"] = json!(BUDGET_EXCEEDED_MARKER);
                }
                log_event("warn", "turn_failed", fields);
                if failure.code == "interrupted"
                    && !events
                        .iter()
                        .any(|record| matches!(record, EventRecord::TurnInterrupted))
                {
                    let record = EventRecord::TurnInterrupted;
                    self.events.publish(&request.session_id, record.clone());
                    events.push(record);
                }
                let summary = if failure.code == "budget_exceeded" {
                    format!("code={} marker={BUDGET_EXCEEDED_MARKER}", failure.code)
                } else {
                    format!("code={}", failure.code)
                };
                self.audit(
                    actor,
                    "turn_fail",
                    if failure.code == "interrupted" {
                        "stopped"
                    } else {
                        "failed"
                    },
                    Some(&request.session_id),
                    None,
                    &summary,
                )
                .await;
                (Err(failure), events)
            }
        }
    }

    async fn execute_turn(
        &self,
        request: &TurnRequest,
        routing: &MentionRouting,
        day: &str,
        scheduled: Option<&ScheduledRunContext>,
        events: &mut Vec<EventRecord>,
        active: &mut ActiveTurnGuard,
    ) -> Result<TurnSuccess, TurnFailure> {
        let (stored_messages, is_new_session) = {
            let store = self.store.lock().await;
            let stored = store.load_messages(&request.session_id).map_err(|err| {
                TurnFailure::new("persistence_error", format!("load failed: {err}"))
            })?;
            let is_new = stored.is_empty();
            (stored, is_new)
        };

        let new_session_system_prompt = is_new_session.then(|| self.effective_system_prompt());
        let (history, next_turn_index) = if is_new_session {
            let history = SessionHistory::from_messages(vec![ConversationMessage {
                role: ConversationRole::System,
                content: new_session_system_prompt
                    .clone()
                    .unwrap_or_else(|| self.config.system_prompt.clone()),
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

        if active.cancelled() {
            return Err(TurnFailure::new("interrupted", "turn interrupted"));
        }

        let normalized_agent = request
            .agent
            .as_deref()
            .and_then(|raw| normalize_agent_name(raw).ok());
        let agent_profile = normalized_agent
            .as_deref()
            .and_then(|name| load_agent_profile(&self.config.agents_dir, name));
        let active_memory_scope = agent_profile
            .as_ref()
            .map(AgentProfile::effective_memory_scope)
            .or_else(|| normalized_agent.clone())
            .unwrap_or_else(|| DEFAULT_MEMORY_SCOPE.to_string());
        let memory_source = match normalized_agent.as_deref() {
            Some(name) => format!("agent:{name}"),
            None => "assistant".to_string(),
        };

        let context_addendum = {
            let store = self.store.lock().await;
            let (scoped_entries, general_entries) =
                load_scoped_memory_for_turn(&store, &active_memory_scope);
            format_agent_context_block(agent_profile.as_ref(), &scoped_entries, &general_entries)
        };
        let effective_history = match context_addendum.as_deref() {
            Some(addendum) => {
                let mut messages = history.messages().to_vec();
                if let Some(first_sys) = messages
                    .iter_mut()
                    .find(|msg| msg.role == ConversationRole::System)
                {
                    first_sys.content =
                        apply_system_context_addendum(&first_sys.content, Some(addendum));
                } else {
                    messages.insert(
                        0,
                        ConversationMessage {
                            role: ConversationRole::System,
                            content: apply_system_context_addendum("", Some(addendum)),
                        },
                    );
                }
                SessionHistory::from_messages(messages).map_err(|err| {
                    TurnFailure::new(
                        "history_invalid",
                        format!("could not apply agent context to history: {err}"),
                    )
                })?
            }
            None => history,
        };

        let mut permission_rules = load_permission_rules(&self.config.permissions_path)
            .map_err(|err| TurnFailure::new("permissions_invalid", err))?;
        let permission_gate = {
            let agent = normalized_agent.clone();
            if let Some(profile) = agent_profile.as_ref() {
                if profile.permissions.is_some() {
                    permission_rules = Some(profile.scoped_permission_rules(permission_rules));
                }
            }
            let role = agent_profile
                .as_ref()
                .map(|profile| profile.role.as_str().to_string());
            let inner: Arc<dyn ToolPermissionGate> = match self.config.approval_timeout {
                Some(timeout) => Arc::new(DaemonApprovalGate::new(
                    Arc::clone(&self.approvals),
                    request.session_id.clone(),
                    timeout,
                    active.token(),
                    self.shutdown_token.clone(),
                    if scheduled.is_some() {
                        "scheduler".to_string()
                    } else {
                        "api".to_string()
                    },
                )),
                None => Arc::new(AllowAllGate),
            };
            build_daemon_permission_gate_with_inner(
                permission_rules,
                agent.as_deref().map(|name| (name, role.as_deref())),
                inner,
            )
        };

        let default_turn_provider = || {
            self.dynamic_provider
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
                .unwrap_or_else(|| Arc::clone(&self.provider) as Arc<dyn LlmProvider>)
        };
        let (active_driver, active_model, _) = self.active_driver_snapshot();
        let turn_provider: Arc<dyn LlmProvider> = match agent_profile.as_ref() {
            Some(profile) => match resolve_profile_provider_override(
                profile,
                active_driver.as_deref(),
                active_model.as_deref(),
                &self.config.drivers_config_path,
            ) {
                Ok(Some(provider)) => provider,
                Ok(None) => default_turn_provider(),
                Err(err) => return Err(TurnFailure::new("driver_override_failed", err)),
            },
            None => default_turn_provider(),
        };

        let mut tools = build_daemon_tools_for_agent(
            &self.config.mcp_config_path,
            &self.config.connectors_dir,
            normalized_agent.as_deref(),
            Some((
                Arc::clone(&self.store),
                active_memory_scope.clone(),
                memory_source,
            )),
        )
        .await;
        let browser_agent = normalized_agent.as_deref().unwrap_or("assistant");
        tools.extend(build_browser_tools(
            Arc::clone(&self.browsers),
            browser_agent,
        ));
        let mut engine = TacetEngine::with_history(
            DynProvider(turn_provider),
            effective_history,
            tools,
            self.config.engine_config.clone(),
        )
        .map_err(|err| {
            TurnFailure::new(
                "history_invalid",
                format!("could not restore engine history: {err}"),
            )
        })?
        .with_permission_gate(permission_gate);

        let event_hub = Arc::clone(&self.events);
        let event_session_id = request.session_id.clone();
        let mut completed_event: Option<EventRecord> = None;
        let (answer, metrics) = engine
            .run_turn_with_cancellation(&request.prompt, active.token(), |event| {
                if matches!(event, tacet_core::events::EngineEvent::AnswerDelta { .. }) {
                    // Stream partial deltas live over SSE without recording them
                    // in turn events, SessionHistory, or SQLite.
                    let record = EventRecord::from(event);
                    event_hub.publish(&event_session_id, record);
                    return;
                }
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
            .map_err(|err| {
                if err == TURN_CANCELLED || active.cancelled() {
                    TurnFailure::new("interrupted", "turn interrupted")
                } else if is_budget_exceeded_error(&err) {
                    TurnFailure::new("budget_exceeded", err)
                } else {
                    TurnFailure::new("provider_error", err)
                }
            })?;

        let answer = tacet_core::redact::redact_secrets(&answer);
        let safe_prompt = tacet_core::redact::redact_secrets(&request.prompt);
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
        let agent = request
            .agent
            .as_deref()
            .and_then(|raw| normalize_agent_name(raw).ok());
        {
            let mut store = self.store.lock().await;
            if is_new_session {
                let system_prompt = new_session_system_prompt
                    .as_deref()
                    .unwrap_or(&self.config.system_prompt);
                store
                    .create_session_with_completed_turn_attributed(
                        &request.session_id,
                        system_prompt,
                        &safe_prompt,
                        &answer,
                        completion,
                        agent.as_deref(),
                    )
                    .map_err(|err| persistence_failure(err, "turn"))?;
            } else {
                store
                    .append_completed_turn_attributed(
                        &request.session_id,
                        &safe_prompt,
                        &answer,
                        completion,
                        agent.as_deref(),
                    )
                    .map_err(|err| persistence_failure(err, "turn"))?;
            }
        }
        if is_new_session {
            let record = EventRecord::SessionCreated { title: None };
            if matches!(events.last(), Some(EventRecord::TurnCompleted { .. })) {
                events.insert(events.len() - 1, record.clone());
            } else {
                events.push(record.clone());
            }
            self.events.publish(&request.session_id, record);
        }
        if let Some(record) = completed_event {
            self.events.publish(&request.session_id, record);
        }

        if !routing.mentions.is_empty() {
            let from_model = if routing.from_agent == "user" {
                None
            } else {
                load_agent_profile(&self.config.agents_dir, &routing.from_agent)
                    .and_then(|profile| profile.model)
            };
            let summary = truncate_chars(&safe_prompt, 500);
            let report = truncate_chars(&answer, 4_000);
            for mention in &routing.mentions {
                let to_model = load_agent_profile(&self.config.agents_dir, mention)
                    .and_then(|profile| profile.model);
                let handoff = AgentHandoff {
                    from_agent: routing.from_agent.clone(),
                    to_agent: mention.clone(),
                    from_model: from_model.clone(),
                    to_model,
                    summary: summary.clone(),
                    artifacts: vec![HandoffArtifact {
                        kind: "turn".to_string(),
                        location: format!("session/{}/turn/{next_turn_index}", request.session_id),
                        summary: Some("Prompt routed via @mention".to_string()),
                    }],
                    report: Some(report.clone()),
                };
                let payload = match serde_json::to_value(&handoff) {
                    Ok(payload) => payload,
                    Err(_) => continue,
                };
                let stored = {
                    let mut store = self.store.lock().await;
                    store.append_handoff(&request.session_id, &payload)
                };
                match stored {
                    Ok(record) => {
                        self.audit(
                            "api",
                            "handoff_recorded",
                            "success",
                            Some(&request.session_id),
                            None,
                            &format!(
                                "id={} from={} to={} session={}",
                                record.id, routing.from_agent, mention, request.session_id
                            ),
                        )
                        .await;
                    }
                    Err(_) => {
                        self.audit(
                            "api",
                            "handoff_recorded",
                            "failed",
                            Some(&request.session_id),
                            None,
                            &format!("from={} to={}", routing.from_agent, mention),
                        )
                        .await;
                    }
                }
            }
        }

        Ok(TurnSuccess {
            answer,
            metrics,
            next_run_at,
        })
    }
}

fn current_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    value.chars().take(max_chars).collect()
}

fn generate_session_id() -> String {
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("session-{}-{}-{seq}", current_millis(), std::process::id())
}

fn generate_task_id() -> String {
    let seq = TASK_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("task-{}-{}-{seq}", current_millis(), std::process::id())
}

fn generate_routine_run_id() -> String {
    let seq = ROUTINE_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("run-{}-{}-{seq}", current_millis(), std::process::id())
}

fn initial_routine_run_payload(session_id: &str, routine: &Routine, started_at: i64) -> Value {
    let steps: Vec<Value> = routine
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            json!({
                "index": index + 1,
                "title": step.title,
                "requires_approval": step.requires_approval,
                "status": "pending",
                "answer": null,
                "error": null,
            })
        })
        .collect();
    json!({
        "session_id": session_id,
        "started_at": started_at,
        "finished_at": null,
        "steps": steps,
        "error_code": null,
        "error": null,
    })
}

fn bound_routine_step_text(raw: &str) -> String {
    let redacted = tacet_core::redact::redact_secrets(raw);
    let total = redacted.chars().count();
    if total <= MAX_ROUTINE_STEP_TEXT_CHARS {
        return redacted;
    }
    let mut truncated: String = redacted
        .chars()
        .take(MAX_ROUTINE_STEP_TEXT_CHARS.saturating_sub(1))
        .collect();
    truncated.push('…');
    truncated
}

fn set_routine_step_status(
    payload: &mut Value,
    index: usize,
    status: &str,
    answer: Option<&str>,
    error: Option<&str>,
) {
    let Some(step) = payload
        .get_mut("steps")
        .and_then(Value::as_array_mut)
        .and_then(|steps| steps.get_mut(index))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    step.insert("status".to_string(), json!(status));
    if let Some(answer) = answer {
        step.insert("answer".to_string(), json!(answer));
    }
    if let Some(error) = error {
        step.insert("error".to_string(), json!(error));
    }
}

async fn persist_routine_run<P: LlmProvider>(
    state: &State<P>,
    run_id: &str,
    status: &str,
    current_step: u32,
    payload: &Value,
) {
    let mut store = state.store.lock().await;
    if store
        .update_routine_run(run_id, status, current_step, payload)
        .is_err()
    {
        log_event(
            "warn",
            "routine_run_persist_failed",
            json!({"run_id": run_id, "kind": "store_error"}),
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn finalize_routine_run<P: LlmProvider + 'static>(
    state: &State<P>,
    routine_id: &str,
    routine_name: &str,
    session_id: &str,
    run_id: &str,
    payload: &mut Value,
    status: &str,
    error_code: Option<&str>,
    error: Option<&str>,
) {
    let finished_at = (state.clock)();
    if let Some(object) = payload.as_object_mut() {
        object.insert("finished_at".to_string(), json!(finished_at));
        object.insert("error_code".to_string(), json!(error_code));
        object.insert("error".to_string(), json!(error));
    }
    let current_step = payload
        .get("steps")
        .and_then(Value::as_array)
        .map(|steps| {
            steps
                .iter()
                .filter(|step| {
                    step.get("status")
                        .and_then(Value::as_str)
                        .is_some_and(|value| value != "pending")
                })
                .count()
        })
        .and_then(|count| u32::try_from(count).ok())
        .unwrap_or(0);
    {
        let mut store = state.store.lock().await;
        if store
            .update_routine_run(run_id, status, current_step, payload)
            .is_err()
        {
            log_event(
                "warn",
                "routine_run_persist_failed",
                json!({"run_id": run_id, "kind": "store_error"}),
            );
        }
    }
    let outcome = match status {
        "success" => "success",
        "denied" => "denied",
        _ => "failed",
    };
    state
        .audit(
            "api",
            "routine_run_finished",
            outcome,
            None,
            None,
            &format!(
                "routine_id={} run_id={} status={} error_code={}",
                routine_id,
                run_id,
                status,
                error_code.unwrap_or("none")
            ),
        )
        .await;
    state.events.publish(
        session_id,
        EventRecord::RoutineRunFinished {
            routine_id: routine_id.to_string(),
            routine_name: routine_name.to_string(),
            run_id: run_id.to_string(),
            status: status.to_string(),
            error_code: error_code.map(str::to_string),
        },
    );
    log_event(
        if outcome == "success" { "info" } else { "warn" },
        "routine_run_finished",
        json!({
            "routine_id": routine_id,
            "run_id": run_id,
            "status": status,
            "error_code": error_code,
        }),
    );
}

async fn execute_routine_run<P: LlmProvider + 'static>(
    state: Arc<State<P>>,
    routine: Routine,
    run_id: String,
    session_id: String,
    trigger: String,
    mut payload: Value,
) {
    let steps_len = u32::try_from(routine.steps.len()).unwrap_or(u32::MAX);
    for (index, step) in routine.steps.iter().enumerate() {
        let step_number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        if state.shutting_down.load(Ordering::SeqCst) {
            set_routine_step_status(
                &mut payload,
                index,
                "failed",
                None,
                Some("daemon is shutting down"),
            );
            finalize_routine_run(
                &state,
                &routine.id,
                &routine.name,
                &session_id,
                &run_id,
                &mut payload,
                "failed",
                Some("shutting_down"),
                Some("daemon is shutting down"),
            )
            .await;
            return;
        }
        if state.emergency_stop_active() {
            set_routine_step_status(
                &mut payload,
                index,
                "failed",
                None,
                Some("emergency stop is active"),
            );
            finalize_routine_run(
                &state,
                &routine.id,
                &routine.name,
                &session_id,
                &run_id,
                &mut payload,
                "failed",
                Some("emergency_stop_active"),
                Some("emergency stop is active; reset it before running routines"),
            )
            .await;
            return;
        }
        if step.requires_approval {
            set_routine_step_status(&mut payload, index, "awaiting_approval", None, None);
            persist_routine_run(&state, &run_id, "awaiting_approval", step_number, &payload).await;
            let arguments = json!({
                "routine_id": routine.id,
                "routine": routine.name,
                "step": step_number,
                "title": step.title,
                "instruction": step.instruction,
            })
            .to_string();
            let outcome = match state
                .approvals
                .request("routine", &session_id, "routine_step", &arguments)
                .await
            {
                Ok(ticket) => {
                    state
                        .approvals
                        .wait_for_decision(ticket, &state.shutdown_token)
                        .await
                }
                Err(reject) => ApprovalWaitOutcome::Denied {
                    reason: reject.reason,
                    expired: false,
                },
            };
            match outcome {
                ApprovalWaitOutcome::Approved => {
                    set_routine_step_status(&mut payload, index, "running", None, None);
                    persist_routine_run(&state, &run_id, "running", step_number, &payload).await;
                }
                ApprovalWaitOutcome::Denied { reason, expired } => {
                    let safe_reason = bound_routine_step_text(&reason);
                    let code = if expired {
                        "approval_expired"
                    } else {
                        "approval_denied"
                    };
                    set_routine_step_status(
                        &mut payload,
                        index,
                        "denied",
                        None,
                        Some(&safe_reason),
                    );
                    finalize_routine_run(
                        &state,
                        &routine.id,
                        &routine.name,
                        &session_id,
                        &run_id,
                        &mut payload,
                        "denied",
                        Some(code),
                        Some(&safe_reason),
                    )
                    .await;
                    return;
                }
            }
        } else {
            set_routine_step_status(&mut payload, index, "running", None, None);
            persist_routine_run(&state, &run_id, "running", step_number, &payload).await;
        }
        if state.shutting_down.load(Ordering::SeqCst) {
            set_routine_step_status(
                &mut payload,
                index,
                "failed",
                None,
                Some("daemon is shutting down"),
            );
            finalize_routine_run(
                &state,
                &routine.id,
                &routine.name,
                &session_id,
                &run_id,
                &mut payload,
                "failed",
                Some("shutting_down"),
                Some("daemon is shutting down"),
            )
            .await;
            return;
        }
        if state.emergency_stop_active() {
            set_routine_step_status(
                &mut payload,
                index,
                "failed",
                None,
                Some("emergency stop is active"),
            );
            finalize_routine_run(
                &state,
                &routine.id,
                &routine.name,
                &session_id,
                &run_id,
                &mut payload,
                "failed",
                Some("emergency_stop_active"),
                Some("emergency stop is active; reset it before running routines"),
            )
            .await;
            return;
        }
        let request = TurnRequest {
            session_id: session_id.clone(),
            prompt: step.instruction.clone(),
            agent: routine.agent.clone(),
        };
        let (outcome, _events) = state.run_turn_pipeline(&request, None).await;
        match outcome {
            Ok(success) => {
                let safe_answer = bound_routine_step_text(&success.answer);
                set_routine_step_status(&mut payload, index, "success", Some(&safe_answer), None);
                persist_routine_run(&state, &run_id, "running", step_number, &payload).await;
            }
            Err(failure) => {
                let safe_message = bound_routine_step_text(&failure.message);
                set_routine_step_status(&mut payload, index, "failed", None, Some(&safe_message));
                finalize_routine_run(
                    &state,
                    &routine.id,
                    &routine.name,
                    &session_id,
                    &run_id,
                    &mut payload,
                    "failed",
                    Some(failure.code),
                    Some(&safe_message),
                )
                .await;
                return;
            }
        }
    }
    finalize_routine_run(
        &state,
        &routine.id,
        &routine.name,
        &session_id,
        &run_id,
        &mut payload,
        "success",
        None,
        None,
    )
    .await;
    log_event(
        "info",
        "routine_run_completed",
        json!({
            "routine_id": routine.id,
            "run_id": run_id,
            "steps": steps_len,
            "trigger": trigger,
        }),
    );
}

fn task_agent_from_payload(payload: &Value) -> Option<String> {
    payload
        .get("agent")
        .and_then(Value::as_str)
        .and_then(|raw| normalize_agent_name(raw).ok())
}

fn task_tokens_from_payload(payload: &Value) -> u64 {
    payload
        .get("tokens")
        .and_then(Value::as_object)
        .and_then(|tokens| tokens.get("total"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn initial_task_payload(task_id: &str, agent: Option<&str>) -> Value {
    json!({
        "schema_version": 1,
        "task_id": task_id,
        "session_id": "",
        "status": "running",
        "agent": agent,
        "steps": [],
        "tokens": {"prompt": 0, "completion": 0, "cached": 0, "total": 0},
        "duration_ms": 0,
        "changed_files": [],
        "diff_summary": {"files_changed": 0, "insertions": 0, "deletions": 0},
        "checks": [],
        "commit": null,
        "pr": null,
        "error_step": null,
        "error": null
    })
}

async fn wait_task_stop(stop: &mut watch::Receiver<TaskStopSignal>) {
    if !stop.borrow().reason.is_empty() {
        return;
    }
    while stop.changed().await.is_ok() {
        if !stop.borrow().reason.is_empty() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

#[allow(clippy::too_many_arguments)]
async fn monitor_task<P: LlmProvider + 'static>(
    state: Arc<State<P>>,
    task_id: String,
    slot: TaskSlot,
    child: tokio::process::Child,
    group: ProcessGroupGuard,
    stdout: Option<tokio::process::ChildStdout>,
    stderr: Option<tokio::process::ChildStderr>,
    stop: watch::Receiver<TaskStopSignal>,
    task_guard: ActiveTaskGuard,
) {
    monitor_task_inner(
        Arc::clone(&state),
        task_id,
        slot,
        child,
        group,
        stdout,
        stderr,
        stop,
        task_guard,
    )
    .await;
    // Task runs now account tokens per model response and runs at launch, so
    // refresh the persisted health snapshot and connected sockets once the
    // process exits, including timeout and emergency-stop paths.
    state.refresh_health_controls().await;
}

#[allow(clippy::too_many_arguments)]
async fn monitor_task_inner<P: LlmProvider + 'static>(
    state: Arc<State<P>>,
    task_id: String,
    slot: TaskSlot,
    mut child: tokio::process::Child,
    mut group: ProcessGroupGuard,
    stdout: Option<tokio::process::ChildStdout>,
    stderr: Option<tokio::process::ChildStderr>,
    mut stop: watch::Receiver<TaskStopSignal>,
    _task_guard: ActiveTaskGuard,
) {
    let mut stdout_handle = tokio::spawn(read_bounded_output(stdout, MAX_API_TASK_STDOUT_BYTES));
    let mut stderr_handle = tokio::spawn(read_bounded_output(stderr, MAX_API_TASK_STDERR_BYTES));
    enum WaitOutcome {
        Exited(std::io::Result<std::process::ExitStatus>),
        TimedOut,
        Stopped,
    }
    let timeout_duration = state.config.api_task_timeout;
    let wait_outcome = tokio::select! {
        biased;
        _ = wait_task_stop(&mut stop) => WaitOutcome::Stopped,
        status = child.wait() => WaitOutcome::Exited(status),
        _ = tokio::time::sleep(timeout_duration) => WaitOutcome::TimedOut,
    };
    let timed_out = matches!(wait_outcome, WaitOutcome::TimedOut);
    let stopped = matches!(wait_outcome, WaitOutcome::Stopped);
    // Kill the whole process group on timeout, emergency stop, abort (via
    // Drop) and after a normal exit so descendants cannot keep running or hold
    // output pipes open.
    group.kill();
    if stopped {
        let _ = child.kill().await;
        let _ = child.wait().await;
        stdout_handle.abort();
        stderr_handle.abort();
        drop(slot);
        let signal = stop.borrow().clone();
        let actor = if signal.actor.trim().is_empty() {
            "api".to_string()
        } else {
            signal.actor
        };
        if state
            .finalize_task_interrupted(&task_id, &actor, &signal.reason)
            .await
            .is_err()
        {
            log_event(
                "error",
                "task_persist_failed",
                json!({"task_id": task_id, "kind": "store_error"}),
            );
        }
        return;
    }
    if timed_out {
        let _ = child.kill().await;
        let _ = child.wait().await;
        stdout_handle.abort();
        stderr_handle.abort();
        drop(slot);
        let message = if timeout_duration.as_secs() == 0 {
            format!("task timed out after {} ms", timeout_duration.as_millis())
        } else {
            format!(
                "task timed out after {} seconds",
                timeout_duration.as_secs()
            )
        };
        if state
            .finalize_task_failure(&task_id, "timeout", &message, Some("task_timeout"))
            .await
            .is_err()
        {
            log_event(
                "error",
                "task_persist_failed",
                json!({"task_id": task_id, "kind": "store_error"}),
            );
        }
        return;
    }
    let (stdout_bytes, stdout_truncated) =
        match tokio::time::timeout(Duration::from_secs(5), &mut stdout_handle).await {
            Ok(Ok(output)) => output,
            _ => {
                stdout_handle.abort();
                (Vec::new(), false)
            }
        };
    let _ = match tokio::time::timeout(Duration::from_secs(5), &mut stderr_handle).await {
        Ok(Ok(output)) => output,
        _ => {
            stderr_handle.abort();
            (Vec::new(), false)
        }
    };

    let exit_status = match wait_outcome {
        WaitOutcome::Exited(Ok(status)) => status,
        WaitOutcome::Exited(Err(err)) => {
            let message = format!("could not wait for task process: {err}");
            drop(slot);
            if state
                .finalize_task_failure(&task_id, "spawn", &message, Some("task_wait_failed"))
                .await
                .is_err()
            {
                log_event(
                    "error",
                    "task_persist_failed",
                    json!({"task_id": task_id, "kind": "store_error"}),
                );
            }
            return;
        }
        WaitOutcome::TimedOut | WaitOutcome::Stopped => unreachable!("handled above"),
    };
    // The child process is gone; release the concurrency slot before persisting
    // the terminal status so a caller that observes completion can launch the
    // next task immediately without racing the slot release.
    drop(slot);

    if stdout_truncated {
        let message = format!("task output exceeded {} bytes", MAX_API_TASK_STDOUT_BYTES);
        if state
            .finalize_task_failure(&task_id, "output", &message, Some("output_too_large"))
            .await
            .is_err()
        {
            log_event(
                "error",
                "task_persist_failed",
                json!({"task_id": task_id, "kind": "store_error"}),
            );
        }
        return;
    }

    let parsed = serde_json::from_slice::<Value>(&stdout_bytes)
        .ok()
        .filter(|value| value.is_object());
    let Some(mut payload) = parsed else {
        let message = format!("task command exited with {exit_status} without a valid JSON report");
        if state
            .finalize_task_failure(&task_id, "report", &message, Some("invalid_task_report"))
            .await
            .is_err()
        {
            log_event(
                "error",
                "task_persist_failed",
                json!({"task_id": task_id, "kind": "store_error"}),
            );
        }
        return;
    };
    let reported_status =
        payload
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or(if exit_status.success() {
                "success"
            } else {
                "failed"
            });
    let normalized_status = if exit_status.success() && reported_status == "success" {
        "success"
    } else {
        "failed"
    };
    if let Some(object) = payload.as_object_mut() {
        object.insert("task_id".to_string(), Value::String(task_id.clone()));
        object.insert(
            "status".to_string(),
            Value::String(normalized_status.to_string()),
        );
        if !exit_status.success() {
            if !object.contains_key("error") {
                object.insert(
                    "error".to_string(),
                    Value::String(format!("task command exited with {exit_status}")),
                );
            }
            if !object.contains_key("error_step") {
                object.insert("error_step".to_string(), Value::String("task".to_string()));
            }
        }
    }
    let report_session_id = payload
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let error_code = payload
        .get("error_code")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            payload
                .get("error_step")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| (normalized_status == "failed").then(|| "task_failed".to_string()));
    if state
        .persist_task_result(
            &task_id,
            normalized_status,
            &payload,
            report_session_id,
            error_code,
        )
        .await
        .is_err()
    {
        log_event(
            "error",
            "task_persist_failed",
            json!({"task_id": task_id, "kind": "store_error"}),
        );
    }
}

async fn read_bounded_output<R: AsyncRead + Unpin>(
    reader: Option<R>,
    max_bytes: usize,
) -> (Vec<u8>, bool) {
    let Some(mut reader) = reader else {
        return (Vec::new(), false);
    };
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                if captured.len() < max_bytes {
                    let remaining = max_bytes - captured.len();
                    let take = remaining.min(read);
                    captured.extend_from_slice(&buffer[..take]);
                    if take < read {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (captured, truncated)
}

struct ScheduledRunContext {
    job_id: String,
    due_at: i64,
    schedule: CronSchedule,
}

pub(crate) struct TurnSuccess {
    pub(crate) answer: String,
    pub(crate) metrics: TurnMetrics,
    pub(crate) next_run_at: Option<i64>,
}

fn turn_log_fields(session_id: &str, scheduled: Option<&ScheduledRunContext>) -> Value {
    let mut fields = json!({"session_id": session_id});
    if let Some(context) = scheduled {
        fields["job_id"] = json!(context.job_id);
    }
    fields
}

pub(crate) struct TurnFailure {
    pub(crate) code: &'static str,
    pub(crate) message: String,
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

/// Resolves a per-turn provider when an agent profile requests a `driver` or
/// `model` that differs from the daemon's configured global default. Returns
/// `Ok(None)` when the daemon runs without a configured driver (e.g. mock test
/// providers) or when the profile matches the global default.
pub(crate) fn resolve_profile_provider_override(
    profile: &AgentProfile,
    active_driver: Option<&str>,
    active_model: Option<&str>,
    drivers_config_path: &Path,
) -> Result<Option<Arc<dyn LlmProvider>>, String> {
    let Some(global_driver) = active_driver.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let profile_driver = driver_label(profile.driver);
    let profile_model = profile
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let global_model = active_model.map(str::trim).filter(|s| !s.is_empty());
    let driver_differs = global_driver != profile_driver;
    let model_differs = profile_model.is_some() && profile_model != global_model;
    if !driver_differs && !model_differs {
        return Ok(None);
    }

    let Some((_name, config)) = resolve_driver_config(
        Some(profile_driver),
        drivers_config_path,
        profile_model.map(str::to_string),
    )?
    else {
        return Ok(None);
    };

    if config.kind == DriverKind::Api {
        let driver = ApiDriver::from_config(&config).map_err(|err| err.to_string())?;
        return Ok(Some(Arc::new(driver)));
    }
    let workdir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let model = config.model.clone();
    let driver = build_driver(&config).map_err(|err| err.to_string())?;
    Ok(Some(Arc::new(DriverLlmProvider::new(
        Arc::from(driver),
        workdir,
        model,
    ))))
}

struct DynProvider(Arc<dyn LlmProvider>);

impl LlmProvider for DynProvider {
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

    fn complete_streaming<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
        on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        self.0.complete_streaming(
            history,
            current_user_input,
            scratchpad,
            tools,
            nudge,
            on_delta,
        )
    }
}

async fn observe_notifications<P: LlmProvider + 'static>(
    state: Arc<State<P>>,
    dispatcher: NotificationDispatcher,
    mut receiver: broadcast::Receiver<StreamEvent>,
    shutdown_rx: &mut watch::Receiver<ShutdownPhase>,
) {
    let mut watch_open = true;
    loop {
        if current_shutdown_phase(shutdown_rx).is_some() {
            break;
        }
        tokio::select! {
            biased;
            changed = shutdown_rx.changed(), if watch_open => {
                match changed {
                    Ok(()) => {
                        if current_shutdown_phase(shutdown_rx).is_some() {
                            break;
                        }
                    }
                    Err(_) => watch_open = false,
                }
            }
            received = receiver.recv() => {
                match received {
                    Ok(stream_event) => {
                        let event = stream_event.event;
                        let report = match &event {
                            EventRecord::TaskStatusChanged { task_id, status, .. }
                                if status == "success" =>
                            {
                                let store = state.store.lock().await;
                                store
                                    .load_task_run(task_id)
                                    .ok()
                                    .flatten()
                                    .map(|task| task.payload)
                            }
                            _ => None,
                        };
                        if watch_open {
                            tokio::select! {
                                biased;
                                _ = shutdown_rx.changed() => break,
                                _ = dispatcher.notify_event(&event, report.as_ref()) => {}
                            }
                        } else {
                            dispatcher.notify_event(&event, report.as_ref()).await;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        log_event(
                            "warn",
                            "notification_events_lagged",
                            json!({"kind": "lagged"}),
                        );
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

async fn run_trigger_poller<P: LlmProvider + 'static>(
    state: Arc<State<P>>,
    interval_duration: Duration,
    shutdown_rx: &mut watch::Receiver<ShutdownPhase>,
) {
    let mut ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + interval_duration,
        interval_duration,
    );
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if current_shutdown_phase(shutdown_rx).is_some() {
            break;
        }
        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || current_shutdown_phase(shutdown_rx).is_some() {
                    break;
                }
            }
            _ = ticker.tick() => {
                if current_shutdown_phase(shutdown_rx).is_some() {
                    break;
                }
                if state.emergency_stop_active() {
                    continue;
                }
                if !state.config.triggers_rules_path.exists() {
                    continue;
                }
                match state.poll_triggers_once("daemon").await {
                    Ok(summary) => {
                        if summary.enqueued > 0 || summary.dispatched > 0 {
                            log_event(
                                "info",
                                "triggers_polled",
                                json!({
                                    "events": summary.events,
                                    "enqueued": summary.enqueued,
                                    "duplicate": summary.duplicate,
                                    "dispatched": summary.dispatched,
                                    "succeeded": summary.succeeded,
                                    "failed": summary.failed,
                                }),
                            );
                        }
                    }
                    Err(err) => {
                        log_event(
                            "warn",
                            "triggers_poll_failed",
                            json!({ "error": err }),
                        );
                    }
                }
            }
        }
    }
}

const ROUTINE_SCHEDULE_POLL_SECS: u64 = 15;
const MAX_SCHEDULED_ROUTINES_SCAN: usize = 256;

struct DueRoutine {
    due_at: i64,
    routine_id: String,
    expression: String,
    schedule: CronSchedule,
}

enum SchedulerTick {
    Job { due_at: i64, job: ScheduleJob },
    Routine(DueRoutine),
    Idle { earliest: Option<i64> },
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
        let emergency_stopped = state.emergency_stop_active();
        let selection = {
            let mut store = state.store.lock().await;
            let mut due_job: Option<(i64, ScheduleJob)> = None;
            let mut due_routine: Option<DueRoutine> = None;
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
                    let replace = due_job.as_ref().is_none_or(|(time, selected)| {
                        state_row.next_run_at < *time
                            || (state_row.next_run_at == *time && job.id < selected.id)
                    });
                    if replace {
                        due_job = Some((state_row.next_run_at, job.clone()));
                    }
                } else {
                    earliest = Some(match earliest {
                        Some(current) => current.min(state_row.next_run_at),
                        None => state_row.next_run_at,
                    });
                }
            }
            if !store_failed {
                let routines = match store.list_routines(MAX_SCHEDULED_ROUTINES_SCAN) {
                    Ok(rows) => rows,
                    Err(_) => {
                        store_failed = true;
                        Vec::new()
                    }
                };
                for routine in routines {
                    if routine.trigger_mode != RoutineTriggerMode::Schedule {
                        continue;
                    }
                    let expression = routine.trigger_config.trim();
                    let Ok(schedule) = CronSchedule::parse(expression) else {
                        continue;
                    };
                    let state_row = match store.load_routine_schedule(&routine.id) {
                        Ok(Some(row)) if row.expression == expression => row,
                        Ok(_) => {
                            let next = schedule
                                .next_after(now)
                                .unwrap_or_else(|| now.saturating_add(60));
                            if store
                                .set_routine_schedule_next(&routine.id, expression, next, now)
                                .is_err()
                            {
                                store_failed = true;
                                break;
                            }
                            earliest = Some(match earliest {
                                Some(current) => current.min(next),
                                None => next,
                            });
                            continue;
                        }
                        Err(_) => {
                            store_failed = true;
                            break;
                        }
                    };
                    if state_row.next_run_at <= now {
                        if emergency_stopped {
                            let next = schedule
                                .next_after(now)
                                .unwrap_or_else(|| now.saturating_add(60));
                            if store
                                .set_routine_schedule_next(&routine.id, expression, next, now)
                                .is_err()
                            {
                                store_failed = true;
                                break;
                            }
                            log_event(
                                "info",
                                "scheduled_routine_skipped_emergency_stop",
                                json!({
                                    "routine_id": routine.id.as_str(),
                                    "due_at": state_row.next_run_at,
                                    "next_run_at": next,
                                }),
                            );
                            earliest = Some(match earliest {
                                Some(current) => current.min(next),
                                None => next,
                            });
                        } else {
                            let replace = due_routine.as_ref().is_none_or(|selected| {
                                state_row.next_run_at < selected.due_at
                                    || (state_row.next_run_at == selected.due_at
                                        && routine.id < selected.routine_id)
                            });
                            if replace {
                                due_routine = Some(DueRoutine {
                                    due_at: state_row.next_run_at,
                                    routine_id: routine.id,
                                    expression: expression.to_string(),
                                    schedule,
                                });
                            }
                        }
                    } else {
                        earliest = Some(match earliest {
                            Some(current) => current.min(state_row.next_run_at),
                            None => state_row.next_run_at,
                        });
                    }
                }
            }
            if store_failed {
                Err(())
            } else if let Some((due_at, job)) = due_job {
                Ok(SchedulerTick::Job { due_at, job })
            } else if let Some(routine) = due_routine {
                Ok(SchedulerTick::Routine(routine))
            } else {
                Ok(SchedulerTick::Idle { earliest })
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
            Ok(SchedulerTick::Job { due_at, job }) => {
                let request = TurnRequest {
                    session_id: job.session_id.clone(),
                    prompt: job.prompt.clone(),
                    agent: None,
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
            Ok(SchedulerTick::Routine(due)) => {
                let now_after = (state.clock)();
                let next_run_at = due
                    .schedule
                    .next_after(now_after)
                    .unwrap_or_else(|| now_after.saturating_add(60));
                let recorded = {
                    let mut store = state.store.lock().await;
                    store.record_routine_schedule_fire(
                        &due.routine_id,
                        &due.expression,
                        due.due_at,
                        next_run_at,
                        now_after,
                    )
                };
                if recorded.is_err() {
                    log_event(
                        "error",
                        "routine_schedule_record_failed",
                        json!({"routine_id": due.routine_id.as_str(), "kind": "store_error"}),
                    );
                    if !wait_scheduler_sleep(shutdown_rx, &mut watch_open, Some(1)).await {
                        break;
                    }
                    continue;
                }
                match state.start_routine_run(&due.routine_id, "schedule").await {
                    Ok(Some(run)) => {
                        log_event(
                            "info",
                            "scheduled_routine_started",
                            json!({
                                "routine_id": due.routine_id.as_str(),
                                "run_id": run.id.as_str(),
                                "due_at": due.due_at,
                                "next_run_at": next_run_at,
                            }),
                        );
                    }
                    Ok(None) => {}
                    Err(RoutineLaunchError::ShuttingDown) => break,
                    Err(RoutineLaunchError::EmergencyStopped) => {
                        log_event(
                            "info",
                            "scheduled_routine_skipped_emergency_stop",
                            json!({
                                "routine_id": due.routine_id.as_str(),
                                "due_at": due.due_at,
                                "next_run_at": next_run_at,
                            }),
                        );
                    }
                    Err(RoutineLaunchError::Store) => {
                        log_event(
                            "error",
                            "scheduled_routine_launch_failed",
                            json!({"routine_id": due.routine_id.as_str(), "kind": "store_error"}),
                        );
                    }
                }
            }
            Ok(SchedulerTick::Idle { earliest }) => {
                // Poll periodically so SQLite routines created, edited, or deleted
                // through the API/UI take effect without restarting the daemon.
                let sleep_secs = earliest
                    .map(|time| ((time - now).max(1) as u64).min(ROUTINE_SCHEDULE_POLL_SECS))
                    .unwrap_or(ROUTINE_SCHEDULE_POLL_SECS);
                if !wait_scheduler_sleep(shutdown_rx, &mut watch_open, Some(sleep_secs)).await {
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

#[cfg(unix)]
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

#[cfg(unix)]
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

fn redact_json_value(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(tacet_core::redact::redact_secrets(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_json_value).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, redact_json_value(value)))
                .collect(),
        ),
        other => other,
    }
}

pub(crate) fn log_event(level: &str, event: &str, fields: Value) {
    let mut record = serde_json::Map::new();
    record.insert("ts".to_string(), json!(now_unix()));
    record.insert("level".to_string(), json!(level));
    record.insert("event".to_string(), json!(event));
    if let Value::Object(fields) = fields {
        for (key, value) in fields {
            record.insert(key, redact_json_value(value));
        }
    }
    eprintln!("{}", Value::Object(record));
}

#[cfg(test)]
mod skills_tests {
    use super::*;

    fn temp_workspace(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "tacet_daemon_skills_{name}_{}_{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn daemon_system_prompt_unchanged_without_skills() {
        let root = temp_workspace("empty");
        let base = "Base daemon prompt.";
        let composed = compose_daemon_system_prompt(base, &root, 12_000);
        assert_eq!(composed, base);
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn daemon_system_prompt_appends_discovered_skills_and_read_skill_loads_body() {
        let root = temp_workspace("with_skill");
        let skills_dir = root.join(".tacet").join("skills");
        fs::create_dir_all(&skills_dir).unwrap();
        fs::write(
            skills_dir.join("deploy.md"),
            "# Deploy\n\nRun release checks before tagging.\n",
        )
        .unwrap();

        let base = "Base daemon prompt.";
        let composed = compose_daemon_system_prompt(base, &root, 12_000);
        assert!(composed.starts_with(base));
        assert!(composed.contains(SKILLS_CATALOG_HEADER));
        assert!(composed.contains("- Deploy: "));

        let tools = tacet_tools::default_tools();
        assert!(tools.iter().any(|tool| tool.spec().name == "read_skill"));

        let read_skill = tacet_tools::ReadSkillTool::in_dir(&root);
        let body = read_skill
            .execute_raw(r#"{"name":"Deploy"}"#)
            .await
            .unwrap();
        assert!(body.contains("Run release checks before tagging."));

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
async fn build_daemon_tools(mcp_config_path: &Path) -> Vec<Box<dyn Tool>> {
    build_daemon_tools_for_agent(
        mcp_config_path,
        Path::new(crate::config::DEFAULT_CONNECTORS_DIR),
        None,
        None,
    )
    .await
}

async fn build_daemon_tools_for_agent(
    mcp_config_path: &Path,
    connectors_dir: &Path,
    agent: Option<&str>,
    memory_context: Option<(Arc<AsyncMutex<Store>>, String, String)>,
) -> Vec<Box<dyn Tool>> {
    let mut tools =
        tacet_tools::default_tools_with_sandbox_masks(vec![connectors_dir.to_path_buf()]);
    if let Some((store, active_scope, source)) = memory_context {
        tools.push(Box::new(SaveMemoryTool::new(
            Arc::clone(&store),
            active_scope.clone(),
            source,
        )));
        tools.push(Box::new(RecallMemoryTool::new(store, active_scope)));
    }
    let mut config = match tacet_tools::load_mcp_config(mcp_config_path) {
        Ok(Some(config)) => config,
        Ok(None) => tacet_tools::McpConfig::default(),
        Err(err) => {
            log_event("warn", "mcp_config_invalid", json!({"warning": err}));
            tacet_tools::McpConfig::default()
        }
    };
    if let Some(agent) = agent {
        let isolated = crate::connectors::load_agent_connector_config(connectors_dir, agent);
        for (name, server) in isolated.mcp_servers {
            config.mcp_servers.insert(name, server);
        }
    }
    for server in config.mcp_servers.values_mut() {
        server
            .sandbox_masked_paths
            .push(connectors_dir.to_path_buf());
    }
    if config.mcp_servers.is_empty() {
        return tools;
    }
    let (mcp_tools, mcp_warnings) = tacet_tools::load_mcp_tools_from_config(config).await;
    for warning in mcp_warnings {
        log_event("warn", "mcp_tool_load_warning", json!({"warning": warning}));
    }
    tools.extend(mcp_tools);
    tools
}

#[cfg(test)]
mod tests {
    use super::*;
    use tacet_core::engine::EngineConfig;
    use tacet_core::events::EngineEvent;
    use tacet_core::llm::{LlmTurnOutput, TokenUsage, ToolCall};
    use tacet_core::permissions::ToolPermissionDecision;

    fn temp_permissions_file(label: &str) -> PathBuf {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TASK_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "tacet_daemon_permissions_{label}_{}_{ts}_{seq}.json",
            std::process::id()
        ))
    }

    #[test]
    fn load_permission_rules_handles_missing_valid_and_invalid_files() {
        let missing = temp_permissions_file("missing");
        let _ = fs::remove_file(&missing);
        assert_eq!(load_permission_rules(&missing).unwrap(), None);

        let valid = temp_permissions_file("valid");
        fs::write(&valid, r#"{"deny":[{"tool":"run_shell"}]}"#).unwrap();
        let loaded = load_permission_rules(&valid).unwrap().unwrap();
        assert_eq!(loaded.deny.len(), 1);
        assert_eq!(loaded.deny[0].tool, "run_shell");
        let _ = fs::remove_file(&valid);

        let invalid = temp_permissions_file("invalid");
        fs::write(&invalid, r#"{"deny":"not_an_array"}"#).unwrap();
        let err = load_permission_rules(&invalid).unwrap_err();
        assert!(err.contains("invalid permission rules"));
        let _ = fs::remove_file(&invalid);
    }

    #[tokio::test]
    async fn build_daemon_permission_gate_denies_matching_rules_and_allows_others() {
        let rules = PermissionRulesConfig::from_json(r#"{"deny":[{"tool":"run_shell"}]}"#).unwrap();
        let gate = build_daemon_permission_gate_for_agent(Some(rules), None);
        assert!(matches!(
            gate.check("run_shell", r#"{"command":"echo hi"}"#).await,
            ToolPermissionDecision::Deny(_)
        ));
        assert_eq!(
            gate.check("list_dir", r#"{"path":"."}"#).await,
            ToolPermissionDecision::Allow
        );

        let open_gate = build_daemon_permission_gate_for_agent(None, None);
        assert_eq!(
            open_gate
                .check("run_shell", r#"{"command":"echo hi"}"#)
                .await,
            ToolPermissionDecision::Allow
        );
    }

    #[tokio::test]
    async fn daemon_agent_permission_gate_refuses_undefined_agent_by_default() {
        let rules = PermissionRulesConfig::from_json(
            r#"{
                "allow": [{"tool": "run_shell"}],
                "agents": {"dev-agent": {"allow": [{"tool": "read_file"}]}}
            }"#,
        )
        .unwrap();
        let gate = build_daemon_permission_gate_for_agent(
            Some(rules.clone()),
            Some(("ghost", Some("ops"))),
        );
        assert!(matches!(
            gate.check("read_file", r#"{"path":"a.txt"}"#).await,
            ToolPermissionDecision::Deny(reason) if reason.contains("no permissions configured")
        ));
        let dev_gate =
            build_daemon_permission_gate_for_agent(Some(rules), Some(("dev-agent", Some("dev"))));
        assert_eq!(
            dev_gate.check("read_file", r#"{"path":"a.txt"}"#).await,
            ToolPermissionDecision::Allow
        );
        assert!(matches!(
            dev_gate
                .check("run_shell", r#"{"command":"echo hi"}"#)
                .await,
            ToolPermissionDecision::Deny(reason) if reason.contains("not allowed")
        ));
    }

    struct ScriptedProvider {
        responses: StdMutex<Vec<LlmResponse>>,
    }

    impl LlmProvider for ScriptedProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            Box::pin(async move {
                let mut responses = self
                    .responses
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                Ok(responses.remove(0))
            })
        }
    }

    #[tokio::test]
    async fn daemon_engine_blocks_denied_tool_and_runs_allowed_tool() {
        let rules = PermissionRulesConfig::from_json(r#"{"deny":[{"tool":"run_shell"}]}"#).unwrap();
        let gate = build_daemon_permission_gate_for_agent(Some(rules), None);
        let provider = ScriptedProvider {
            responses: StdMutex::new(vec![
                LlmResponse {
                    output: LlmTurnOutput::ToolCalls(vec![
                        ToolCall {
                            id: "call_denied".to_string(),
                            name: "run_shell".to_string(),
                            arguments_json: r#"{"command":"echo blocked"}"#.to_string(),
                        },
                        ToolCall {
                            id: "call_allowed".to_string(),
                            name: "list_dir".to_string(),
                            arguments_json: r#"{"path":"."}"#.to_string(),
                        },
                    ]),
                    usage: TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 5,
                        cached_tokens: 0,
                    },
                },
                LlmResponse {
                    output: LlmTurnOutput::FinalAnswer("done".to_string()),
                    usage: TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 5,
                        cached_tokens: 0,
                    },
                },
            ]),
        };

        let history = SessionHistory::from_messages(vec![ConversationMessage {
            role: ConversationRole::System,
            content: "system".to_string(),
        }])
        .unwrap();
        let mut engine = TacetEngine::with_history(
            provider,
            history,
            tacet_tools::default_tools(),
            EngineConfig::default(),
        )
        .unwrap()
        .with_permission_gate(gate);

        let mut denied_tools = Vec::new();
        let mut completed_tools = Vec::new();
        let (answer, _metrics) = engine
            .run_turn("check tools", |event| match event {
                EngineEvent::ToolPermissionDenied { tool_name, .. } => {
                    denied_tools.push(tool_name);
                }
                EngineEvent::ToolCompleted { tool_name, .. } => {
                    completed_tools.push(tool_name);
                }
                _ => {}
            })
            .await
            .unwrap();

        assert_eq!(answer, "done");
        assert_eq!(denied_tools, vec!["run_shell".to_string()]);
        assert_eq!(completed_tools, vec!["list_dir".to_string()]);
    }
}

#[cfg(test)]
mod mcp_tests {
    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tacet-daemon-mcp-{label}-{}-{}",
            std::process::id(),
            TASK_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[tokio::test]
    async fn missing_mcp_config_falls_back_to_default_tools() {
        let dir = unique_temp_dir("missing");
        let missing = dir.join("mcp.json");
        let expected = tacet_tools::default_tools().len();

        let tools = build_daemon_tools(&missing).await;
        assert_eq!(tools.len(), expected);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn invalid_mcp_config_falls_back_to_default_tools() {
        let dir = unique_temp_dir("invalid");
        let config_path = dir.join("mcp.json");
        fs::write(&config_path, "{ not valid json").expect("write invalid config");
        let expected = tacet_tools::default_tools().len();

        let tools = build_daemon_tools(&config_path).await;
        assert_eq!(tools.len(), expected);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failing_mcp_server_is_skipped_without_blocking() {
        let dir = unique_temp_dir("failing");
        let config_path = dir.join("mcp.json");
        fs::write(
            &config_path,
            r#"{"mcpServers":{"broken":{"command":"nonexistent-tacet-mcp-bin"}}}"#,
        )
        .expect("write config");
        let expected = tacet_tools::default_tools().len();

        let tools = build_daemon_tools(&config_path).await;
        assert_eq!(tools.len(), expected);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn valid_stdio_mcp_server_registers_tools_alongside_defaults() {
        const MOCK_SCRIPT: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"mock","version":"0.1.0"}}}\n'
      ;;
    *'"method":"notifications/initialized"'*)
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"msg":{"type":"string"}}}}]}}\n'
      ;;
    *)
      ;;
  esac
done
"#;
        let dir = unique_temp_dir("valid");
        let config_path = dir.join("mcp.json");
        let config = json!({
            "mcpServers": {
                "mock": {
                    "command": "sh",
                    "args": ["-c", MOCK_SCRIPT]
                }
            }
        });
        fs::write(&config_path, config.to_string()).expect("write config");
        let expected_defaults = tacet_tools::default_tools().len();

        let tools = build_daemon_tools(&config_path).await;
        assert_eq!(tools.len(), expected_defaults + 1);
        assert!(tools.iter().any(|t| t.spec().name == "mcp__mock__echo"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_profile_provider_override_honors_driver_model_and_falls_back() {
        let profile = AgentProfile {
            name: "writer".to_string(),
            role: tacet_drivers::agents::AgentRole::Dev,
            driver: DriverKind::Claude,
            model: Some("claude-sonnet-4".to_string()),
            allowed_tools: Vec::new(),
            quota_budget: None,
            description: Some("Clear prose writer".to_string()),
            memory_scope: Some("writing".to_string()),
            permissions: None,
            avatar: None,
        };
        let missing_cfg = PathBuf::from("/nonexistent/drivers.toml");

        // No configured daemon driver (mock/test provider): always falls back to self.provider.
        let none_when_mock = resolve_profile_provider_override(&profile, None, None, &missing_cfg)
            .expect("mock fallback must succeed");
        assert!(none_when_mock.is_none());

        // Matching driver and model: reuses self.provider.
        let none_when_same = resolve_profile_provider_override(
            &profile,
            Some("claude"),
            Some("claude-sonnet-4"),
            &missing_cfg,
        )
        .expect("matching profile must succeed");
        assert!(none_when_same.is_none());

        // Different driver: resolves a dedicated DriverLlmProvider.
        let override_driver = resolve_profile_provider_override(
            &profile,
            Some("opencode"),
            Some("deepseek-v4.1-flash"),
            &missing_cfg,
        )
        .expect("driver override should resolve");
        assert!(override_driver.is_some());

        // Same driver, different model: resolves a dedicated DriverLlmProvider.
        let override_model = resolve_profile_provider_override(
            &profile,
            Some("claude"),
            Some("claude-haiku"),
            &missing_cfg,
        )
        .expect("model override should resolve");
        assert!(override_model.is_some());
    }
}
