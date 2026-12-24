//! Incremental SSE parser, bounded FIFO buffer and reconnecting live controller.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::sync::watch;

use crate::client::ApiClient;
use crate::config::ApiConfig;
use crate::error::{DashboardError, ErrorKind};
use crate::models::{MetricsSummary, StreamEnvelope};
use crate::view::{
    live_event_view, LiveEventView, LiveStatusView, LiveUpdate, StreamStatus, MAX_LIVE_EVENTS,
};

/// Maximum byte size of one SSE `data:` payload accepted by the dashboard.
pub const MAX_SSE_FRAME_BYTES: usize = 64 * 1024;
const MAX_SSE_PENDING_BYTES: usize = MAX_SSE_FRAME_BYTES + 4096;

fn protocol_error(message: impl Into<String>) -> DashboardError {
    DashboardError::new(ErrorKind::Protocol, message)
}

/// Parsed SSE frame with optional event name and joined `data:` lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    pub event: Option<String>,
    pub data: String,
}

/// One item emitted by the incremental parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseItem {
    Comment,
    Frame(SseFrame),
}

/// Incremental SSE parser with a hard per-frame byte bound.
#[derive(Debug, Default)]
pub struct SseParser {
    pending: Vec<u8>,
    event: Option<String>,
    data: String,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds arbitrary chunks (including partial UTF-8 lines) and returns complete items.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<SseItem>, DashboardError> {
        self.pending.extend_from_slice(chunk);
        let mut items = Vec::new();
        loop {
            let Some(pos) = self.pending.iter().position(|byte| *byte == b'\n') else {
                if self.pending.len() > MAX_SSE_PENDING_BYTES {
                    return Err(protocol_error(
                        "Flux live invalide : ligne SSE trop volumineuse.",
                    ));
                }
                break;
            };
            let mut line: Vec<u8> = self.pending.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.process_line(&line, &mut items)?;
            if self.pending.len() > MAX_SSE_PENDING_BYTES {
                return Err(protocol_error(
                    "Flux live invalide : ligne SSE trop volumineuse.",
                ));
            }
        }
        Ok(items)
    }

    fn process_line(
        &mut self,
        line: &[u8],
        items: &mut Vec<SseItem>,
    ) -> Result<(), DashboardError> {
        if line.is_empty() {
            if self.event.is_some() || !self.data.is_empty() {
                let frame = SseFrame {
                    event: self.event.take(),
                    data: std::mem::take(&mut self.data),
                };
                items.push(SseItem::Frame(frame));
            }
            return Ok(());
        }
        if line[0] == b':' {
            items.push(SseItem::Comment);
            return Ok(());
        }
        let text = std::str::from_utf8(line)
            .map_err(|_| protocol_error("Flux live invalide : texte SSE non UTF-8."))?;
        let (field, mut value) = match text.split_once(':') {
            Some((field, value)) => (field, value),
            None => (text, ""),
        };
        if let Some(stripped) = value.strip_prefix(' ') {
            value = stripped;
        }
        match field {
            "data" => {
                if self.data.len().saturating_add(value.len() + 1) > MAX_SSE_FRAME_BYTES {
                    return Err(protocol_error(
                        "Flux live invalide : trame SSE trop volumineuse.",
                    ));
                }
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
            }
            "event" => {
                if value.len() > 256 {
                    return Err(protocol_error(
                        "Flux live invalide : nom d'événement trop long.",
                    ));
                }
                self.event = Some(value.to_string());
            }
            _ => {}
        }
        Ok(())
    }
}

