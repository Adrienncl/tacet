//! Local HTTP API for sessions, persisted metrics and live events.
//!
//! The server binds a loopback TCP listener only. `GET` routes stay read-only
//! and unauthenticated, while write routes under `/v1` require a loopback
//! `Host`/`Origin`, a local bearer token compared in constant time, a JSON
//! `Content-Type` and a bounded `Content-Length`; reads use a connection opened
//! read-only. SSE events fan out through a bounded broadcast queue; lagging
//! subscribers are disconnected with an explicit error instead of blocking
//! turns or buffering without bound.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard as StdMutexGuard};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::Router;
use futures_util::future::join_all;
use futures_util::stream::{self, Stream};
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tacet_core::llm::LlmProvider;
use tacet_core::permissions::PermissionRulesConfig;
use tacet_drivers::agents::{AgentProfile, GeneralistPreset};
use tacet_store::{
    ArchiveSearchQuery, AuditChainVerification, AuditEvent, AuditExportQuery, MemoryCategory,
    MemoryEntry, Routine, RoutineRun, RoutineStep, RoutineTriggerMode, Session, Store,
    TaskBudgetKind, TaskRunState,
};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinSet;

use crate::agents_admin::{
    create_profile, delete_profile, get_profile, list_profiles, presets as agent_presets,
    resolve_mention_routing, update_profile, ProfileError,
};
use crate::approval::{ApprovalResolveError, MAX_APPROVAL_ID_BYTES};
use crate::browser::{BrowserActionInput, BrowserError};
use crate::config::{
    ApiPublicUrl, ApiToken, MAX_AGENT_NAME_BYTES, MAX_API_BODY_BYTES,
    MAX_API_PAIRING_CODE_TTL_SECS, MAX_API_PAIRING_MAX_OUTSTANDING, MAX_API_PROMPT_BYTES,
    MAX_API_SESSION_TITLE_BYTES,
};
use crate::daemon::{
    current_shutdown_phase, log_event, session_members_setting_key, session_title_setting_key,
    Clock, DeleteSessionOutcome, PrValidationError, RoutineLaunchError, ShutdownPhase,
    State as DaemonState, TaskLaunchError, TurnFailure,
};
use crate::driver_provider::{
    build_driver_provider, driver_kind_name, parse_driver_kind, profile_driver_config,
    sandbox_config_for, DriverSelectionReason,
};
use crate::health::{EmergencyStopHealth, HealthManager, HealthSnapshot, TaskBudgetHealth};
use crate::protocol::{EventRecord, MetricsSummary};
use crate::team::{bound_label, load_team_profiles, normalize_agent_name};
use crate::web;

/// Stable schema version carried by every SSE event envelope.
pub const API_SCHEMA_VERSION: u32 = 1;
/// Default page size for `GET /v1/sessions`.
pub const DEFAULT_SESSIONS_LIMIT: usize = 50;
/// Maximum page size for `GET /v1/sessions`; larger values are capped.
pub const MAX_SESSIONS_LIMIT: usize = 200;
/// Default page size for `GET /v1/sessions/{id}/archive`.
pub const DEFAULT_ARCHIVE_LIMIT: usize = 20;
/// Maximum page size for `GET /v1/sessions/{id}/archive`; larger values are capped.
pub const MAX_ARCHIVE_LIMIT: usize = 100;
/// Default page size for `GET /v1/sessions/{id}/metrics`.
pub const DEFAULT_METRICS_LIMIT: usize = 50;
/// Maximum page size for `GET /v1/sessions/{id}/metrics`; larger values are capped.
pub const MAX_METRICS_LIMIT: usize = 200;
/// Default number of matches returned by `GET /v1/archive/search`.
pub const DEFAULT_ARCHIVE_SEARCH_LIMIT: usize = tacet_store::DEFAULT_ARCHIVE_SEARCH_LIMIT;
/// Maximum number of matches returned by `GET /v1/archive/search`; larger values are capped.
pub const MAX_ARCHIVE_SEARCH_LIMIT: usize = tacet_store::MAX_ARCHIVE_SEARCH_RESULTS;
/// Default snippet length for `GET /v1/archive/search`.
pub const DEFAULT_ARCHIVE_SEARCH_SNIPPET_CHARS: usize =
    tacet_store::DEFAULT_ARCHIVE_SEARCH_SNIPPET_CHARS;
/// Maximum snippet length for `GET /v1/archive/search`; larger values are capped.
pub const MAX_ARCHIVE_SEARCH_SNIPPET_CHARS: usize = tacet_store::MAX_ARCHIVE_SEARCH_SNIPPET_CHARS;
/// Maximum byte length accepted for an archive search query text.
pub const MAX_ARCHIVE_SEARCH_QUERY_BYTES: usize = 512;
/// Maximum serialized response bytes for an archive search page.
pub const MAX_ARCHIVE_SEARCH_RESPONSE_BYTES: usize = 256 * 1024;
/// Default character budget for `GET /v1/sessions/{id}/summary`.
pub const DEFAULT_SESSION_SUMMARY_CHARS: usize = tacet_store::DEFAULT_SESSION_SUMMARY_CHARS;
/// Maximum character budget for `GET /v1/sessions/{id}/summary`; larger values are capped.
pub const MAX_SESSION_SUMMARY_CHARS: usize = tacet_store::MAX_SESSION_SUMMARY_CHARS;
/// Maximum serialized response bytes for `GET /v1/sessions/{id}/summary`.
pub const MAX_SESSION_SUMMARY_RESPONSE_BYTES: usize = 32 * 1024;
/// Default page size for `GET /v1/tasks`.
pub const DEFAULT_TASKS_LIMIT: usize = 50;
/// Maximum page size for `GET /v1/tasks`; larger values are capped.
pub const MAX_TASKS_LIMIT: usize = 200;
/// Default page size for `GET /v1/audit`.
pub const DEFAULT_AUDIT_LIMIT: usize = 50;
/// Maximum page size for `GET /v1/audit`; larger values are capped.
pub const MAX_AUDIT_LIMIT: usize = 200;
/// Default number of events returned by `GET /v1/audit/export`.
pub const DEFAULT_AUDIT_EXPORT_LIMIT: usize = tacet_store::DEFAULT_AUDIT_EXPORT_LIMIT;
/// Maximum number of events returned by `GET /v1/audit/export`; larger values are capped.
pub const MAX_AUDIT_EXPORT_LIMIT: usize = tacet_store::MAX_AUDIT_EXPORT_LIMIT;
/// Maximum serialized response bytes for `GET /v1/audit/export`.
pub const MAX_AUDIT_EXPORT_BYTES: usize = tacet_store::MAX_AUDIT_EXPORT_BYTES;
/// Maximum serialized response bytes for `GET /v1/audit/integrity`.
pub const MAX_AUDIT_INTEGRITY_RESPONSE_BYTES: usize = 16 * 1024;
/// Default page size for `GET /v1/memory`.
pub const DEFAULT_MEMORY_LIMIT: usize = 50;
/// Maximum page size for `GET /v1/memory`; larger values are capped.
pub const MAX_MEMORY_LIMIT: usize = 200;
/// Maximum serialized response bytes for a memory page.
pub const MAX_MEMORY_RESPONSE_BYTES: usize = 1024 * 1024;
/// Maximum byte length accepted for a memory search query.
pub const MAX_MEMORY_QUERY_BYTES: usize = 256;
/// Maximum byte length accepted for one memory content field.
pub const MAX_MEMORY_CONTENT_BYTES: usize = 16 * 1024;
/// Maximum byte length accepted for one memory source field.
pub const MAX_MEMORY_SOURCE_BYTES: usize = 512;
/// Maximum serialized byte length of one SSE `data:` JSON frame.
pub const MAX_SSE_EVENT_BYTES: usize = 64 * 1024;
/// Maximum HTTP/1 request head (start line plus headers) accepted per request.
pub const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;
/// Maximum number of HTTP/1 request header fields accepted per request.
pub const MAX_HTTP_HEADERS: usize = 64;
/// Maximum path byte length accepted by the API router.
pub const MAX_PATH_BYTES: usize = 2048;
/// Maximum query-string byte length accepted by the API router.
pub const MAX_QUERY_BYTES: usize = 1024;
/// Maximum message entries returned by `GET /v1/sessions/{id}`.
pub const MAX_SESSION_DETAIL_MESSAGES: usize = 1000;
/// Maximum total content bytes accepted for `GET /v1/sessions/{id}` messages.
pub const MAX_SESSION_DETAIL_CONTENT_BYTES: usize = 512 * 1024;
/// Maximum serialized response bytes for `GET /v1/sessions/{id}`.
pub const MAX_SESSION_DETAIL_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum serialized payload bytes for one archived turn in an API page.
pub const MAX_ARCHIVE_PAYLOAD_BYTES: usize = 256 * 1024;
/// Maximum serialized response bytes for an archive page.
pub const MAX_ARCHIVE_RESPONSE_BYTES: usize = 1024 * 1024;
/// Maximum serialized response bytes for a metrics page.
pub const MAX_METRICS_RESPONSE_BYTES: usize = 1024 * 1024;
/// Maximum serialized response bytes for an audit page.
pub const MAX_AUDIT_RESPONSE_BYTES: usize = 1024 * 1024;
/// Maximum serialized response bytes for a sessions page.
pub const MAX_LIST_RESPONSE_BYTES: usize = 256 * 1024;
/// Maximum serialized response bytes for `GET /v1/health`.
pub const MAX_HEALTH_RESPONSE_BYTES: usize = 16 * 1024;
/// Maximum serialized response bytes for `GET /v1/drivers`.
pub const MAX_DRIVERS_RESPONSE_BYTES: usize = 128 * 1024;
/// Maximum serialized response bytes for `GET /v1/team`.
pub const MAX_TEAM_RESPONSE_BYTES: usize = 256 * 1024;
/// Default page size for `GET /v1/sessions/{id}/handoffs`.
pub const DEFAULT_HANDOFFS_LIMIT: usize = 20;
/// Maximum page size for `GET /v1/sessions/{id}/handoffs`.
pub const MAX_HANDOFFS_LIMIT: usize = 100;
/// Maximum serialized response bytes for a session handoffs page.
pub const MAX_HANDOFFS_RESPONSE_BYTES: usize = 256 * 1024;
/// Maximum serialized response bytes for `GET /v1/planning`.
pub const MAX_PLANNING_RESPONSE_BYTES: usize = 256 * 1024;
/// Maximum serialized response bytes for `GET /v1/settings`.
pub const MAX_SETTINGS_RESPONSE_BYTES: usize = 32 * 1024;
/// Maximum serialized UTF-8 byte length of the read-only triggers status response.
pub const MAX_TRIGGERS_RESPONSE_BYTES: usize = 64 * 1024;
/// Maximum byte size read from trigger rules/state files for `/v1/triggers`.
const MAX_TRIGGERS_JSON_BYTES: u64 = 1024 * 1024;
/// Maximum serialized response bytes for `GET /v1/approvals`.
pub const MAX_APPROVALS_RESPONSE_BYTES: usize = 256 * 1024;
/// Default page size for `GET /v1/routines`.
pub const DEFAULT_ROUTINES_LIMIT: usize = 50;
/// Maximum page size for `GET /v1/routines`; larger values are capped.
pub const MAX_ROUTINES_LIMIT: usize = 200;
/// Default page size for `GET /v1/routines/{id}/runs`.
pub const DEFAULT_ROUTINE_RUNS_LIMIT: usize = 20;
/// Maximum page size for `GET /v1/routines/{id}/runs`; larger values are capped.
pub const MAX_ROUTINE_RUNS_LIMIT: usize = 100;
/// Maximum serialized response bytes for a routines page.
pub const MAX_ROUTINES_RESPONSE_BYTES: usize = 512 * 1024;
/// Maximum serialized response bytes for a routine runs page.
pub const MAX_ROUTINE_RUNS_RESPONSE_BYTES: usize = 1024 * 1024;
/// Maximum UTF-8 bytes in a routine name.
pub const MAX_ROUTINE_NAME_BYTES: usize = 128;
/// Maximum UTF-8 bytes in a routine description.
pub const MAX_ROUTINE_DESCRIPTION_BYTES: usize = 2048;
/// Maximum UTF-8 bytes in a routine trigger configuration.
pub const MAX_ROUTINE_TRIGGER_CONFIG_BYTES: usize = 256;
/// Maximum number of ordered steps in one routine.
pub const MAX_ROUTINE_STEPS: usize = 50;
/// Maximum UTF-8 bytes in one routine step title.
pub const MAX_ROUTINE_STEP_TITLE_BYTES: usize = 128;
/// Maximum UTF-8 bytes in one routine step instruction.
pub const MAX_ROUTINE_STEP_INSTRUCTION_BYTES: usize = 4096;
/// Maximum serialized response bytes for browser session endpoints.
pub const MAX_BROWSER_RESPONSE_BYTES: usize = 512 * 1024;
/// Maximum serialized response bytes for connector catalog and bindings.
pub const MAX_CONNECTORS_RESPONSE_BYTES: usize = 256 * 1024;
/// Maximum HTTP JSON request body accepted on `POST /v1/sessions/{id}/turns`
/// to accommodate bounded prompt text plus up to 4 bounded attachments.
pub const MAX_API_TURN_BODY_BYTES: usize = 128 * 1024;
/// Maximum number of attachments accepted on one chat turn.
pub const MAX_API_ATTACHMENTS: usize = 4;
/// Maximum byte size accepted for a single chat attachment.
pub const MAX_ATTACHMENT_BYTES: usize = 16 * 1024;
/// Maximum combined byte size accepted across all attachments in one turn.
pub const MAX_TOTAL_ATTACHMENT_BYTES: usize = 32 * 1024;
/// Maximum UTF-8 byte length accepted for a sanitized attachment filename.
pub const MAX_ATTACHMENT_NAME_BYTES: usize = 128;
/// Maximum characters extracted from one text attachment into turn context.
pub const MAX_ATTACHMENT_TEXT_PREVIEW_CHARS: usize = 4 * 1024;
/// Maximum total characters added to turn context across all attachments.
pub const MAX_ATTACHMENT_CONTEXT_CHARS: usize = 12 * 1024;
const MAX_CONNECTOR_ID_BYTES: usize = 128;
const MAX_TEAM_ACTIVE_ITEMS: usize = 100;
const MAX_PLANNING_JOBS: usize = 100;
const MAX_PLANNING_SESSIONS: usize = 100;
const MAX_PLANNING_LABEL_BYTES: usize = 128;
const MAX_CRON_EXPRESSION_BYTES: usize = 256;
const MAX_SCHEDULER_OUTCOME_BYTES: usize = 64;
const MAX_METRIC_SUMMARY_BYTES: usize = 64 * 1024;
const MAX_WRITE_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_TASKS_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_SESSION_ID_BYTES: usize = 128;

/// One SSE event envelope with a stable versioned contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamEvent {
    pub schema_version: u32,
    pub cursor: u64,
    pub timestamp: i64,
    pub session_id: String,
    #[serde(flatten)]
    pub event: EventRecord,
}

/// Bounded fan-out hub for live daemon turn and scheduler events.
pub(crate) struct EventHub {
    sender: broadcast::Sender<StreamEvent>,
    next_cursor: AtomicU64,
    publish_lock: StdMutex<()>,
    clock: Clock,
}

impl EventHub {
    pub(crate) fn new(capacity: usize, clock: Clock) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(1));
        Self {
            sender,
            next_cursor: AtomicU64::new(0),
            publish_lock: StdMutex::new(()),
            clock,
        }
    }

    pub(crate) fn publish(&self, session_id: &str, mut event: EventRecord) {
        let _publish_guard = self
            .publish_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        event.bound();
        let cursor = self
            .next_cursor
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        let stream_event = StreamEvent {
            schema_version: API_SCHEMA_VERSION,
            cursor,
            timestamp: (self.clock)(),
            session_id: session_id.to_string(),
            event,
        };
        let encoded_len = serde_json::to_vec(&stream_event).map_or(usize::MAX, |bytes| bytes.len());
        if encoded_len > MAX_SSE_EVENT_BYTES {
            log_event(
                "error",
                "api_event_too_large",
                json!({"bytes": encoded_len, "max_bytes": MAX_SSE_EVENT_BYTES}),
            );
            return;
        }
        // `broadcast::Sender::send` is synchronous and bounded: with no
        // receiver it is a no-op, and a slow receiver later observes `Lagged`.
        let _ = self.sender.send(stream_event);
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<StreamEvent> {
        self.sender.subscribe()
    }

    #[cfg(test)]
    pub(crate) fn subscriber_count(&self) -> usize {
        self.sender.receiver_count()
    }
}

/// Shared state for the HTTP handlers.
pub(crate) struct ApiState<P: LlmProvider> {
    store: Arc<StdMutex<Store>>,
    health: Arc<StdMutex<HealthManager>>,
    events: Arc<EventHub>,
    shutdown: watch::Receiver<ShutdownPhase>,
    keepalive: Duration,
    daemon: Arc<DaemonState<P>>,
    api_token: ApiToken,
    api_public_url: Option<ApiPublicUrl>,
    auth: Arc<StdMutex<AuthState>>,
    model_catalog: Arc<StdMutex<ModelCatalogCache>>,
    model_probe_locks: Arc<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    driver_config_lock: Arc<tokio::sync::Mutex<()>>,
}

const MODEL_CATALOG_TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
struct ModelCatalogCache {
    entries: HashMap<String, CachedModelList>,
}

struct CachedModelList {
    fetched_at: Instant,
    models: Option<Vec<String>>,
}

impl ModelCatalogCache {
    fn fresh(&self, kind: &str) -> Option<Option<Vec<String>>> {
        let entry = self.entries.get(kind)?;
        if entry.fetched_at.elapsed() < MODEL_CATALOG_TTL {
            Some(entry.models.clone())
        } else {
            None
        }
    }

    fn store(&mut self, kind: String, models: Option<Vec<String>>) {
        self.entries.insert(
            kind,
            CachedModelList {
                fetched_at: Instant::now(),
                models,
            },
        );
    }
}

const AUTH_MAX_FAILED_ATTEMPTS: u32 = 5;
const AUTH_LOCKOUT_SECS: i64 = 60;
const MAX_AUTH_SESSIONS: usize = 64;
const MAX_AUTH_SESSION_LIST: usize = 50;
const MAX_AUTH_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_PAIRING_CODE_BYTES: usize = 256;
const MAX_SESSION_REVOKE_ID_BYTES: usize = 128;

#[derive(Clone)]
struct PairingCode {
    code: String,
    expires_at: i64,
}

#[derive(Default)]
struct AuthState {
    /// Single-use pairing codes stored in memory only; consumed atomically.
    pairing_codes: Vec<PairingCode>,
    failed_attempts: u32,
    locked_until: i64,
}

impl AuthState {
    fn prune_expired(&mut self, now: i64) {
        self.pairing_codes.retain(|entry| entry.expires_at > now);
    }

    fn mint_pairing_code(
        &mut self,
        now: i64,
        ttl_secs: i64,
        max_outstanding: usize,
    ) -> Result<(String, i64), ()> {
        self.pairing_codes.retain(|entry| entry.expires_at > now);
        if self.pairing_codes.len() >= max_outstanding.max(1) {
            return Err(());
        }
        let code = generate_hex_bytes(32)?;
        let expires_at = now.saturating_add(ttl_secs.max(1));
        self.pairing_codes.push(PairingCode {
            code: code.clone(),
            expires_at,
        });
        Ok((code, expires_at))
    }

    fn consume_pairing_code(&mut self, code: &str, now: i64) -> bool {
        self.pairing_codes.retain(|entry| entry.expires_at > now);
        let Some(index) = self
            .pairing_codes
            .iter()
            .position(|entry| constant_time_eq(entry.code.as_bytes(), code.as_bytes()))
        else {
            return false;
        };
        self.pairing_codes.remove(index);
        true
    }

    fn is_locked(&mut self, now: i64) -> bool {
        self.prune_expired(now);
        if self.locked_until != 0 && self.locked_until <= now {
            self.locked_until = 0;
            self.failed_attempts = 0;
        }
        self.locked_until > now
    }

    fn record_failed_attempt(&mut self, now: i64) {
        self.failed_attempts = self.failed_attempts.saturating_add(1);
        if self.failed_attempts >= AUTH_MAX_FAILED_ATTEMPTS {
            self.locked_until = now.saturating_add(AUTH_LOCKOUT_SECS);
        }
    }

    fn clear_lockout(&mut self) {
        self.failed_attempts = 0;
        self.locked_until = 0;
    }
}

fn session_ttl_secs<P: LlmProvider>(state: &ApiState<P>) -> i64 {
    state
        .daemon
        .config
        .api_session_ttl
        .as_secs()
        .clamp(1, crate::config::MAX_API_SESSION_TTL_SECS) as i64
}

async fn issue_persisted_session<P: LlmProvider>(
    state: &ApiState<P>,
    now: i64,
) -> Result<String, ()> {
    let token = generate_hex_bytes(32)?;
    let id = generate_hex_bytes(16)?;
    let token_hash = tacet_store::hash_auth_session_token(&token);
    let expires_at = now.saturating_add(session_ttl_secs(state));
    state
        .daemon
        .store
        .lock()
        .await
        .create_auth_session(&id, &token_hash, now, expires_at, MAX_AUTH_SESSIONS)
        .map_err(|_| ())?;
    Ok(token)
}

async fn validate_persisted_session<P: LlmProvider>(
    state: &ApiState<P>,
    token: &str,
    now: i64,
) -> Option<String> {
    let token_hash = tacet_store::hash_auth_session_token(token);
    let ttl_secs = session_ttl_secs(state);
    state
        .daemon
        .store
        .lock()
        .await
        .validate_auth_session_hash(&token_hash, now, ttl_secs)
        .ok()
        .flatten()
}

fn lock_auth(auth: &Arc<StdMutex<AuthState>>) -> StdMutexGuard<'_, AuthState> {
    auth.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn generate_hex_bytes(len: usize) -> Result<String, ()> {
    crate::random::random_hex(len).map_err(|_| ())
}

impl<P: LlmProvider> Clone for ApiState<P> {
    fn clone(&self) -> Self {
        Self {
            store: Arc::clone(&self.store),
            health: Arc::clone(&self.health),
            events: Arc::clone(&self.events),
            shutdown: self.shutdown.clone(),
            keepalive: self.keepalive,
            daemon: Arc::clone(&self.daemon),
            api_token: self.api_token.clone(),
            api_public_url: self.api_public_url.clone(),
            auth: Arc::clone(&self.auth),
            model_catalog: Arc::clone(&self.model_catalog),
            model_probe_locks: Arc::clone(&self.model_probe_locks),
            driver_config_lock: Arc::clone(&self.driver_config_lock),
        }
    }
}

impl<P: LlmProvider> ApiState<P> {
    pub(crate) fn new(
        store: Arc<StdMutex<Store>>,
        daemon: Arc<DaemonState<P>>,
        api_token: ApiToken,
        shutdown: watch::Receiver<ShutdownPhase>,
        keepalive: Duration,
        api_public_url: Option<ApiPublicUrl>,
    ) -> Self {
        let health = Arc::clone(&daemon.health);
        let events = Arc::clone(&daemon.events);
        Self {
            store,
            health,
            events,
            shutdown,
            keepalive,
            daemon,
            api_token,
            api_public_url,
            auth: Arc::new(StdMutex::new(AuthState::default())),
            model_catalog: Arc::new(StdMutex::new(ModelCatalogCache::default())),
            model_probe_locks: Arc::new(StdMutex::new(HashMap::new())),
            driver_config_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }
}

/// Marker extension inserted into requests accepted over the owner-only
/// local OS IPC listener (Unix domain socket or Windows Named Pipe).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LocalIpcTrusted;

fn is_local_ipc(extensions: &axum::http::Extensions) -> bool {
    extensions.get::<LocalIpcTrusted>().is_some()
}

pub(crate) fn router<P: LlmProvider + 'static>(state: ApiState<P>) -> Router {
    Router::new().fallback(handle_request).with_state(state)
}

/// Router used exclusively by the owner-only local OS IPC listener.
/// Every request arriving through this router is tagged as trusted local IPC.
pub(crate) fn router_local_ipc<P: LlmProvider + 'static>(state: ApiState<P>) -> Router {
    Router::new()
        .fallback(handle_request_local_ipc)
        .with_state(state)
}

async fn handle_request_local_ipc<P: LlmProvider + 'static>(
    state: State<ApiState<P>>,
    mut request: Request,
) -> Response {
    request.extensions_mut().insert(LocalIpcTrusted);
    handle_request(state, request).await
}

/// Serves the API with hard HTTP/1 head limits and graceful connection shutdown.
pub(crate) async fn serve(
    listener: TcpListener,
    app: Router,
    mut shutdown: watch::Receiver<ShutdownPhase>,
) {
    let mut connections = JoinSet::new();
    loop {
        if current_shutdown_phase(&shutdown).is_some() {
            break;
        }
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                match changed {
                    Ok(()) => {
                        if current_shutdown_phase(&shutdown).is_some() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let connection_app = app.clone();
                        let connection_shutdown = shutdown.clone();
                        connections.spawn(async move {
                            serve_connection(stream, connection_app, connection_shutdown).await;
                        });
                    }
                    Err(_) => {
                        log_event("warn", "api_accept_failed", json!({}));
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
            joined = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(_)) = joined {
                    log_event("warn", "api_connection_task_failed", json!({}));
                }
            }
        }
    }
    drop(listener);
    while let Some(joined) = connections.join_next().await {
        if joined.is_err() {
            log_event("warn", "api_connection_task_failed", json!({}));
        }
    }
}

pub(crate) async fn serve_connection<S>(
    stream: S,
    app: Router,
    mut shutdown: watch::Receiver<ShutdownPhase>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let mut builder = http1::Builder::new();
    builder
        .max_header_size(MAX_HTTP_HEADER_BYTES)
        .max_headers(MAX_HTTP_HEADERS)
        .max_buf_size(MAX_HTTP_HEADER_BYTES);
    let connection = builder.serve_connection(TokioIo::new(stream), TowerToHyperService::new(app));
    tokio::pin!(connection);
    let mut graceful = current_shutdown_phase(&shutdown).is_some();
    if graceful {
        connection.as_mut().graceful_shutdown();
    }
    loop {
        tokio::select! {
            result = connection.as_mut() => {
                if let Err(_err) = result {
                    // Malformed, oversized or abruptly closed connections are
                    // isolated to this connection and never logged with payloads.
                }
                break;
            }
            changed = shutdown.changed(), if !graceful => {
                match changed {
                    Ok(()) => {
                        if current_shutdown_phase(&shutdown).is_some() {
                            graceful = true;
                            connection.as_mut().graceful_shutdown();
                        }
                    }
                    Err(_) => {
                        graceful = true;
                        connection.as_mut().graceful_shutdown();
                    }
                }
            }
        }
    }
}

struct ApiFailure {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl ApiFailure {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }
}

