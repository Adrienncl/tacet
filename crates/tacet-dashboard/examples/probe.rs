//! Headless smoke probe for a running loopback daemon.
//!
//! Usage: `cargo run -p tacet-dashboard --example probe -- <session-id> [live-seconds]`
//! It reads `TACET_DASHBOARD_API_URL` (default `http://127.0.0.1:7878`), prints
//! only counts/labels/metrics (never prompts or secrets) and exits non-zero on
//! configuration or API errors.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tacet_dashboard::sse::{LiveOptions, LiveSink};
use tacet_dashboard::view::LiveUpdate;
use tacet_dashboard::DashboardBackend;

#[tokio::main]
async fn main() -> Result<(), String> {
    let backend = DashboardBackend::from_env().map_err(|error| error.message)?;
    let session = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "demo".to_string());
    let live_seconds: u64 = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(3);

    let health = backend.health().await.map_err(|error| error.message)?;
    println!(
        "api={} health_state={} turns_completed={} turns_failed={}",
        backend.api_url(),
        health.state_label,
        health.turns_completed,
        health.turns_failed
    );

    let sessions = backend
        .sessions(50, None)
        .await
        .map_err(|error| error.message)?;
    println!(
        "sessions={} ids={:?}",
        sessions.count,
        sessions
            .sessions
            .iter()
            .map(|row| row.id.clone())
            .collect::<Vec<_>>()
    );

    let detail = backend
        .session_detail(&session)
        .await
        .map_err(|error| error.message)?;
    println!(
        "session={} messages={} roles={:?}",
        detail.session_id,
        detail.count,
        detail
            .messages
            .iter()
            .map(|message| message.role.clone())
            .collect::<Vec<_>>()
    );

    let archive = backend
        .archive(&session, 20, None)
        .await
        .map_err(|error| error.message)?;
    let vault_refs: Vec<String> = archive
        .turns
        .iter()
        .flat_map(|turn| turn.entries.iter())
        .filter_map(|entry| entry.vault_ref.clone())
        .collect();
    println!(
        "archive_turns={} entries={} vault_refs={:?} notice_hors_contexte={}",
        archive.count,
        archive
            .turns
            .iter()
            .map(|turn| turn.entries.len())
            .sum::<usize>(),
        vault_refs,
        archive.notice.contains("hors contexte")
    );

    let metrics = backend
        .metrics(&session, 50)
        .await
        .map_err(|error| error.message)?;
    println!(
        "metrics_rows={} newest_turn={:?} newest_tokens={:?}",
        metrics.count,
        metrics.rows.first().map(|row| row.turn_index),
        metrics
            .rows
            .first()
            .map(|row| row.total_tokens_label.clone())
    );

    let updates: Arc<Mutex<Vec<LiveUpdate>>> = Arc::new(Mutex::new(Vec::new()));
    let sink_updates = Arc::clone(&updates);
    let sink: LiveSink = Arc::new(move |update| {
        sink_updates.lock().unwrap().push(update);
    });
    let control = backend.spawn_live(LiveOptions::default(), sink);
    tokio::time::sleep(Duration::from_secs(live_seconds)).await;
    control.stop();
    let _ = tokio::time::timeout(Duration::from_secs(2), control.wait_stopped()).await;
    let snapshot = updates.lock().unwrap().clone();
    let events: Vec<String> = snapshot
        .iter()
        .filter_map(|update| match update {
            LiveUpdate::Event { event, .. } => Some(format!(
                "{}:{}:{}:{}",
                event.cursor,
                event.session_id,
                event.event_label,
                event
                    .metrics
                    .as_ref()
                    .map(|metrics| metrics.total_tokens_label.clone())
                    .unwrap_or_else(|| "-".to_string())
            )),
            _ => None,
        })
        .collect();
    let stopped = matches!(
        snapshot.last(),
        Some(LiveUpdate::Status {
            status: tacet_dashboard::view::StreamStatus::Stopped,
            ..
        })
    );
    println!("live_events={:?} live_stopped={stopped}", events);

    let archive_after = backend
        .archive(&session, 20, None)
        .await
        .map_err(|error| error.message)?;
    let metrics_after = backend
        .metrics(&session, 50)
        .await
        .map_err(|error| error.message)?;
    println!(
        "after_archive_turns={} after_metrics_rows={}",
        archive_after.count, metrics_after.count
    );
    Ok(())
}