/// Parses the JSON `data:` payload of a daemon SSE event.
pub fn parse_stream_envelope(data: &str) -> Result<StreamEnvelope, DashboardError> {
    #[derive(Deserialize)]
    struct RawEnvelope {
        schema_version: u32,
        cursor: u64,
        timestamp: i64,
        session_id: String,
        #[serde(flatten)]
        rest: Map<String, Value>,
    }
    let raw: RawEnvelope = serde_json::from_str(data)
        .map_err(|_| protocol_error("Flux live invalide : événement JSON illisible."))?;
    if raw.schema_version != 1 {
        return Err(protocol_error(format!(
            "Flux live invalide : version de schéma {} non prise en charge.",
            raw.schema_version
        )));
    }
    let mut rest = raw.rest;
    let event_type = rest
        .remove("type")
        .and_then(|value| value.as_str().map(str::to_string))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| protocol_error("Flux live invalide : type d'événement manquant."))?;
    let metrics = match rest.get("metrics") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            serde_json::from_value::<MetricsSummary>(value.clone())
                .map_err(|_| protocol_error("Flux live invalide : métriques illisibles."))?,
        ),
    };
    Ok(StreamEnvelope {
        schema_version: raw.schema_version,
        cursor: raw.cursor,
        timestamp: raw.timestamp,
        session_id: raw.session_id,
        event_type,
        payload: Value::Object(rest),
        metrics,
    })
}

/// FIFO bounded buffer retaining at most `capacity` live events.
#[derive(Debug, Clone)]
pub struct BoundedEventBuffer {
    capacity: usize,
    events: VecDeque<LiveEventView>,
}

impl BoundedEventBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            events: VecDeque::new(),
        }
    }

    pub fn with_default_capacity() -> Self {
        Self::new(MAX_LIVE_EVENTS)
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Appends an event, evicting the oldest when at capacity.
    pub fn push(&mut self, event: LiveEventView) {
        if self.events.len() >= self.capacity {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    pub fn snapshot(&self) -> Vec<LiveEventView> {
        self.events.iter().cloned().collect()
    }

    pub fn drain_ordered(&mut self) -> Vec<LiveEventView> {
        self.events.drain(..).collect()
    }

    fn clear(&mut self) {
        self.events.clear();
    }
}

/// Bounded exponential backoff policy for SSE reconnects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub multiplier: u32,
    pub max_attempts: u32,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(5),
            multiplier: 2,
            max_attempts: 5,
        }
    }
}

impl ReconnectPolicy {
    /// Delay before the given 1-based reconnect attempt, capped at `max_backoff`.
    pub fn delay_for(&self, attempt: u32) -> Duration {
        if attempt == 0 {
            return Duration::ZERO;
        }
        let max_backoff = self.max_backoff.max(self.initial_backoff);
        let mut delay = self.initial_backoff.min(max_backoff);
        let multiplier = self.multiplier.max(1);
        for _ in 1..attempt {
            if delay >= max_backoff {
                return max_backoff;
            }
            delay = delay.saturating_mul(multiplier).min(max_backoff);
        }
        delay.min(max_backoff)
    }
}

/// Options for a live SSE subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveOptions {
    pub reconnect: ReconnectPolicy,
    pub buffer_capacity: usize,
}

impl Default for LiveOptions {
    fn default() -> Self {
        Self {
            reconnect: ReconnectPolicy::default(),
            buffer_capacity: MAX_LIVE_EVENTS,
        }
    }
}

/// Injectable sleeper so reconnect tests never rely on real wall-clock waits.
pub trait Sleeper: Send + Sync + 'static {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
}

/// Production sleeper using `tokio::time::sleep`.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioSleeper;

impl Sleeper for TokioSleeper {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// Receives every live update emitted by the controller.
pub type LiveSink = Arc<dyn Fn(LiveUpdate) + Send + Sync + 'static>;

struct LiveState {
    status: StreamStatus,
    paused: bool,
    buffered: BoundedEventBuffer,
    last_error: Option<String>,
    running: bool,
}

struct LiveShared {
    state: Mutex<LiveState>,
    sink: LiveSink,
    stop_tx: watch::Sender<bool>,
    done_tx: watch::Sender<bool>,
}

impl LiveShared {
    fn new(options: &LiveOptions, sink: LiveSink) -> Self {
        let (stop_tx, _) = watch::channel(false);
        let (done_tx, _) = watch::channel(false);
        Self {
            state: Mutex::new(LiveState {
                status: StreamStatus::Stopped,
                paused: false,
                buffered: BoundedEventBuffer::new(options.buffer_capacity),
                last_error: None,
                running: false,
            }),
            sink,
            stop_tx,
            done_tx,
        }
    }

