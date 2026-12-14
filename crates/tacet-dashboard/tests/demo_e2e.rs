mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use support::{sse_frame, wait_for, write_error, write_sse_headers, write_value, TestServer};
use tacet_dashboard::config::ApiConfig;
use tacet_dashboard::sse::{LiveOptions, LiveSink};
use tacet_dashboard::view::{LiveUpdate, StreamStatus};
use tacet_dashboard::DashboardBackend;
use tokio::io::AsyncWriteExt;

const XSS_PAYLOAD: &str = "<script>alert('archive-xss')</script><img src=x onerror=alert(2)>";

fn session_summary(id: &str, updated_at: i64) -> Value {
    json!({
        "id": id,
        "created_at": 1_700_000_000,
        "updated_at": updated_at,
        "message_count": 3,
        "archived_count": 2
    })
}

fn metrics_summary(total: u32, prompt: u32, completion: u32) -> Value {
    json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "cached_tokens": 10,
        "total_tokens": total,
        "tool_calls_count": 1,
        "raw_tool_chars": 2000,
        "sent_tool_chars": 500,
        "tool_rust_ms": 4,
        "llm_ms": 90,
        "history_compactions": 0,
        "history_compacted_chars": 0
    })
}

async fn start_demo_server() -> TestServer {
    TestServer::start(|request, mut stream| async move {
        let path = request.path.as_str();
        match path {
            "/v1/health" => {
                write_value(
                    &mut stream,
                    200,
                    &json!({
                        "pid": 9001,
                        "started_at": 1_700_000_000,
                        "state": "ready",
                        "turns_completed": 2,
                        "turns_failed": 0,
                        "last_turn_at": 1_700_000_010,
                        "scheduler": {
                            "enabled_jobs": 1,
                            "next_due_at": 1_700_000_060,
                            "last_run_at": 1_700_000_000,
                            "last_run_job_id": "demo-job",
                            "last_run_outcome": "success",
                            "last_run_tokens": 80,
                            "max_turns_per_day": 100,
                            "max_tokens_per_day": 1000000
                        }
                    }),
                )
                .await;
            }
            "/v1/sessions?limit=1" => {
                write_value(
                    &mut stream,
                    200,
                    &json!({
                        "limit": 1,
                        "next_before": "1700000001:second-session",
                        "sessions": [session_summary("demo", 1_700_000_010)]
                    }),
                )
                .await;
            }
            "/v1/sessions?limit=1&before=1700000001:second-session" => {
                write_value(
                    &mut stream,
                    200,
                    &json!({
                        "limit": 1,
                        "next_before": null,
                        "sessions": [session_summary("second-session", 1_700_000_001)]
                    }),
                )
                .await;
            }
            "/v1/sessions/demo" => {
                let long_answer = format!(
                    "Réponse de démonstration avec un contenu long. {} {}",
                    "détail ".repeat(160),
                    XSS_PAYLOAD
                );
                write_value(
                    &mut stream,
                    200,
                    &json!({
                        "session": {"id": "demo", "created_at": 1_700_000_000, "updated_at": 1_700_000_010},
                        "messages": [
                            {"position": 0, "role": "system", "content": "Tu es Tacet.", "created_at": 1_700_000_000},
                            {"position": 1, "role": "user", "content": "Montre l'état du projet.", "created_at": 1_700_000_001},
                            {"position": 2, "role": "assistant", "content": long_answer, "created_at": 1_700_000_010}
                        ]
                    }),
                )
                .await;
            }
            "/v1/sessions/demo/archive?limit=1" => {
                write_value(
                    &mut stream,
                    200,
                    &json!({
                        "session_id": "demo",
                        "limit": 1,
                        "next_before": 1,
                        "archived_turns": [{
                            "turn_index": 1,
                            "created_at": 1_700_000_010,
                            "payload": {"entries": [
                                {"ToolRequest": {
                                    "call_id": "call_demo",
                                    "tool_name": "read_file",
                                    "arguments_json": "{\"path\":\"README.md\"}"
                                }},
                                {"BoundedToolResult": {
                                    "call_id": "call_demo",
                                    "tool_name": "read_file",
                                    "preview_for_llm": format!("{} {}", "ligne de sortie ".repeat(90), XSS_PAYLOAD),
                                    "vault_id": 7
                                }}
                            ]}
                        }]
                    }),
                )
                .await;
            }
            "/v1/sessions/demo/archive?limit=1&before=1" => {
                write_value(
                    &mut stream,
                    200,
                    &json!({
                        "session_id": "demo",
                        "limit": 1,
                        "next_before": null,
                        "archived_turns": [{
                            "turn_index": 0,
                            "created_at": 1_700_000_000,
                            "payload": {"entries": [
                                {"BoundedToolResult": {
                                    "call_id": "call_old",
                                    "tool_name": "search_text",
                                    "preview_for_llm": "aperçu expiré",
                                    "vault_id": 2
                                }}
                            ]}
                        }]
                    }),
                )
                .await;
            }
            "/v1/sessions/demo/metrics?limit=50" => {
                write_value(
                    &mut stream,
                    200,
                    &json!({
                        "session_id": "demo",
                        "limit": 50,
                        "metrics": [
                            {"turn_index": 0, "created_at": 1_700_000_000, "summary": metrics_summary(80, 60, 20)},
                            {"turn_index": 1, "created_at": 1_700_000_010, "summary": metrics_summary(120, 90, 30)}
                        ]
                    }),
                )
                .await;
            }
            "/v1/events" => {
                write_sse_headers(&mut stream).await;
                let frames = [
                    sse_frame(&json!({
                        "schema_version": 1, "cursor": 1, "timestamp": 1_700_000_020,
                        "session_id": "demo", "type": "turn_started"
                    })),
                    sse_frame(&json!({
                        "schema_version": 1, "cursor": 2, "timestamp": 1_700_000_021,
                        "session_id": "demo", "type": "tool_started",
                        "tool_name": "read_file", "arguments_json": "{\"path\":\"README.md\"}"
                    })),
                    sse_frame(&json!({
                        "schema_version": 1, "cursor": 3, "timestamp": 1_700_000_022,
                        "session_id": "demo", "type": "tool_completed",
                        "tool_name": "read_file", "duration_ms": 4,
                        "raw_chars": 2000, "sent_chars": 500, "vault_id": 7
                    })),
                    sse_frame(&json!({
                        "schema_version": 1, "cursor": 4, "timestamp": 1_700_000_023,
                        "session_id": "demo", "type": "scratchpad_purged",
                        "entries_cleared": 2
                    })),
                    sse_frame(&json!({
                        "schema_version": 1, "cursor": 5, "timestamp": 1_700_000_024,
                        "session_id": "demo", "type": "turn_completed",
                        "final_answer": "synthetic-answer-secret",
                        "metrics": metrics_summary(120, 90, 30)
                    })),
                ];
                for frame in frames {
                    let _ = stream.write_all(&frame).await;
                }
                let _ = stream.flush().await;
                // Keep the demo stream open until the dashboard stops it.
                std::future::pending::<()>().await;
            }
            _ => write_error(&mut stream, 404, "not_found", "unknown route").await,
        }
    })
    .await
}