fn is_known_get_route(segments: &[&str]) -> bool {
    match segments {
        ["", "v1", "health"]
        | ["", "v1", "permissions"]
        | ["", "v1", "drivers"]
        | ["", "v1", "sessions"]
        | ["", "v1", "sessions", _]
        | ["", "v1", "events"]
        | ["", "v1", "tasks"]
        | ["", "v1", "tasks", _]
        | ["", "v1", "audit"]
        | ["", "v1", "audit", "integrity"]
        | ["", "v1", "audit", "export"]
        | ["", "v1", "archive", "search"]
        | ["", "v1", "team"]
        | ["", "v1", "planning"]
        | ["", "v1", "settings"]
        | ["", "v1", "triggers"]
        | ["", "v1", "approvals"]
        | ["", "v1", "routines"]
        | ["", "v1", "routines", _]
        | ["", "v1", "routines", _, "runs"]
        | ["", "v1", "auth", "sessions"]
        | ["", "v1", "auth", "magic"]
        | ["", "v1", "agents"]
        | ["", "v1", "agents", "presets"]
        | ["", "v1", "agents", _]
        | ["", "v1", "connectors"]
        | ["", "v1", "connectors", _]
        | ["", "v1", "memory"]
        | ["", "v1", "browser", "sessions"] => true,
        ["", "v1", "sessions", _, action] => {
            matches!(*action, "archive" | "metrics" | "summary" | "handoffs")
        }
        ["", "v1", "browser", "sessions", _] | ["", "v1", "browser", "sessions", _, "events"] => {
            true
        }
        _ => false,
    }
}

fn is_browser_post_only_route(segments: &[&str]) -> bool {
    matches!(
        segments,
        [
            "",
            "v1",
            "browser",
            "sessions",
            _,
            "actions" | "human-actions" | "takeover" | "handback" | "teardown"
        ] | ["", "v1", "browser", "sessions", _, "tabs", _, "permission"]
    )
}

async fn handle_request<P: LlmProvider + 'static>(
    State(state): State<ApiState<P>>,
    request: Request,
) -> Response {
    if !is_local_ipc(request.extensions())
        && !has_allowed_host(request.headers(), state.api_public_url.as_ref())
    {
        return error_response(
            StatusCode::FORBIDDEN,
            "forbidden_host",
            "Host must name localhost, a 127.0.0.0/8 address, [::1] or the configured public URL",
        );
    }
    let path = request.uri().path().to_string();
    if path.len() > MAX_PATH_BYTES {
        return error_response(
            StatusCode::BAD_REQUEST,
            "request_too_large",
            format!("request path exceeds {MAX_PATH_BYTES} bytes"),
        );
    }

    if request.method() == Method::PUT {
        let segments: Vec<&str> = path.split('/').collect();
        if matches!(segments.as_slice(), ["", "v1", "permissions"]) {
            return handle_put_permissions(state, request).await;
        }
        if matches!(segments.as_slice(), ["", "v1", "settings", "driver"]) {
            return handle_put_settings_driver(state, request).await;
        }
        if let ["", "v1", "settings", "drivers", raw_kind, "default-model"] = segments.as_slice() {
            return handle_put_settings_driver_default_model(state, request, raw_kind).await;
        }
        if let ["", "v1", "memory", raw_id] = segments.as_slice() {
            return handle_put_memory(state, request, raw_id).await;
        }
        if let ["", "v1", "routines", raw_id] = segments.as_slice() {
            return handle_put_routine(state, request, raw_id).await;
        }
        if is_browser_post_only_route(&segments) {
            return post_only_response();
        }
        if let ["", "v1", "agents", raw_name] = segments.as_slice() {
            return handle_put_agent(state, request, raw_name).await;
        }
        if matches!(
            segments.as_slice(),
            ["", "v1", "prs", _, "validate"]
                | ["", "v1", "team", "stop"]
                | ["", "v1", "agents", _, "stop"]
                | ["", "v1", "auth", "pair" | "logout" | "pairing-codes"]
                | ["", "v1", "auth", "sessions", "revoke"]
                | ["", "v1", "approvals", _, "approve" | "deny"]
                | ["", "v1", "triggers", "poll"]
        ) {
            return post_only_response();
        }
        if !is_known_get_route(&segments) && !web::is_known_asset_path(&path) {
            return error_response(StatusCode::NOT_FOUND, "not_found", "unknown route");
        }
        let mut response = error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "only GET is allowed on this route",
        );
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET"));
        return response;
    }

    if request.method() == Method::PATCH {
        let segments: Vec<&str> = path.split('/').collect();
        if let ["", "v1", "sessions", raw_id] = segments.as_slice() {
            return handle_patch_session(state, request, raw_id).await;
        }
        if !is_known_get_route(&segments) && !web::is_known_asset_path(&path) {
            return error_response(StatusCode::NOT_FOUND, "not_found", "unknown route");
        }
        let mut response = error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "only GET is allowed on this route",
        );
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET"));
        return response;
    }

    if request.method() == Method::DELETE {
        let segments: Vec<&str> = path.split('/').collect();
        if let ["", "v1", "sessions", raw_id] = segments.as_slice() {
            return handle_delete_session(state, request, raw_id).await;
        }
        if let ["", "v1", "memory", raw_id] = segments.as_slice() {
            return handle_delete_memory(state, request, raw_id).await;
        }
        if let ["", "v1", "routines", raw_id] = segments.as_slice() {
            return handle_delete_routine(state, request, raw_id).await;
        }
        if is_browser_post_only_route(&segments) {
            return post_only_response();
        }
        if let ["", "v1", "connectors", raw_id] = segments.as_slice() {
            return handle_delete_connector(state, request, raw_id).await;
        }
        if let ["", "v1", "agents", raw_name] = segments.as_slice() {
            return handle_delete_agent(state, request, raw_name).await;
        }
        if matches!(
            segments.as_slice(),
            ["", "v1", "prs", _, "validate"]
                | ["", "v1", "team", "stop"]
                | ["", "v1", "agents", _, "stop"]
                | ["", "v1", "auth", "pair" | "logout" | "pairing-codes"]
                | ["", "v1", "auth", "sessions", "revoke"]
                | ["", "v1", "approvals", _, "approve" | "deny"]
                | ["", "v1", "triggers", "poll"]
        ) {
            return post_only_response();
        }
        if !is_known_get_route(&segments) && !web::is_known_asset_path(&path) {
            return error_response(StatusCode::NOT_FOUND, "not_found", "unknown route");
        }
        let mut response = error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "only GET is allowed on this route",
        );
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET"));
        return response;
    }

    if request.method() == Method::POST {
        let segments: Vec<&str> = path.split('/').collect();
        match segments.as_slice() {
            ["", "v1", "sessions"] => return handle_post_session(state, request).await,
            ["", "v1", "agents"] => return handle_post_agent(state, request).await,
            ["", "v1", "memory"] => return handle_post_memory(state, request).await,
            ["", "v1", "memory", "purge"] => {
                return handle_post_memory_purge(state, request).await;
            }
            ["", "v1", "routines"] => return handle_post_routine(state, request).await,
            ["", "v1", "routines", raw_id, "run"] => {
                return handle_post_routine_run(state, request, raw_id).await;
            }
            ["", "v1", "sessions", raw_id, "turns"] => {
                return handle_post_turn(state, request, raw_id).await;
            }
            ["", "v1", "sessions", raw_id, "interrupt"] => {
                return handle_post_interrupt(state, request, raw_id).await;
            }
            ["", "v1", "tasks"] => return handle_post_task(state, request).await,
            ["", "v1", "team", "stop"] => return handle_post_team_stop(state, request).await,
            ["", "v1", "agents", raw_name, "stop"] => {
                return handle_post_agent_stop(state, request, raw_name).await;
            }
            ["", "v1", "prs", raw_number, "validate"] => {
                return handle_post_validate_pr(state, request, raw_number).await;
            }
            ["", "v1", "emergency-stop"] => {
                return handle_post_emergency_stop(state, request).await;
            }
            ["", "v1", "emergency-stop", "reset"] => {
                return handle_post_emergency_reset(state, request).await;
            }
            ["", "v1", "triggers", "poll"] => {
                return handle_post_triggers_poll(state, request).await;
            }
            ["", "v1", "auth", "pair"] => return handle_post_auth_pair(state, request).await,
            ["", "v1", "auth", "logout"] => return handle_post_auth_logout(state, request).await,
            ["", "v1", "auth", "pairing-codes"] => {
                return handle_post_pairing_codes(state, request).await;
            }
            ["", "v1", "auth", "sessions", "revoke"] => {
                return handle_post_auth_sessions_revoke(state, request).await;
            }
            ["", "v1", "approvals", raw_id, action] if matches!(*action, "approve" | "deny") => {
                return handle_post_approval_decision(state, request, raw_id, *action == "approve")
                    .await;
            }
            ["", "v1", "browser", "sessions"] => {
                return handle_post_browser_session(state, request).await;
            }
            ["", "v1", "browser", "sessions", raw_agent, "actions"] => {
                return handle_post_browser_action(state, request, raw_agent, false).await;
            }
            ["", "v1", "browser", "sessions", raw_agent, "human-actions"] => {
                return handle_post_browser_action(state, request, raw_agent, true).await;
            }
            ["", "v1", "browser", "sessions", raw_agent, "takeover"] => {
                return handle_post_browser_takeover(state, request, raw_agent).await;
            }
            ["", "v1", "browser", "sessions", raw_agent, "handback"] => {
                return handle_post_browser_handback(state, request, raw_agent).await;
            }
            ["", "v1", "browser", "sessions", raw_agent, "teardown"] => {
                return handle_post_browser_teardown(state, request, raw_agent).await;
            }
            ["", "v1", "browser", "sessions", raw_agent, "tabs", raw_tab, "permission"] => {
                return handle_post_browser_tab_permission(state, request, raw_agent, raw_tab)
                    .await;
            }
            ["", "v1", "connectors"] => {
                return handle_post_connector(state, request).await;
            }
            _ => {
                if !is_known_get_route(&segments) && !web::is_known_asset_path(&path) {
                    return error_response(StatusCode::NOT_FOUND, "not_found", "unknown route");
                }
                let mut response = error_response(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "method_not_allowed",
                    "only GET is allowed on this route",
                );
                response
                    .headers_mut()
                    .insert(header::ALLOW, HeaderValue::from_static("GET"));
                return response;
            }
        }
    }

    if request.method() != Method::GET {
        let mut response = error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "only GET and authenticated POST writes are allowed",
        );
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET"));
        return response;
    }

    let uri = request.uri();
    let params = match parse_query(uri.query()) {
        Ok(params) => params,
        Err(failure) => return failure_response(failure),
    };
    if let Some(response) = web::serve_get(&path) {
        return response;
    }
    let segments: Vec<&str> = path.split('/').collect();
    let result = match segments.as_slice() {
        ["", "v1", "health"] => handle_health(&state),
        ["", "v1", "permissions"] => handle_permissions(&state),
        ["", "v1", "drivers"] => handle_drivers(&state).await,
        ["", "v1", "sessions"] => handle_sessions(&state, &params),
        ["", "v1", "sessions", raw_id] => {
            decode_segment(raw_id).and_then(|id| handle_session_detail(&state, &id))
        }
        ["", "v1", "sessions", raw_id, "archive"] => {
            decode_segment(raw_id).and_then(|id| handle_archive(&state, &id, &params))
        }
        ["", "v1", "sessions", raw_id, "metrics"] => {
            decode_segment(raw_id).and_then(|id| handle_metrics(&state, &id, &params))
        }
        ["", "v1", "sessions", raw_id, "summary"] => {
            decode_segment(raw_id).and_then(|id| handle_session_summary(&state, &id, &params))
        }
        ["", "v1", "sessions", raw_id, "handoffs"] => {
            decode_segment(raw_id).and_then(|id| handle_session_handoffs(&state, &id, &params))
        }
        ["", "v1", "agents"] => handle_agents_list(&state),
        ["", "v1", "agents", "presets"] => handle_agent_presets(),
        ["", "v1", "agents", raw_name] => {
            decode_segment(raw_name).and_then(|name| handle_agent_detail(&state, &name))
        }
        ["", "v1", "archive", "search"] => handle_archive_search(&state, &params),
        ["", "v1", "events"] => Ok(handle_events(&state)),
        ["", "v1", "tasks"] => handle_tasks(&state, &params),
        ["", "v1", "tasks", raw_id] => {
            decode_segment(raw_id).and_then(|id| handle_task_detail(&state, &id))
        }
        ["", "v1", "audit"] => handle_audit(&state, &params),
        ["", "v1", "audit", "integrity"] => handle_audit_integrity(&state),
        ["", "v1", "audit", "export"] => handle_audit_export(&state, &params),
        ["", "v1", "team"] => handle_team(&state),
        ["", "v1", "planning"] => handle_planning(&state),
        ["", "v1", "settings"] => handle_settings(&state),
        ["", "v1", "settings", "driver"] => Ok(put_only_response()),
        ["", "v1", "settings", "drivers", _, "default-model"] => Ok(put_only_response()),
        ["", "v1", "triggers"] => handle_triggers(&state),
        ["", "v1", "approvals"] => handle_approvals(&state).await,
        ["", "v1", "browser", "sessions"] => handle_browser_sessions(&state),
        ["", "v1", "browser", "sessions", raw_agent] => {
            decode_agent_name(raw_agent).and_then(|agent| handle_browser_session(&state, &agent))
        }
        ["", "v1", "browser", "sessions", raw_agent, "events"] => {
            decode_agent_name(raw_agent).and_then(|agent| handle_browser_stream(&state, &agent))
        }
        ["", "v1", "auth", "sessions"] => handle_auth_sessions(&state, request.headers()).await,
        ["", "v1", "auth", "magic"] => {
            return handle_get_auth_magic(&state, request.headers(), &params).await;
        }
        ["", "v1", "team", "stop"] | ["", "v1", "agents", _, "stop"] => Ok(post_only_response()),
        ["", "v1", "auth", "pair" | "logout" | "pairing-codes"] => Ok(post_only_response()),
        ["", "v1", "auth", "sessions", "revoke"] => Ok(post_only_response()),
        ["", "v1", "approvals", _, "approve" | "deny"] => Ok(post_only_response()),
        ["", "v1", "triggers", "poll"] => Ok(post_only_response()),
        ["", "v1", "routines", _, "run"] => Ok(post_only_response()),
        ["", "v1", "routines"] => handle_routines(&state, &params),
        ["", "v1", "routines", raw_id] => {
            decode_routine_id(raw_id).and_then(|id| handle_routine_detail(&state, &id))
        }
        ["", "v1", "routines", raw_id, "runs"] => {
            decode_routine_id(raw_id).and_then(|id| handle_routine_runs(&state, &id, &params))
        }
        ["", "v1", "browser", "sessions", _, "actions" | "human-actions" | "takeover" | "handback" | "teardown"]
        | ["", "v1", "browser", "sessions", _, "tabs", _, "permission"] => Ok(post_only_response()),
        ["", "v1", "connectors"] => handle_connectors(&state).await,
        ["", "v1", "connectors", raw_id] => handle_connector_detail(&state, raw_id).await,
        ["", "v1", "memory"] => handle_memory(&state, &params),
        ["", "v1", "memory", "purge"] => Ok(post_only_response()),
        ["", "v1", "emergency-stop", ..] => {
            let mut response = error_response(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "only POST is allowed on this route",
            );
            response
                .headers_mut()
                .insert(header::ALLOW, HeaderValue::from_static("POST"));
            Ok(response)
        }
        ["", "v1", "sessions", _, action] if matches!(*action, "turns" | "interrupt") => {
            Ok(post_only_response())
        }
        ["", "v1", "prs", _, "validate"] => Ok(post_only_response()),
        _ => Err(ApiFailure::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "unknown route",
        )),
    };
    match result {
        Ok(response) => response,
        Err(failure) => failure_response(failure),
    }
}

fn origin_prelude<P: LlmProvider>(state: &ApiState<P>, request: &Request) -> Result<(), Response> {
    if request.uri().query().is_some_and(|query| !query.is_empty()) {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "query_not_allowed",
            "write routes do not accept query parameters, including tokens",
        ));
    }
    if is_local_ipc(request.extensions()) {
        return Ok(());
    }
    if !has_allowed_origin(request.headers(), state.api_public_url.as_ref()) {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "forbidden_origin",
            "Origin must name localhost, a 127.0.0.0/8 address, [::1] or the configured public URL",
        ));
    }
    Ok(())
}

fn unauthorized_response(message: &'static str) -> Response {
    let mut response = error_response(StatusCode::UNAUTHORIZED, "unauthorized", message);
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

async fn write_prelude<P: LlmProvider>(
    state: &ApiState<P>,
    headers: &HeaderMap,
    query: Option<&str>,
    trusted_local_ipc: bool,
) -> Result<(), Response> {
    if query.is_some_and(|value| !value.is_empty()) {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "query_not_allowed",
            "write routes do not accept query parameters, including tokens",
        ));
    }
    if trusted_local_ipc {
        return Ok(());
    }
    if !has_allowed_origin(headers, state.api_public_url.as_ref()) {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "forbidden_origin",
            "Origin must name localhost, a 127.0.0.0/8 address, [::1] or the configured public URL",
        ));
    }
    if !has_valid_bearer_token(headers, &state.api_token)
        && !has_valid_session_cookie(state, headers).await
    {
        return Err(unauthorized_response(
            "missing or invalid bearer token or session cookie",
        ));
    }
    Ok(())
}

fn has_allowed_origin(headers: &HeaderMap, public: Option<&ApiPublicUrl>) -> bool {
    let mut values = headers.get_all(header::ORIGIN).iter();
    let Some(value) = values.next() else {
        return true;
    };
    if values.next().is_some() {
        return false;
    }
    value.to_str().is_ok_and(|origin| {
        is_loopback_origin(origin) || public.is_some_and(|public| public.matches_origin(origin))
    })
}

fn has_allowed_host(headers: &HeaderMap, public: Option<&ApiPublicUrl>) -> bool {
    let mut values = headers.get_all(header::HOST).iter();
    let Some(value) = values.next() else {
        return false;
    };
    if values.next().is_some() {
        return false;
    }
    value.to_str().is_ok_and(|authority| {
        is_loopback_host_authority(authority)
            || public.is_some_and(|public| public.matches_host(authority))
    })
}

fn session_cookie_token(headers: &HeaderMap) -> Option<&str> {
    let mut found = None;
    for header in headers.get_all(header::COOKIE) {
        let Ok(text) = header.to_str() else {
            continue;
        };
        for value in text
            .split(';')
            .filter_map(|part| part.trim().strip_prefix("tacet_session="))
        {
            if found.is_some()
                || value.len() != 64
                || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return None;
            }
            found = Some(value);
        }
    }
    found
}

async fn has_valid_session_cookie<P: LlmProvider>(
    state: &ApiState<P>,
    headers: &HeaderMap,
) -> bool {
    let Some(token) = session_cookie_token(headers) else {
        return false;
    };
    let now = (state.daemon.clock)();
    validate_persisted_session(state, token, now)
        .await
        .is_some()
}

fn cookie_is_secure(public: &Option<ApiPublicUrl>) -> bool {
    public.as_ref().is_some_and(|public| public.https)
}

fn insert_session_cookie(response: &mut Response, token: &str, max_age: i64, secure: bool) {
    let secure = if secure { "; Secure" } else { "" };
    let value = format!(
        "tacet_session={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}"
    );
    if let Ok(cookie) = HeaderValue::from_str(&value) {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
}

fn is_loopback_origin(origin: &str) -> bool {
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));
    let Some(authority) = rest else {
        return false;
    };
    if authority
        .bytes()
        .any(|byte| matches!(byte, b'/' | b'?' | b'#'))
    {
        return false;
    }
    is_loopback_host_authority(authority)
}

fn has_valid_bearer_token(headers: &HeaderMap, expected: &ApiToken) -> bool {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let Some(value) = values.next() else {
        return false;
    };
    if values.next().is_some() {
        return false;
    }
    let Ok(value) = value.to_str() else {
        return false;
    };
    let Some((scheme, token)) = value.split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer")
        && !token.is_empty()
        && constant_time_eq(token.as_bytes(), expected.expose().as_bytes())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let max_len = left.len().max(right.len());
    let mut diff = left.len() ^ right.len();
    for index in 0..max_len {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        diff |= usize::from(a ^ b);
    }
    diff == 0
}

async fn read_json_body(request: Request) -> Result<Value, ApiFailure> {
    read_json_body_with_limit(request, MAX_API_BODY_BYTES).await
}

async fn read_json_body_with_limit(
    request: Request,
    max_bytes: usize,
) -> Result<Value, ApiFailure> {
    let content_type = {
        let mut values = request.headers().get_all(header::CONTENT_TYPE).iter();
        let Some(value) = values.next() else {
            return Err(ApiFailure::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                "Content-Type must be application/json",
            ));
        };
        if values.next().is_some() {
            return Err(ApiFailure::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                "exactly one Content-Type header is required",
            ));
        }
        value.to_str().ok().map(str::to_string).ok_or_else(|| {
            ApiFailure::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                "Content-Type must be application/json",
            )
        })?
    };
    let media_type = content_type.split(';').next().unwrap_or("").trim();
    if !media_type.eq_ignore_ascii_case("application/json") {
        return Err(ApiFailure::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "Content-Type must be application/json",
        ));
    }
    if request.headers().contains_key(header::TRANSFER_ENCODING) {
        return Err(ApiFailure::bad_request(
            "invalid_request",
            "Transfer-Encoding is not supported; send Content-Length",
        ));
    }
    let content_length = {
        let mut values = request.headers().get_all(header::CONTENT_LENGTH).iter();
        let Some(value) = values.next() else {
            return Err(ApiFailure::new(
                StatusCode::LENGTH_REQUIRED,
                "length_required",
                "Content-Length header is required on write routes",
            ));
        };
        if values.next().is_some() {
            return Err(ApiFailure::bad_request(
                "invalid_content_length",
                "exactly one Content-Length header is required",
            ));
        }
        let length = value
            .to_str()
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .ok_or_else(|| {
                ApiFailure::bad_request(
                    "invalid_content_length",
                    "Content-Length must be a non-negative integer",
                )
            })?;
        if length > max_bytes {
            return Err(ApiFailure::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_too_large",
                format!("request body exceeds {max_bytes} bytes"),
            ));
        }
        length
    };
    let body = axum::body::to_bytes(request.into_body(), max_bytes)
        .await
        .map_err(|_| ApiFailure::bad_request("invalid_request", "could not read request body"))?;
    if body.len() != content_length {
        return Err(ApiFailure::bad_request(
            "invalid_request",
            "request body length does not match Content-Length",
        ));
    }
    if body.is_empty() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|_| ApiFailure::bad_request("invalid_json", "request body is not valid JSON"))?;
    if !value.is_object() {
        return Err(ApiFailure::bad_request(
            "invalid_json",
            "request body must be a JSON object",
        ));
    }
    Ok(value)
}

async fn read_empty_or_json_body(request: Request) -> Result<(), ApiFailure> {
    let has_content_type = request.headers().contains_key(header::CONTENT_TYPE);
    let has_positive_length = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<usize>().ok())
        .is_some_and(|length| length > 0);
    if !has_content_type
        && !has_positive_length
        && !request.headers().contains_key(header::TRANSFER_ENCODING)
    {
        return Ok(());
    }
    read_json_body(request).await.map(|_| ())
}

fn validate_session_id(session_id: &str) -> Result<(), ApiFailure> {
    if session_id.is_empty()
        || session_id.len() > MAX_SESSION_ID_BYTES
        || session_id.chars().any(|ch| ch.is_control())
    {
        return Err(ApiFailure::bad_request(
            "invalid_session_id",
            "session id must be non-empty, bounded and free of control characters",
        ));
    }
    Ok(())
}

fn validate_agent_name(raw: &str) -> Result<String, ApiFailure> {
    let trimmed = raw.trim();
    if trimmed.len() > MAX_AGENT_NAME_BYTES {
        return Err(ApiFailure::bad_request(
            "invalid_agent",
            "agent name is too long",
        ));
    }
    normalize_agent_name(trimmed).map_err(|message| {
        ApiFailure::bad_request("invalid_agent", format!("invalid agent name: {message}"))
    })
}

fn decode_agent_name(raw_segment: &str) -> Result<String, ApiFailure> {
    let decoded = decode_segment(raw_segment)?;
    validate_agent_name(&decoded)
}

async fn handle_post_session<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed: CreateSessionRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "expected optional string field 'title' and optional 'members' list",
            ))
        }
    };
    let title = match parsed.title {
        None => None,
        Some(title) => {
            let trimmed = title.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.len() > MAX_API_SESSION_TITLE_BYTES {
                return failure_response(ApiFailure::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "title_too_long",
                    format!("session title exceeds {MAX_API_SESSION_TITLE_BYTES} bytes"),
                ));
            } else if trimmed.chars().any(|ch| ch.is_control()) {
                return failure_response(ApiFailure::bad_request(
                    "invalid_request",
                    "session title must not contain control characters",
                ));
            } else {
                Some(trimmed.to_string())
            }
        }
    };
    let members = match parsed.members {
        None => Vec::new(),
        Some(raw_members) => {
            let profiles = list_profiles(&state.daemon.config.agents_dir);
            let mut members: Vec<String> = Vec::new();
            for raw in raw_members {
                let name = match normalize_agent_name(&raw) {
                    Ok(name) => name,
                    Err(message) => {
                        return failure_response(ApiFailure::bad_request(
                            "invalid_agent",
                            format!("invalid group member: {message}"),
                        ))
                    }
                };
                if !profiles.iter().any(|profile| profile.name == name) {
                    return failure_response(ApiFailure::bad_request(
                        "unknown_agent",
                        format!("group member `{name}` is not configured in the team roster"),
                    ));
                }
                if !members.iter().any(|existing| existing == &name) {
                    members.push(name);
                }
            }
            if members.len() > 32 {
                return failure_response(ApiFailure::bad_request(
                    "invalid_request",
                    "too many group members",
                ));
            }
            members
        }
    };
    let members_meta = (!members.is_empty()).then(|| members.clone());
    match state
        .daemon
        .create_api_session_with_members(title.clone(), members)
        .await
    {
        Ok(session) => {
            let response = SessionCreateResponse {
                session: session_meta_json(&session, title, members_meta),
            };
            respond_json(StatusCode::CREATED, &response, MAX_WRITE_RESPONSE_BYTES)
        }
        Err(_) => failure_response(store_failure("create_session")),
    }
}

async fn handle_patch_session<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let session_id = match decode_segment(raw_id).and_then(|id| {
        validate_session_id(&id)?;
        Ok(id)
    }) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed: RenameSessionRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "expected string field 'title'",
            ))
        }
    };
    let title = parsed.title.trim();
    if title.is_empty() {
        return failure_response(ApiFailure::bad_request(
            "invalid_request",
            "'title' must not be empty",
        ));
    }
    if title.len() > MAX_API_SESSION_TITLE_BYTES {
        return failure_response(ApiFailure::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "title_too_long",
            format!("session title exceeds {MAX_API_SESSION_TITLE_BYTES} bytes"),
        ));
    }
    if title.chars().any(|ch| ch.is_control()) {
        return failure_response(ApiFailure::bad_request(
            "invalid_request",
            "session title must not contain control characters",
        ));
    }
    match state.daemon.rename_api_session(&session_id, title).await {
        Ok(Some((session, members))) => {
            let response = SessionCreateResponse {
                session: session_meta_json(&session, Some(title.to_string()), members),
            };
            respond_json(StatusCode::OK, &response, MAX_WRITE_RESPONSE_BYTES)
        }
        Ok(None) => failure_response(session_not_found()),
        Err(_) => failure_response(store_failure("rename_session")),
    }
}

async fn handle_delete_session<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let session_id = match decode_segment(raw_id).and_then(|id| {
        validate_session_id(&id)?;
        Ok(id)
    }) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_empty_or_json_body(request).await {
        return failure_response(failure);
    }
    match state.daemon.delete_api_session(&session_id).await {
        Ok(DeleteSessionOutcome::Deleted) => respond_json(
            StatusCode::OK,
            &json!({"ok": true, "id": session_id, "deleted": true}),
            MAX_WRITE_RESPONSE_BYTES,
        ),
        Ok(DeleteSessionOutcome::NotFound) => failure_response(session_not_found()),
        Ok(DeleteSessionOutcome::ActiveTurn) => failure_response(ApiFailure::new(
            StatusCode::CONFLICT,
            "session_active",
            "cannot delete session while a turn is active",
        )),
        Err(_) => failure_response(store_failure("delete_session")),
    }
}