    fn lock(&self) -> MutexGuard<'_, LiveState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn status_update(state: &LiveState, detail: Option<String>) -> LiveUpdate {
    LiveUpdate::Status {
        status: state.status,
        label: state.status.label_fr().to_string(),
        paused: state.paused,
        buffered: state.buffered.len(),
        detail,
    }
}

fn emit_status(shared: &LiveShared, status: StreamStatus, detail: Option<String>) {
    let mut state = shared.lock();
    state.status = status;
    state.running = !matches!(status, StreamStatus::Stopped);
    if matches!(status, StreamStatus::Live) {
        state.last_error = None;
    }
    if matches!(status, StreamStatus::Stopped) {
        state.paused = false;
        state.buffered.clear();
    }
    if matches!(status, StreamStatus::Reconnecting | StreamStatus::Stopped) {
        if let Some(message) = &detail {
            if matches!(status, StreamStatus::Stopped) || state.last_error.is_none() {
                state.last_error = Some(message.clone());
            }
        }
    }
    let update = status_update(&state, detail);
    (shared.sink)(update);
}

fn emit_notice(shared: &LiveShared, level: &str, message: String) {
    let state = shared.lock();
    let update = LiveUpdate::Notice {
        level: level.to_string(),
        message,
        buffered: state.buffered.len(),
    };
    (shared.sink)(update);
}

fn publish_event(shared: &LiveShared, event: LiveEventView) {
    let mut state = shared.lock();
    if state.paused {
        // Never buffer ephemeral streaming token chunks so durable events are not evicted.
        if event.event_type != "answer_delta" {
            state.buffered.push(event);
        }
        return;
    }
    let buffered = state.buffered.len();
    let update = LiveUpdate::Event {
        event: Box::new(event),
        paused: false,
        buffered,
    };
    (shared.sink)(update);
}

fn mark_done(shared: &LiveShared) {
    shared.done_tx.send_replace(true);
}

/// Control handle for a running live subscription.
pub struct LiveControl {
    shared: Arc<LiveShared>,
}

impl LiveControl {
    pub fn snapshot(&self) -> LiveStatusView {
        let state = self.shared.lock();
        LiveStatusView {
            status: state.status,
            label: state.status.label_fr().to_string(),
            paused: state.paused,
            buffered: state.buffered.len(),
            last_error: state.last_error.clone(),
            running: state.running,
        }
    }

    /// While paused, incoming events are kept in the bounded FIFO buffer.
    pub fn pause(&self) -> LiveStatusView {
        {
            let mut state = self.shared.lock();
            if !state.paused {
                state.paused = true;
                let detail = if state.running {
                    Some(format!(
                        "Flux en pause : les événements restent en mémoire ({} max).",
                        state.buffered.capacity()
                    ))
                } else {
                    None
                };
                let update = status_update(&state, detail);
                (self.shared.sink)(update);
            }
        }
        self.snapshot()
    }

    /// Resumes emission, replaying buffered events in FIFO order before live ones.
    pub fn resume(&self) -> LiveStatusView {
        {
            let mut state = self.shared.lock();
            if state.paused {
                state.paused = false;
                let buffered = state.buffered.drain_ordered();
                for event in buffered {
                    let update = LiveUpdate::Event {
                        event: Box::new(event),
                        paused: false,
                        buffered: state.buffered.len(),
                    };
                    (self.shared.sink)(update);
                }
                let update = status_update(&state, None);
                (self.shared.sink)(update);
            }
        }
        self.snapshot()
    }

    /// Signals cancellation; the stream is dropped and the task emits `stopped`.
    pub fn stop(&self) {
        self.shared.stop_tx.send_replace(true);
    }

    /// Waits until the background task has finished cleanup.
    pub async fn wait_stopped(&self) {
        let mut rx = self.shared.done_tx.subscribe();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }

