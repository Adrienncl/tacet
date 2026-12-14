//! Read-only local HTTP API for sessions, persisted metrics and live events.
//!
//! The server binds a loopback TCP listener only, serves `GET` under `/v1`,
//! rejects every other method with a structured `405` before touching state,
//! and reads SQLite through a connection opened read-only. SSE events fan out
//! through a bounded broadcast queue; lagging subscribers are disconnected with
//! an explicit error instead of blocking turns or buffering without bound.

use std::convert::Infallible;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard as StdMutexGuard};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::Router;
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tacet_store::Store;
use tokio::sync::{broadcast, watch};

use crate::daemon::{current_shutdown_phase, log_event, Clock, ShutdownPhase};
use crate::health::{HealthManager, HealthSnapshot};
use crate::protocol::EventRecord;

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
/// Maximum serialized byte length of one SSE `data:` JSON frame.
pub const MAX_SSE_EVENT_BYTES: usize = 64 * 1024;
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
/// Maximum serialized response bytes for a sessions page.
pub const MAX_LIST_RESPONSE_BYTES: usize = 256 * 1024;
/// Maximum serialized response bytes for `GET /v1/health`.
pub const MAX_HEALTH_RESPONSE_BYTES: usize = 16 * 1024;
const MAX_METRIC_SUMMARY_BYTES: usize = 64 * 1024;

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
    clock: Clock,
}

impl EventHub {
    pub(crate) fn new(capacity: usize, clock: Clock) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(1));
        Self {
            sender,
            next_cursor: AtomicU64::new(0),
            clock,
        }
    }

    pub(crate) fn publish(&self, session_id: &str, mut event: EventRecord) {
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

/// Shared state for the read-only HTTP handlers.
#[derive(Clone)]
pub(crate) struct ApiState {
    store: Arc<StdMutex<Store>>,
    health: Arc<StdMutex<HealthManager>>,
    events: Arc<EventHub>,
    shutdown: watch::Receiver<ShutdownPhase>,
    keepalive: Duration,
}

impl ApiState {
    pub(crate) fn new(
        store: Arc<StdMutex<Store>>,
        health: Arc<StdMutex<HealthManager>>,
        events: Arc<EventHub>,
        shutdown: watch::Receiver<ShutdownPhase>,
        keepalive: Duration,
    ) -> Self {
        Self {
            store,
            health,
            events,
            shutdown,
            keepalive,
        }
    }
}

pub(crate) fn router(state: ApiState) -> Router {
    Router::new().fallback(handle_request).with_state(state)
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

async fn handle_request(State(state): State<ApiState>, request: Request) -> Response {
    if request.method() != Method::GET {
        let mut response = error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "only GET is allowed on the read-only API",
        );
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET"));
        return response;
    }

    let uri = request.uri();
    let path = uri.path();
    if path.len() > MAX_PATH_BYTES {
        return error_response(
            StatusCode::BAD_REQUEST,
            "request_too_large",
            format!("request path exceeds {MAX_PATH_BYTES} bytes"),
        );
    }
    let params = match parse_query(uri.query()) {
        Ok(params) => params,
        Err(failure) => return failure_response(failure),
    };
    let segments: Vec<&str> = path.split('/').collect();
    let result = match segments.as_slice() {
        ["", "v1", "health"] => handle_health(&state),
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
        ["", "v1", "events"] => Ok(handle_events(&state)),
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

fn handle_health(state: &ApiState) -> Result<Response, ApiFailure> {
    let snapshot: HealthSnapshot = lock_health(&state.health).snapshot();
    Ok(respond_json(
        StatusCode::OK,
        &snapshot,
        MAX_HEALTH_RESPONSE_BYTES,
    ))
}

fn handle_sessions(state: &ApiState, params: &[(String, String)]) -> Result<Response, ApiFailure> {
    let limit = parse_limit(params, DEFAULT_SESSIONS_LIMIT, MAX_SESSIONS_LIMIT)?;
    let (before_updated_at, before_id) = parse_sessions_before(params)?;
    let rows = {
        let store = lock_store(&state.store);
        store
            .list_sessions(
                limit.saturating_add(1),
                before_updated_at,
                before_id.as_deref(),
            )
            .map_err(|_| store_failure("list_sessions"))?
    };
    let has_more = rows.len() > limit;
    let mut sessions = Vec::with_capacity(rows.len().min(limit));
    for row in rows.into_iter().take(limit) {
        sessions.push(SessionJson {
            id: row.id,
            created_at: row.created_at,
            updated_at: row.updated_at,
            message_count: row.message_count,
            archived_count: row.archived_count,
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

fn handle_session_detail(state: &ApiState, session_id: &str) -> Result<Response, ApiFailure> {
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
    let messages = store
        .load_messages(session_id)
        .map_err(|_| store_failure("load_messages"))?;
    drop(store);
    let messages = messages
        .into_iter()
        .map(|message| MessageJson {
            position: message.position,
            role: message.role.as_str().to_string(),
            content: message.content,
            created_at: message.created_at,
        })
        .collect();
    let response = SessionDetailResponse {
        session: SessionMetaJson {
            id: session.id,
            created_at: session.created_at,
            updated_at: session.updated_at,
        },
        messages,
    };
    Ok(respond_json(
        StatusCode::OK,
        &response,
        MAX_SESSION_DETAIL_RESPONSE_BYTES,
    ))
}

fn handle_archive(
    state: &ApiState,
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

fn handle_metrics(
    state: &ApiState,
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

fn handle_events(state: &ApiState) -> Response {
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
}

#[derive(Serialize)]
struct MessageJson {
    position: u32,
    role: String,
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