async fn handle_post_turn<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let session_id = match decode_segment(raw_id).and_then(|id| {
        validate_session_id(&id)?;
        Ok(id)
    }) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    let body = match read_json_body_with_limit(request, MAX_API_TURN_BODY_BYTES).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed: TurnSubmitRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "expected string field 'prompt' and optional valid 'attachments'",
            ))
        }
    };
    let prompt = parsed.prompt.trim();
    if prompt.is_empty() {
        return failure_response(ApiFailure::bad_request(
            "invalid_request",
            "'prompt' must not be empty",
        ));
    }
    if prompt.len() > MAX_API_PROMPT_BYTES {
        return failure_response(ApiFailure::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "prompt_too_long",
            format!("prompt exceeds {MAX_API_PROMPT_BYTES} bytes"),
        ));
    }
    let attachment_context = match validate_and_format_attachments(&parsed.attachments) {
        Ok(ctx) => ctx,
        Err(failure) => return failure_response(failure),
    };
    let agent = match parsed.agent.as_deref() {
        None => None,
        Some(raw) => match validate_agent_attribution(raw, &state.daemon.config.agents_dir) {
            Ok(agent) => Some(agent),
            Err(failure) => return failure_response(failure),
        },
    };
    let routing =
        match resolve_mention_routing(&state.daemon.config.agents_dir, prompt, agent.as_deref()) {
            Ok(routing) => routing,
            Err(message) => {
                let (code, detail) = message
                    .split_once(": ")
                    .unwrap_or(("invalid_agent", message.as_str()));
                let code = match code {
                    "unknown_agent" => "unknown_agent",
                    _ => "invalid_agent",
                };
                return failure_response(ApiFailure::bad_request(code, detail.to_string()));
            }
        };
    let effective_prompt = match attachment_context {
        Some(context) => format!("{prompt}\n\n{context}"),
        None => prompt.to_string(),
    };
    let (outcome, events) = state
        .daemon
        .submit_api_turn(&session_id, &effective_prompt, agent)
        .await;
    match outcome {
        Ok(success) => {
            let response = TurnSubmitResponse {
                ok: true,
                session_id,
                answer: success.answer,
                agent: routing.effective_agent,
                mentions: routing.mentions,
                metrics: MetricsSummary::from(&success.metrics),
                events,
            };
            respond_json(StatusCode::OK, &response, MAX_WRITE_RESPONSE_BYTES)
        }
        Err(failure) => {
            let status = turn_failure_status(&failure);
            error_response(status, failure.code, failure.message)
        }
    }
}

fn turn_failure_status(failure: &TurnFailure) -> StatusCode {
    match failure.code {
        "too_many_active_turns" | "session_limit_exceeded" | "budget_exceeded" => {
            StatusCode::TOO_MANY_REQUESTS
        }
        "turn_in_progress" | "interrupted" | "session_overflow" | "emergency_stop_active" => {
            StatusCode::CONFLICT
        }
        "shutting_down" => StatusCode::SERVICE_UNAVAILABLE,
        "provider_error" => StatusCode::BAD_GATEWAY,
        "history_invalid" => StatusCode::BAD_REQUEST,
        "archive_too_large" => StatusCode::PAYLOAD_TOO_LARGE,
        "persistence_error" => StatusCode::INTERNAL_SERVER_ERROR,
        "internal_error" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    }
}

async fn handle_post_interrupt<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let session_id = match decode_segment(raw_id).and_then(|id| {
        validate_session_id(&id)?;
        Ok(id)
    }) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_json_body(request).await {
        return failure_response(failure);
    }
    let exists = {
        let store = lock_store(&state.store);
        match store.load_session(&session_id) {
            Ok(session) => session.is_some(),
            Err(_) => return failure_response(store_failure("load_session")),
        }
    };
    if !exists {
        return failure_response(session_not_found());
    }
    let interrupted = state.daemon.interrupt_session(&session_id);
    state
        .daemon
        .audit_session_interrupt(&session_id, interrupted)
        .await;
    let response = InterruptResponse {
        ok: true,
        session_id,
        interrupted,
    };
    respond_json(StatusCode::OK, &response, MAX_WRITE_RESPONSE_BYTES)
}

async fn handle_post_task<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed: TaskLaunchRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "expected string field 'input' and optional booleans 'push' and 'pr'",
            ))
        }
    };
    let input = parsed.input.trim();
    if input.is_empty() {
        return failure_response(ApiFailure::bad_request(
            "invalid_request",
            "'input' must not be empty",
        ));
    }
    if input.len() > MAX_API_PROMPT_BYTES {
        return failure_response(ApiFailure::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "prompt_too_long",
            format!("task input exceeds {MAX_API_PROMPT_BYTES} bytes"),
        ));
    }
    let agent = match parsed.agent.as_deref() {
        None => None,
        Some(raw) => match validate_agent_attribution(raw, &state.daemon.config.agents_dir) {
            Ok(agent) => Some(agent),
            Err(failure) => return failure_response(failure),
        },
    };
    match state
        .daemon
        .launch_task(input, parsed.push, parsed.pr, agent)
        .await
    {
        Ok(task) => respond_json(
            StatusCode::ACCEPTED,
            &TaskEnvelope {
                task: TaskJson::from(task),
            },
            MAX_TASKS_RESPONSE_BYTES,
        ),
        Err(TaskLaunchError::TooMany { max }) => failure_response(ApiFailure::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_task_runs",
            format!("at most {max} task processes may run concurrently"),
        )),
        Err(TaskLaunchError::ShuttingDown) => failure_response(ApiFailure::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutting_down",
            "daemon is shutting down",
        )),
        Err(TaskLaunchError::EmergencyStopped) => failure_response(ApiFailure::new(
            StatusCode::CONFLICT,
            "emergency_stop_active",
            "emergency stop is active; reset it before starting new work",
        )),
        Err(TaskLaunchError::Budget(kind)) => {
            let message = match kind {
                TaskBudgetKind::Runs => format!(
                    "daily task run limit reached (limit: {})",
                    state.daemon.config.task_limits.max_runs_per_day
                ),
                TaskBudgetKind::Tokens => format!(
                    "daily task token limit reached (limit: {})",
                    state.daemon.config.task_limits.max_tokens_per_day
                ),
            };
            failure_response(ApiFailure::new(
                StatusCode::TOO_MANY_REQUESTS,
                "task_budget_exceeded",
                message,
            ))
        }
        Err(TaskLaunchError::Spawn(message)) => failure_response(ApiFailure::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "task_spawn_failed",
            message,
        )),
        Err(TaskLaunchError::Store) => failure_response(store_failure("launch_task")),
    }
}

fn validate_agent_attribution(raw: &str, agents_dir: &Path) -> Result<String, ApiFailure> {
    let name = normalize_agent_name(raw).map_err(|message| {
        ApiFailure::bad_request("invalid_agent", format!("invalid 'agent': {message}"))
    })?;
    let loaded = load_team_profiles(agents_dir);
    if !loaded.profiles.is_empty() && !loaded.profiles.iter().any(|profile| profile.name == name) {
        return Err(ApiFailure::bad_request(
            "unknown_agent",
            "agent is not configured in the team roster",
        ));
    }
    Ok(name)
}

fn control_actor(source: Option<&str>) -> Result<&'static str, ApiFailure> {
    match source.map(str::trim).unwrap_or("api") {
        "" | "api" => Ok("api"),
        "ui" => Ok("ui"),
        "cli" => Ok("cli"),
        other if other.eq_ignore_ascii_case("api") => Ok("api"),
        other if other.eq_ignore_ascii_case("ui") => Ok("ui"),
        other if other.eq_ignore_ascii_case("cli") => Ok("cli"),
        _ => Err(ApiFailure::bad_request(
            "invalid_request",
            "'source' must be one of api, ui or cli",
        )),
    }
}

fn post_only_response() -> Response {
    let mut response = error_response(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "only POST is allowed on this route",
    );
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    response
}

fn parse_pr_number(raw: &str) -> Result<u64, ApiFailure> {
    let invalid =
        || ApiFailure::bad_request("invalid_pr_number", "PR number must be a positive integer");
    if raw.is_empty() || raw.len() > 10 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    match raw.parse::<u64>() {
        Ok(number) if number > 0 && number <= u64::from(u32::MAX) => Ok(number),
        _ => Err(invalid()),
    }
}

async fn handle_post_validate_pr<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_number: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let number = match parse_pr_number(raw_number) {
        Ok(number) => number,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_json_body(request).await {
        return failure_response(failure);
    }
    match state.daemon.validate_pr(number).await {
        Ok((merged, merge_status)) => respond_json(
            StatusCode::OK,
            &json!({
                "ok": true, "number": number, "audited": true,
                "merged": merged, "merge_status": merge_status
            }),
            MAX_WRITE_RESPONSE_BYTES,
        ),
        Err(PrValidationError::MergeFailed) => error_response(
            StatusCode::BAD_GATEWAY,
            "merge_failed",
            "merge command failed; validation audit recorded",
        ),
        Err(PrValidationError::MergeTimeout) => error_response(
            StatusCode::GATEWAY_TIMEOUT,
            "merge_timeout",
            "merge command timed out; validation audit recorded",
        ),
        Err(PrValidationError::Store) => failure_response(store_failure("validate_pr")),
    }
}

async fn handle_post_emergency_stop<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed: EmergencyControlRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "expected optional string field 'source'",
            ))
        }
    };
    let actor = match control_actor(parsed.source.as_deref()) {
        Ok(actor) => actor,
        Err(failure) => return failure_response(failure),
    };
    match state.daemon.trigger_emergency_stop(actor).await {
        Ok(outcome) => {
            let response = EmergencyStopResponse {
                ok: true,
                stopped: outcome.stopped,
                stopped_at: outcome.stopped_at,
                interrupted_turns: outcome.interrupted_turns,
                interrupted_tasks: outcome.interrupted_tasks,
            };
            respond_json(StatusCode::OK, &response, MAX_WRITE_RESPONSE_BYTES)
        }
        Err(_) => failure_response(store_failure("emergency_stop")),
    }
}

async fn handle_post_emergency_reset<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed: EmergencyControlRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "expected optional string field 'source'",
            ))
        }
    };
    let actor = match control_actor(parsed.source.as_deref()) {
        Ok(actor) => actor,
        Err(failure) => return failure_response(failure),
    };
    match state.daemon.reset_emergency_stop(actor).await {
        Ok(()) => respond_json(
            StatusCode::OK,
            &EmergencyResetResponse {
                ok: true,
                stopped: false,
            },
            MAX_WRITE_RESPONSE_BYTES,
        ),
        Err(_) => failure_response(store_failure("emergency_stop_reset")),
    }
}

async fn handle_post_team_stop<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed: EmergencyControlRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "expected optional string field 'source'",
            ))
        }
    };
    let actor = match control_actor(parsed.source.as_deref()) {
        Ok(actor) => actor,
        Err(failure) => return failure_response(failure),
    };
    let outcome = state.daemon.stop_team(actor).await;
    respond_json(
        StatusCode::OK,
        &TeamStopResponse {
            ok: true,
            interrupted_turns: outcome.interrupted_turns,
            interrupted_tasks: outcome.interrupted_tasks,
        },
        MAX_WRITE_RESPONSE_BYTES,
    )
}

async fn handle_post_agent_stop<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_name: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let name = match decode_segment(raw_name).and_then(|raw| {
        if raw.len() > MAX_AGENT_NAME_BYTES {
            return Err(ApiFailure::bad_request(
                "invalid_agent",
                "agent name is too long",
            ));
        }
        normalize_agent_name(&raw).map_err(|message| {
            ApiFailure::bad_request("invalid_agent", format!("invalid agent name: {message}"))
        })
    }) {
        Ok(name) => name,
        Err(failure) => return failure_response(failure),
    };
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed: EmergencyControlRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "expected optional string field 'source'",
            ))
        }
    };
    let actor = match control_actor(parsed.source.as_deref()) {
        Ok(actor) => actor,
        Err(failure) => return failure_response(failure),
    };
    let loaded = load_team_profiles(&state.daemon.config.agents_dir);
    if !loaded.profiles.iter().any(|profile| profile.name == name) {
        return failure_response(ApiFailure::new(
            StatusCode::NOT_FOUND,
            "agent_not_found",
            "unknown agent",
        ));
    }
    let outcome = state.daemon.stop_agent(actor, &name).await;
    respond_json(
        StatusCode::OK,
        &AgentStopResponse {
            ok: true,
            agent: name,
            interrupted_turns: outcome.interrupted_turns,
            interrupted_tasks: outcome.interrupted_tasks,
        },
        MAX_WRITE_RESPONSE_BYTES,
    )
}

async fn handle_auth_sessions<P: LlmProvider>(
    state: &ApiState<P>,
    headers: &HeaderMap,
) -> Result<Response, ApiFailure> {
    let now = (state.daemon.clock)();
    let cookie_token = session_cookie_token(headers).map(str::to_string);
    let (sessions, current_session_id) = {
        let current = match cookie_token.as_deref() {
            Some(token) => validate_persisted_session(state, token, now).await,
            None => None,
        };
        let sessions = state
            .daemon
            .store
            .lock()
            .await
            .list_auth_sessions(now, MAX_AUTH_SESSION_LIST)
            .map_err(|_| {
                ApiFailure::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "could not list auth sessions",
                )
            })?;
        (sessions, current)
    };
    let sessions: Vec<Value> = sessions
        .into_iter()
        .map(|record| {
            json!({
                "id": record.id,
                "created_at": record.created_at,
                "last_seen_at": record.last_seen_at,
                "expires_at": record.expires_at,
            })
        })
        .collect();
    let body = json!({
        "sessions": sessions,
        "current_session_id": current_session_id,
        "max_sessions": MAX_AUTH_SESSIONS,
        "max_listed": MAX_AUTH_SESSION_LIST,
    });
    Ok(respond_json(StatusCode::OK, &body, MAX_AUTH_RESPONSE_BYTES))
}

async fn handle_post_pairing_codes<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    if let Err(failure) = read_empty_or_json_body(request).await {
        return failure_response(failure);
    }
    let now = (state.daemon.clock)();
    let ttl_secs = state
        .daemon
        .config
        .api_pairing_code_ttl
        .as_secs()
        .clamp(1, MAX_API_PAIRING_CODE_TTL_SECS);
    let max_outstanding = state
        .daemon
        .config
        .api_pairing_code_max_outstanding
        .clamp(1, MAX_API_PAIRING_MAX_OUTSTANDING);
    let minted = lock_auth(&state.auth).mint_pairing_code(now, ttl_secs as i64, max_outstanding);
    let (code, expires_at) = match minted {
        Ok(value) => value,
        Err(()) => {
            return failure_response(ApiFailure::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_pairing_codes",
                "too many outstanding pairing codes; wait for expiry or consume one",
            ))
        }
    };
    let magic_path = format!("/v1/auth/magic?code={code}");
    let public_url = state.api_public_url.as_ref().map(ApiPublicUrl::origin_url);
    let magic_url = public_url
        .as_deref()
        .map(|origin| format!("{origin}{magic_path}"));
    let mut payload = json!({
        "ok": true,
        "code": code,
        "expires_at": expires_at,
        "ttl_secs": ttl_secs,
        "magic_path": magic_path,
    });
    if let Some(origin) = public_url {
        payload["public_url"] = json!(origin);
    }
    if let Some(url) = magic_url {
        payload["magic_url"] = json!(url);
    }
    respond_json(StatusCode::OK, &payload, MAX_AUTH_RESPONSE_BYTES)
}

fn with_magic_security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    response
}

async fn handle_get_auth_magic<P: LlmProvider>(
    state: &ApiState<P>,
    headers: &HeaderMap,
    params: &[(String, String)],
) -> Response {
    if !has_allowed_origin(headers, state.api_public_url.as_ref()) {
        return with_magic_security_headers(error_response(
            StatusCode::FORBIDDEN,
            "forbidden_origin",
            "Origin must name localhost, a 127.0.0.0/8 address, [::1] or the configured public URL",
        ));
    }
    let now = (state.daemon.clock)();
    if lock_auth(&state.auth).is_locked(now) {
        return with_magic_security_headers(failure_response(ApiFailure::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_attempts",
            "too many failed pairing attempts; try again later",
        )));
    }
    if params.len() != 1 || params[0].0 != "code" {
        return with_magic_security_headers(failure_response(ApiFailure::bad_request(
            "invalid_query",
            "expected a single 'code' query parameter",
        )));
    }
    let code = params[0].1.trim();
    if code.is_empty() || code.len() > MAX_PAIRING_CODE_BYTES {
        lock_auth(&state.auth).record_failed_attempt(now);
        return with_magic_security_headers(unauthorized_response(
            "invalid or expired pairing code",
        ));
    }
    let consumed = {
        let mut auth = lock_auth(&state.auth);
        if auth.consume_pairing_code(code, now) {
            auth.clear_lockout();
            true
        } else {
            auth.record_failed_attempt(now);
            false
        }
    };
    if !consumed {
        return with_magic_security_headers(unauthorized_response(
            "invalid or expired pairing code",
        ));
    }
    let session_token = match issue_persisted_session(state, now).await {
        Ok(token) => token,
        Err(()) => {
            return with_magic_security_headers(failure_response(ApiFailure::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "could not create session",
            )))
        }
    };
    let secure = cookie_is_secure(&state.api_public_url);
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SEE_OTHER;
    response
        .headers_mut()
        .insert(header::LOCATION, HeaderValue::from_static("/"));
    insert_session_cookie(
        &mut response,
        &session_token,
        session_ttl_secs(state),
        secure,
    );
    with_magic_security_headers(response)
}

async fn handle_post_auth_pair<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = origin_prelude(&state, &request) {
        return response;
    }
    let now = (state.daemon.clock)();
    if lock_auth(&state.auth).is_locked(now) {
        return failure_response(ApiFailure::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_attempts",
            "too many failed pairing attempts; try again later",
        ));
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let Some(code) = body.get("code").and_then(Value::as_str).map(str::trim) else {
        return failure_response(ApiFailure::bad_request(
            "invalid_request",
            "expected pairing code",
        ));
    };
    if code.is_empty() || code.len() > MAX_PAIRING_CODE_BYTES {
        lock_auth(&state.auth).record_failed_attempt(now);
        return unauthorized_response("invalid or expired pairing code");
    }
    let consumed = {
        let mut auth = lock_auth(&state.auth);
        if auth.consume_pairing_code(code, now) {
            auth.clear_lockout();
            true
        } else {
            auth.record_failed_attempt(now);
            false
        }
    };
    if !consumed {
        return unauthorized_response("invalid or expired pairing code");
    }
    let session_token = match issue_persisted_session(&state, now).await {
        Ok(token) => token,
        Err(()) => {
            return failure_response(ApiFailure::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "could not create session",
            ))
        }
    };
    let secure = cookie_is_secure(&state.api_public_url);
    let mut response = respond_json(
        StatusCode::OK,
        &json!({"ok":true}),
        MAX_WRITE_RESPONSE_BYTES,
    );
    insert_session_cookie(
        &mut response,
        &session_token,
        session_ttl_secs(&state),
        secure,
    );
    response
}

async fn handle_post_auth_logout<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = origin_prelude(&state, &request) {
        return response;
    }
    let cookie = session_cookie_token(request.headers()).map(str::to_string);
    let bearer = has_valid_bearer_token(request.headers(), &state.api_token);
    let now = (state.daemon.clock)();
    let cookie_valid = match cookie.as_deref() {
        Some(token) => validate_persisted_session(&state, token, now)
            .await
            .is_some(),
        None => false,
    };
    if !cookie_valid && !bearer {
        return unauthorized_response("missing or invalid bearer token or session cookie");
    }
    let revoked = match cookie.as_deref().map(tacet_store::hash_auth_session_token) {
        Some(token_hash) => state
            .daemon
            .store
            .lock()
            .await
            .delete_auth_session_by_hash(&token_hash)
            .unwrap_or(false),
        None => false,
    };
    let secure = cookie_is_secure(&state.api_public_url);
    let mut response = respond_json(
        StatusCode::OK,
        &json!({"ok": true, "revoked": revoked}),
        MAX_WRITE_RESPONSE_BYTES,
    );
    insert_session_cookie(&mut response, "", 0, secure);
    response
}

fn validate_auth_session_id(raw: &str) -> Result<&str, ApiFailure> {
    let id = raw.trim();
    if id.is_empty()
        || id.len() > MAX_SESSION_REVOKE_ID_BYTES
        || id.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(ApiFailure::bad_request(
            "invalid_session_id",
            "session id must be non-empty, bounded and free of whitespace or control characters",
        ));
    }
    Ok(id)
}

async fn handle_post_auth_sessions_revoke<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let cookie_token = session_cookie_token(request.headers()).map(str::to_string);
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let all = match body.get("all") {
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "'all' must be a boolean",
            ))
        }
        None => false,
    };
    let now = (state.daemon.clock)();
    let secure = cookie_is_secure(&state.api_public_url);
    if all {
        let (revoked, remaining) = {
            let store = state.daemon.store.lock().await;
            let revoked = store.revoke_all_auth_sessions().unwrap_or(0);
            let remaining = store.count_auth_sessions(now).unwrap_or(0);
            (revoked, remaining)
        };
        let mut response = respond_json(
            StatusCode::OK,
            &json!({"ok": true, "revoked": revoked, "remaining": remaining}),
            MAX_WRITE_RESPONSE_BYTES,
        );
        insert_session_cookie(&mut response, "", 0, secure);
        return response;
    }
    let Some(raw_id) = body.get("session_id").and_then(Value::as_str) else {
        return failure_response(ApiFailure::bad_request(
            "invalid_request",
            "expected session_id or all=true",
        ));
    };
    let id = match validate_auth_session_id(raw_id) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    let (revoked, remaining, current_revoked) = {
        let store = state.daemon.store.lock().await;
        let _ = store.prune_expired_auth_sessions(now);
        let current_id = cookie_token
            .as_deref()
            .map(tacet_store::hash_auth_session_token)
            .and_then(|hash| store.auth_session_id_by_hash(&hash, now).ok().flatten());
        let revoked = store.revoke_auth_session_by_id(id).unwrap_or(0);
        let remaining = store.count_auth_sessions(now).unwrap_or(0);
        let current_revoked = current_id.as_deref() == Some(id) && revoked > 0;
        (revoked, remaining, current_revoked)
    };
    let mut response = respond_json(
        StatusCode::OK,
        &json!({"ok": true, "revoked": revoked, "remaining": remaining}),
        MAX_WRITE_RESPONSE_BYTES,
    );
    if current_revoked {
        insert_session_cookie(&mut response, "", 0, secure);
    }
    response
}

fn handle_audit<P: LlmProvider>(
    state: &ApiState<P>,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    let limit = parse_limit(params, DEFAULT_AUDIT_LIMIT, MAX_AUDIT_LIMIT)?;
    let before = match query_value(params, "before") {
        None => None,
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) if value > 0 => Some(value),
            _ => {
                return Err(ApiFailure::bad_request(
                    "invalid_query",
                    "'before' must be a positive event id",
                ))
            }
        },
    };
    let rows = {
        let store = lock_store(&state.store);
        store
            .list_audit_events(limit.saturating_add(1), before)
            .map_err(|_| store_failure("list_audit_events"))?
    };
    let has_more = rows.len() > limit;
    let events: Vec<AuditEventJson> = rows
        .into_iter()
        .take(limit)
        .map(AuditEventJson::from)
        .collect();
    let next_before = if has_more {
        events.last().map(|event| event.id)
    } else {
        None
    };
    let response = AuditResponse {
        limit,
        next_before,
        events,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_AUDIT_RESPONSE_BYTES,
    ))
}

fn handle_audit_integrity<P: LlmProvider>(state: &ApiState<P>) -> Result<Response, ApiFailure> {
    let verification = {
        let store = lock_store(&state.store);
        store
            .verify_audit_chain()
            .map_err(|_| store_failure("verify_audit_chain"))?
    };
    let response = AuditIntegrityResponse::from(verification);
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_AUDIT_INTEGRITY_RESPONSE_BYTES,
    ))
}

fn parse_audit_export_timestamp(
    params: &[(String, String)],
    key: &'static str,
) -> Result<Option<i64>, ApiFailure> {
    match query_value(params, key) {
        None => Ok(None),
        Some(raw) => raw.parse::<i64>().map(Some).map_err(|_| {
            ApiFailure::bad_request(
                "invalid_query",
                format!("'{key}' must be an integer Unix timestamp"),
            )
        }),
    }
}

fn parse_audit_export_query(params: &[(String, String)]) -> Result<AuditExportQuery, ApiFailure> {
    for (key, _) in params {
        if !matches!(
            key.as_str(),
            "limit" | "before_id" | "timestamp_from" | "timestamp_to"
        ) {
            return Err(ApiFailure::bad_request(
                "invalid_query",
                "unsupported query parameter for audit export",
            ));
        }
    }
    let limit = parse_limit(params, DEFAULT_AUDIT_EXPORT_LIMIT, MAX_AUDIT_EXPORT_LIMIT)?;
    let before_id = match query_value(params, "before_id") {
        None => None,
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) if value > 0 => Some(value),
            _ => {
                return Err(ApiFailure::bad_request(
                    "invalid_query",
                    "'before_id' must be a positive event id",
                ))
            }
        },
    };
    let timestamp_from = parse_audit_export_timestamp(params, "timestamp_from")?;
    let timestamp_to = parse_audit_export_timestamp(params, "timestamp_to")?;
    if let (Some(from), Some(to)) = (timestamp_from, timestamp_to) {
        if from > to {
            return Err(ApiFailure::bad_request(
                "invalid_query",
                "'timestamp_from' must not exceed 'timestamp_to'",
            ));
        }
    }
    Ok(AuditExportQuery {
        limit,
        before_id,
        timestamp_from,
        timestamp_to,
    })
}

fn handle_audit_export<P: LlmProvider>(
    state: &ApiState<P>,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    let query = parse_audit_export_query(params)?;
    let rendered = {
        let store = lock_store(&state.store);
        store
            .export_audit_json(&query)
            .map_err(|_| store_failure("export_audit_json"))?
    };
    if rendered.len() > MAX_AUDIT_EXPORT_BYTES {
        return Err(response_too_large(MAX_AUDIT_EXPORT_BYTES));
    }
    Ok(attachment_json_response(
        StatusCode::OK,
        rendered.into_bytes(),
    ))
}

fn parse_memory_category(raw: &str, code: &'static str) -> Result<MemoryCategory, ApiFailure> {
    match raw.trim() {
        "fact" => Ok(MemoryCategory::Fact),
        "lesson" => Ok(MemoryCategory::Lesson),
        "rule" => Ok(MemoryCategory::Rule),
        _ => Err(ApiFailure::bad_request(
            code,
            "'category' must be one of fact, lesson, rule",
        )),
    }
}

fn parse_memory_id(raw: &str) -> Result<i64, ApiFailure> {
    let decoded = decode_segment(raw)?;
    let invalid =
        || ApiFailure::bad_request("invalid_memory_id", "memory id must be a positive integer");
    if decoded.is_empty()
        || decoded.len() > 20
        || !decoded.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    match decoded.parse::<i64>() {
        Ok(id) if id > 0 => Ok(id),
        _ => Err(invalid()),
    }
}