    /// Bounded buffered events snapshot (primarily for tests and diagnostics).
    pub fn buffered_events(&self) -> Vec<LiveEventView> {
        self.shared.lock().buffered.snapshot()
    }
}

/// Spawns a live SSE subscription with production defaults.
pub fn spawn_live_stream(config: ApiConfig, options: LiveOptions, sink: LiveSink) -> LiveControl {
    match ApiClient::new(&config) {
        Ok(client) => spawn_live_stream_with_client(client, options, sink, TokioSleeper),
        Err(err) => failed_live_control(&options, sink, err.message),
    }
}

fn failed_live_control(options: &LiveOptions, sink: LiveSink, message: String) -> LiveControl {
    let shared = Arc::new(LiveShared::new(options, sink));
    emit_notice(&shared, "error", message.clone());
    emit_status(&shared, StreamStatus::Stopped, Some(message));
    mark_done(&shared);
    LiveControl { shared }
}

/// Spawns a live SSE subscription with an explicit client and sleeper.
pub fn spawn_live_stream_with_client<S: Sleeper>(
    client: ApiClient,
    options: LiveOptions,
    sink: LiveSink,
    sleeper: S,
) -> LiveControl {
    let shared = Arc::new(LiveShared::new(&options, sink));
    {
        let mut state = shared.lock();
        state.status = StreamStatus::Connecting;
        state.running = true;
        state.last_error = None;
        let update = status_update(&state, None);
        (shared.sink)(update);
    }
    let task_shared = Arc::clone(&shared);
    tokio::spawn(async move {
        run_live_task(client, options, Arc::clone(&task_shared), sleeper).await;
        mark_done(&task_shared);
    });
    LiveControl { shared }
}

fn extract_sse_error_code(data: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct ErrorEnvelope {
        error: ErrorDetail,
    }
    #[derive(Deserialize)]
    struct ErrorDetail {
        code: String,
    }
    let envelope: ErrorEnvelope = serde_json::from_str(data).ok()?;
    let code = envelope.error.code;
    if code.is_empty()
        || code.len() > 48
        || !code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return None;
    }
    Some(code)
}

