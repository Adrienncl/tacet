mod support;

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use support::{sse_frame, sse_named_frame, wait_for, write_error, write_sse_headers, TestServer};
use tacet_dashboard::client::{ApiClient, ClientLimits};
use tacet_dashboard::config::ApiConfig;
use tacet_dashboard::sse::{
    spawn_live_stream_with_client, LiveOptions, LiveSink, ReconnectPolicy, Sleeper,
};
use tacet_dashboard::view::{LiveUpdate, StreamStatus};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

#[derive(Clone, Default)]
struct RecordingSleeper {
    sleeps: Arc<Mutex<Vec<Duration>>>,
}

impl Sleeper for RecordingSleeper {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        self.sleeps.lock().unwrap().push(duration);
        Box::pin(async {})
    }
}

impl RecordingSleeper {
    fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

type Updates = Arc<Mutex<Vec<LiveUpdate>>>;

fn recording_sink() -> (Updates, LiveSink) {
    let updates: Updates = Arc::new(Mutex::new(Vec::new()));
    let sink_updates = Arc::clone(&updates);
    let sink: LiveSink = Arc::new(move |update| {
        sink_updates.lock().unwrap().push(update);
    });
    (updates, sink)
}

fn statuses(updates: &Updates) -> Vec<StreamStatus> {
    updates
        .lock()
        .unwrap()
        .iter()
        .filter_map(|update| match update {
            LiveUpdate::Status { status, .. } => Some(*status),
            _ => None,
        })
        .collect()
}

fn event_cursors(updates: &Updates) -> Vec<u64> {
    updates
        .lock()
        .unwrap()
        .iter()
        .filter_map(|update| match update {
            LiveUpdate::Event { event, .. } => Some(event.cursor),
            _ => None,
        })
        .collect()
}

fn notices(updates: &Updates) -> Vec<String> {
    updates
        .lock()
        .unwrap()
        .iter()
        .filter_map(|update| match update {
            LiveUpdate::Notice { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn live_client(server: &TestServer) -> ApiClient {
    let config = ApiConfig::parse(&server.base_url()).unwrap();
    let limits = ClientLimits {
        request_timeout: Duration::from_secs(2),
        connect_timeout: Duration::from_secs(2),
        ..ClientLimits::default()
    };
    ApiClient::with_limits(&config, limits).unwrap()
}

fn event_frame(
    cursor: u64,
    session_id: &str,
    timestamp: i64,
    event_type: &str,
    extra: Value,
) -> Vec<u8> {
    let mut object = json!({
        "schema_version": 1,
        "cursor": cursor,
        "timestamp": timestamp,
        "session_id": session_id,
        "type": event_type
    });
    if let (Some(target), Some(extra_object)) = (object.as_object_mut(), extra.as_object()) {
        for (key, value) in extra_object {
            target.insert(key.clone(), value.clone());
        }
    }
    sse_frame(&object)
}

fn sample_metrics() -> Value {
    json!({
        "prompt_tokens": 10,
        "completion_tokens": 2,
        "cached_tokens": 1,
        "total_tokens": 12,
        "tool_calls_count": 1,
        "raw_tool_chars": 500,
        "sent_tool_chars": 100,
        "tool_rust_ms": 3,
        "llm_ms": 120,
        "history_compactions": 0,
        "history_compacted_chars": 0
    })
}

struct SseHarness {
    server: TestServer,
    connections: mpsc::UnboundedReceiver<(TcpStream, support::Request)>,
}

async fn start_sse_server() -> SseHarness {
    let (tx, rx) = mpsc::unbounded_channel();
    let server = TestServer::start(move |request, mut stream| {
        let tx = tx.clone();
        async move {
            if request.path == "/v1/events" {
                write_sse_headers(&mut stream).await;
                let _ = tx.send((stream, request));
            } else {
                write_error(&mut stream, 404, "not_found", "unknown route").await;
            }
        }
    })
    .await;
    SseHarness {
        server,
        connections: rx,
    }
}

async fn next_connection(
    rx: &mut mpsc::UnboundedReceiver<(TcpStream, support::Request)>,
) -> (TcpStream, support::Request) {
    tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .expect("timed out waiting for SSE connection")
        .expect("SSE channel closed")
}

#[tokio::test]
async fn ordered_live_events_carry_session_time_cursor_and_metrics() {
    let mut harness = start_sse_server().await;
    let client = live_client(&harness.server);
    let (updates, sink) = recording_sink();
    let sleeper = RecordingSleeper::default();
    let control =
        spawn_live_stream_with_client(client, LiveOptions::default(), sink, sleeper.clone());

    let (mut stream, request) = next_connection(&mut harness.connections).await;
    assert_eq!(request.method, "GET");
    assert_eq!(request.header("accept"), Some("text/event-stream"));

    let frames = [
        b": connected\n\n".to_vec(),
        event_frame(1, "demo", 1_700_000_000, "turn_started", json!({})),
        event_frame(
            2,
            "demo",
            1_700_000_001,
            "tool_started",
            json!({"tool_name": "list_files", "arguments_json": "{}"}),
        ),
        event_frame(
            3,
            "demo",
            1_700_000_002,
            "tool_completed",
            json!({
                "tool_name": "list_files",
                "duration_ms": 4,
                "raw_chars": 100,
                "sent_chars": 50,
                "vault_id": 2
            }),
        ),
        event_frame(
            4,
            "demo",
            1_700_000_003,
            "turn_completed",
            json!({"final_answer": "secret answer", "metrics": sample_metrics()}),
        ),
        event_frame(
            5,
            "scheduler-session",
            1_700_000_004,
            "scheduler_run_finished",
            json!({
                "job_id": "job1",
                "outcome": "success",
                "tokens": 12,
                "error_code": null,
                "next_run_at": 1_700_000_100
            }),
        ),
    ];
    for frame in frames {
        stream.write_all(&frame).await.unwrap();
    }
    stream.flush().await.unwrap();

    wait_for(
        || event_cursors(&updates) == vec![1, 2, 3, 4, 5],
        "five ordered events",
    )
    .await;
    let updates_snapshot = updates.lock().unwrap().clone();
    assert_eq!(
        statuses(&updates),
        vec![StreamStatus::Connecting, StreamStatus::Live]
    );
    let events: Vec<_> = updates_snapshot
        .iter()
        .filter_map(|update| match update {
            LiveUpdate::Event { event, .. } => Some(event.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(events[0].session_id, "demo");
    assert_eq!(events[0].time_label, "2023-11-14 22:13:20 UTC");
    assert_eq!(events[0].event_label, "Tour démarré");
    assert_eq!(
        events[2].detail.as_deref(),
        Some("Outil : list_files · 4 ms · 100 → 50 car. · vault#2")
    );
    let completed = &events[3];
    assert_eq!(completed.event_label, "Tour terminé");
    assert_eq!(completed.session_id, "demo");
    let metrics = completed.metrics.as_ref().unwrap();
    assert_eq!(metrics.total_tokens_label, "12 tokens");
    assert_eq!(metrics.durations_label, "Rust 3 ms · LLM 120 ms");
    assert!(completed.summary.contains("12 tokens"));
    assert!(!completed.summary.contains("secret answer"));
    assert_eq!(events[4].session_id, "scheduler-session");
    assert_eq!(events[4].event_label, "Job planifié terminé");
    assert!(events[4].summary.contains("job1"));
    assert_eq!(sleeper.sleeps(), Vec::<Duration>::new());

    control.stop();
    tokio::time::timeout(Duration::from_secs(2), control.wait_stopped())
        .await
        .expect("live task should stop");
    assert_eq!(statuses(&updates).last(), Some(&StreamStatus::Stopped));
}

#[tokio::test]
async fn reconnect_after_server_disconnect_works_with_recorded_backoff() {
    let mut harness = start_sse_server().await;
    let client = live_client(&harness.server);
    let (updates, sink) = recording_sink();
    let sleeper = RecordingSleeper::default();
    let options = LiveOptions {
        reconnect: ReconnectPolicy {
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(100),
            multiplier: 2,
            max_attempts: 3,
        },
        buffer_capacity: 500,
    };
    let control = spawn_live_stream_with_client(client, options, sink, sleeper.clone());

    let (mut first, _) = next_connection(&mut harness.connections).await;
    first
        .write_all(&event_frame(1, "demo", 100, "turn_started", json!({})))
        .await
        .unwrap();
    first.flush().await.unwrap();
    wait_for(|| event_cursors(&updates) == vec![1], "first live event").await;

    // Close the first SSE connection without sending a stop request.
    drop(first);
    wait_for(
        || statuses(&updates).contains(&StreamStatus::Reconnecting),
        "reconnecting status",
    )
    .await;

    let (mut second, _) = next_connection(&mut harness.connections).await;
    second
        .write_all(&event_frame(
            2,
            "demo",
            101,
            "turn_completed",
            json!({"final_answer": "ok", "metrics": sample_metrics()}),
        ))
        .await
        .unwrap();
    second.flush().await.unwrap();
    wait_for(
        || event_cursors(&updates) == vec![1, 2],
        "second live event",
    )
    .await;
    assert_eq!(sleeper.sleeps(), vec![Duration::from_millis(10)]);
    let status_trace = statuses(&updates);
    assert!(status_trace.starts_with(&[
        StreamStatus::Connecting,
        StreamStatus::Live,
        StreamStatus::Reconnecting,
        StreamStatus::Live,
    ]));

    control.stop();
    tokio::time::timeout(Duration::from_secs(2), control.wait_stopped())
        .await
        .expect("live task should stop");
    assert_eq!(statuses(&updates).last(), Some(&StreamStatus::Stopped));
}

#[tokio::test]
async fn reconnect_is_bounded_with_capped_exponential_backoff() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let recorded_attempts = Arc::clone(&attempts);
    let server = TestServer::start(move |request, mut stream| {
        let recorded_attempts = Arc::clone(&recorded_attempts);
        async move {
            if request.path == "/v1/events" {
                recorded_attempts.fetch_add(1, Ordering::SeqCst);
                write_error(&mut stream, 503, "service_down", "temporarily unavailable").await;
            } else {
                write_error(&mut stream, 404, "not_found", "unknown route").await;
            }
        }
    })
    .await;
    let client = live_client(&server);
    let (updates, sink) = recording_sink();
    let sleeper = RecordingSleeper::default();
    let options = LiveOptions {
        reconnect: ReconnectPolicy {
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(35),
            multiplier: 2,
            max_attempts: 4,
        },
        buffer_capacity: 500,
    };
    let control = spawn_live_stream_with_client(client, options, sink, sleeper.clone());
    tokio::time::timeout(Duration::from_secs(3), control.wait_stopped())
        .await
        .expect("bounded reconnect should stop without sleeping for real");
    assert_eq!(attempts.load(Ordering::SeqCst), 5);
    assert_eq!(
        sleeper.sleeps(),
        vec![
            Duration::from_millis(10),
            Duration::from_millis(20),
            Duration::from_millis(35),
            Duration::from_millis(35),
        ]
    );
    assert!(event_cursors(&updates).is_empty());
    let final_status = statuses(&updates).last().copied();
    assert_eq!(final_status, Some(StreamStatus::Stopped));
    let snapshot = control.snapshot();
    assert_eq!(snapshot.status, StreamStatus::Stopped);
    assert!(!snapshot.running);
    assert!(snapshot
        .last_error
        .as_deref()
        .unwrap_or("")
        .contains("arrêté après 4"));
    assert!(notices(&updates)
        .iter()
        .any(|notice| notice.contains("Erreur interne du daemon")));
}

#[tokio::test]
async fn pause_buffers_fifo_and_resume_replays_in_order() {
    let mut harness = start_sse_server().await;
    let client = live_client(&harness.server);
    let (updates, sink) = recording_sink();
    let sleeper = RecordingSleeper::default();
    let options = LiveOptions {
        reconnect: ReconnectPolicy::default(),
        buffer_capacity: 3,
    };
    let control = spawn_live_stream_with_client(client, options, sink, sleeper);

    let (mut stream, _) = next_connection(&mut harness.connections).await;
    stream
        .write_all(&event_frame(1, "demo", 100, "turn_started", json!({})))
        .await
        .unwrap();
    stream.flush().await.unwrap();
    wait_for(
        || event_cursors(&updates) == vec![1],
        "first event before pause",
    )
    .await;

    let paused = control.pause();
    assert!(paused.paused);
    wait_for(
        || {
            updates
                .lock()
                .unwrap()
                .iter()
                .any(|update| matches!(update, LiveUpdate::Status { paused: true, .. }))
        },
        "paused status update",
    )
    .await;

    for cursor in 2..=5 {
        stream
            .write_all(&event_frame(
                cursor,
                "demo",
                100 + cursor as i64,
                "turn_started",
                json!({}),
            ))
            .await
            .unwrap();
    }
    stream.flush().await.unwrap();
    wait_for(|| control.snapshot().buffered == 3, "bounded pause buffer").await;

    // Cursor 2 was evicted (FIFO cap 3) and nothing new reached the UI yet.
    assert_eq!(event_cursors(&updates), vec![1]);
    let buffered: Vec<u64> = control
        .buffered_events()
        .iter()
        .map(|event| event.cursor)
        .collect();
    assert_eq!(buffered, vec![3, 4, 5]);

    let resumed = control.resume();
    assert!(!resumed.paused);
    assert_eq!(resumed.buffered, 0);
    wait_for(
        || event_cursors(&updates) == vec![1, 3, 4, 5],
        "replayed buffer in order",
    )
    .await;
    assert!(control.buffered_events().is_empty());

    stream
        .write_all(&event_frame(6, "demo", 200, "turn_started", json!({})))
        .await
        .unwrap();
    stream.flush().await.unwrap();
    wait_for(
        || event_cursors(&updates) == vec![1, 3, 4, 5, 6],
        "live event after resume",
    )
    .await;

    control.stop();
    tokio::time::timeout(Duration::from_secs(2), control.wait_stopped())
        .await
        .expect("live task should stop");
}

#[tokio::test]
async fn stop_cancels_stream_and_closes_socket_cleanly() {
    let mut harness = start_sse_server().await;
    let client = live_client(&harness.server);
    let (updates, sink) = recording_sink();
    let sleeper = RecordingSleeper::default();
    let control = spawn_live_stream_with_client(client, LiveOptions::default(), sink, sleeper);

    let (mut stream, _) = next_connection(&mut harness.connections).await;
    stream
        .write_all(&event_frame(1, "demo", 100, "turn_started", json!({})))
        .await
        .unwrap();
    stream.flush().await.unwrap();
    wait_for(|| event_cursors(&updates) == vec![1], "event before stop").await;

    control.stop();
    tokio::time::timeout(Duration::from_secs(2), control.wait_stopped())
        .await
        .expect("stop should cancel the stream");
    assert_eq!(statuses(&updates).last(), Some(&StreamStatus::Stopped));
    let snapshot = control.snapshot();
    assert_eq!(snapshot.status, StreamStatus::Stopped);
    assert!(!snapshot.running);

    // The server side observes the connection closing promptly.
    let mut buffer = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer)).await;
    match read {
        Ok(Ok(0)) | Ok(Err(_)) => {}
        other => panic!("expected closed SSE socket after stop, got {other:?}"),
    }
    let events_after_stop = event_cursors(&updates);
    assert_eq!(events_after_stop, vec![1]);
}

#[tokio::test]
async fn subscriber_lagged_error_frame_triggers_reconnect() {
    let mut harness = start_sse_server().await;
    let client = live_client(&harness.server);
    let (updates, sink) = recording_sink();
    let sleeper = RecordingSleeper::default();
    let options = LiveOptions {
        reconnect: ReconnectPolicy {
            initial_backoff: Duration::from_millis(5),
            max_backoff: Duration::from_millis(20),
            multiplier: 2,
            max_attempts: 2,
        },
        buffer_capacity: 500,
    };
    let control = spawn_live_stream_with_client(client, options, sink, sleeper);

    let (mut first, _) = next_connection(&mut harness.connections).await;
    first.write_all(b": connected\n\n").await.unwrap();
    first
        .write_all(&sse_named_frame(
            "error",
            &json!({
                "schema_version": 1,
                "error": {"code": "subscriber_lagged", "message": "subscriber fell behind"}
            }),
        ))
        .await
        .unwrap();
    first.flush().await.unwrap();

    wait_for(
        || {
            notices(&updates)
                .iter()
                .any(|notice| notice.contains("subscriber_lagged"))
        },
        "subscriber_lagged notice",
    )
    .await;
    let (mut second, _) = next_connection(&mut harness.connections).await;
    second
        .write_all(&event_frame(7, "demo", 300, "turn_started", json!({})))
        .await
        .unwrap();
    second.flush().await.unwrap();
    wait_for(
        || event_cursors(&updates) == vec![7],
        "event after lagged reconnect",
    )
    .await;
    assert!(statuses(&updates).contains(&StreamStatus::Reconnecting));
    assert_eq!(control.snapshot().last_error, None);

    control.stop();
    tokio::time::timeout(Duration::from_secs(2), control.wait_stopped())
        .await
        .expect("live task should stop");
}