fn validate_memory_content(raw: &str) -> Result<String, ApiFailure> {
    let value = raw.trim();
    if value.is_empty() {
        return Err(ApiFailure::bad_request(
            "invalid_request",
            "'content' must not be empty",
        ));
    }
    if value.len() > MAX_MEMORY_CONTENT_BYTES {
        return Err(ApiFailure::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "memory_content_too_long",
            format!("'content' exceeds {MAX_MEMORY_CONTENT_BYTES} bytes"),
        ));
    }
    if value
        .chars()
        .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
    {
        return Err(ApiFailure::bad_request(
            "invalid_request",
            "'content' must not contain control characters",
        ));
    }
    Ok(value.to_string())
}

fn validate_memory_source(raw: &str) -> Result<String, ApiFailure> {
    let value = raw.trim();
    if value.is_empty() {
        return Err(ApiFailure::bad_request(
            "invalid_request",
            "'source' must not be empty",
        ));
    }
    if value.len() > MAX_MEMORY_SOURCE_BYTES {
        return Err(ApiFailure::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "memory_source_too_long",
            format!("'source' exceeds {MAX_MEMORY_SOURCE_BYTES} bytes"),
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(ApiFailure::bad_request(
            "invalid_request",
            "'source' must not contain control characters",
        ));
    }
    Ok(value.to_string())
}

fn validate_memory_scope_query(raw: &str) -> Result<Option<String>, ApiFailure> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if tacet_store::validate_memory_scope(trimmed).is_err() {
        return Err(ApiFailure::bad_request(
            "invalid_query",
            "'scope' must be non-empty, bounded and free of separators or control characters",
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn parse_memory_write(
    body: Value,
) -> Result<(MemoryCategory, String, String, Option<String>), ApiFailure> {
    let parsed: MemoryWriteRequest = serde_json::from_value(body).map_err(|_| {
        ApiFailure::bad_request(
            "invalid_request",
            "expected string fields 'category', 'content' and 'source', optional 'scope'",
        )
    })?;
    let category = parse_memory_category(&parsed.category, "invalid_request")?;
    let content = validate_memory_content(&parsed.content)?;
    let source = validate_memory_source(&parsed.source)?;
    let scope = match parsed
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        None => None,
        Some(scope) => {
            if tacet_store::validate_memory_scope(scope).is_err() {
                return Err(ApiFailure::bad_request(
                    "invalid_request",
                    "'scope' must be non-empty, bounded and free of separators or control characters",
                ));
            }
            Some(scope.to_string())
        }
    };
    Ok((category, content, source, scope))
}

fn memory_not_found() -> ApiFailure {
    ApiFailure::new(
        StatusCode::NOT_FOUND,
        "memory_not_found",
        "unknown memory entry",
    )
}

fn connectors_failure(failure: crate::connectors::ConnectorFailure) -> ApiFailure {
    match failure {
        crate::connectors::ConnectorFailure::Invalid { code, message } => {
            ApiFailure::bad_request(code, message)
        }
        crate::connectors::ConnectorFailure::Store => store_failure("connector_store"),
        crate::connectors::ConnectorFailure::Io => ApiFailure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "connector_io_error",
            "could not write the isolated connector configuration",
        ),
    }
}

fn parse_connector_id(raw: &str) -> Result<String, ApiFailure> {
    let decoded = decode_segment(raw)?;
    if decoded.is_empty()
        || decoded.len() > MAX_CONNECTOR_ID_BYTES
        || decoded
            .bytes()
            .any(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'-' | b'_'))
    {
        return Err(ApiFailure::bad_request(
            "invalid_connector_id",
            "connector id must be non-empty and bounded",
        ));
    }
    Ok(decoded)
}

async fn handle_connectors<P: LlmProvider + 'static>(
    state: &ApiState<P>,
) -> Result<Response, ApiFailure> {
    let bindings = state
        .daemon
        .list_connector_bindings()
        .await
        .map_err(|_| store_failure("list_connector_bindings"))?;
    let response = ConnectorsResponse {
        schema_version: API_SCHEMA_VERSION,
        generated_at: (state.daemon.clock)(),
        templates: crate::connectors::CONNECTOR_TEMPLATES,
        bindings: bindings
            .into_iter()
            .map(|binding| ConnectorBindingJson::from_binding(state, binding))
            .collect(),
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_CONNECTORS_RESPONSE_BYTES,
    ))
}

async fn handle_connector_detail<P: LlmProvider + 'static>(
    state: &ApiState<P>,
    connector_id: &str,
) -> Result<Response, ApiFailure> {
    let id = parse_connector_id(connector_id)?;
    let binding = state
        .daemon
        .load_connector_binding(&id)
        .await
        .map_err(|_| store_failure("load_connector_binding"))?
        .ok_or_else(|| {
            ApiFailure::new(
                StatusCode::NOT_FOUND,
                "connector_not_found",
                "unknown connector binding",
            )
        })?;
    let response = ConnectorDetailResponse {
        schema_version: API_SCHEMA_VERSION,
        binding: ConnectorBindingJson::from_binding(state, binding),
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_CONNECTORS_RESPONSE_BYTES,
    ))
}

async fn handle_post_connector<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed: crate::connectors::ActivateConnectorRequest =
        match serde_json::from_value(body) {
            Ok(parsed) => parsed,
            Err(_) => {
                return failure_response(ApiFailure::bad_request(
                    "invalid_request",
                    "expected connector fields 'template', 'agent', optional 'name', 'config' and 'credentials'",
                ))
            }
        };
    match state.daemon.activate_connector(&parsed).await {
        Ok(binding) => {
            let response = ConnectorDetailResponse {
                schema_version: API_SCHEMA_VERSION,
                binding: ConnectorBindingJson::from_binding(&state, binding),
            };
            respond_json(
                StatusCode::CREATED,
                &response,
                MAX_CONNECTORS_RESPONSE_BYTES,
            )
        }
        Err(failure) => failure_response(connectors_failure(failure)),
    }
}

async fn handle_delete_connector<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let id = match parse_connector_id(raw_id) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_empty_or_json_body(request).await {
        return failure_response(failure);
    }
    match state.daemon.revoke_connector(&id).await {
        Ok(Some(binding)) => respond_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "id": binding.id,
                "revoked": true,
            }),
            MAX_CONNECTORS_RESPONSE_BYTES,
        ),
        Ok(None) => failure_response(ApiFailure::new(
            StatusCode::NOT_FOUND,
            "connector_not_found",
            "unknown connector binding",
        )),
        Err(failure) => failure_response(connectors_failure(failure)),
    }
}

fn handle_memory<P: LlmProvider>(
    state: &ApiState<P>,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    let limit = parse_limit(params, DEFAULT_MEMORY_LIMIT, MAX_MEMORY_LIMIT)?;
    let category = match query_value(params, "category") {
        None => None,
        Some(raw) => Some(parse_memory_category(raw, "invalid_query")?),
    };
    let scope = match query_value(params, "scope") {
        None => None,
        Some(raw) => validate_memory_scope_query(raw)?,
    };
    let query = query_value(params, "q")
        .or_else(|| query_value(params, "query"))
        .unwrap_or("");
    if query.len() > MAX_MEMORY_QUERY_BYTES {
        return Err(ApiFailure::bad_request(
            "invalid_query",
            format!("'query' exceeds {MAX_MEMORY_QUERY_BYTES} bytes"),
        ));
    }
    if query.chars().any(char::is_control) {
        return Err(ApiFailure::bad_request(
            "invalid_query",
            "'query' must not contain control characters",
        ));
    }
    let entries = {
        let store = lock_store(&state.store);
        store
            .search_memory_scoped(query, category, scope.as_deref(), limit)
            .map_err(|_| store_failure("search_memory"))?
    };
    let response = MemoryListResponse {
        limit,
        scope,
        entries: entries.into_iter().map(MemoryEntryJson::from).collect(),
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_MEMORY_RESPONSE_BYTES,
    ))
}

async fn handle_post_memory<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let (category, content, source, scope) = match parse_memory_write(body) {
        Ok(parsed) => parsed,
        Err(failure) => return failure_response(failure),
    };
    match state
        .daemon
        .create_memory_scoped(
            category,
            &content,
            &source,
            scope
                .as_deref()
                .unwrap_or(tacet_store::DEFAULT_MEMORY_SCOPE),
        )
        .await
    {
        Ok(entry) => respond_json(
            StatusCode::CREATED,
            &MemoryEntryResponse {
                entry: MemoryEntryJson::from(entry),
            },
            MAX_MEMORY_RESPONSE_BYTES,
        ),
        Err(_) => failure_response(store_failure("insert_memory")),
    }
}

async fn handle_put_memory<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let id = match parse_memory_id(raw_id) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let (category, content, source, scope) = match parse_memory_write(body) {
        Ok(parsed) => parsed,
        Err(failure) => return failure_response(failure),
    };
    match state
        .daemon
        .update_memory_scoped(id, category, &content, &source, scope.as_deref())
        .await
    {
        Ok(Some(entry)) => respond_json(
            StatusCode::OK,
            &MemoryEntryResponse {
                entry: MemoryEntryJson::from(entry),
            },
            MAX_MEMORY_RESPONSE_BYTES,
        ),
        Ok(None) => failure_response(memory_not_found()),
        Err(_) => failure_response(store_failure("update_memory")),
    }
}

async fn handle_delete_memory<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let id = match parse_memory_id(raw_id) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_empty_or_json_body(request).await {
        return failure_response(failure);
    }
    match state.daemon.delete_memory(id).await {
        Ok(true) => respond_json(
            StatusCode::OK,
            &json!({"ok": true, "id": id, "deleted": true}),
            MAX_WRITE_RESPONSE_BYTES,
        ),
        Ok(false) => failure_response(memory_not_found()),
        Err(_) => failure_response(store_failure("delete_memory")),
    }
}

async fn handle_post_memory_purge<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed: MemoryPurgeRequest = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "expected optional string field 'category'",
            ))
        }
    };
    let category = match parsed.category {
        None => None,
        Some(raw) => match parse_memory_category(&raw, "invalid_request") {
            Ok(category) => Some(category),
            Err(failure) => return failure_response(failure),
        },
    };
    let scope = match parsed
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        None => None,
        Some(raw) => match validate_memory_scope_query(raw) {
            Ok(scope) => scope,
            Err(failure) => return failure_response(failure),
        },
    };
    match state
        .daemon
        .purge_memory_scoped(category, scope.as_deref())
        .await
    {
        Ok(deleted) => respond_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "deleted": deleted,
                "category": category.map(MemoryCategory::as_str),
                "scope": scope
            }),
            MAX_WRITE_RESPONSE_BYTES,
        ),
        Err(_) => failure_response(store_failure("purge_memory")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoutineStepRequest {
    #[serde(default)]
    title: String,
    instruction: String,
    #[serde(default)]
    requires_approval: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoutineWriteRequest {
    name: String,
    #[serde(default)]
    description: String,
    steps: Vec<RoutineStepRequest>,
    trigger_mode: String,
    #[serde(default)]
    trigger_config: String,
    #[serde(default)]
    agent: Option<String>,
}

#[derive(Serialize)]
struct RoutineStepJson {
    title: String,
    instruction: String,
    requires_approval: bool,
}

impl From<&RoutineStep> for RoutineStepJson {
    fn from(step: &RoutineStep) -> Self {
        Self {
            title: step.title.clone(),
            instruction: step.instruction.clone(),
            requires_approval: step.requires_approval,
        }
    }
}

#[derive(Serialize)]
struct RoutineJson {
    id: String,
    name: String,
    description: String,
    steps: Vec<RoutineStepJson>,
    trigger_mode: String,
    trigger_config: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    created_at: i64,
    updated_at: i64,
}

impl From<Routine> for RoutineJson {
    fn from(routine: Routine) -> Self {
        Self {
            id: routine.id,
            name: routine.name,
            description: routine.description,
            steps: routine.steps.iter().map(RoutineStepJson::from).collect(),
            trigger_mode: routine.trigger_mode.as_str().to_string(),
            trigger_config: routine.trigger_config,
            agent: routine.agent,
            created_at: routine.created_at,
            updated_at: routine.updated_at,
        }
    }
}

#[derive(Serialize)]
struct RoutineRunJson {
    id: String,
    routine_id: String,
    status: String,
    trigger: String,
    current_step: u32,
    session_id: Option<String>,
    started_at: i64,
    finished_at: Option<i64>,
    steps: Value,
    error_code: Option<String>,
    error: Option<String>,
    created_at: i64,
    updated_at: i64,
}

impl From<RoutineRun> for RoutineRunJson {
    fn from(run: RoutineRun) -> Self {
        let payload = &run.payload;
        Self {
            id: run.id,
            routine_id: run.routine_id,
            status: run.status,
            trigger: run.trigger,
            current_step: run.current_step,
            session_id: payload
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            started_at: payload
                .get("started_at")
                .and_then(Value::as_i64)
                .unwrap_or(run.created_at),
            finished_at: payload.get("finished_at").and_then(Value::as_i64),
            steps: payload.get("steps").cloned().unwrap_or_else(|| json!([])),
            error_code: payload
                .get("error_code")
                .and_then(Value::as_str)
                .map(str::to_string),
            error: payload
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string),
            created_at: run.created_at,
            updated_at: run.updated_at,
        }
    }
}

#[derive(Serialize)]
struct RoutineEnvelope {
    routine: RoutineJson,
}

#[derive(Serialize)]
struct RoutinesResponse {
    schema_version: u32,
    generated_at: i64,
    limit: usize,
    routines: Vec<RoutineJson>,
}

#[derive(Serialize)]
struct RoutineRunsResponse {
    schema_version: u32,
    generated_at: i64,
    routine_id: String,
    limit: usize,
    runs: Vec<RoutineRunJson>,
}

#[derive(Serialize)]
struct RoutineRunEnvelope {
    ok: bool,
    run: RoutineRunJson,
}

struct ParsedRoutineWrite {
    name: String,
    description: String,
    steps: Vec<RoutineStep>,
    trigger_mode: RoutineTriggerMode,
    trigger_config: String,
    agent: Option<String>,
}

fn has_forbidden_routine_layout_control(value: &str) -> bool {
    value
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
}

fn parse_routine_write(body: Value, agents_dir: &Path) -> Result<ParsedRoutineWrite, ApiFailure> {
    let parsed: RoutineWriteRequest = serde_json::from_value(body).map_err(|_| {
        ApiFailure::bad_request(
            "invalid_request",
            "expected fields 'name', 'description', 'steps', 'trigger_mode', 'trigger_config' and optional 'agent'",
        )
    })?;
    let name = parsed.name.trim();
    if name.is_empty() || name.len() > MAX_ROUTINE_NAME_BYTES || name.chars().any(char::is_control)
    {
        return Err(ApiFailure::bad_request(
            "invalid_routine_name",
            format!("routine name must be non-empty, at most {MAX_ROUTINE_NAME_BYTES} bytes and free of control characters"),
        ));
    }
    let description = parsed.description;
    if description.len() > MAX_ROUTINE_DESCRIPTION_BYTES
        || has_forbidden_routine_layout_control(&description)
    {
        return Err(ApiFailure::bad_request(
            "invalid_routine_description",
            format!("routine description must be at most {MAX_ROUTINE_DESCRIPTION_BYTES} bytes and free of control characters"),
        ));
    }
    if parsed.steps.is_empty() || parsed.steps.len() > MAX_ROUTINE_STEPS {
        return Err(ApiFailure::bad_request(
            "invalid_routine_steps",
            format!("routine must define between 1 and {MAX_ROUTINE_STEPS} steps"),
        ));
    }
    let mut steps = Vec::with_capacity(parsed.steps.len());
    for raw in parsed.steps {
        let title = raw.title.trim().to_string();
        if title.len() > MAX_ROUTINE_STEP_TITLE_BYTES || title.chars().any(char::is_control) {
            return Err(ApiFailure::bad_request(
                "invalid_routine_steps",
                format!("step title must be at most {MAX_ROUTINE_STEP_TITLE_BYTES} bytes and free of control characters"),
            ));
        }
        let instruction = raw.instruction.trim().to_string();
        if instruction.is_empty()
            || instruction.len() > MAX_ROUTINE_STEP_INSTRUCTION_BYTES
            || has_forbidden_routine_layout_control(&instruction)
        {
            return Err(ApiFailure::bad_request(
                "invalid_routine_steps",
                format!("step instruction must be non-empty, at most {MAX_ROUTINE_STEP_INSTRUCTION_BYTES} bytes and free of control characters"),
            ));
        }
        steps.push(RoutineStep {
            title,
            instruction,
            requires_approval: raw.requires_approval,
        });
    }
    let trigger_mode = match parsed.trigger_mode.trim() {
        "manual" => RoutineTriggerMode::Manual,
        "schedule" => RoutineTriggerMode::Schedule,
        "event" => RoutineTriggerMode::Event,
        _ => {
            return Err(ApiFailure::bad_request(
                "invalid_trigger_mode",
                "'trigger_mode' must be one of manual, schedule, event",
            ));
        }
    };
    let trigger_config = parsed.trigger_config.trim().to_string();
    if trigger_config.len() > MAX_ROUTINE_TRIGGER_CONFIG_BYTES
        || trigger_config.chars().any(char::is_control)
    {
        return Err(ApiFailure::bad_request(
            "invalid_trigger_config",
            format!("trigger configuration must be at most {MAX_ROUTINE_TRIGGER_CONFIG_BYTES} bytes and free of control characters"),
        ));
    }
    let trigger_config = match trigger_mode {
        RoutineTriggerMode::Manual => String::new(),
        RoutineTriggerMode::Schedule => {
            if trigger_config.is_empty() {
                return Err(ApiFailure::bad_request(
                    "invalid_trigger_config",
                    "schedule trigger requires a 5-field UTC cron expression",
                ));
            }
            crate::scheduler::CronSchedule::parse(&trigger_config).map_err(|reason| {
                ApiFailure::bad_request(
                    "invalid_trigger_config",
                    format!("invalid cron expression: {reason}"),
                )
            })?;
            trigger_config
        }
        RoutineTriggerMode::Event => {
            if trigger_config.is_empty() {
                return Err(ApiFailure::bad_request(
                    "invalid_trigger_config",
                    "event trigger requires a non-empty event name",
                ));
            }
            trigger_config
        }
    };
    let agent = match parsed
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => Some(validate_agent_attribution(raw, agents_dir)?),
        None => None,
    };
    Ok(ParsedRoutineWrite {
        name: name.to_string(),
        description,
        steps,
        trigger_mode,
        trigger_config,
        agent,
    })
}

fn decode_routine_id(raw: &str) -> Result<String, ApiFailure> {
    let id = decode_segment(raw)?;
    if id.is_empty() || id.len() > MAX_SESSION_ID_BYTES || id.chars().any(char::is_control) {
        return Err(ApiFailure::bad_request(
            "invalid_routine_id",
            "routine id must be non-empty, bounded and free of control characters",
        ));
    }
    Ok(id)
}

fn routine_not_found() -> ApiFailure {
    ApiFailure::new(
        StatusCode::NOT_FOUND,
        "routine_not_found",
        "unknown routine",
    )
}

fn handle_routines<P: LlmProvider>(
    state: &ApiState<P>,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    let limit = parse_limit(params, DEFAULT_ROUTINES_LIMIT, MAX_ROUTINES_LIMIT)?;
    let routines = {
        let store = lock_store(&state.store);
        store
            .list_routines(limit)
            .map_err(|_| store_failure("list_routines"))?
    };
    let response = RoutinesResponse {
        schema_version: API_SCHEMA_VERSION,
        generated_at: (state.daemon.clock)(),
        limit,
        routines: routines.into_iter().map(RoutineJson::from).collect(),
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_ROUTINES_RESPONSE_BYTES,
    ))
}

fn handle_routine_detail<P: LlmProvider>(
    state: &ApiState<P>,
    routine_id: &str,
) -> Result<Response, ApiFailure> {
    let routine = {
        let store = lock_store(&state.store);
        store
            .load_routine(routine_id)
            .map_err(|_| store_failure("load_routine"))?
    };
    match routine {
        Some(routine) => Ok(respond_json(
            StatusCode::OK,
            &RoutineEnvelope {
                routine: RoutineJson::from(routine),
            },
            MAX_ROUTINES_RESPONSE_BYTES,
        )),
        None => Err(routine_not_found()),
    }
}

fn handle_routine_runs<P: LlmProvider>(
    state: &ApiState<P>,
    routine_id: &str,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    let limit = parse_limit(params, DEFAULT_ROUTINE_RUNS_LIMIT, MAX_ROUTINE_RUNS_LIMIT)?;
    let (routine_exists, runs) = {
        let store = lock_store(&state.store);
        let routine = store
            .load_routine(routine_id)
            .map_err(|_| store_failure("load_routine"))?;
        if routine.is_none() {
            (false, Vec::new())
        } else {
            let runs = store
                .list_routine_runs(routine_id, limit)
                .map_err(|_| store_failure("list_routine_runs"))?;
            (true, runs)
        }
    };
    if !routine_exists {
        return Err(routine_not_found());
    }
    let response = RoutineRunsResponse {
        schema_version: API_SCHEMA_VERSION,
        generated_at: (state.daemon.clock)(),
        routine_id: routine_id.to_string(),
        limit,
        runs: runs.into_iter().map(RoutineRunJson::from).collect(),
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_ROUTINE_RUNS_RESPONSE_BYTES,
    ))
}

async fn handle_post_routine<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed = match parse_routine_write(body, &state.daemon.config.agents_dir) {
        Ok(parsed) => parsed,
        Err(failure) => return failure_response(failure),
    };
    match state
        .daemon
        .create_routine(
            &parsed.name,
            &parsed.description,
            &parsed.steps,
            parsed.trigger_mode,
            &parsed.trigger_config,
            parsed.agent.as_deref(),
        )
        .await
    {
        Ok(routine) => respond_json(
            StatusCode::CREATED,
            &RoutineEnvelope {
                routine: RoutineJson::from(routine),
            },
            MAX_ROUTINES_RESPONSE_BYTES,
        ),
        Err(_) => failure_response(store_failure("insert_routine")),
    }
}

async fn handle_put_routine<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let id = match decode_routine_id(raw_id) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let parsed = match parse_routine_write(body, &state.daemon.config.agents_dir) {
        Ok(parsed) => parsed,
        Err(failure) => return failure_response(failure),
    };
    match state
        .daemon
        .update_routine(
            &id,
            &parsed.name,
            &parsed.description,
            &parsed.steps,
            parsed.trigger_mode,
            &parsed.trigger_config,
            parsed.agent.as_deref(),
        )
        .await
    {
        Ok(Some(routine)) => respond_json(
            StatusCode::OK,
            &RoutineEnvelope {
                routine: RoutineJson::from(routine),
            },
            MAX_ROUTINES_RESPONSE_BYTES,
        ),
        Ok(None) => failure_response(routine_not_found()),
        Err(_) => failure_response(store_failure("update_routine")),
    }
}

async fn handle_delete_routine<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let id = match decode_routine_id(raw_id) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_empty_or_json_body(request).await {
        return failure_response(failure);
    }
    match state.daemon.delete_routine(&id).await {
        Ok(true) => respond_json(
            StatusCode::OK,
            &json!({"ok": true, "id": id, "deleted": true}),
            MAX_WRITE_RESPONSE_BYTES,
        ),
        Ok(false) => failure_response(routine_not_found()),
        Err(_) => failure_response(store_failure("delete_routine")),
    }
}

async fn handle_post_routine_run<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let id = match decode_routine_id(raw_id) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_json_body(request).await {
        return failure_response(failure);
    }
    let daemon = Arc::clone(&state.daemon);
    match daemon.start_routine_run(&id, "manual").await {
        Ok(Some(run)) => respond_json(
            StatusCode::ACCEPTED,
            &RoutineRunEnvelope {
                ok: true,
                run: RoutineRunJson::from(run),
            },
            MAX_ROUTINE_RUNS_RESPONSE_BYTES,
        ),
        Ok(None) => failure_response(routine_not_found()),
        Err(RoutineLaunchError::ShuttingDown) => failure_response(ApiFailure::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutting_down",
            "daemon is shutting down",
        )),
        Err(RoutineLaunchError::EmergencyStopped) => failure_response(ApiFailure::new(
            StatusCode::CONFLICT,
            "emergency_stop_active",
            "emergency stop is active; reset it before running routines",
        )),
        Err(RoutineLaunchError::Store) => failure_response(store_failure("start_routine_run")),
    }
}

fn handle_tasks<P: LlmProvider>(
    state: &ApiState<P>,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    let limit = parse_limit(params, DEFAULT_TASKS_LIMIT, MAX_TASKS_LIMIT)?;
    let rows = {
        let store = lock_store(&state.store);
        store
            .list_task_runs(limit)
            .map_err(|_| store_failure("list_task_runs"))?
    };
    let tasks = rows.into_iter().map(TaskJson::from).collect();
    let response = TasksResponse { limit, tasks };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_TASKS_RESPONSE_BYTES,
    ))
}

fn handle_task_detail<P: LlmProvider>(
    state: &ApiState<P>,
    task_id: &str,
) -> Result<Response, ApiFailure> {
    if task_id.is_empty()
        || task_id.len() > MAX_SESSION_ID_BYTES
        || task_id.chars().any(|ch| ch.is_control())
    {
        return Err(ApiFailure::bad_request(
            "invalid_task_id",
            "task id must be non-empty, bounded and free of control characters",
        ));
    }
    let task = {
        let store = lock_store(&state.store);
        store
            .load_task_run(task_id)
            .map_err(|_| store_failure("load_task_run"))?
    };
    match task {
        Some(task) => Ok(respond_json(
            StatusCode::OK,
            &TaskEnvelope {
                task: TaskJson::from(task),
            },
            MAX_TASKS_RESPONSE_BYTES,
        )),
        None => Err(ApiFailure::new(
            StatusCode::NOT_FOUND,
            "task_not_found",
            "unknown task",
        )),
    }
}

fn is_loopback_host_authority(authority: &str) -> bool {
    if authority.is_empty()
        || authority
            .bytes()
            .any(|byte| byte <= b' ' || matches!(byte, b'/' | b'@' | b'\\' | b'#' | b'?'))
    {
        return false;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((address, suffix)) = rest.split_once(']') else {
            return false;
        };
        let Ok(address) = address.parse::<Ipv6Addr>() else {
            return false;
        };
        return address.is_loopback()
            && (suffix.is_empty() || suffix.strip_prefix(':').is_some_and(is_valid_host_port));
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if host.is_empty() || port.is_some_and(|port| !is_valid_host_port(port)) {
        return false;
    }
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
}

fn is_valid_host_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

fn handle_health<P: LlmProvider + 'static>(state: &ApiState<P>) -> Result<Response, ApiFailure> {
    let mut snapshot: HealthSnapshot = lock_health(&state.health).snapshot();
    let day = crate::scheduler::utc_day_string((state.daemon.clock)());
    let usage = {
        let store = lock_store(&state.store);
        store
            .load_task_daily_usage(&day)
            .map_err(|_| store_failure("load_task_daily_usage"))?
    };
    snapshot.task_budget.day = day;
    snapshot.task_budget.runs_used = usage.as_ref().map_or(0, |usage| usage.runs);
    snapshot.task_budget.tokens_used = usage.as_ref().map_or(0, |usage| usage.tokens);
    snapshot.task_budget.runs_limit = state.daemon.config.task_limits.max_runs_per_day;
    snapshot.task_budget.tokens_limit = state.daemon.config.task_limits.max_tokens_per_day;
    snapshot.task_budget.tokens_per_task_limit =
        state.daemon.config.task_limits.max_tokens_per_task;
    snapshot.emergency_stop.active = state.daemon.emergency_stop_active();
    snapshot.emergency_stop.stopped_at = state.daemon.emergency_stop_timestamp();
    Ok(respond_json(
        StatusCode::OK,
        &snapshot,
        MAX_HEALTH_RESPONSE_BYTES,
    ))
}