#[tokio::test]
async fn headless_demo_end_to_end_through_backend_views_and_live_stream() {
    let server = start_demo_server().await;
    let config = ApiConfig::parse(&server.base_url()).unwrap();
    let backend = DashboardBackend::from_config(config.clone()).unwrap();
    assert_eq!(backend.api_url(), server.base_url());

    // Health header panel.
    let health = backend.health().await.unwrap();
    assert_eq!(health.state_label, "Prêt");
    assert_eq!(health.turns_completed_label, "2");
    assert_eq!(health.scheduler.last_run_job_id, "demo-job");
    assert_eq!(health.scheduler.last_run_tokens_label, "80 tokens");

    // Session list with pagination and refresh.
    let first_page = backend.sessions(1, None).await.unwrap();
    assert_eq!(first_page.count, 1);
    assert_eq!(first_page.sessions[0].id, "demo");
    assert_eq!(
        first_page.sessions[0].summary_label,
        "3 messages · 2 tours archivés"
    );
    assert!(first_page.has_more);
    let cursor = first_page.next_before.clone().unwrap();
    let second_page = backend.sessions(1, Some(&cursor)).await.unwrap();
    assert_eq!(second_page.sessions[0].id, "second-session");
    assert!(!second_page.has_more);
    let refreshed = backend.sessions(1, None).await.unwrap();
    assert_eq!(refreshed.sessions[0].id, "demo");

    // Session detail messages in order with roles, truncation and XSS payload as text.
    let detail = backend.session_detail("demo").await.unwrap();
    let roles: Vec<&str> = detail
        .messages
        .iter()
        .map(|message| message.role.as_str())
        .collect();
    assert_eq!(roles, vec!["system", "user", "assistant"]);
    assert_eq!(detail.messages[0].role_label, "Système");
    assert_eq!(detail.messages[1].role_label, "Utilisateur");
    assert_eq!(detail.messages[2].role_label, "Assistant");
    let assistant = &detail.messages[2];
    assert!(assistant.content.truncated);
    assert!(assistant.content.full.contains(XSS_PAYLOAD));
    assert!(assistant.content.preview.len() < assistant.content.full.len());
    assert_eq!(detail.empty_message, None);

    // Archive turns separate from messages, paginated, with vault reference and expiry note.
    let archive_first = backend.archive("demo", 1, None).await.unwrap();
    assert!(archive_first.notice.contains("hors contexte"));
    assert!(archive_first.notice.contains("expiré"));
    assert!(archive_first.has_more);
    assert_eq!(archive_first.turns.len(), 1);
    let turn1 = &archive_first.turns[0];
    assert_eq!(turn1.turn_index, 1);
    assert_eq!(turn1.entries.len(), 2);
    assert_eq!(turn1.entries[0].kind_label, "Demande d'outil");
    assert_eq!(turn1.entries[0].tool_name, "read_file");
    assert_eq!(turn1.entries[0].body.full, "{\"path\":\"README.md\"}");
    assert_eq!(turn1.entries[1].kind_label, "Résultat borné");
    assert_eq!(turn1.entries[1].vault_ref.as_deref(), Some("vault#7"));
    assert!(turn1.entries[1].body.truncated);
    assert!(turn1.entries[1].body.full.contains(XSS_PAYLOAD));
    assert!(turn1.entries[1]
        .note
        .as_deref()
        .unwrap_or("")
        .contains("expiré"));

    let before = archive_first.next_before.unwrap();
    let archive_second = backend.archive("demo", 1, Some(before)).await.unwrap();
    assert!(!archive_second.has_more);
    assert_eq!(archive_second.turns[0].turn_index, 0);
    assert_eq!(
        archive_second.turns[0].entries[0].vault_ref.as_deref(),
        Some("vault#2")
    );

    // Metrics newest first with readable cards.
    let metrics = backend.metrics("demo", 50).await.unwrap();
    let turns: Vec<u32> = metrics.rows.iter().map(|row| row.turn_index).collect();
    assert_eq!(turns, vec![1, 0]);
    assert_eq!(metrics.rows[0].total_tokens, 120);
    assert_eq!(metrics.rows[0].saved_tool_chars, 1500);
    assert_eq!(metrics.rows[0].llm_ms_label, "90 ms");
    assert_eq!(metrics.empty_message, None);

    // Live telemetry seeded stream through the same backend spawn used by start_live.
    let updates: Arc<Mutex<Vec<LiveUpdate>>> = Arc::new(Mutex::new(Vec::new()));
    let sink_updates = Arc::clone(&updates);
    let sink: LiveSink = Arc::new(move |update| {
        sink_updates.lock().unwrap().push(update);
    });
    let control = backend.spawn_live(LiveOptions::default(), sink);
    wait_for(
        || {
            updates
                .lock()
                .unwrap()
                .iter()
                .filter(|update| matches!(update, LiveUpdate::Event { .. }))
                .count()
                == 5
        },
        "five demo live events",
    )
    .await;
    let snapshot = updates.lock().unwrap().clone();
    let events: Vec<_> = snapshot
        .iter()
        .filter_map(|update| match update {
            LiveUpdate::Event { event, .. } => Some(event.clone()),
            _ => None,
        })
        .collect();
    let cursors: Vec<u64> = events.iter().map(|event| event.cursor).collect();
    assert_eq!(cursors, vec![1, 2, 3, 4, 5]);
    assert!(events.iter().all(|event| event.session_id == "demo"));
    assert_eq!(events[0].event_label, "Tour démarré");
    assert_eq!(events[1].event_label, "Outil lancé");
    assert_eq!(events[2].event_label, "Outil terminé");
    assert_eq!(events[3].event_label, "Brouillon purgé");
    assert_eq!(events[4].event_label, "Tour terminé");
    assert_eq!(
        events[4].metrics.as_ref().unwrap().total_tokens_label,
        "120 tokens"
    );
    let serialized = serde_json::to_string(&snapshot).unwrap();
    assert!(!serialized.contains("synthetic-answer-secret"));
    assert!(!serialized.contains("synthetic-secret-token"));
    assert!(!serialized.contains("sk-"));
    assert!(snapshot.iter().any(|update| matches!(
        update,
        LiveUpdate::Status {
            status: StreamStatus::Live,
            ..
        }
    )));

    control.stop();
    tokio::time::timeout(Duration::from_secs(2), control.wait_stopped())
        .await
        .expect("demo live task should stop cleanly");
}