async fn run_live_task<S: Sleeper>(
    client: ApiClient,
    options: LiveOptions,
    shared: Arc<LiveShared>,
    sleeper: S,
) {
    let mut stop_rx = shared.stop_tx.subscribe();
    let base_url = client.base_url().to_string();
    let policy = options.reconnect;
    let mut attempt: u32 = 0;

    loop {
        if *stop_rx.borrow() {
            break;
        }
        let connect_result = {
            let connect = client.connect_events();
            tokio::pin!(connect);
            tokio::select! {
                biased;
                _ = stop_rx.changed() => break,
                result = &mut connect => result,
            }
        };

        let mut disconnect_detail: Option<String> = None;
        match connect_result {
            Ok(mut response) => {
                emit_status(&shared, StreamStatus::Live, None);
                let mut parser = SseParser::new();
                loop {
                    let chunk = tokio::select! {
                        biased;
                        _ = stop_rx.changed() => break,
                        chunk = response.chunk() => chunk,
                    };
                    match chunk {
                        Ok(Some(bytes)) => match parser.feed(&bytes) {
                            Ok(items) => {
                                let mut should_reconnect = false;
                                for item in items {
                                    match item {
                                        SseItem::Comment => {}
                                        SseItem::Frame(frame) => {
                                            if frame.event.as_deref() == Some("error") {
                                                let message = match extract_sse_error_code(&frame.data).as_deref() {
                                                    Some("subscriber_lagged") => "Le daemon a signalé un abonné en retard (subscriber_lagged). Reconnexion…".to_string(),
                                                    Some(code) => format!("Erreur du flux SSE ({code}). Reconnexion…"),
                                                    None => "Erreur du flux SSE signalée par le daemon. Reconnexion…".to_string(),
                                                };
                                                emit_notice(&shared, "error", message.clone());
                                                disconnect_detail = Some(message);
                                                should_reconnect = true;
                                                break;
                                            }
                                            match parse_stream_envelope(&frame.data) {
                                                Ok(envelope) => {
                                                    attempt = 0;
                                                    publish_event(
                                                        &shared,
                                                        live_event_view(&envelope),
                                                    );
                                                }
                                                Err(err) => {
                                                    emit_notice(
                                                        &shared,
                                                        "error",
                                                        err.message.clone(),
                                                    );
                                                    disconnect_detail = Some(err.message);
                                                    should_reconnect = true;
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                                if should_reconnect {
                                    break;
                                }
                            }
                            Err(err) => {
                                emit_notice(&shared, "error", err.message.clone());
                                disconnect_detail = Some(err.message);
                                break;
                            }
                        },
                        Ok(None) => {
                            disconnect_detail = Some(
                                "Connexion SSE interrompue par le daemon ; reconnexion…"
                                    .to_string(),
                            );
                            break;
                        }
                        Err(_) => {
                            disconnect_detail = Some(format!(
                                "Flux live interrompu : erreur réseau avec le daemon local ({base_url})."
                            ));
                            break;
                        }
                    }
                }
                if *stop_rx.borrow() {
                    break;
                }
            }
            Err(err) => {
                emit_notice(&shared, "error", err.message.clone());
                disconnect_detail = Some(err.message);
            }
        }

        if *stop_rx.borrow() {
            break;
        }
        attempt = attempt.saturating_add(1);
        if policy.max_attempts == 0 || attempt > policy.max_attempts {
            let detail = format!(
                "Flux live arrêté après {} tentative(s) de reconnexion.",
                policy.max_attempts
            );
            emit_notice(&shared, "error", detail.clone());
            emit_status(&shared, StreamStatus::Stopped, Some(detail));
            return;
        }
        let delay = policy.delay_for(attempt);
        let detail = match disconnect_detail {
            Some(message) => format!(
                "{message} Tentative {}/{} dans {} ms.",
                attempt,
                policy.max_attempts,
                delay.as_millis()
            ),
            None => format!(
                "Reconnexion {}/{} dans {} ms…",
                attempt,
                policy.max_attempts,
                delay.as_millis()
            ),
        };
        emit_status(&shared, StreamStatus::Reconnecting, Some(detail));
        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            _ = sleeper.sleep(delay) => {}
        }
    }

    emit_status(&shared, StreamStatus::Stopped, None);
}

/// Convenience constructor for tests that want an `ApiConfig` from a loopback URL.
pub fn loopback_config(url: &str) -> Result<ApiConfig, DashboardError> {
    ApiConfig::parse(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_event(cursor: u64) -> LiveEventView {
        LiveEventView {
            schema_version: 1,
            cursor,
            cursor_label: format!("curseur {cursor}"),
            timestamp: 0,
            time_label: String::new(),
            session_id: "s".to_string(),
            event_type: "turn_started".to_string(),
            event_label: "Tour démarré".to_string(),
            detail: None,
            metrics: None,
            summary: String::new(),
        }
    }

    #[test]
    fn buffer_is_fifo_and_evicts_oldest_at_capacity() {
        let mut buffer = BoundedEventBuffer::new(3);
        for cursor in 1..=5 {
            buffer.push(sample_event(cursor));
        }
        assert_eq!(buffer.len(), 3);
        let cursors: Vec<u64> = buffer.snapshot().iter().map(|event| event.cursor).collect();
        assert_eq!(cursors, vec![3, 4, 5]);
        buffer.push(sample_event(6));
        let cursors: Vec<u64> = buffer.snapshot().iter().map(|event| event.cursor).collect();
        assert_eq!(cursors, vec![4, 5, 6]);
    }

    #[test]
    fn default_buffer_caps_at_500_events() {
        let mut buffer = BoundedEventBuffer::with_default_capacity();
        assert_eq!(buffer.capacity(), 500);
        for cursor in 1..=600 {
            buffer.push(sample_event(cursor));
        }
        assert_eq!(buffer.len(), 500);
        let snapshot = buffer.snapshot();
        assert_eq!(snapshot.first().unwrap().cursor, 101);
        assert_eq!(snapshot.last().unwrap().cursor, 600);
    }

    #[test]
    fn parser_handles_partial_chunks_comments_crlf_and_multiline_data() {
        let mut parser = SseParser::new();
        let mut items = Vec::new();
        assert!(parser.feed(b": connected\r").unwrap().is_empty());
        items.extend(parser.feed(b"\n\r\n").unwrap());
        assert_eq!(items, vec![SseItem::Comment]);
        items.clear();
        items.extend(parser.feed(b"data: {\"a\":").unwrap());
        assert!(items.is_empty());
        items.extend(parser.feed(b"1}\n\n").unwrap());
        assert_eq!(
            items,
            vec![SseItem::Frame(SseFrame {
                event: None,
                data: "{\"a\":1}".to_string()
            })]
        );
        items.clear();
        items.extend(
            parser
                .feed(b"event: custom\ndata: line1\ndata: line2\n\n")
                .unwrap(),
        );
        assert_eq!(
            items,
            vec![SseItem::Frame(SseFrame {
                event: Some("custom".to_string()),
                data: "line1\nline2".to_string()
            })]
        );
    }

    #[test]
    fn parser_rejects_oversized_frames() {
        let mut parser = SseParser::new();
        let mut chunk = b"data: ".to_vec();
        chunk.extend(std::iter::repeat_n(b'x', MAX_SSE_FRAME_BYTES + 10));
        chunk.extend_from_slice(b"\n\n");
        let err = parser.feed(&chunk).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Protocol);
        assert!(err.message.contains("trop volumineuse"));
    }

    #[test]
    fn parser_rejects_malformed_utf8() {
        let mut parser = SseParser::new();
        let err = parser.feed(b"data: \xff\xfe\n\n").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Protocol);
    }

    #[test]
    fn envelope_parser_validates_schema_type_and_metrics() {
        let valid = r#"{"schema_version":1,"cursor":7,"timestamp":1000,"session_id":"s1","type":"turn_completed","final_answer":"ok","metrics":{"prompt_tokens":10,"completion_tokens":2,"cached_tokens":1,"total_tokens":12,"tool_calls_count":0,"raw_tool_chars":0,"sent_tool_chars":0,"tool_rust_ms":0,"llm_ms":5,"history_compactions":0,"history_compacted_chars":0}}"#;
        let envelope = parse_stream_envelope(valid).unwrap();
        assert_eq!(envelope.cursor, 7);
        assert_eq!(envelope.session_id, "s1");
        assert_eq!(envelope.event_type, "turn_completed");
        assert_eq!(envelope.metrics.as_ref().unwrap().total_tokens, 12);

        for invalid in [
            "not json",
            r#"{"schema_version":2,"cursor":1,"timestamp":0,"session_id":"s","type":"turn_started"}"#,
            r#"{"schema_version":1,"cursor":1,"timestamp":0,"session_id":"s"}"#,
            r#"{"schema_version":1,"cursor":1,"timestamp":0,"session_id":"s","type":"turn_completed","metrics":{}}"#,
        ] {
            let err = parse_stream_envelope(invalid).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Protocol, "payload: {invalid}");
        }
    }

    #[test]
    fn reconnect_backoff_is_exponential_and_capped() {
        let policy = ReconnectPolicy {
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_millis(350),
            multiplier: 3,
            max_attempts: 5,
        };
        assert_eq!(policy.delay_for(0), Duration::ZERO);
        assert_eq!(policy.delay_for(1), Duration::from_millis(100));
        assert_eq!(policy.delay_for(2), Duration::from_millis(300));
        assert_eq!(policy.delay_for(3), Duration::from_millis(350));
        assert_eq!(policy.delay_for(10), Duration::from_millis(350));

        let defaults = ReconnectPolicy::default();
        assert_eq!(defaults.delay_for(1), Duration::from_millis(250));
        assert_eq!(defaults.delay_for(2), Duration::from_millis(500));
        assert_eq!(defaults.delay_for(5), Duration::from_secs(4));
        assert_eq!(defaults.delay_for(20), Duration::from_secs(5));
    }

    #[test]
    fn answer_delta_maps_verbatim_and_is_not_buffered_while_paused() {
        let raw = r#"{"schema_version":1,"cursor":42,"timestamp":1000,"session_id":"s1","type":"answer_delta","delta":"hello "}"#;
        let envelope = parse_stream_envelope(raw).unwrap();
        let view = live_event_view(&envelope);
        assert_eq!(view.event_type, "answer_delta");
        assert_eq!(view.detail.as_deref(), Some("hello "));
        assert_eq!(view.summary, "hello ");

        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let shared = LiveShared::new(
            &LiveOptions {
                buffer_capacity: 4,
                ..LiveOptions::default()
            },
            Arc::new(move |update| seen_clone.lock().unwrap().push(update)),
        );
        shared.lock().paused = true;
        publish_event(&shared, view);
        assert!(shared.lock().buffered.is_empty());
        assert!(seen.lock().unwrap().is_empty());
    }
}