fn team_task_json(state: TaskRunState, active_agent: Option<Option<String>>) -> TeamTaskJson {
    let agent = match active_agent {
        Some(agent) => agent.and_then(|value| normalize_agent_name(&value).ok()),
        None => state
            .payload
            .get("agent")
            .and_then(Value::as_str)
            .and_then(|raw| normalize_agent_name(raw).ok()),
    };
    TeamTaskJson {
        task_id: bound_label(&state.task_id, MAX_SESSION_ID_BYTES),
        session_id: bound_label(&state.session_id, MAX_SESSION_ID_BYTES),
        agent,
        status: "running".to_string(),
        created_at: state.created_at,
        updated_at: state.updated_at,
    }
}

fn handle_team<P: LlmProvider + 'static>(state: &ApiState<P>) -> Result<Response, ApiFailure> {
    let generated_at = (state.daemon.clock)();
    let day = crate::scheduler::utc_day_string(generated_at);
    let loaded = load_team_profiles(&state.daemon.config.agents_dir);
    let active_turns: Vec<TeamTurnJson> = state
        .daemon
        .active_turn_snapshot()
        .into_iter()
        .map(|turn| TeamTurnJson {
            session_id: bound_label(&turn.session_id, MAX_SESSION_ID_BYTES),
            agent: turn
                .agent
                .and_then(|agent| normalize_agent_name(&agent).ok()),
            status: "running".to_string(),
            started_at: turn.started_at,
        })
        .take(MAX_TEAM_ACTIVE_ITEMS)
        .collect();
    let active_attributions = state.daemon.active_task_attributions();
    let (task_budget, active_tasks, agent_usages) = {
        let store = lock_store(&state.store);
        let usage = store
            .load_task_daily_usage(&day)
            .map_err(|_| store_failure("load_task_daily_usage"))?;
        let task_budget = TaskBudgetHealth {
            day,
            runs_used: usage.as_ref().map_or(0, |usage| usage.runs),
            runs_limit: state.daemon.config.task_limits.max_runs_per_day,
            tokens_used: usage.as_ref().map_or(0, |usage| usage.tokens),
            tokens_limit: state.daemon.config.task_limits.max_tokens_per_day,
            tokens_per_task_limit: state.daemon.config.task_limits.max_tokens_per_task,
        };
        let mut agent_usages = Vec::with_capacity(loaded.profiles.len());
        for profile in &loaded.profiles {
            let usage = store
                .load_agent_daily_usage(&profile.name, &task_budget.day)
                .map_err(|_| store_failure("load_agent_daily_usage"))?;
            agent_usages.push(usage.map_or((0, 0, 0), |row| (row.turns, row.tasks, row.tokens)));
        }
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        for (task_id, agent) in &active_attributions {
            seen.insert(task_id.clone());
            match store
                .load_task_run(task_id)
                .map_err(|_| store_failure("load_task_run"))?
            {
                Some(row) => rows.push(team_task_json(row, Some(agent.clone()))),
                None => rows.push(TeamTaskJson {
                    task_id: bound_label(task_id, MAX_SESSION_ID_BYTES),
                    session_id: "pending".to_string(),
                    agent: agent
                        .as_deref()
                        .and_then(|value| normalize_agent_name(value).ok()),
                    status: "running".to_string(),
                    created_at: generated_at,
                    updated_at: generated_at,
                }),
            }
        }
        let listed = store
            .list_task_runs(MAX_TASKS_LIMIT)
            .map_err(|_| store_failure("list_task_runs"))?;
        for row in listed {
            if row.status == "running" && !seen.contains(&row.task_id) {
                seen.insert(row.task_id.clone());
                rows.push(team_task_json(row, None));
            }
        }
        rows.sort_by(|left, right| left.task_id.cmp(&right.task_id));
        rows.truncate(MAX_TEAM_ACTIVE_ITEMS);
        (task_budget, rows, agent_usages)
    };
    let agents: Vec<TeamAgentJson> = loaded
        .profiles
        .iter()
        .enumerate()
        .map(|(index, profile)| {
            let (turns, tasks, tokens) = agent_usages.get(index).copied().unwrap_or((0, 0, 0));
            let used_budget = turns.saturating_add(tasks);
            let quota_budget = profile.quota_budget;
            let remaining_budget = quota_budget.map(|budget| budget.saturating_sub(used_budget));
            let agent_turns: Vec<TeamTurnJson> = active_turns
                .iter()
                .filter(|turn| turn.agent.as_deref() == Some(profile.name.as_str()))
                .cloned()
                .collect();
            let agent_tasks: Vec<TeamTaskJson> = active_tasks
                .iter()
                .filter(|task| task.agent.as_deref() == Some(profile.name.as_str()))
                .cloned()
                .collect();
            let status = if agent_turns.is_empty() && agent_tasks.is_empty() {
                "idle"
            } else {
                "working"
            };
            TeamAgentJson {
                name: profile.name.clone(),
                role: profile.role.to_string(),
                driver: profile.driver.to_string(),
                model: profile.model.clone(),
                allowed_tools: profile.allowed_tools.clone(),
                quota_budget,
                description: profile.description.clone(),
                memory_scope: profile.memory_scope.clone(),
                permissions: profile
                    .permissions
                    .as_ref()
                    .and_then(|value| serde_json::to_value(value).ok()),
                avatar: profile.avatar.clone(),
                status,
                usage: TeamAgentUsageJson {
                    day: task_budget.day.clone(),
                    turns,
                    tasks,
                    tokens,
                    quota_budget,
                    used_budget,
                    remaining_budget,
                },
                active_turns: agent_turns,
                active_tasks: agent_tasks,
            }
        })
        .collect();
    let usage = TeamUsageJson {
        day: task_budget.day.clone(),
        agents: agents.len(),
        active_turns: active_turns.len(),
        active_tasks: active_tasks.len(),
        skipped_profiles: loaded.skipped_files,
        task_budget: task_budget.clone(),
    };
    let response = TeamResponse {
        schema_version: API_SCHEMA_VERSION,
        generated_at,
        agents,
        active_turns,
        active_tasks,
        usage,
        task_budget,
        emergency_stop: EmergencyStopHealth {
            active: state.daemon.emergency_stop_active(),
            stopped_at: state.daemon.emergency_stop_timestamp(),
        },
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_TEAM_RESPONSE_BYTES,
    ))
}

fn handle_planning<P: LlmProvider>(state: &ApiState<P>) -> Result<Response, ApiFailure> {
    let generated_at = (state.daemon.clock)();
    let day = crate::scheduler::utc_day_string(generated_at);
    let jobs = match crate::scheduler::load_schedules(&state.daemon.config.schedules_path) {
        Ok(jobs) => jobs,
        Err(err) => {
            log_event(
                "error",
                "api_planning_schedule_error",
                json!({"code": err.code()}),
            );
            return Err(ApiFailure::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "invalid_schedule_config",
                "schedule configuration could not be loaded",
            ));
        }
    };
    let total_jobs = jobs.len();
    let enabled_jobs = jobs.iter().filter(|job| job.enabled).count();
    let mut job_rows = Vec::with_capacity(total_jobs.min(MAX_PLANNING_JOBS));
    let mut job_session_ids = Vec::with_capacity(total_jobs.min(MAX_PLANNING_JOBS));
    let (session_usage, task_budget) = {
        let store = lock_store(&state.store);
        for job in jobs.iter().take(MAX_PLANNING_JOBS) {
            let persisted = store
                .load_scheduler_job(&job.id)
                .map_err(|_| store_failure("load_scheduler_job"))?;
            let next_run_at = if job.enabled {
                persisted
                    .as_ref()
                    .map(|row| row.next_run_at)
                    .or_else(|| job.schedule.next_after(generated_at))
            } else {
                None
            };
            let last_run_at = persisted.as_ref().and_then(|row| row.last_run_at);
            let last_outcome = persisted
                .as_ref()
                .and_then(|row| row.last_outcome.as_deref())
                .map(|value| bound_label(value, MAX_SCHEDULER_OUTCOME_BYTES))
                .filter(|value| !value.is_empty());
            let last_tokens = persisted.as_ref().map_or(0, |row| row.last_tokens);
            job_session_ids.push(job.session_id.clone());
            job_rows.push(PlanningJobJson {
                id: bound_label(&job.id, MAX_PLANNING_LABEL_BYTES),
                schedule: bound_label(&job.expression, MAX_CRON_EXPRESSION_BYTES),
                session_id: bound_label(&job.session_id, MAX_PLANNING_LABEL_BYTES),
                enabled: job.enabled,
                next_run_at,
                last_run_at,
                last_outcome,
                last_tokens,
            });
        }
        let mut session_ids = Vec::new();
        let mut seen = HashSet::new();
        for row in store
            .list_sessions(MAX_PLANNING_SESSIONS, None, None)
            .map_err(|_| store_failure("list_sessions"))?
        {
            if seen.insert(row.id.clone()) {
                session_ids.push(row.id);
            }
        }
        for session_id in job_session_ids {
            if session_ids.len() >= MAX_PLANNING_SESSIONS {
                break;
            }
            if seen.insert(session_id.clone()) {
                session_ids.push(session_id);
            }
        }
        let mut session_usage = Vec::new();
        for session_id in session_ids {
            let Some(usage) = store
                .load_daily_usage(&session_id, &day)
                .map_err(|_| store_failure("load_daily_usage"))?
            else {
                continue;
            };
            if usage.turns == 0 && usage.tokens == 0 {
                continue;
            }
            session_usage.push(PlanningSessionUsageJson {
                session_id: bound_label(&usage.session_id, MAX_PLANNING_LABEL_BYTES),
                turns_used: usage.turns,
                tokens_used: usage.tokens,
            });
        }
        session_usage.sort_by(|left, right| left.session_id.cmp(&right.session_id));
        let task_usage = store
            .load_task_daily_usage(&day)
            .map_err(|_| store_failure("load_task_daily_usage"))?;
        let task_budget = TaskBudgetHealth {
            day: day.clone(),
            runs_used: task_usage.as_ref().map_or(0, |usage| usage.runs),
            runs_limit: state.daemon.config.task_limits.max_runs_per_day,
            tokens_used: task_usage.as_ref().map_or(0, |usage| usage.tokens),
            tokens_limit: state.daemon.config.task_limits.max_tokens_per_day,
            tokens_per_task_limit: state.daemon.config.task_limits.max_tokens_per_task,
        };
        (session_usage, task_budget)
    };
    let response = PlanningResponse {
        schema_version: API_SCHEMA_VERSION,
        generated_at,
        day,
        schedules: PlanningSchedulesJson {
            jobs: job_rows,
            total: total_jobs,
            enabled: enabled_jobs,
            truncated: total_jobs > MAX_PLANNING_JOBS,
        },
        session_limits: SessionLimitsJson {
            max_turns_per_day: state.daemon.config.session_limits.max_turns_per_day,
            max_tokens_per_day: state.daemon.config.session_limits.max_tokens_per_day,
        },
        session_usage,
        task_limits: TaskLimitsJson {
            max_runs_per_day: state.daemon.config.task_limits.max_runs_per_day,
            max_tokens_per_day: state.daemon.config.task_limits.max_tokens_per_day,
            max_tokens_per_task: state.daemon.config.task_limits.max_tokens_per_task,
        },
        task_budget,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_PLANNING_RESPONSE_BYTES,
    ))
}

fn safe_setting_label(raw: Option<&str>, max_bytes: usize) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || trimmed.starts_with('/')
        || trimmed.starts_with('~')
        || trimmed.contains('\\')
        || trimmed.contains("://")
    {
        return None;
    }
    Some(bound_label(trimmed, max_bytes))
}

fn trigger_rule_source(kind: &str) -> Option<&'static str> {
    match kind {
        "issue_ready" | "pr_comment" | "ci_failed" => Some("github"),
        "email_received" => Some("email"),
        "calendar_upcoming" => Some("calendar"),
        "local_file_changed" => Some("local_files"),
        "web_page_changed" => Some("web_watch"),
        _ => None,
    }
}

fn read_trigger_status_json(path: &Path, label: &str) -> Result<Option<Value>, ApiFailure> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(ApiFailure::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "trigger_status_unavailable",
                format!("could not read {label}"),
            ))
        }
    };
    if metadata.len() > MAX_TRIGGERS_JSON_BYTES {
        return Err(ApiFailure::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_trigger_config",
            format!("{label} exceeds {MAX_TRIGGERS_JSON_BYTES} bytes"),
        ));
    }
    let raw = fs::read_to_string(path).map_err(|_| {
        ApiFailure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "trigger_status_unavailable",
            format!("could not read {label}"),
        )
    })?;
    serde_json::from_str(&raw).map(Some).map_err(|_| {
        ApiFailure::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_trigger_config",
            format!("{label} is not valid JSON"),
        )
    })
}

fn build_triggers_status_json<P: LlmProvider>(state: &ApiState<P>) -> Result<Value, ApiFailure> {
    let config = &state.daemon.config;
    let rules_value = read_trigger_status_json(&config.triggers_rules_path, "trigger rules")?;
    let state_value = read_trigger_status_json(&config.triggers_state_path, "trigger state")?;
    let mut configured_sources: HashSet<String> = HashSet::new();
    if let Some(Value::Object(sources)) =
        rules_value.as_ref().and_then(|value| value.get("sources"))
    {
        for (name, value) in sources {
            if !value.is_null() {
                configured_sources.insert(name.clone());
            }
        }
    }
    let rule_entries: Vec<&Value> = match rules_value.as_ref() {
        Some(Value::Array(entries)) => entries.iter().collect(),
        Some(Value::Object(map)) => map
            .get("rules")
            .and_then(Value::as_array)
            .map(|entries| entries.iter().collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let default_github_rules = rules_value.is_none();
    let state_object = state_value.as_ref().and_then(Value::as_object);
    let array_len = |key: &str| {
        state_object
            .and_then(|map| map.get(key))
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    };
    let observed = state_object
        .and_then(|map| map.get("observed"))
        .and_then(Value::as_object);
    let observed_count = |prefix: &str| {
        observed.map_or(0, |map| {
            map.keys().filter(|key| key.starts_with(prefix)).count()
        })
    };
    let mut sources = Vec::new();
    for label in ["github", "email", "calendar", "local_files", "web_watch"] {
        let configured = label == "github" || configured_sources.contains(label);
        let rules = if label == "github" && default_github_rules {
            3
        } else {
            rule_entries
                .iter()
                .filter(|rule| {
                    rule.get("kind")
                        .and_then(Value::as_str)
                        .and_then(trigger_rule_source)
                        == Some(label)
                })
                .count()
        };
        let observed = match label {
            "local_files" => observed_count("local_files:"),
            "web_watch" => observed_count("web_watch:"),
            _ => 0,
        };
        sources.push(json!({
            "source": label,
            "label": label,
            "configured": configured,
            "rules": rules,
            "observed": observed,
            "detail": if configured { "configured" } else { "not configured" },
        }));
    }
    Ok(json!({
        "schema_version": API_SCHEMA_VERSION,
        "generated_at": (state.daemon.clock)(),
        "rules_path": ".tacet/triggers.json",
        "state_path": ".tacet/triggers-state.json",
        "sources": sources,
        "queue_len": array_len("queue"),
        "seen_count": array_len("seen"),
        "audit_len": array_len("audit"),
        "dropped_overflow": state_object
            .and_then(|map| map.get("dropped_overflow"))
            .and_then(Value::as_u64)
            .unwrap_or(0),
        "observed_count": observed.map_or(0, |map| map.len()),
    }))
}

fn handle_triggers<P: LlmProvider>(state: &ApiState<P>) -> Result<Response, ApiFailure> {
    let response = build_triggers_status_json(state)?;
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_TRIGGERS_RESPONSE_BYTES,
    ))
}

async fn handle_post_triggers_poll<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    if state.daemon.emergency_stop_active() {
        return error_response(
            StatusCode::CONFLICT,
            "emergency_stop_active",
            "emergency stop is active; trigger polling is paused",
        );
    }
    let summary = match state.daemon.poll_triggers_once("api").await {
        Ok(summary) => summary,
        Err(err) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "trigger_poll_failed",
                err,
            );
        }
    };
    let triggers = match build_triggers_status_json(&state) {
        Ok(value) => value,
        Err(failure) => return failure_response(failure),
    };
    let response = json!({
        "schema_version": API_SCHEMA_VERSION,
        "generated_at": (state.daemon.clock)(),
        "status": summary.status,
        "polled_at": summary.polled_at,
        "sources_polled": summary.sources_polled,
        "events": summary.events,
        "enqueued": summary.enqueued,
        "duplicate": summary.duplicate,
        "queue_len": summary.queue_len,
        "seen_count": summary.seen_count,
        "audit_len": summary.audit_len,
        "dropped_overflow": summary.dropped_overflow,
        "observed_count": summary.observed_count,
        "dispatched": summary.dispatched,
        "succeeded": summary.succeeded,
        "failed": summary.failed,
        "triggers": triggers,
    });
    respond_json(StatusCode::OK, &response, MAX_TRIGGERS_RESPONSE_BYTES)
}

fn handle_settings<P: LlmProvider + 'static>(state: &ApiState<P>) -> Result<Response, ApiFailure> {
    let config = &state.daemon.config;
    let engine = &config.engine_config;
    let retention = &config.retention_policy;
    let notifications = &config.notifications;
    let (active_driver, active_model, active_reason) = state.daemon.active_driver_snapshot();
    let response = SettingsResponse {
        schema_version: API_SCHEMA_VERSION,
        generated_at: (state.daemon.clock)(),
        driver: SettingsDriverJson {
            active: safe_setting_label(active_driver.as_deref(), MAX_PLANNING_LABEL_BYTES),
            model: safe_setting_label(active_model.as_deref(), MAX_PLANNING_LABEL_BYTES),
            reason: safe_setting_label(active_reason.as_deref(), MAX_PLANNING_LABEL_BYTES),
        },
        engine: SettingsEngineJson {
            context_token_budget: engine.context_token_budget,
            max_steps: engine.max_steps,
            max_tool_calls: engine.max_tool_calls,
            max_turn_secs: engine.max_turn_secs,
            max_network_calls: engine.max_network_calls,
            max_retries: engine.max_retries,
            history_max_chars: engine.history_max_chars,
            history_keep_recent_turns: engine.history_keep_recent_turns,
            max_vault_entries: engine.max_vault_entries,
            max_vault_bytes: engine.max_vault_bytes,
            max_archived_turns: engine.max_archived_turns,
            max_archived_bytes: engine.max_archived_bytes,
        },
        session_limits: SessionLimitsJson {
            max_turns_per_day: config.session_limits.max_turns_per_day,
            max_tokens_per_day: config.session_limits.max_tokens_per_day,
        },
        task_limits: TaskLimitsJson {
            max_runs_per_day: config.task_limits.max_runs_per_day,
            max_tokens_per_day: config.task_limits.max_tokens_per_day,
            max_tokens_per_task: config.task_limits.max_tokens_per_task,
        },
        api: SettingsApiJson {
            bind: config.api_bind.to_string(),
            public_url_configured: config.api_public_url.is_some(),
            max_active_turns: config.api_max_active_turns,
            max_task_processes: config.api_max_task_processes,
            event_queue_capacity: config.api_event_queue_capacity,
        },
        notifications: SettingsNotificationsJson {
            enabled: !notifications.is_disabled(),
            telegram_configured: notifications.telegram.is_some(),
            discord_configured: notifications.discord.is_some(),
            timeout_secs: notifications.timeout.as_secs(),
        },
        timeouts: SettingsTimeoutsJson {
            shutdown_grace_secs: config.shutdown_grace.as_secs(),
            api_task_timeout_secs: config.api_task_timeout.as_secs(),
            sse_keepalive_secs: config.api_sse_keepalive.as_secs(),
            notification_timeout_secs: notifications.timeout.as_secs(),
            tool_approval_timeout_secs: config
                .approval_timeout
                .map_or(0, |timeout| timeout.as_secs()),
        },
        retention: SettingsRetentionJson {
            max_sessions: retention.max_sessions,
            max_archived_turns_per_session: retention.max_archived_turns_per_session,
            max_archived_bytes_per_session: retention.max_archived_bytes_per_session,
            max_turn_metrics_per_session: retention.max_turn_metrics_per_session,
            max_turn_metrics_bytes_per_session: retention.max_turn_metrics_bytes_per_session,
            max_audit_events: retention.max_audit_events,
            max_audit_bytes: retention.max_audit_bytes,
        },
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_SETTINGS_RESPONSE_BYTES,
    ))
}

async fn handle_approvals<P: LlmProvider + 'static>(
    state: &ApiState<P>,
) -> Result<Response, ApiFailure> {
    let generated_at = (state.daemon.clock)();
    let approvals = state.daemon.approvals.list().await;
    let response = ApprovalsResponse {
        schema_version: API_SCHEMA_VERSION,
        generated_at,
        max_pending: state.daemon.approvals.max_pending(),
        timeout_secs: state.daemon.approvals.timeout_secs(),
        approvals,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_APPROVALS_RESPONSE_BYTES,
    ))
}

async fn require_paired_session_cookie_for<P: LlmProvider>(
    state: &ApiState<P>,
    headers: &HeaderMap,
    message: &'static str,
) -> Result<String, Response> {
    let Some(token) = session_cookie_token(headers) else {
        return Err(unauthorized_response(message));
    };
    let now = (state.daemon.clock)();
    match validate_persisted_session(state, token, now).await {
        Some(session_id) => Ok(session_id),
        None => Err(unauthorized_response(message)),
    }
}

async fn require_paired_session_cookie<P: LlmProvider>(
    state: &ApiState<P>,
    headers: &HeaderMap,
) -> Result<String, Response> {
    require_paired_session_cookie_for(
        state,
        headers,
        "a paired panel session cookie is required for approval decisions",
    )
    .await
}

async fn require_paired_browser_cookie<P: LlmProvider>(
    state: &ApiState<P>,
    headers: &HeaderMap,
) -> Result<String, Response> {
    require_paired_session_cookie_for(
        state,
        headers,
        "a paired panel session cookie is required for human browser controls",
    )
    .await
}

async fn handle_post_approval_decision<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_id: &str,
    approve: bool,
) -> Response {
    if let Err(response) = origin_prelude(&state, &request) {
        return response;
    }
    let panel_session_id = if is_local_ipc(request.extensions()) {
        "local-ipc".to_string()
    } else {
        match require_paired_session_cookie(&state, request.headers()).await {
            Ok(session_id) => session_id,
            Err(response) => return response,
        }
    };
    if let Err(failure) = read_json_body(request).await {
        return failure_response(failure);
    }
    let id = match decode_segment(raw_id) {
        Ok(id) => id,
        Err(failure) => return failure_response(failure),
    };
    if id.is_empty()
        || id.len() > MAX_APPROVAL_ID_BYTES
        || !id.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return failure_response(ApprovalResolveError::NotFound.into_response());
    }
    match state
        .daemon
        .approvals
        .resolve(&id, approve, "panel", Some(panel_session_id))
        .await
    {
        Ok(resolved) => respond_json(
            StatusCode::OK,
            &json!({
                "ok": true,
                "id": resolved.approval.id,
                "session_id": resolved.approval.session_id,
                "tool_name": resolved.approval.tool_name,
                "decision": resolved.resolution.decision.as_str(),
                "resolved_at": resolved.resolution.resolved_at,
            }),
            MAX_WRITE_RESPONSE_BYTES,
        ),
        Err(error) => failure_response(error.into_response()),
    }
}

impl ApprovalResolveError {
    fn into_response(self) -> ApiFailure {
        match self {
            Self::NotFound => ApiFailure::new(
                StatusCode::NOT_FOUND,
                "approval_not_found",
                "unknown approval request",
            ),
            Self::AlreadyResolved => ApiFailure::new(
                StatusCode::CONFLICT,
                "approval_already_resolved",
                "approval request was already resolved or expired",
            ),
            Self::Expired => ApiFailure::new(
                StatusCode::CONFLICT,
                "approval_expired",
                "approval request has expired",
            ),
        }
    }
}

async fn browser_actor<P: LlmProvider>(state: &ApiState<P>, headers: &HeaderMap) -> &'static str {
    let Some(token) = session_cookie_token(headers) else {
        return "api";
    };
    let now = (state.daemon.clock)();
    if validate_persisted_session(state, token, now)
        .await
        .is_some()
    {
        "panel"
    } else {
        "api"
    }
}

fn browser_failure(error: BrowserError) -> ApiFailure {
    let status = match error.code() {
        "browser_session_not_found" | "browser_tab_not_found" => StatusCode::NOT_FOUND,
        "browser_session_exists"
        | "browser_human_takeover_active"
        | "browser_human_takeover_required"
        | "browser_tab_limit_reached" => StatusCode::CONFLICT,
        "browser_tab_permission_required" | "browser_network_denied" => StatusCode::FORBIDDEN,
        "too_many_browser_sessions" => StatusCode::TOO_MANY_REQUESTS,
        "browser_profile_error"
        | "browser_backend_unavailable"
        | "internal_error"
        | "browser_internal_error" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    };
    ApiFailure::new(status, error.code(), error.message())
}

fn handle_browser_sessions<P: LlmProvider>(state: &ApiState<P>) -> Result<Response, ApiFailure> {
    let generated_at = (state.daemon.clock)();
    let sessions = state.daemon.browsers.list();
    Ok(respond_json(
        StatusCode::OK,
        &json!({
            "schema_version": API_SCHEMA_VERSION,
            "generated_at": generated_at,
            "sessions": sessions,
        }),
        MAX_BROWSER_RESPONSE_BYTES,
    ))
}

fn handle_browser_session<P: LlmProvider>(
    state: &ApiState<P>,
    agent: &str,
) -> Result<Response, ApiFailure> {
    let generated_at = (state.daemon.clock)();
    match state.daemon.browsers.get(agent) {
        Ok(session) => Ok(respond_json(
            StatusCode::OK,
            &json!({
                "schema_version": API_SCHEMA_VERSION,
                "generated_at": generated_at,
                "session": session,
            }),
            MAX_BROWSER_RESPONSE_BYTES,
        )),
        Err(error) => Err(browser_failure(error)),
    }
}

async fn handle_post_browser_session<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let actor = browser_actor(&state, request.headers()).await;
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let Some(raw_agent) = body.get("agent").and_then(Value::as_str) else {
        return failure_response(ApiFailure::bad_request(
            "invalid_request",
            "expected string field 'agent'",
        ));
    };
    let agent = match validate_agent_name(raw_agent) {
        Ok(agent) => agent,
        Err(failure) => return failure_response(failure),
    };
    match state.daemon.browsers.start(actor, &agent).await {
        Ok(session) => respond_json(
            StatusCode::CREATED,
            &json!({
                "schema_version": API_SCHEMA_VERSION,
                "session": session,
            }),
            MAX_BROWSER_RESPONSE_BYTES,
        ),
        Err(error) => failure_response(browser_failure(error)),
    }
}

async fn handle_post_browser_action<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_agent: &str,
    human: bool,
) -> Response {
    let actor = if human {
        if let Err(response) = origin_prelude(&state, &request) {
            return response;
        }
        if !is_local_ipc(request.extensions()) {
            if let Err(response) = require_paired_browser_cookie(&state, request.headers()).await {
                return response;
            }
        }
        "panel"
    } else {
        if let Err(response) = write_prelude(
            &state,
            request.headers(),
            request.uri().query(),
            is_local_ipc(request.extensions()),
        )
        .await
        {
            return response;
        }
        browser_actor(&state, request.headers()).await
    };
    let agent = match decode_agent_name(raw_agent) {
        Ok(agent) => agent,
        Err(failure) => return failure_response(failure),
    };
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let input: BrowserActionInput = match serde_json::from_value(body) {
        Ok(input) => input,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_browser_action",
                "expected a browser action JSON object",
            ))
        }
    };
    let result = if human {
        state
            .daemon
            .browsers
            .human_action(actor, &agent, input)
            .await
    } else {
        state
            .daemon
            .browsers
            .agent_action(actor, &agent, input)
            .await
    };
    match result {
        Ok(result) => respond_json(
            StatusCode::OK,
            &json!({
                "schema_version": API_SCHEMA_VERSION,
                "ok": true,
                "action": result.action,
                "tab_id": result.tab_id,
                "session": result.view,
            }),
            MAX_BROWSER_RESPONSE_BYTES,
        ),
        Err(error) => failure_response(browser_failure(error)),
    }
}

async fn handle_post_browser_takeover<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_agent: &str,
) -> Response {
    if let Err(response) = origin_prelude(&state, &request) {
        return response;
    }
    if !is_local_ipc(request.extensions()) {
        if let Err(response) = require_paired_browser_cookie(&state, request.headers()).await {
            return response;
        }
    }
    let actor = "panel";
    let agent = match decode_agent_name(raw_agent) {
        Ok(agent) => agent,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_json_body(request).await {
        return failure_response(failure);
    }
    match state.daemon.browsers.take_over(actor, &agent).await {
        Ok(session) => respond_json(
            StatusCode::OK,
            &json!({
                "schema_version": API_SCHEMA_VERSION,
                "ok": true,
                "control": session.control,
                "session": session,
            }),
            MAX_BROWSER_RESPONSE_BYTES,
        ),
        Err(error) => failure_response(browser_failure(error)),
    }
}

async fn handle_post_browser_handback<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_agent: &str,
) -> Response {
    if let Err(response) = origin_prelude(&state, &request) {
        return response;
    }
    if !is_local_ipc(request.extensions()) {
        if let Err(response) = require_paired_browser_cookie(&state, request.headers()).await {
            return response;
        }
    }
    let actor = "panel";
    let agent = match decode_agent_name(raw_agent) {
        Ok(agent) => agent,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_json_body(request).await {
        return failure_response(failure);
    }
    match state.daemon.browsers.hand_back(actor, &agent).await {
        Ok(session) => respond_json(
            StatusCode::OK,
            &json!({
                "schema_version": API_SCHEMA_VERSION,
                "ok": true,
                "control": session.control,
                "session": session,
            }),
            MAX_BROWSER_RESPONSE_BYTES,
        ),
        Err(error) => failure_response(browser_failure(error)),
    }
}

async fn handle_post_browser_teardown<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_agent: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let actor = browser_actor(&state, request.headers()).await;
    let agent = match decode_agent_name(raw_agent) {
        Ok(agent) => agent,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_json_body(request).await {
        return failure_response(failure);
    }
    match state.daemon.browsers.teardown(actor, &agent).await {
        Ok(outcome) => respond_json(
            StatusCode::OK,
            &json!({
                "schema_version": API_SCHEMA_VERSION,
                "ok": true,
                "agent": outcome.agent,
                "profile_removed": outcome.profile_removed,
            }),
            MAX_WRITE_RESPONSE_BYTES,
        ),
        Err(error) => failure_response(browser_failure(error)),
    }
}

async fn handle_post_browser_tab_permission<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_agent: &str,
    raw_tab: &str,
) -> Response {
    if let Err(response) = origin_prelude(&state, &request) {
        return response;
    }
    if !is_local_ipc(request.extensions()) {
        if let Err(response) = require_paired_browser_cookie(&state, request.headers()).await {
            return response;
        }
    }
    let actor = "panel";
    let agent = match decode_agent_name(raw_agent) {
        Ok(agent) => agent,
        Err(failure) => return failure_response(failure),
    };
    let tab_id = match decode_segment(raw_tab) {
        Ok(tab_id) => tab_id,
        Err(failure) => return failure_response(failure),
    };
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let granted = match body.get("granted") {
        Some(Value::Bool(granted)) => *granted,
        _ => {
            return failure_response(ApiFailure::bad_request(
                "invalid_request",
                "'granted' must be a boolean",
            ))
        }
    };
    match state
        .daemon
        .browsers
        .set_tab_permission(actor, &agent, &tab_id, granted)
        .await
    {
        Ok(session) => respond_json(
            StatusCode::OK,
            &json!({
                "schema_version": API_SCHEMA_VERSION,
                "ok": true,
                "tab_id": tab_id,
                "granted": granted,
                "session": session,
            }),
            MAX_BROWSER_RESPONSE_BYTES,
        ),
        Err(error) => failure_response(browser_failure(error)),
    }
}

fn handle_browser_stream<P: LlmProvider>(
    state: &ApiState<P>,
    agent: &str,
) -> Result<Response, ApiFailure> {
    if let Err(error) = state.daemon.browsers.get(agent) {
        return Err(browser_failure(error));
    }
    let receiver = state.events.subscribe();
    let stream = browser_sse_stream(
        receiver,
        state.shutdown.clone(),
        state.keepalive,
        agent.to_string(),
    );
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(response)
}

fn handle_permissions<P: LlmProvider>(state: &ApiState<P>) -> Result<Response, ApiFailure> {
    let rules = crate::daemon::load_permission_rules(&state.daemon.config.permissions_path)
        .map_err(|_| permissions_failure("permissions_read_failed"))?;
    let response = PermissionsResponse {
        exists: rules.is_some(),
        rules: rules.unwrap_or_default(),
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_WRITE_RESPONSE_BYTES,
    ))
}

async fn handle_put_permissions<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let Ok(serialized) = serde_json::to_string(&body) else {
        return failure_response(ApiFailure::bad_request(
            "invalid_permissions",
            "permission rules must be a JSON object",
        ));
    };
    let rules = match PermissionRulesConfig::from_json(&serialized) {
        Ok(rules) => rules,
        Err(_) => {
            return failure_response(ApiFailure::bad_request(
                "invalid_permissions",
                "expected allow/deny arrays of {tool, optional prefix} rules",
            ))
        }
    };
    if write_permission_rules(&state.daemon.config.permissions_path, &rules).is_err() {
        return failure_response(permissions_failure("permissions_write_failed"));
    }
    respond_json(
        StatusCode::OK,
        &PermissionsResponse {
            exists: true,
            rules,
        },
        MAX_WRITE_RESPONSE_BYTES,
    )
}

fn write_permission_rules(path: &Path, rules: &PermissionRulesConfig) -> Result<(), ()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|_| ())?;
    }
    let content = serde_json::to_vec_pretty(rules).map_err(|_| ())?;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, content).map_err(|_| ())?;
    fs::rename(&tmp, path).map_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

fn permissions_failure(event: &'static str) -> ApiFailure {
    log_event("error", event, json!({"kind": "permissions_error"}));
    ApiFailure::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal_error",
        "could not access permission rules",
    )
}

const DRIVER_CATALOG: [(&str, &str, &str); 4] = [
    ("claude", "Claude Max", "claude"),
    ("codex", "ChatGPT (Codex)", "codex"),
    ("agy", "Gemini (agy)", "agy"),
    ("opencode", "opencode Go", "opencode"),
];

fn executable_on_path(name: &str) -> bool {
    tacet_drivers::executable_on_path(name)
}

const MAX_MODEL_NAME_BYTES: usize = 128;

fn put_only_response() -> Response {
    let mut response = error_response(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "only PUT is allowed on this route",
    );
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("PUT"));
    response
}

fn validate_model_override(raw: Option<&Value>) -> Result<Option<String>, ApiFailure> {
    let Some(value) = raw else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(text) = value.as_str() else {
        return Err(ApiFailure::bad_request(
            "invalid_model",
            "model must be a string or null",
        ));
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_MODEL_NAME_BYTES {
        return Err(ApiFailure::bad_request(
            "invalid_model",
            format!("model must not exceed {MAX_MODEL_NAME_BYTES} bytes"),
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/' | b'@'))
    {
        return Err(ApiFailure::bad_request(
            "invalid_model",
            "model contains unsupported characters",
        ));
    }
    Ok(Some(trimmed.to_string()))
}

async fn handle_put_settings_driver<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let Some(object) = body.as_object() else {
        return failure_response(ApiFailure::bad_request(
            "invalid_driver",
            "expected a JSON object with a driver field",
        ));
    };
    let Some(raw_driver) = object.get("driver").and_then(Value::as_str) else {
        return failure_response(ApiFailure::bad_request(
            "invalid_driver",
            "driver is required and must be a string",
        ));
    };
    let normalized = raw_driver.trim().to_ascii_lowercase();
    let Some(kind) = parse_driver_kind(&normalized) else {
        return failure_response(ApiFailure::bad_request(
            "invalid_driver",
            "unsupported driver; expected one of: claude, codex, agy, opencode, api",
        ));
    };
    let model = match validate_model_override(object.get("model")) {
        Ok(model) => model,
        Err(failure) => return failure_response(failure),
    };
    let config_guard = state.driver_config_lock.lock().await;
    let config_path = &state.daemon.config.drivers_config_path;
    let mut candidate = if config_path.exists() {
        match tacet_drivers::DriversConfig::load(config_path) {
            Ok(config) => config,
            Err(_) => {
                log_event(
                    "error",
                    "driver_config_write_failed",
                    json!({"kind": "io_error"}),
                );
                return failure_response(ApiFailure::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "driver_persist_failed",
                    "could not persist driver selection",
                ));
            }
        }
    } else {
        tacet_drivers::DriversConfig::default()
    };
    candidate.select_driver(kind, model.clone());
    let effective_model = model
        .clone()
        .or_else(|| candidate.default_model_for(kind).map(str::to_string));
    let selected_profile = match candidate
        .profiles
        .get(tacet_drivers::SETTINGS_SELECTED_PROFILE_NAME)
    {
        Some(profile) => profile.clone(),
        None => {
            return failure_response(ApiFailure::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "driver_switch_failed",
                "could not resolve the selected driver",
            ))
        }
    };

    let (current_active, current_model, current_reason) = state.daemon.active_driver_snapshot();
    let env_overridden =
        current_reason.as_deref() == Some(DriverSelectionReason::EnvOverride.as_str());
    let mut pending_switch = None;
    if !env_overridden && state.daemon.driver_switching_enabled {
        let driver_config = match profile_driver_config(&selected_profile, effective_model.clone())
        {
            Ok(config) => config,
            Err(_) => {
                log_event(
                    "error",
                    "driver_switch_failed",
                    json!({"kind": "driver_error"}),
                );
                return failure_response(ApiFailure::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "driver_switch_failed",
                    "could not switch the active driver",
                ));
            }
        };
        let built = match build_driver_provider(
            driver_kind_name(kind),
            &driver_config,
            selected_profile.transport,
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
            state.daemon.driver_state.clone(),
            state.daemon.driver_permission_gate.clone(),
        ) {
            Ok(built) => built,
            Err(_) => {
                log_event(
                    "error",
                    "driver_switch_failed",
                    json!({"kind": "driver_error"}),
                );
                return failure_response(ApiFailure::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "driver_switch_failed",
                    "could not switch the active driver",
                ));
            }
        };
        pending_switch = Some((driver_config.kind, built));
    }

    if candidate.save(config_path).is_err() {
        log_event(
            "error",
            "driver_config_write_failed",
            json!({"kind": "io_error"}),
        );
        return failure_response(ApiFailure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "driver_persist_failed",
            "could not persist driver selection",
        ));
    }
    let (response_active, response_model, response_reason, summary) = if env_overridden {
        let summary = match effective_model.as_deref() {
            Some(model) => format!(
                "preferred driver saved as {normalized} (model: {model}), active driver remains overridden by environment"
            ),
            None => format!(
                "preferred driver saved as {normalized}, active driver remains overridden by environment"
            ),
        };
        (
            current_active.unwrap_or_else(|| normalized.clone()),
            current_model,
            DriverSelectionReason::EnvOverride.as_str().to_string(),
            summary,
        )
    } else {
        if let Some((switched_kind, built)) = pending_switch {
            *state
                .daemon
                .dynamic_provider
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(built.provider);
            state.daemon.driver_state.set_active(
                driver_kind_name(switched_kind),
                switched_kind,
                built.transport,
            );
        }
        let reason = DriverSelectionReason::SettingsSelection
            .as_str()
            .to_string();
        state.daemon.set_active_driver(
            normalized.clone(),
            effective_model.clone(),
            Some(reason.clone()),
        );
        let summary = match effective_model.as_deref() {
            Some(model) => format!("active driver updated to {normalized} (model: {model})"),
            None => format!("active driver updated to {normalized}"),
        };
        (normalized.clone(), effective_model.clone(), reason, summary)
    };
    drop(config_guard);
    state
        .daemon
        .audit("api", "settings.driver.updated", "ok", None, None, &summary)
        .await;
    respond_json(
        StatusCode::OK,
        &json!({
            "schema_version": API_SCHEMA_VERSION,
            "driver": {
                "active": response_active,
                "model": response_model,
                "reason": response_reason,
            },
            "restart_required": false,
        }),
        MAX_SETTINGS_RESPONSE_BYTES,
    )
}

async fn handle_put_settings_driver_default_model<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_kind: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let normalized = raw_kind.trim().to_ascii_lowercase();
    let Some(kind) = parse_driver_kind(&normalized) else {
        return failure_response(ApiFailure::bad_request(
            "invalid_driver",
            "unsupported driver; expected one of: claude, codex, agy, opencode, api",
        ));
    };
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let Some(object) = body.as_object() else {
        return failure_response(ApiFailure::bad_request(
            "invalid_model",
            "expected a JSON object with a model field",
        ));
    };
    let model = match validate_model_override(object.get("model")) {
        Ok(model) => model,
        Err(failure) => return failure_response(failure),
    };
    let config_guard = state.driver_config_lock.lock().await;
    let config_path = &state.daemon.config.drivers_config_path;
    let mut candidate = if config_path.exists() {
        match tacet_drivers::DriversConfig::load(config_path) {
            Ok(config) => config,
            Err(_) => {
                log_event(
                    "error",
                    "driver_config_write_failed",
                    json!({"kind": "io_error"}),
                );
                return failure_response(ApiFailure::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "driver_persist_failed",
                    "could not persist driver selection",
                ));
            }
        }
    } else {
        tacet_drivers::DriversConfig::default()
    };
    candidate.set_default_model(kind, model.clone());
    let (active_driver, _, active_reason) = state.daemon.active_driver_snapshot();
    let is_active = match active_driver.as_deref() {
        Some(name) => candidate
            .profiles
            .get(name)
            .map(|profile| profile.kind == kind)
            .unwrap_or_else(|| parse_driver_kind(name) == Some(kind)),
        None => false,
    };
    let settings_selection = matches!(
        active_reason.as_deref(),
        Some("settings_selection" | "saved_selection")
    );
    let active_profile_name = if is_active {
        if settings_selection {
            candidate
                .active
                .as_deref()
                .filter(|name| {
                    candidate
                        .profiles
                        .get(*name)
                        .map(|profile| profile.kind == kind)
                        .unwrap_or(false)
                })
                .map(str::to_string)
                .or_else(|| {
                    candidate
                        .profiles
                        .get(tacet_drivers::SETTINGS_SELECTED_PROFILE_NAME)
                        .filter(|profile| profile.kind == kind)
                        .map(|_| tacet_drivers::SETTINGS_SELECTED_PROFILE_NAME.to_string())
                })
        } else {
            active_driver
                .as_deref()
                .filter(|name| {
                    candidate
                        .profiles
                        .get(*name)
                        .map(|profile| profile.kind == kind)
                        .unwrap_or(false)
                })
                .map(str::to_string)
        }
    } else {
        None
    };
    if let Some(name) = &active_profile_name {
        if name == tacet_drivers::SETTINGS_SELECTED_PROFILE_NAME {
            if let Some(profile) = candidate.profiles.get_mut(name) {
                profile.model = None;
            }
        }
    }
    // Resolution precedence is explicit named-profile model > provider default
    // > CLI automatic. Only the Settings-managed reserved profile has its model
    // cleared above; a user-managed profile keeps its explicit model.
    let preserved_profile_model = if is_active {
        active_profile_name
            .as_deref()
            .filter(|name| *name != tacet_drivers::SETTINGS_SELECTED_PROFILE_NAME)
            .and_then(|name| candidate.profiles.get(name))
            .and_then(|profile| profile.model.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    } else {
        None
    };
    let effective_active_model = preserved_profile_model.clone().or_else(|| model.clone());
    let mut pending_switch = None;
    if is_active && state.daemon.driver_switching_enabled {
        let profile = active_profile_name
            .as_ref()
            .and_then(|name| candidate.profiles.get(name))
            .cloned()
            .unwrap_or_else(|| tacet_drivers::DriverProfile {
                kind,
                executable: None,
                model: None,
                extra_args: Vec::new(),
                env: std::collections::BTreeMap::new(),
                transport: tacet_drivers::DriverTransport::Auto,
            });
        let model_override = if preserved_profile_model.is_some() {
            None
        } else {
            model.clone()
        };
        let driver_config = match profile_driver_config(&profile, model_override) {
            Ok(config) => config,
            Err(_) => {
                log_event(
                    "error",
                    "driver_switch_failed",
                    json!({"kind": "driver_error"}),
                );
                return failure_response(ApiFailure::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "driver_switch_failed",
                    "could not switch the active driver",
                ));
            }
        };
        let built = match build_driver_provider(
            driver_kind_name(kind),
            &driver_config,
            profile.transport,
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
            state.daemon.driver_state.clone(),
            state.daemon.driver_permission_gate.clone(),
        ) {
            Ok(built) => built,
            Err(_) => {
                log_event(
                    "error",
                    "driver_switch_failed",
                    json!({"kind": "driver_error"}),
                );
                return failure_response(ApiFailure::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "driver_switch_failed",
                    "could not switch the active driver",
                ));
            }
        };
        pending_switch = Some((driver_config.kind, built));
    }
    if candidate.save(config_path).is_err() {
        log_event(
            "error",
            "driver_config_write_failed",
            json!({"kind": "io_error"}),
        );
        return failure_response(ApiFailure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "driver_persist_failed",
            "could not persist driver selection",
        ));
    }
    if let Some((switched_kind, built)) = pending_switch {
        *state
            .daemon
            .dynamic_provider
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(built.provider);
        state.daemon.driver_state.set_active(
            driver_kind_name(switched_kind),
            switched_kind,
            built.transport,
        );
    }
    if is_active {
        let display_name = active_profile_name
            .as_deref()
            .filter(|name| *name != tacet_drivers::SETTINGS_SELECTED_PROFILE_NAME)
            .map(str::to_string)
            .unwrap_or_else(|| driver_kind_name(kind).to_string());
        state
            .daemon
            .set_active_driver(display_name, effective_active_model, active_reason);
    }
    drop(config_guard);
    let summary = match model.as_deref() {
        Some(model) => format!(
            "default model updated for {} (model: {model})",
            driver_kind_name(kind)
        ),
        None => format!(
            "default model cleared for {} (automatic)",
            driver_kind_name(kind)
        ),
    };
    state
        .daemon
        .audit(
            "api",
            "settings.driver_default_model.updated",
            "ok",
            None,
            None,
            &summary,
        )
        .await;
    respond_json(
        StatusCode::OK,
        &json!({
            "schema_version": API_SCHEMA_VERSION,
            "driver": driver_kind_name(kind),
            "default_model": model,
            "restart_required": false,
        }),
        MAX_SETTINGS_RESPONSE_BYTES,
    )
}

fn transport_label(transport: tacet_drivers::DriverTransport) -> &'static str {
    match transport {
        tacet_drivers::DriverTransport::Auto => "auto",
        tacet_drivers::DriverTransport::Acp => "acp",
        tacet_drivers::DriverTransport::Cli => "cli",
    }
}

const MAX_DRIVER_MODELS: usize = 32;

async fn models_for_driver<P: LlmProvider + 'static>(
    state: &ApiState<P>,
    kind: tacet_drivers::DriverKind,
    kind_name: &str,
    binary: &str,
    detected: bool,
) -> (Vec<String>, &'static str) {
    let fallback = tacet_drivers::fallback_models_owned(kind);
    if !detected || kind == tacet_drivers::DriverKind::Api {
        return (fallback, "fallback");
    }
    let cached = {
        let cache = state
            .model_catalog
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.fresh(kind_name)
    };
    if let Some(models) = cached {
        return match models {
            Some(models) if !models.is_empty() => (models, "detected"),
            _ => (fallback, "fallback"),
        };
    }
    // Coalesce concurrent cold-cache probes per driver kind so a burst of
    // unauthenticated GET /v1/drivers requests spawns at most one CLI probe.
    let probe_lock = {
        let mut locks = state
            .model_probe_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            locks
                .entry(kind_name.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    };
    let _probe_guard = probe_lock.lock().await;
    let cached = {
        let cache = state
            .model_catalog
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.fresh(kind_name)
    };
    if let Some(models) = cached {
        return match models {
            Some(models) if !models.is_empty() => (models, "detected"),
            _ => (fallback, "fallback"),
        };
    }
    let sandbox = match sandbox_config_for(kind) {
        Ok(sandbox) => sandbox,
        Err(_) => return (fallback, "fallback"),
    };
    let discovered = tacet_drivers::discover_models(kind, binary, sandbox.as_ref())
        .await
        .map(|mut models| {
            models.truncate(MAX_DRIVER_MODELS);
            models
        })
        .filter(|models| !models.is_empty());
    {
        let mut cache = state
            .model_catalog
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.store(kind_name.to_string(), discovered.clone());
    }
    match discovered {
        Some(models) => (models, "detected"),
        None => (fallback, "fallback"),
    }
}

async fn handle_drivers<P: LlmProvider + 'static>(
    state: &ApiState<P>,
) -> Result<Response, ApiFailure> {
    let (active_driver, _, _) = state.daemon.active_driver_snapshot();
    let drivers_config =
        tacet_drivers::DriversConfig::load(&state.daemon.config.drivers_config_path)
            .unwrap_or_default();
    let quota_json = |status: &str, resets_at: Option<&str>, message: Option<&str>| {
        json!({
            "status": status,
            "remaining_percent": null,
            "resets_at": resets_at,
            "message": message,
        })
    };
    let model_catalog = join_all(DRIVER_CATALOG.iter().map(|(kind, _, binary)| {
        let kind = *kind;
        let binary = *binary;
        let driver_kind = parse_driver_kind(kind).unwrap_or(tacet_drivers::DriverKind::Api);
        let detected = executable_on_path(binary);
        async move {
            let models = models_for_driver(state, driver_kind, kind, binary, detected).await;
            (detected, models)
        }
    }))
    .await;
    let mut drivers: Vec<Value> = Vec::with_capacity(DRIVER_CATALOG.len() + 1);
    for ((kind, label, binary), (detected, (models, models_source))) in
        DRIVER_CATALOG.iter().zip(model_catalog)
    {
        let kind = *kind;
        let label = *label;
        let binary = *binary;
        let driver_kind = parse_driver_kind(kind).unwrap_or(tacet_drivers::DriverKind::Api);
        let snap = state.daemon.driver_state.status_for_kind(driver_kind);
        let quota = match snap.quota {
            Some(tacet_drivers::DriverQuotaStatus::Available) => {
                quota_json("available", None, None)
            }
            Some(tacet_drivers::DriverQuotaStatus::Exhausted { reset_at, message }) => {
                quota_json("exhausted", reset_at.as_deref(), Some(message.as_str()))
            }
            None => quota_json("unknown", None, None),
        };
        let default_model = drivers_config
            .default_model_for(driver_kind)
            .map(str::to_string);
        drivers.push(json!({
            "kind": kind,
            "label": label,
            "binary": binary,
            "detected": detected,
            "configured": snap.configured || active_driver.as_deref() == Some(kind),
            "active": snap.active || active_driver.as_deref() == Some(kind),
            "transport": snap.transport.map(transport_label),
            "quota": quota,
            "models": models,
            "models_source": models_source,
            "default_model": default_model,
        }));
    }
    let api_snap = state
        .daemon
        .driver_state
        .status_for_kind(tacet_drivers::DriverKind::Api);
    drivers.push(json!({
        "kind": "api",
        "label": "API key (optional)",
        "detected": false,
        "configured": api_snap.configured || active_driver.as_deref() == Some("api"),
        "active": api_snap.active || active_driver.as_deref() == Some("api"),
        "transport": null,
        "quota": quota_json("not_applicable", None, None),
        "models": tacet_drivers::fallback_models_owned(tacet_drivers::DriverKind::Api),
        "models_source": "fallback",
        "default_model": drivers_config
            .default_model_for(tacet_drivers::DriverKind::Api)
            .map(str::to_string),
    }));
    Ok(respond_json(
        StatusCode::OK,
        &json!({"drivers": drivers}),
        MAX_DRIVERS_RESPONSE_BYTES,
    ))
}

fn profile_failure(error: ProfileError) -> ApiFailure {
    match error {
        ProfileError::NotFound => ApiFailure::new(
            StatusCode::NOT_FOUND,
            "agent_not_found",
            "unknown agent profile",
        ),
        ProfileError::Conflict => ApiFailure::new(
            StatusCode::CONFLICT,
            "agent_exists",
            "agent profile already exists",
        ),
        ProfileError::Limit => ApiFailure::bad_request(
            "agent_limit_reached",
            "too many agent profiles are configured",
        ),
        ProfileError::TooLarge => ApiFailure::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "agent_profile_too_large",
            "agent profile exceeds the 8 KiB file limit",
        ),
        ProfileError::Invalid(message) => ApiFailure::bad_request("invalid_agent_profile", message),
        ProfileError::Io => ApiFailure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "agent_profile_write_failed",
            "could not persist agent profile",
        ),
    }
}

fn route_agent_name(raw: &str) -> Result<String, ApiFailure> {
    decode_segment(raw).and_then(|decoded| {
        if decoded.len() > MAX_AGENT_NAME_BYTES {
            return Err(ApiFailure::bad_request(
                "invalid_agent",
                "agent name is too long",
            ));
        }
        normalize_agent_name(&decoded).map_err(|message| {
            ApiFailure::bad_request("invalid_agent", format!("invalid agent name: {message}"))
        })
    })
}

fn parse_agent_profile(body: Value, forced_name: Option<&str>) -> Result<AgentProfile, ApiFailure> {
    let mut object = match body {
        Value::Object(map) => map,
        _ => {
            return Err(ApiFailure::bad_request(
                "invalid_agent_profile",
                "agent profile must be a JSON object",
            ))
        }
    };
    if let Some(name) = forced_name {
        match object.get("name").and_then(Value::as_str) {
            Some(existing) if existing != name => {
                return Err(ApiFailure::bad_request(
                    "invalid_agent",
                    "profile name must match the route name",
                ))
            }
            Some(_) => {}
            None => {
                object.insert("name".to_string(), json!(name));
            }
        }
    }
    let profile: AgentProfile = serde_json::from_value(Value::Object(object)).map_err(|error| {
        ApiFailure::bad_request(
            "invalid_agent_profile",
            format!("invalid agent profile: {error}"),
        )
    })?;
    profile
        .validate()
        .map_err(|error| ApiFailure::bad_request("invalid_agent_profile", error.to_string()))?;
    Ok(profile)
}

fn handle_agents_list<P: LlmProvider>(state: &ApiState<P>) -> Result<Response, ApiFailure> {
    let agents: Vec<AgentProfile> = list_profiles(&state.daemon.config.agents_dir)
        .into_iter()
        .map(AgentProfile::with_resolved_avatar)
        .collect();
    respond_agent_json(
        StatusCode::OK,
        &AgentsResponse {
            schema_version: API_SCHEMA_VERSION,
            agents,
        },
    )
}

fn handle_agent_presets() -> Result<Response, ApiFailure> {
    respond_agent_json(
        StatusCode::OK,
        &AgentPresetsResponse {
            schema_version: API_SCHEMA_VERSION,
            presets: agent_presets(),
        },
    )
}

fn handle_agent_detail<P: LlmProvider>(
    state: &ApiState<P>,
    raw_name: &str,
) -> Result<Response, ApiFailure> {
    let name = normalize_agent_name(raw_name)
        .map_err(|message| ApiFailure::bad_request("invalid_agent", message))?;
    let profile = get_profile(&state.daemon.config.agents_dir, &name)
        .map_err(profile_failure)?
        .ok_or_else(|| profile_failure(ProfileError::NotFound))?
        .with_resolved_avatar();
    respond_agent_json(
        StatusCode::OK,
        &AgentResponse {
            schema_version: API_SCHEMA_VERSION,
            agent: profile,
        },
    )
}

fn respond_agent_json<T: Serialize>(status: StatusCode, value: &T) -> Result<Response, ApiFailure> {
    let bytes = serde_json::to_vec(value).map_err(|_| {
        ApiFailure::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "could not serialize response",
        )
    })?;
    if bytes.len() > MAX_WRITE_RESPONSE_BYTES {
        return Err(response_too_large(MAX_WRITE_RESPONSE_BYTES));
    }
    Ok(json_bytes_response(status, bytes))
}

async fn handle_post_agent<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let profile = match parse_agent_profile(body, None) {
        Ok(profile) => profile,
        Err(failure) => return failure_response(failure),
    };
    let name = profile.name.clone();
    let role = profile.role.as_str();
    let created = match create_profile(&state.daemon.config.agents_dir, profile) {
        Ok(profile) => profile,
        Err(error) => return failure_response(profile_failure(error)),
    };
    state
        .daemon
        .audit(
            "api",
            "agent_create",
            "success",
            None,
            None,
            &format!("name={name} role={role}"),
        )
        .await;
    respond_json(
        StatusCode::CREATED,
        &AgentResponse {
            schema_version: API_SCHEMA_VERSION,
            agent: created.with_resolved_avatar(),
        },
        MAX_WRITE_RESPONSE_BYTES,
    )
}

async fn handle_put_agent<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_name: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let name = match route_agent_name(raw_name) {
        Ok(name) => name,
        Err(failure) => return failure_response(failure),
    };
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(failure) => return failure_response(failure),
    };
    let profile = match parse_agent_profile(body, Some(&name)) {
        Ok(profile) => profile,
        Err(failure) => return failure_response(failure),
    };
    let updated = match update_profile(&state.daemon.config.agents_dir, &name, profile) {
        Ok(profile) => profile,
        Err(error) => return failure_response(profile_failure(error)),
    };
    state
        .daemon
        .audit(
            "api",
            "agent_update",
            "success",
            None,
            None,
            &format!("name={name} role={}", updated.role.as_str()),
        )
        .await;
    respond_json(
        StatusCode::OK,
        &AgentResponse {
            schema_version: API_SCHEMA_VERSION,
            agent: updated.with_resolved_avatar(),
        },
        MAX_WRITE_RESPONSE_BYTES,
    )
}

async fn handle_delete_agent<P: LlmProvider + 'static>(
    state: ApiState<P>,
    request: Request,
    raw_name: &str,
) -> Response {
    if let Err(response) = write_prelude(
        &state,
        request.headers(),
        request.uri().query(),
        is_local_ipc(request.extensions()),
    )
    .await
    {
        return response;
    }
    let name = match route_agent_name(raw_name) {
        Ok(name) => name,
        Err(failure) => return failure_response(failure),
    };
    if let Err(failure) = read_empty_or_json_body(request).await {
        return failure_response(failure);
    }
    if let Err(error) = delete_profile(&state.daemon.config.agents_dir, &name) {
        return failure_response(profile_failure(error));
    }
    state
        .daemon
        .audit(
            "api",
            "agent_delete",
            "success",
            None,
            None,
            &format!("name={name}"),
        )
        .await;
    respond_json(
        StatusCode::OK,
        &json!({"ok": true, "name": name, "deleted": true}),
        MAX_WRITE_RESPONSE_BYTES,
    )
}

fn handle_session_handoffs<P: LlmProvider>(
    state: &ApiState<P>,
    session_id: &str,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    validate_session_id(session_id)?;
    if params.iter().any(|(key, _)| key != "limit") {
        return Err(ApiFailure::bad_request(
            "invalid_query",
            "unsupported query parameter for session handoffs",
        ));
    }
    let limit = parse_limit(params, DEFAULT_HANDOFFS_LIMIT, MAX_HANDOFFS_LIMIT)?;
    let handoffs = {
        let store = lock_store(&state.store);
        if store
            .load_session(session_id)
            .map_err(|_| store_failure("load_session"))?
            .is_none()
        {
            return Err(session_not_found());
        }
        store
            .load_handoffs(session_id, limit)
            .map_err(|_| store_failure("load_handoffs"))?
    };
    let handoffs: Vec<Value> = handoffs
        .into_iter()
        .map(|record| {
            let payload = record.payload;
            json!({
                "id": record.id,
                "session_id": record.session_id,
                "created_at": record.created_at,
                "from_agent": payload.get("from_agent").cloned().unwrap_or_else(|| json!("user")),
                "to_agent": payload.get("to_agent").cloned().unwrap_or_else(|| json!("unknown")),
                "summary": payload.get("summary").cloned().unwrap_or(Value::Null),
                "artifacts": payload.get("artifacts").cloned().unwrap_or_else(|| json!([])),
                "report": payload.get("report").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let response = HandoffsResponse {
        schema_version: API_SCHEMA_VERSION,
        session_id: session_id.to_string(),
        limit,
        handoffs,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_HANDOFFS_RESPONSE_BYTES,
    ))
}

fn handle_sessions<P: LlmProvider>(
    state: &ApiState<P>,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    let limit = parse_limit(params, DEFAULT_SESSIONS_LIMIT, MAX_SESSIONS_LIMIT)?;
    let (before_updated_at, before_id) = parse_sessions_before(params)?;
    let (rows, titles) = {
        let store = lock_store(&state.store);
        let rows = store
            .list_sessions(
                limit.saturating_add(1),
                before_updated_at,
                before_id.as_deref(),
            )
            .map_err(|_| store_failure("list_sessions"))?;
        let titles = rows
            .iter()
            .map(|row| {
                store
                    .get_setting(&session_title_setting_key(&row.id))
                    .ok()
                    .flatten()
            })
            .collect::<Vec<_>>();
        (rows, titles)
    };
    let has_more = rows.len() > limit;
    let mut sessions = Vec::with_capacity(rows.len().min(limit));
    for (row, title) in rows.into_iter().zip(titles).take(limit) {
        sessions.push(SessionJson {
            id: row.id,
            created_at: row.created_at,
            updated_at: row.updated_at,
            message_count: row.message_count,
            archived_count: row.archived_count,
            title,
        });
    }
    let next_before = if has_more {
        sessions
            .last()
            .map(|last| format!("{}:{}", last.updated_at, percent_encode(&last.id)))
    } else {
        None
    };
    let response = SessionsResponse {
        limit,
        next_before,
        sessions,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_LIST_RESPONSE_BYTES,
    ))
}

fn handle_session_detail<P: LlmProvider>(
    state: &ApiState<P>,
    session_id: &str,
) -> Result<Response, ApiFailure> {
    let store = lock_store(&state.store);
    let session = store
        .load_session(session_id)
        .map_err(|_| store_failure("load_session"))?
        .ok_or_else(session_not_found)?;
    let stats = store
        .message_stats(session_id)
        .map_err(|_| store_failure("message_stats"))?;
    if stats.count > MAX_SESSION_DETAIL_MESSAGES as u64
        || stats.bytes > MAX_SESSION_DETAIL_CONTENT_BYTES as u64
    {
        return Err(ApiFailure::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "response_too_large",
            format!(
                "session messages exceed the API detail limits ({} messages, {} content bytes)",
                MAX_SESSION_DETAIL_MESSAGES, MAX_SESSION_DETAIL_CONTENT_BYTES
            ),
        ));
    }
    let title = store
        .get_setting(&session_title_setting_key(&session.id))
        .ok()
        .flatten();
    let members = store
        .get_setting(&session_members_setting_key(&session.id))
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
    let messages = store
        .load_messages(session_id)
        .map_err(|_| store_failure("load_messages"))?;
    drop(store);
    let messages = messages
        .into_iter()
        .map(|message| MessageJson {
            position: message.position,
            role: message.role.as_str().to_string(),
            agent: message
                .agent
                .and_then(|raw| normalize_agent_name(&raw).ok()),
            content: message.content,
            created_at: message.created_at,
        })
        .collect();
    let response = SessionDetailResponse {
        session: session_meta_json(&session, title, members),
        messages,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_SESSION_DETAIL_RESPONSE_BYTES,
    ))
}

fn handle_archive<P: LlmProvider>(
    state: &ApiState<P>,
    session_id: &str,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    let limit = parse_limit(params, DEFAULT_ARCHIVE_LIMIT, MAX_ARCHIVE_LIMIT)?;
    let before = parse_before_u32(params)?;
    let store = lock_store(&state.store);
    if store
        .load_session(session_id)
        .map_err(|_| store_failure("load_session"))?
        .is_none()
    {
        return Err(session_not_found());
    }
    let rows = store
        .load_archived_turns_page(session_id, limit.saturating_add(1), before)
        .map_err(|_| store_failure("load_archived_turns_page"))?;
    drop(store);

    let mut has_more = rows.len() > limit;
    let mut archived_turns = Vec::new();
    let mut used_bytes = 0usize;
    let budget = MAX_ARCHIVE_RESPONSE_BYTES.saturating_sub(256);
    for turn in rows.into_iter().take(limit) {
        let payload_len = serde_json::to_vec(&turn.payload)
            .map_err(|_| store_failure("serialize_archive_payload"))?
            .len();
        if payload_len > MAX_ARCHIVE_PAYLOAD_BYTES {
            return Err(ApiFailure::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "archive_payload_too_large",
                format!(
                    "archived turn {} exceeds the {MAX_ARCHIVE_PAYLOAD_BYTES} byte payload limit",
                    turn.turn_index
                ),
            ));
        }
        let row_len = payload_len.saturating_add(96);
        if used_bytes.saturating_add(row_len) > budget {
            if archived_turns.is_empty() {
                return Err(response_too_large(MAX_ARCHIVE_RESPONSE_BYTES));
            }
            has_more = true;
            break;
        }
        used_bytes = used_bytes.saturating_add(row_len);
        archived_turns.push(ArchivedTurnJson {
            turn_index: turn.turn_index,
            payload: turn.payload,
            created_at: turn.created_at,
        });
    }
    let next_before = if has_more {
        archived_turns.last().map(|turn| turn.turn_index)
    } else {
        None
    };
    let response = ArchiveResponse {
        session_id: session_id.to_string(),
        limit,
        next_before,
        archived_turns,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_ARCHIVE_RESPONSE_BYTES,
    ))
}

fn parse_bounded_usize_param(
    params: &[(String, String)],
    key: &'static str,
    default: usize,
    max: usize,
) -> Result<usize, ApiFailure> {
    match query_value(params, key) {
        None => Ok(default),
        Some(raw) => raw
            .parse::<usize>()
            .map(|value| value.min(max))
            .map_err(|_| {
                ApiFailure::bad_request(
                    "invalid_query",
                    format!("'{key}' must be a non-negative integer"),
                )
            }),
    }
}

fn parse_archive_timestamp(
    params: &[(String, String)],
    key: &'static str,
) -> Result<Option<i64>, ApiFailure> {
    match query_value(params, key) {
        None => Ok(None),
        Some(raw) => raw.parse::<i64>().map(Some).map_err(|_| {
            ApiFailure::bad_request(
                "invalid_query",
                format!("'{key}' must be an integer Unix timestamp"),
            )
        }),
    }
}

fn handle_archive_search<P: LlmProvider>(
    state: &ApiState<P>,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    if params.iter().any(|(key, _)| {
        !matches!(
            key.as_str(),
            "query" | "session_id" | "from" | "to" | "limit" | "snippet_chars"
        )
    }) {
        return Err(ApiFailure::bad_request(
            "invalid_query",
            "unsupported query parameter for archive search",
        ));
    }
    let text = query_value(params, "query").unwrap_or("");
    if text.len() > MAX_ARCHIVE_SEARCH_QUERY_BYTES {
        return Err(ApiFailure::bad_request(
            "invalid_query",
            format!("'query' exceeds {MAX_ARCHIVE_SEARCH_QUERY_BYTES} bytes"),
        ));
    }
    if text.chars().any(char::is_control) {
        return Err(ApiFailure::bad_request(
            "invalid_query",
            "'query' must not contain control characters",
        ));
    }
    let session_id = match query_value(params, "session_id") {
        None => None,
        Some(raw)
            if raw.is_empty()
                || raw.len() > MAX_SESSION_ID_BYTES
                || raw.chars().any(char::is_control) =>
        {
            return Err(ApiFailure::bad_request(
                "invalid_query",
                "'session_id' must be non-empty, bounded and free of control characters",
            ))
        }
        Some(raw) => Some(raw.to_string()),
    };
    let created_at_from = parse_archive_timestamp(params, "from")?;
    let created_at_to = parse_archive_timestamp(params, "to")?;
    if let (Some(from), Some(to)) = (created_at_from, created_at_to) {
        if from > to {
            return Err(ApiFailure::bad_request(
                "invalid_query",
                "'from' must not exceed 'to'",
            ));
        }
    }
    let limit = parse_limit(
        params,
        DEFAULT_ARCHIVE_SEARCH_LIMIT,
        MAX_ARCHIVE_SEARCH_LIMIT,
    )?;
    let snippet_chars = parse_bounded_usize_param(
        params,
        "snippet_chars",
        DEFAULT_ARCHIVE_SEARCH_SNIPPET_CHARS,
        MAX_ARCHIVE_SEARCH_SNIPPET_CHARS,
    )?;
    let matches = {
        let store = lock_store(&state.store);
        store
            .search_archive(&ArchiveSearchQuery {
                session_id: session_id.as_deref(),
                created_at_from,
                created_at_to,
                text,
                limit,
                snippet_chars,
            })
            .map_err(|_| store_failure("search_archive"))?
    };
    let matches: Vec<ArchiveSearchMatchJson> = matches
        .into_iter()
        .map(|hit| ArchiveSearchMatchJson {
            session_id: hit.session_id,
            turn_index: hit.turn_index,
            created_at: hit.created_at,
            snippet: hit.snippet,
        })
        .collect();
    let response = ArchiveSearchResponse {
        schema_version: API_SCHEMA_VERSION,
        text: text.to_string(),
        session_id,
        created_at_from,
        created_at_to,
        limit,
        snippet_chars,
        count: matches.len(),
        matches,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_ARCHIVE_SEARCH_RESPONSE_BYTES,
    ))
}

fn handle_session_summary<P: LlmProvider>(
    state: &ApiState<P>,
    session_id: &str,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    validate_session_id(session_id)?;
    if params.iter().any(|(key, _)| key != "max_chars") {
        return Err(ApiFailure::bad_request(
            "invalid_query",
            "unsupported query parameter for session summary",
        ));
    }
    let max_chars = parse_bounded_usize_param(
        params,
        "max_chars",
        DEFAULT_SESSION_SUMMARY_CHARS,
        MAX_SESSION_SUMMARY_CHARS,
    )?;
    let digest = {
        let store = lock_store(&state.store);
        if store
            .load_session(session_id)
            .map_err(|_| store_failure("load_session"))?
            .is_none()
        {
            return Err(session_not_found());
        }
        store
            .summarize_session(session_id, max_chars)
            .map_err(|_| store_failure("summarize_session"))?
    };
    let response = SessionSummaryResponse {
        schema_version: API_SCHEMA_VERSION,
        session_id: digest.session_id,
        max_chars,
        message_count: digest.message_count,
        system_messages: digest.system_messages,
        user_messages: digest.user_messages,
        assistant_messages: digest.assistant_messages,
        included_messages: digest.included_messages,
        omitted_messages: digest.omitted_messages,
        truncated: digest.truncated,
        text: digest.text,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_SESSION_SUMMARY_RESPONSE_BYTES,
    ))
}

fn handle_metrics<P: LlmProvider>(
    state: &ApiState<P>,
    session_id: &str,
    params: &[(String, String)],
) -> Result<Response, ApiFailure> {
    let limit = parse_limit(params, DEFAULT_METRICS_LIMIT, MAX_METRICS_LIMIT)?;
    let store = lock_store(&state.store);
    if store
        .load_session(session_id)
        .map_err(|_| store_failure("load_session"))?
        .is_none()
    {
        return Err(session_not_found());
    }
    let rows = store
        .load_turn_metrics(session_id, limit)
        .map_err(|_| store_failure("load_turn_metrics"))?;
    drop(store);
    let mut metrics = Vec::with_capacity(rows.len());
    for row in rows {
        let summary_len = serde_json::to_vec(&row.summary)
            .map_err(|_| store_failure("serialize_metrics_summary"))?
            .len();
        if summary_len > MAX_METRIC_SUMMARY_BYTES {
            return Err(response_too_large(MAX_METRICS_RESPONSE_BYTES));
        }
        metrics.push(MetricJson {
            turn_index: row.turn_index,
            created_at: row.created_at,
            summary: row.summary,
        });
    }
    let response = MetricsResponse {
        session_id: session_id.to_string(),
        limit,
        metrics,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_METRICS_RESPONSE_BYTES,
    ))
}

fn handle_events<P: LlmProvider>(state: &ApiState<P>) -> Response {
    let receiver = state.events.subscribe();
    let shutdown = state.shutdown.clone();
    let stream = sse_stream(receiver, shutdown, state.keepalive);
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    response
}

enum SseOutcome {
    Item(Bytes),
    Lagged(u64),
    Closed,
}

fn sse_stream(
    receiver: broadcast::Receiver<StreamEvent>,
    shutdown: watch::Receiver<ShutdownPhase>,
    keepalive: Duration,
) -> impl Stream<Item = Result<Bytes, Infallible>> {
    struct SseState {
        receiver: broadcast::Receiver<StreamEvent>,
        shutdown: watch::Receiver<ShutdownPhase>,
        interval: tokio::time::Interval,
        connected: bool,
        done: bool,
    }

    let mut interval = tokio::time::interval_at(
        tokio::time::Instant::now() + keepalive,
        keepalive.max(Duration::from_millis(1)),
    );
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let initial = SseState {
        receiver,
        shutdown,
        interval,
        connected: false,
        done: false,
    };

    stream::unfold(initial, |mut state| async move {
        if state.done {
            return None;
        }
        if !state.connected {
            state.connected = true;
            return Some((Ok(Bytes::from_static(b": connected\n\n")), state));
        }
        let outcome = {
            let SseState {
                receiver,
                shutdown,
                interval,
                ..
            } = &mut state;
            loop {
                if current_shutdown_phase(shutdown).is_some() {
                    break SseOutcome::Closed;
                }
                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        match changed {
                            Ok(()) => {
                                if current_shutdown_phase(shutdown).is_some() {
                                    break SseOutcome::Closed;
                                }
                            }
                            Err(_) => break SseOutcome::Closed,
                        }
                    }
                    received = receiver.recv() => {
                        match received {
                            Ok(event) => {
                                match encode_sse_event(&event) {
                                    Some(bytes) => break SseOutcome::Item(bytes),
                                    None => continue,
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                break SseOutcome::Lagged(skipped);
                            }
                            Err(broadcast::error::RecvError::Closed) => break SseOutcome::Closed,
                        }
                    }
                    _ = interval.tick() => {
                        break SseOutcome::Item(Bytes::from_static(b": keepalive\n\n"));
                    }
                }
            }
        };
        match outcome {
            SseOutcome::Item(bytes) => Some((Ok(bytes), state)),
            SseOutcome::Closed => None,
            SseOutcome::Lagged(skipped) => {
                log_event("warn", "api_subscriber_lagged", json!({"skipped": skipped}));
                let payload = json!({
                    "schema_version": API_SCHEMA_VERSION,
                    "error": {
                        "code": "subscriber_lagged",
                        "message": "subscriber fell behind the bounded event queue; stream closed"
                    }
                });
                state.done = true;
                Some((
                    Ok(Bytes::from(format!("event: error\ndata: {payload}\n\n"))),
                    state,
                ))
            }
        }
    })
}

fn browser_event_for_agent(event: &EventRecord, agent: &str) -> bool {
    match event {
        EventRecord::BrowserStateChanged {
            agent: event_agent, ..
        }
        | EventRecord::BrowserFrame {
            agent: event_agent, ..
        } => event_agent == agent,
        _ => false,
    }
}

fn browser_sse_stream(
    receiver: broadcast::Receiver<StreamEvent>,
    shutdown: watch::Receiver<ShutdownPhase>,
    keepalive: Duration,
    agent: String,
) -> impl Stream<Item = Result<Bytes, Infallible>> {
    struct BrowserSseState {
        receiver: broadcast::Receiver<StreamEvent>,
        shutdown: watch::Receiver<ShutdownPhase>,
        interval: tokio::time::Interval,
        connected: bool,
        done: bool,
        agent: String,
    }

    let mut interval = tokio::time::interval_at(
        tokio::time::Instant::now() + keepalive,
        keepalive.max(Duration::from_millis(1)),
    );
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let initial = BrowserSseState {
        receiver,
        shutdown,
        interval,
        connected: false,
        done: false,
        agent,
    };

    stream::unfold(initial, |mut state| async move {
        if state.done {
            return None;
        }
        if !state.connected {
            state.connected = true;
            return Some((Ok(Bytes::from_static(b": connected\n\n")), state));
        }
        let outcome = {
            let BrowserSseState {
                receiver,
                shutdown,
                interval,
                agent,
                ..
            } = &mut state;
            loop {
                if current_shutdown_phase(shutdown).is_some() {
                    break SseOutcome::Closed;
                }
                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        match changed {
                            Ok(()) => {
                                if current_shutdown_phase(shutdown).is_some() {
                                    break SseOutcome::Closed;
                                }
                            }
                            Err(_) => break SseOutcome::Closed,
                        }
                    }
                    received = receiver.recv() => {
                        match received {
                            Ok(event) => {
                                if !browser_event_for_agent(&event.event, agent) {
                                    continue;
                                }
                                match encode_sse_event(&event) {
                                    Some(bytes) => break SseOutcome::Item(bytes),
                                    None => continue,
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                break SseOutcome::Lagged(skipped);
                            }
                            Err(broadcast::error::RecvError::Closed) => break SseOutcome::Closed,
                        }
                    }
                    _ = interval.tick() => {
                        break SseOutcome::Item(Bytes::from_static(b": keepalive\n\n"));
                    }
                }
            }
        };
        match outcome {
            SseOutcome::Item(bytes) => Some((Ok(bytes), state)),
            SseOutcome::Closed => None,
            SseOutcome::Lagged(skipped) => {
                log_event("warn", "api_subscriber_lagged", json!({"skipped": skipped}));
                let payload = json!({
                    "schema_version": API_SCHEMA_VERSION,
                    "error": {
                        "code": "subscriber_lagged",
                        "message": "subscriber fell behind the bounded event queue; stream closed"
                    }
                });
                state.done = true;
                Some((
                    Ok(Bytes::from(format!("event: error\ndata: {payload}\n\n"))),
                    state,
                ))
            }
        }
    })
}

fn encode_sse_event(event: &StreamEvent) -> Option<Bytes> {
    let encoded = serde_json::to_vec(event).ok()?;
    if encoded.len() > MAX_SSE_EVENT_BYTES {
        log_event(
            "error",
            "api_event_too_large",
            json!({"bytes": encoded.len(), "max_bytes": MAX_SSE_EVENT_BYTES}),
        );
        return None;
    }
    let mut frame = Vec::with_capacity(encoded.len() + 8);
    frame.extend_from_slice(b"data: ");
    frame.extend_from_slice(&encoded);
    frame.extend_from_slice(b"\n\n");
    Some(Bytes::from(frame))
}

fn parse_query(query: Option<&str>) -> Result<Vec<(String, String)>, ApiFailure> {
    let Some(query) = query else {
        return Ok(Vec::new());
    };
    if query.len() > MAX_QUERY_BYTES {
        return Err(ApiFailure::bad_request(
            "request_too_large",
            format!("query string exceeds {MAX_QUERY_BYTES} bytes"),
        ));
    }
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let mut params = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(raw_key, true).map_err(|_| {
            ApiFailure::bad_request("invalid_query", "malformed query string encoding")
        })?;
        let value = percent_decode(raw_value, true).map_err(|_| {
            ApiFailure::bad_request("invalid_query", "malformed query string encoding")
        })?;
        params.push((key, value));
    }
    Ok(params)
}

fn query_value<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn parse_limit(
    params: &[(String, String)],
    default: usize,
    max: usize,
) -> Result<usize, ApiFailure> {
    match query_value(params, "limit") {
        None => Ok(default),
        Some(value) => {
            let parsed: usize = value.parse().map_err(|_| {
                ApiFailure::bad_request("invalid_query", "'limit' must be a positive integer")
            })?;
            if parsed == 0 {
                return Err(ApiFailure::bad_request(
                    "invalid_query",
                    "'limit' must be greater than zero",
                ));
            }
            Ok(parsed.min(max))
        }
    }
}

fn parse_sessions_before(
    params: &[(String, String)],
) -> Result<(Option<i64>, Option<String>), ApiFailure> {
    let Some(value) = query_value(params, "before") else {
        return Ok((None, None));
    };
    if let Ok(timestamp) = value.parse::<i64>() {
        return Ok((Some(timestamp), None));
    }
    let Some((timestamp_text, id)) = value.split_once(':') else {
        return Err(ApiFailure::bad_request(
            "invalid_query",
            "'before' must be a Unix timestamp or a next_before cursor",
        ));
    };
    let timestamp: i64 = timestamp_text.parse().map_err(|_| {
        ApiFailure::bad_request("invalid_query", "'before' cursor timestamp is invalid")
    })?;
    if id.is_empty() {
        return Err(ApiFailure::bad_request(
            "invalid_query",
            "'before' cursor session id must not be empty",
        ));
    }
    Ok((Some(timestamp), Some(id.to_string())))
}

fn parse_before_u32(params: &[(String, String)]) -> Result<Option<u32>, ApiFailure> {
    match query_value(params, "before") {
        None => Ok(None),
        Some(value) => value.parse::<u32>().map(Some).map_err(|_| {
            ApiFailure::bad_request("invalid_query", "'before' must be a non-negative integer")
        }),
    }
}

fn decode_segment(raw: &str) -> Result<String, ApiFailure> {
    percent_decode(raw, false)
        .map_err(|_| ApiFailure::bad_request("invalid_path", "malformed percent encoding in path"))
}

fn percent_decode(input: &str, plus_as_space: bool) -> Result<String, ()> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    return Err(());
                }
                let high = hex_value(bytes[index + 1])?;
                let low = hex_value(bytes[index + 2])?;
                output.push((high << 4) | low);
                index += 3;
            }
            b'+' if plus_as_space => {
                output.push(b' ');
                index += 1;
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(output).map_err(|_| ())
}

fn hex_value(byte: u8) -> Result<u8, ()> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(()),
    }
}

fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(byte as char);
        } else {
            output.push('%');
            output.push(HEX[(byte >> 4) as usize] as char);
            output.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    output
}

#[derive(Serialize)]
struct SessionJson {
    id: String,
    created_at: i64,
    updated_at: i64,
    message_count: u64,
    archived_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

#[derive(Serialize)]
struct SessionsResponse {
    limit: usize,
    next_before: Option<String>,
    sessions: Vec<SessionJson>,
}

#[derive(Serialize)]
struct SessionMetaJson {
    id: String,
    created_at: i64,
    updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members: Option<Vec<String>>,
}

fn session_meta_json(
    session: &Session,
    title: Option<String>,
    members: Option<Vec<String>>,
) -> SessionMetaJson {
    SessionMetaJson {
        id: session.id.clone(),
        created_at: session.created_at,
        updated_at: session.updated_at,
        title,
        members,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSessionRequest {
    #[serde(default)]
    title: Option<String>,
    #[serde(default, alias = "agents", alias = "group_agents")]
    members: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameSessionRequest {
    title: String,
}

#[derive(Serialize)]
struct SessionCreateResponse {
    session: SessionMetaJson,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnAttachmentInput {
    name: String,
    mime_type: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    size_bytes: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnSubmitRequest {
    #[serde(alias = "message", alias = "content")]
    prompt: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    attachments: Vec<TurnAttachmentInput>,
}

enum AttachmentKind {
    Text,
    Document,
    Image,
}

fn classify_attachment_mime(raw_mime: &str) -> Option<(String, AttachmentKind)> {
    let base = raw_mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let kind = match base.as_str() {
        "text/plain"
        | "text/markdown"
        | "text/csv"
        | "application/json"
        | "application/x-ndjson"
        | "text/xml"
        | "application/xml"
        | "application/yaml"
        | "text/yaml"
        | "application/toml" => AttachmentKind::Text,
        "application/pdf"
        | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        | "application/msword"
        | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        | "application/vnd.ms-excel" => AttachmentKind::Document,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif" => AttachmentKind::Image,
        _ => return None,
    };
    Some((base, kind))
}

fn validate_attachment_filename(raw_name: &str) -> Result<String, ApiFailure> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ATTACHMENT_NAME_BYTES {
        return Err(ApiFailure::bad_request(
            "invalid_attachment_name",
            format!("attachment filename must be 1..={MAX_ATTACHMENT_NAME_BYTES} bytes"),
        ));
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_control() || c == '\0')
    {
        return Err(ApiFailure::bad_request(
            "invalid_attachment_name",
            "attachment filename must be a single sanitized path segment",
        ));
    }
    Ok(trimmed.to_string())
}

fn clamp_attachment_chars(text: &str, max_chars: usize) -> (String, bool) {
    let total = text.chars().count();
    if total <= max_chars {
        return (text.to_string(), false);
    }
    let truncated: String = text.chars().take(max_chars).collect();
    (truncated, true)
}

fn validate_and_format_attachments(
    attachments: &[TurnAttachmentInput],
) -> Result<Option<String>, ApiFailure> {
    if attachments.is_empty() {
        return Ok(None);
    }
    if attachments.len() > MAX_API_ATTACHMENTS {
        return Err(ApiFailure::bad_request(
            "too_many_attachments",
            format!("at most {MAX_API_ATTACHMENTS} attachments are allowed per turn"),
        ));
    }

    let mut total_bytes = 0usize;
    let mut blocks = Vec::with_capacity(attachments.len());
    let mut remaining_chars = MAX_ATTACHMENT_CONTEXT_CHARS;

    for item in attachments {
        let name = validate_attachment_filename(&item.name)?;
        let (mime, kind) = classify_attachment_mime(&item.mime_type).ok_or_else(|| {
            ApiFailure::bad_request(
                "unsupported_attachment_type",
                "attachment MIME type is not in the allowlist",
            )
        })?;
        let text_len = item.text.as_deref().map(str::len).unwrap_or(0);
        let effective_bytes = item.size_bytes.unwrap_or(text_len).max(text_len);
        if effective_bytes > MAX_ATTACHMENT_BYTES {
            return Err(ApiFailure::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "attachment_too_large",
                format!("attachment '{name}' exceeds {MAX_ATTACHMENT_BYTES} bytes"),
            ));
        }
        total_bytes = total_bytes.saturating_add(effective_bytes);
        if total_bytes > MAX_TOTAL_ATTACHMENT_BYTES {
            return Err(ApiFailure::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "attachments_too_large",
                format!("total attachments exceed {MAX_TOTAL_ATTACHMENT_BYTES} bytes"),
            ));
        }

        let block = match (&kind, item.text.as_deref()) {
            (AttachmentKind::Text, Some(raw_text)) if !raw_text.trim().is_empty() => {
                let redacted = tacet_core::redact::redact_secrets(raw_text);
                let budget = remaining_chars.min(MAX_ATTACHMENT_TEXT_PREVIEW_CHARS);
                if budget == 0 {
                    format!(
                        "[Attached file: {name} ({mime}, {effective_bytes} bytes) — content truncated to stay within turn budget]"
                    )
                } else {
                    let (excerpt, truncated) = clamp_attachment_chars(&redacted, budget);
                    remaining_chars = remaining_chars.saturating_sub(excerpt.chars().count());
                    let suffix = if truncated { "\n[truncated]" } else { "" };
                    format!(
                        "[Attached file: {name} ({mime}, {effective_bytes} bytes)]\n{excerpt}{suffix}\n[/Attached file]"
                    )
                }
            }
            (AttachmentKind::Image, _) => format!(
                "[Attached image: {name} ({mime}, {effective_bytes} bytes) — binary content omitted from context]"
            ),
            (AttachmentKind::Document, _) => format!(
                "[Attached document: {name} ({mime}, {effective_bytes} bytes) — binary content omitted from context]"
            ),
            (AttachmentKind::Text, _) => {
                format!("[Attached file: {name} ({mime}, {effective_bytes} bytes) — empty]")
            }
        };
        blocks.push(block);
    }

    Ok(Some(blocks.join("\n\n")))
}

#[derive(Serialize)]
struct TurnSubmitResponse {
    ok: bool,
    session_id: String,
    answer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    mentions: Vec<String>,
    metrics: MetricsSummary,
    events: Vec<EventRecord>,
}

#[derive(Serialize)]
struct InterruptResponse {
    ok: bool,
    session_id: String,
    interrupted: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskLaunchRequest {
    #[serde(alias = "prompt", alias = "issue")]
    input: String,
    #[serde(default)]
    push: bool,
    #[serde(default)]
    pr: bool,
    #[serde(default)]
    agent: Option<String>,
}

#[derive(Serialize)]
struct TaskJson {
    task_id: String,
    session_id: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    created_at: i64,
    updated_at: i64,
    report: Value,
}

impl From<TaskRunState> for TaskJson {
    fn from(state: TaskRunState) -> Self {
        let agent = state
            .payload
            .get("agent")
            .and_then(Value::as_str)
            .and_then(|raw| normalize_agent_name(raw).ok());
        Self {
            task_id: state.task_id,
            session_id: state.session_id,
            status: state.status,
            agent,
            created_at: state.created_at,
            updated_at: state.updated_at,
            report: state.payload,
        }
    }
}

#[derive(Serialize)]
struct TaskEnvelope {
    task: TaskJson,
}

#[derive(Serialize)]
struct TasksResponse {
    limit: usize,
    tasks: Vec<TaskJson>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmergencyControlRequest {
    #[serde(default)]
    source: Option<String>,
}

#[derive(Serialize)]
struct EmergencyStopResponse {
    ok: bool,
    stopped: bool,
    stopped_at: Option<i64>,
    interrupted_turns: usize,
    interrupted_tasks: usize,
}

#[derive(Serialize)]
struct EmergencyResetResponse {
    ok: bool,
    stopped: bool,
}

#[derive(Serialize)]
struct TeamStopResponse {
    ok: bool,
    interrupted_turns: usize,
    interrupted_tasks: usize,
}

#[derive(Serialize)]
struct AgentStopResponse {
    ok: bool,
    agent: String,
    interrupted_turns: usize,
    interrupted_tasks: usize,
}

#[derive(Serialize, Clone)]
struct TeamTurnJson {
    session_id: String,
    agent: Option<String>,
    status: String,
    started_at: i64,
}

#[derive(Serialize, Clone)]
struct TeamTaskJson {
    task_id: String,
    session_id: String,
    agent: Option<String>,
    status: String,
    created_at: i64,
    updated_at: i64,
}

#[derive(Serialize)]
struct TeamAgentUsageJson {
    day: String,
    turns: u64,
    tasks: u64,
    tokens: u64,
    quota_budget: Option<u64>,
    used_budget: u64,
    remaining_budget: Option<u64>,
}

#[derive(Serialize)]
struct TeamAgentJson {
    name: String,
    role: String,
    driver: String,
    model: Option<String>,
    allowed_tools: Vec<String>,
    quota_budget: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permissions: Option<serde_json::Value>,
    avatar: tacet_drivers::BotAvatarSpec,
    status: &'static str,
    usage: TeamAgentUsageJson,
    active_turns: Vec<TeamTurnJson>,
    active_tasks: Vec<TeamTaskJson>,
}

#[derive(Serialize)]
struct TeamUsageJson {
    day: String,
    agents: usize,
    active_turns: usize,
    active_tasks: usize,
    skipped_profiles: usize,
    task_budget: TaskBudgetHealth,
}

#[derive(Serialize)]
struct TeamResponse {
    schema_version: u32,
    generated_at: i64,
    agents: Vec<TeamAgentJson>,
    active_turns: Vec<TeamTurnJson>,
    active_tasks: Vec<TeamTaskJson>,
    usage: TeamUsageJson,
    task_budget: TaskBudgetHealth,
    emergency_stop: EmergencyStopHealth,
}

#[derive(Serialize)]
struct AgentsResponse {
    schema_version: u32,
    agents: Vec<AgentProfile>,
}

#[derive(Serialize)]
struct AgentResponse {
    schema_version: u32,
    agent: AgentProfile,
}

#[derive(Serialize)]
struct AgentPresetsResponse {
    schema_version: u32,
    presets: Vec<GeneralistPreset>,
}

#[derive(Serialize)]
struct HandoffsResponse {
    schema_version: u32,
    session_id: String,
    limit: usize,
    handoffs: Vec<Value>,
}

#[derive(Serialize)]
struct PlanningJobJson {
    id: String,
    schedule: String,
    session_id: String,
    enabled: bool,
    next_run_at: Option<i64>,
    last_run_at: Option<i64>,
    last_outcome: Option<String>,
    last_tokens: u64,
}

#[derive(Serialize)]
struct PlanningSchedulesJson {
    jobs: Vec<PlanningJobJson>,
    total: usize,
    enabled: usize,
    truncated: bool,
}

#[derive(Serialize)]
struct SessionLimitsJson {
    max_turns_per_day: u64,
    max_tokens_per_day: u64,
}

#[derive(Serialize)]
struct TaskLimitsJson {
    max_runs_per_day: u64,
    max_tokens_per_day: u64,
    max_tokens_per_task: u64,
}

#[derive(Serialize)]
struct PlanningSessionUsageJson {
    session_id: String,
    turns_used: u64,
    tokens_used: u64,
}

#[derive(Serialize)]
struct PlanningResponse {
    schema_version: u32,
    generated_at: i64,
    day: String,
    schedules: PlanningSchedulesJson,
    session_limits: SessionLimitsJson,
    session_usage: Vec<PlanningSessionUsageJson>,
    task_limits: TaskLimitsJson,
    task_budget: TaskBudgetHealth,
}

#[derive(Serialize)]
struct SettingsDriverJson {
    active: Option<String>,
    model: Option<String>,
    reason: Option<String>,
}

#[derive(Serialize)]
struct SettingsEngineJson {
    context_token_budget: usize,
    max_steps: usize,
    max_tool_calls: Option<usize>,
    max_turn_secs: Option<u64>,
    max_network_calls: Option<usize>,
    max_retries: usize,
    history_max_chars: usize,
    history_keep_recent_turns: usize,
    max_vault_entries: usize,
    max_vault_bytes: usize,
    max_archived_turns: usize,
    max_archived_bytes: usize,
}

#[derive(Serialize)]
struct SettingsApiJson {
    bind: String,
    public_url_configured: bool,
    max_active_turns: usize,
    max_task_processes: usize,
    event_queue_capacity: usize,
}

#[derive(Serialize)]
struct SettingsNotificationsJson {
    enabled: bool,
    telegram_configured: bool,
    discord_configured: bool,
    timeout_secs: u64,
}

#[derive(Serialize)]
struct SettingsTimeoutsJson {
    shutdown_grace_secs: u64,
    api_task_timeout_secs: u64,
    sse_keepalive_secs: u64,
    notification_timeout_secs: u64,
    tool_approval_timeout_secs: u64,
}

#[derive(Serialize)]
struct SettingsRetentionJson {
    max_sessions: usize,
    max_archived_turns_per_session: usize,
    max_archived_bytes_per_session: usize,
    max_turn_metrics_per_session: usize,
    max_turn_metrics_bytes_per_session: usize,
    max_audit_events: usize,
    max_audit_bytes: usize,
}

#[derive(Serialize)]
struct SettingsResponse {
    schema_version: u32,
    generated_at: i64,
    driver: SettingsDriverJson,
    engine: SettingsEngineJson,
    session_limits: SessionLimitsJson,
    task_limits: TaskLimitsJson,
    api: SettingsApiJson,
    notifications: SettingsNotificationsJson,
    timeouts: SettingsTimeoutsJson,
    retention: SettingsRetentionJson,
}

#[derive(Serialize)]
struct ApprovalsResponse {
    schema_version: u32,
    generated_at: i64,
    max_pending: usize,
    timeout_secs: u64,
    approvals: Vec<crate::approval::PendingApproval>,
}

#[derive(Serialize)]
struct PermissionsResponse {
    exists: bool,
    #[serde(flatten)]
    rules: PermissionRulesConfig,
}

#[derive(Serialize)]
struct AuditEventJson {
    id: i64,
    timestamp: i64,
    actor: String,
    action: String,
    session_id: Option<String>,
    task_id: Option<String>,
    outcome: String,
    summary: String,
}

impl From<AuditEvent> for AuditEventJson {
    fn from(event: AuditEvent) -> Self {
        Self {
            id: event.id,
            timestamp: event.timestamp,
            actor: event.actor,
            action: event.action,
            session_id: event.session_id,
            task_id: event.task_id,
            outcome: event.outcome,
            summary: event.summary,
        }
    }
}

#[derive(Serialize)]
struct AuditResponse {
    limit: usize,
    next_before: Option<i64>,
    events: Vec<AuditEventJson>,
}

#[derive(Serialize)]
struct AuditIntegrityResponse {
    valid: bool,
    checked: usize,
    first_bad_id: Option<i64>,
    reason: Option<String>,
}

impl From<AuditChainVerification> for AuditIntegrityResponse {
    fn from(verification: AuditChainVerification) -> Self {
        Self {
            valid: verification.valid,
            checked: verification.checked,
            first_bad_id: verification.first_bad_id,
            reason: verification.reason,
        }
    }
}

#[derive(Serialize)]
struct MemoryEntryJson {
    id: i64,
    category: String,
    content: String,
    source: String,
    scope: String,
    created_at: i64,
}

impl From<MemoryEntry> for MemoryEntryJson {
    fn from(entry: MemoryEntry) -> Self {
        Self {
            id: entry.id,
            category: entry.category.as_str().to_string(),
            content: entry.content,
            source: entry.source,
            scope: entry.scope,
            created_at: entry.created_at,
        }
    }
}

#[derive(Serialize)]
struct MemoryEntryResponse {
    entry: MemoryEntryJson,
}

#[derive(Serialize)]
struct MemoryListResponse {
    limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
    entries: Vec<MemoryEntryJson>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryWriteRequest {
    category: String,
    content: String,
    source: String,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryPurgeRequest {
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Serialize)]
struct ConnectorBindingJson {
    id: String,
    template: String,
    name: String,
    agent: String,
    network: String,
    status: &'static str,
    credential_fields: Vec<String>,
    created_at: i64,
    updated_at: i64,
}

#[derive(Serialize)]
struct ConnectorsResponse {
    schema_version: u32,
    generated_at: i64,
    templates: &'static [crate::connectors::ConnectorTemplate],
    bindings: Vec<ConnectorBindingJson>,
}

#[derive(Serialize)]
struct ConnectorDetailResponse {
    schema_version: u32,
    binding: ConnectorBindingJson,
}

impl ConnectorBindingJson {
    fn from_binding<P: LlmProvider + 'static>(
        state: &ApiState<P>,
        binding: tacet_store::ConnectorBinding,
    ) -> Self {
        let status = state.daemon.connector_status(&binding);
        let credential_fields = crate::connectors::credential_field_summary(&binding);
        Self {
            id: binding.id,
            template: binding.template,
            name: binding.name,
            agent: binding.agent,
            network: binding.network,
            status,
            credential_fields,
            created_at: binding.created_at,
            updated_at: binding.updated_at,
        }
    }
}

#[derive(Serialize)]
struct MessageJson {
    position: u32,
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    content: String,
    created_at: i64,
}

#[derive(Serialize)]
struct SessionDetailResponse {
    session: SessionMetaJson,
    messages: Vec<MessageJson>,
}

#[derive(Serialize)]
struct ArchivedTurnJson {
    turn_index: u32,
    payload: Value,
    created_at: i64,
}

#[derive(Serialize)]
struct ArchiveResponse {
    session_id: String,
    limit: usize,
    next_before: Option<u32>,
    archived_turns: Vec<ArchivedTurnJson>,
}

#[derive(Serialize)]
struct MetricJson {
    turn_index: u32,
    created_at: i64,
    summary: Value,
}

#[derive(Serialize)]
struct MetricsResponse {
    session_id: String,
    limit: usize,
    metrics: Vec<MetricJson>,
}

#[derive(Serialize)]
struct ArchiveSearchMatchJson {
    session_id: String,
    turn_index: u32,
    created_at: i64,
    snippet: String,
}

#[derive(Serialize)]
struct ArchiveSearchResponse {
    schema_version: u32,
    text: String,
    session_id: Option<String>,
    created_at_from: Option<i64>,
    created_at_to: Option<i64>,
    limit: usize,
    snippet_chars: usize,
    count: usize,
    matches: Vec<ArchiveSearchMatchJson>,
}

#[derive(Serialize)]
struct SessionSummaryResponse {
    schema_version: u32,
    session_id: String,
    max_chars: usize,
    message_count: u64,
    system_messages: u64,
    user_messages: u64,
    assistant_messages: u64,
    included_messages: u64,
    omitted_messages: u64,
    truncated: bool,
    text: String,
}

fn session_not_found() -> ApiFailure {
    ApiFailure::new(
        StatusCode::NOT_FOUND,
        "session_not_found",
        "unknown session",
    )
}

fn response_too_large(max_bytes: usize) -> ApiFailure {
    ApiFailure::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "response_too_large",
        format!("response exceeds the {max_bytes} byte limit"),
    )
}

fn store_failure(action: &'static str) -> ApiFailure {
    log_event(
        "error",
        "api_store_error",
        json!({"action": action, "kind": "store_error"}),
    );
    ApiFailure::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal_error",
        "could not read the local store",
    )
}

fn failure_response(failure: ApiFailure) -> Response {
    error_response(failure.status, failure.code, failure.message)
}

fn error_response(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let body = json!({"error": {"code": code, "message": message.into()}});
    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| {
        br#"{"error":{"code":"internal_error","message":"could not serialize error"}}"#.to_vec()
    });
    json_bytes_response(status, bytes)
}

fn respond_json<T: Serialize>(status: StatusCode, value: &T, max_bytes: usize) -> Response {
    match serde_json::to_vec(value) {
        Ok(bytes) if bytes.len() <= max_bytes => json_bytes_response(status, bytes),
        Ok(_) => error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "response_too_large",
            format!("response exceeds the {max_bytes} byte limit"),
        ),
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "could not serialize response",
        ),
    }
}

fn json_bytes_response(status: StatusCode, bytes: Vec<u8>) -> Response {
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn attachment_json_response(status: StatusCode, bytes: Vec<u8>) -> Response {
    let mut response = json_bytes_response(status, bytes);
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"tacet-audit-export.json\""),
    );
    response
}

fn lock_store(store: &Arc<StdMutex<Store>>) -> StdMutexGuard<'_, Store> {
    store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_health(health: &Arc<StdMutex<HealthManager>>) -> StdMutexGuard<'_, HealthManager> {
    health
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{MetricsSummary, MAX_EVENT_TEXT_BYTES};
    use futures_util::StreamExt;

    #[test]
    fn host_validation_accepts_only_loopback_authorities() {
        for valid in [
            "localhost",
            "LOCALHOST:7878",
            "127.0.0.1",
            "127.0.0.1:7878",
            "127.42.0.9:1",
            "[::1]",
            "[::1]:7878",
        ] {
            assert!(
                is_loopback_host_authority(valid),
                "expected valid: {valid:?}"
            );
        }
        for invalid in [
            "",
            "evil.example",
            "evil.example:7878",
            "localhost.evil.example",
            "127.0.0.1.evil.example",
            "127.0.0.1:7878:evil",
            "127.0.0.1:",
            "127.0.0.1:notaport",
            "127.0.0.1:70000",
            "0.0.0.0:7878",
            "192.0.2.10:7878",
            "::1",
            "[::ffff:127.0.0.1]:7878",
            "[::1]:",
            "[::1]evil",
            "localhost@evil.example",
            "localhost/path",
            " localhost",
        ] {
            assert!(
                !is_loopback_host_authority(invalid),
                "expected invalid: {invalid:?}"
            );
        }
    }

    #[test]
    fn concurrent_publishers_keep_strictly_increasing_cursors_in_broadcast_order() {
        let clock: Clock = Arc::new(|| 42);
        let hub = Arc::new(EventHub::new(512, clock));
        let mut receiver = hub.subscribe();
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut workers = Vec::new();
        for worker in 0..8usize {
            let hub = Arc::clone(&hub);
            let barrier = Arc::clone(&barrier);
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                for index in 0..50usize {
                    hub.publish(
                        "s1",
                        EventRecord::ScratchpadPurged {
                            entries_cleared: worker * 50 + index,
                        },
                    );
                }
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }
        let mut cursors = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            cursors.push(event.cursor);
        }
        assert_eq!(cursors, (1..=400).collect::<Vec<_>>());
    }

    #[test]
    fn bounded_event_text_truncates_utf8_without_breaking_characters() {
        let short = "short";
        assert_eq!(crate::protocol::bound_event_text(short), short);
        let long = "é".repeat(MAX_EVENT_TEXT_BYTES);
        let bounded = crate::protocol::bound_event_text(&long);
        assert!(bounded.len() <= MAX_EVENT_TEXT_BYTES);
        assert!(bounded.ends_with("...[truncated]"));
        assert!(bounded.is_char_boundary(bounded.len()));
    }

    #[tokio::test]
    async fn slow_subscriber_is_disconnected_with_explicit_error_without_blocking_others() {
        let clock: Clock = Arc::new(|| 1234);
        let hub = EventHub::new(2, clock);
        let mut slow = hub.subscribe();
        let mut fast = hub.subscribe();
        assert_eq!(hub.subscriber_count(), 2);

        let mut received = Vec::new();
        for index in 0..5u64 {
            hub.publish(
                "s1",
                EventRecord::ScratchpadPurged {
                    entries_cleared: index as usize,
                },
            );
            if let Ok(event) = fast.try_recv() {
                received.push(event.cursor);
            }
        }
        // The publisher never blocked and the draining subscriber kept up.
        assert_eq!(received, vec![1, 2, 3, 4, 5]);

        // The slow subscriber sees an explicit Lagged error, not unbounded growth.
        match slow.try_recv() {
            Err(broadcast::error::TryRecvError::Lagged(skipped)) => assert!(skipped >= 1),
            other => panic!("expected Lagged, got {other:?}"),
        }

        let (_shutdown_tx, shutdown_rx) = watch::channel(ShutdownPhase::Running);
        let stream_receiver = hub.subscribe();
        for index in 5..10u64 {
            hub.publish(
                "s1",
                EventRecord::ScratchpadPurged {
                    entries_cleared: index as usize,
                },
            );
        }
        let mut stream = Box::pin(sse_stream(
            stream_receiver,
            shutdown_rx,
            Duration::from_secs(60),
        ));
        let handshake = stream.next().await.unwrap().unwrap();
        assert_eq!(&handshake[..], b": connected\n\n");
        let mut frames = Vec::new();
        while let Some(frame) = tokio::time::timeout(Duration::from_millis(100), stream.next())
            .await
            .ok()
            .flatten()
        {
            frames.push(String::from_utf8(frame.unwrap().to_vec()).unwrap());
            if frames
                .iter()
                .any(|frame| frame.contains("subscriber_lagged"))
            {
                assert!(stream.next().await.is_none());
                break;
            }
        }
        assert!(
            frames
                .iter()
                .any(|frame| frame.contains("subscriber_lagged")),
            "frames: {frames:?}"
        );

        drop(stream);
        drop(slow);
        drop(fast);
        assert_eq!(hub.subscriber_count(), 0);
    }

    #[test]
    fn drivers_response_budget_covers_maximum_model_catalog() {
        let max_model = "m".repeat(tacet_drivers::models::MAX_MODEL_ID_BYTES);
        let models: Vec<Value> = (0..tacet_drivers::models::MAX_DISCOVERED_MODELS)
            .map(|_| Value::String(max_model.clone()))
            .collect();
        let mut drivers: Vec<Value> = (0..4)
            .map(|index| {
                json!({
                    "kind": format!("driver{index}"),
                    "label": "label",
                    "binary": "binary",
                    "detected": true,
                    "configured": true,
                    "active": index == 0,
                    "transport": "auto",
                    "quota": {"status": "available", "remaining_percent": null, "resets_at": null, "message": null},
                    "models": models.clone(),
                    "models_source": "detected",
                    "default_model": max_model.clone(),
                })
            })
            .collect();
        drivers.push(json!({
            "kind": "api",
            "label": "API key (optional)",
            "detected": false,
            "configured": false,
            "active": false,
            "transport": null,
            "quota": {"status": "not_applicable", "remaining_percent": null, "resets_at": null, "message": null},
            "models": tacet_drivers::fallback_models_owned(tacet_drivers::DriverKind::Api),
            "models_source": "fallback",
            "default_model": max_model.clone(),
        }));
        let bytes = serde_json::to_vec(&json!({"drivers": drivers})).unwrap();
        assert!(
            bytes.len() <= MAX_DRIVERS_RESPONSE_BYTES,
            "drivers response {} exceeds {}",
            bytes.len(),
            MAX_DRIVERS_RESPONSE_BYTES
        );
    }

    #[test]
    fn stream_event_serializes_stable_fields_and_metrics_summary() {
        let event = StreamEvent {
            schema_version: API_SCHEMA_VERSION,
            cursor: 7,
            timestamp: 1000,
            session_id: "s1".to_string(),
            event: EventRecord::TurnCompleted {
                final_answer: "done".to_string(),
                metrics: MetricsSummary {
                    prompt_tokens: 10,
                    completion_tokens: 2,
                    cached_tokens: 1,
                    total_tokens: 12,
                    tool_calls_count: 0,
                    raw_tool_chars: 0,
                    sent_tool_chars: 0,
                    tool_rust_ms: 0,
                    llm_ms: 5,
                    history_compactions: 0,
                    history_compacted_chars: 0,
                },
            },
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["cursor"], 7);
        assert_eq!(value["timestamp"], 1000);
        assert_eq!(value["session_id"], "s1");
        assert_eq!(value["type"], "turn_completed");
        assert_eq!(value["final_answer"], "done");
        assert_eq!(value["metrics"]["total_tokens"], 12);
        assert_eq!(value["metrics"]["llm_ms"], 5);
    }
}
