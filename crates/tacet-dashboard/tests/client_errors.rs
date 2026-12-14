mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use support::{write_error, write_json, write_value, TestServer};
use tacet_dashboard::client::{
    ApiClient, ClientLimits, MAX_ARCHIVE_LIMIT, MAX_METRICS_LIMIT, MAX_SESSIONS_LIMIT,
};
use tacet_dashboard::config::ApiConfig;
use tacet_dashboard::error::ErrorKind;

fn client_for(server: &TestServer, limits: ClientLimits) -> ApiClient {
    let config = ApiConfig::parse(&server.base_url()).unwrap();
    ApiClient::with_limits(&config, limits).unwrap()
}

#[tokio::test]
async fn health_and_sessions_pagination_use_bounded_paths() {
    let paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&paths);
    let server = TestServer::start(move |request, mut stream| {
        let recorded = Arc::clone(&recorded);
        async move {
            recorded.lock().unwrap().push(request.path.clone());
            if request.path == format!("/v1/sessions?limit={MAX_SESSIONS_LIMIT}") {
                write_value(
                    &mut stream,
                    200,
                    &json!({
                        "limit": MAX_SESSIONS_LIMIT,
                        "next_before": "1700000000:demo",
                        "sessions": [{
                            "id": "demo",
                            "created_at": 1700000000,
                            "updated_at": 1700000001,
                            "message_count": 3,
                            "archived_count": 1
                        }]
                    }),
                )
                .await;
            } else if request.path == "/v1/sessions?limit=5&before=1700000000:demo" {
                write_value(
                    &mut stream,
                    200,
                    &json!({
                        "limit": 5,
                        "next_before": null,
                        "sessions": []
                    }),
                )
                .await;
            } else if request.path == "/v1/health" {
                write_value(
                    &mut stream,
                    200,
                    &json!({
                        "pid": 4242,
                        "started_at": 1700000000,
                        "state": "ready",
                        "turns_completed": 2,
                        "turns_failed": 0,
                        "last_turn_at": 1700000010,
                        "scheduler": {
                            "enabled_jobs": 1,
                            "next_due_at": null,
                            "last_run_at": null,
                            "last_run_job_id": null,
                            "last_run_outcome": null,
                            "last_run_tokens": 0,
                            "max_turns_per_day": 100,
                            "max_tokens_per_day": 1000000
                        }
                    }),
                )
                .await;
            } else {
                write_error(&mut stream, 404, "not_found", "unknown route").await;
            }
        }
    })
    .await;
    let client = client_for(&server, ClientLimits::default());

    let health = client.health().await.unwrap();
    assert_eq!(health.pid, 4242);
    assert_eq!(health.state, "ready");

    let first = client.list_sessions(9999, None).await.unwrap();
    assert_eq!(first.limit, MAX_SESSIONS_LIMIT);
    assert_eq!(first.sessions.len(), 1);
    assert_eq!(first.next_before.as_deref(), Some("1700000000:demo"));
    let second = client
        .list_sessions(5, first.next_before.as_deref())
        .await
        .unwrap();
    assert!(second.next_before.is_none());
    assert!(second.sessions.is_empty());

    let recorded = paths.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            "/v1/health".to_string(),
            format!("/v1/sessions?limit={MAX_SESSIONS_LIMIT}"),
            "/v1/sessions?limit=5&before=1700000000:demo".to_string(),
        ]
    );
}

#[tokio::test]
async fn detail_archive_and_metrics_paths_are_encoded_and_capped() {
    let paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&paths);
    let server = TestServer::start(move |request, mut stream| {
        let recorded = Arc::clone(&recorded);
        async move {
            recorded.lock().unwrap().push(request.path.clone());
            match request.path.as_str() {
                "/v1/sessions/a%2Fb%20c" => {
                    write_value(
                        &mut stream,
                        200,
                        &json!({
                            "session": {"id": "a/b c", "created_at": 1, "updated_at": 2},
                            "messages": [
                                {"position": 0, "role": "system", "content": "sys", "created_at": 1},
                                {"position": 1, "role": "user", "content": "question", "created_at": 1},
                                {"position": 2, "role": "assistant", "content": "answer", "created_at": 2}
                            ]
                        }),
                    )
                    .await;
                }
                "/v1/sessions/a%2Fb%20c/archive?limit=100&before=7" => {
                    write_value(
                        &mut stream,
                        200,
                        &json!({
                            "session_id": "a/b c",
                            "limit": 100,
                            "next_before": null,
                            "archived_turns": [{
                                "turn_index": 7,
                                "created_at": 2,
                                "payload": {"entries": [{"ToolRequest": {
                                    "call_id": "call_1",
                                    "tool_name": "list_files",
                                    "arguments_json": "{\"path\":\".\"}"
                                }}]}
                            }]
                        }),
                    )
                    .await;
                }
                "/v1/sessions/a%2Fb%20c/metrics?limit=200" => {
                    write_value(
                        &mut stream,
                        200,
                        &json!({
                            "session_id": "a/b c",
                            "limit": 200,
                            "metrics": [{
                                "turn_index": 0,
                                "created_at": 2,
                                "summary": {
                                    "prompt_tokens": 10,
                                    "completion_tokens": 2,
                                    "cached_tokens": 1,
                                    "total_tokens": 12,
                                    "tool_calls_count": 0,
                                    "raw_tool_chars": 0,
                                    "sent_tool_chars": 0,
                                    "tool_rust_ms": 0,
                                    "llm_ms": 5,
                                    "history_compactions": 0,
                                    "history_compacted_chars": 0
                                }
                            }]
                        }),
                    )
                    .await;
                }
                "/v1/sessions/bad-role" => {
                    write_value(
                        &mut stream,
                        200,
                        &json!({
                            "session": {"id": "bad-role", "created_at": 1, "updated_at": 2},
                            "messages": [
                                {"position": 0, "role": "tool", "content": "leak", "created_at": 1}
                            ]
                        }),
                    )
                    .await;
                }
                "/v1/sessions/malformed" => {
                    write_json(&mut stream, 200, b"{not json").await;
                }
                _ => write_error(&mut stream, 404, "not_found", "unknown route").await,
            }
        }
    })
    .await;
    let client = client_for(&server, ClientLimits::default());

    let detail = client.session_detail("a/b c").await.unwrap();
    assert_eq!(detail.session.id, "a/b c");
    assert_eq!(detail.messages.len(), 3);

    let archive = client.archive("a/b c", 99_999, Some(7)).await.unwrap();
    assert_eq!(archive.limit, MAX_ARCHIVE_LIMIT);
    assert_eq!(archive.archived_turns.len(), 1);

    let metrics = client.metrics("a/b c", 99_999).await.unwrap();
    assert_eq!(metrics.limit, MAX_METRICS_LIMIT);
    assert_eq!(metrics.metrics.len(), 1);

    let bad_role = client.session_detail("bad-role").await.unwrap_err();
    assert_eq!(bad_role.kind, ErrorKind::InvalidResponse);
    assert!(bad_role.message.contains("Réponse invalide"));

    let malformed = client.session_detail("malformed").await.unwrap_err();
    assert_eq!(malformed.kind, ErrorKind::InvalidResponse);
    assert!(malformed.message.contains("JSON illisible"));

    assert_eq!(
        paths.lock().unwrap().as_slice(),
        [
            "/v1/sessions/a%2Fb%20c",
            "/v1/sessions/a%2Fb%20c/archive?limit=100&before=7",
            "/v1/sessions/a%2Fb%20c/metrics?limit=200",
            "/v1/sessions/bad-role",
            "/v1/sessions/malformed",
        ]
    );
}

#[tokio::test]
async fn http_errors_map_to_readable_french_states() {
    let server = TestServer::start(|request, mut stream| async move {
        match request.path.as_str() {
            "/v1/sessions/forbidden" => {
                write_error(
                    &mut stream,
                    403,
                    "forbidden_host",
                    "Host must name localhost",
                )
                .await;
            }
            "/v1/sessions/unknown" => {
                write_error(&mut stream, 404, "session_not_found", "unknown session").await;
            }
            "/v1/sessions/method" => {
                write_error(&mut stream, 405, "method_not_allowed", "only GET").await;
            }
            "/v1/sessions/server" => {
                write_error(&mut stream, 500, "internal_error", "could not read store").await;
            }
            "/v1/sessions/unavailable" => {
                write_error(
                    &mut stream,
                    503,
                    "subscriber_lagged",
                    "temporarily unavailable",
                )
                .await;
            }
            "/v1/sessions/badreq" => {
                write_error(&mut stream, 400, "invalid_query", "bad query").await;
            }
            "/v1/sessions/toolarge" => {
                write_error(&mut stream, 413, "response_too_large", "too big").await;
            }
            "/v1/sessions/teapot" => {
                write_json(&mut stream, 418, b"not json").await;
            }
            _ => write_error(&mut stream, 404, "not_found", "unknown route").await,
        }
    })
    .await;
    let client = client_for(&server, ClientLimits::default());

    let forbidden = client.session_detail("forbidden").await.unwrap_err();
    assert_eq!(forbidden.kind, ErrorKind::ForbiddenHost);
    assert!(forbidden.message.contains("Accès refusé"));
    assert!(forbidden.message.contains("403"));
    assert!(forbidden.message.contains("forbidden_host"));

    let not_found = client.session_detail("unknown").await.unwrap_err();
    assert_eq!(not_found.kind, ErrorKind::NotFound);
    assert!(not_found.message.contains("Session introuvable"));
    assert!(not_found.message.contains("404"));

    let method = client.session_detail("method").await.unwrap_err();
    assert_eq!(method.kind, ErrorKind::MethodNotAllowed);
    assert!(method.message.contains("405"));
    assert!(method.message.contains("GET"));

    let server_error = client.session_detail("server").await.unwrap_err();
    assert_eq!(server_error.kind, ErrorKind::ServerError);
    assert!(server_error.message.contains("Erreur interne du daemon"));
    assert!(server_error.message.contains("500"));

    let unavailable = client.session_detail("unavailable").await.unwrap_err();
    assert_eq!(unavailable.kind, ErrorKind::ServerError);
    assert!(unavailable.message.contains("503"));

    let bad_request = client.session_detail("badreq").await.unwrap_err();
    assert_eq!(bad_request.kind, ErrorKind::BadRequest);
    assert!(bad_request.message.contains("400"));
    assert!(bad_request.message.contains("invalid_query"));

    let too_large = client.session_detail("toolarge").await.unwrap_err();
    assert_eq!(too_large.kind, ErrorKind::PayloadTooLarge);
    assert!(too_large.message.contains("413"));

    let unexpected = client.session_detail("teapot").await.unwrap_err();
    assert_eq!(unexpected.kind, ErrorKind::UnexpectedStatus);
    assert!(unexpected.message.contains("418"));
}

#[tokio::test]
async fn oversized_and_malformed_responses_are_bounded_errors() {
    let server = TestServer::start(|request, mut stream| async move {
        match request.path.as_str() {
            "/v1/health" => {
                let big = json!({
                    "pid": 1,
                    "started_at": 1,
                    "state": "ready",
                    "turns_completed": 0,
                    "turns_failed": 0,
                    "last_turn_at": null,
                    "scheduler": {
                        "enabled_jobs": 0,
                        "next_due_at": null,
                        "last_run_at": null,
                        "last_run_job_id": null,
                        "last_run_outcome": null,
                        "last_run_tokens": 0,
                        "max_turns_per_day": 0,
                        "max_tokens_per_day": 0,
                        "padding": "x".repeat(200)
                    }
                });
                write_value(&mut stream, 200, &big).await;
            }
            "/v1/sessions?limit=50" => {
                // Deliberately no Content-Length: the client must stop while reading chunks.
                let body = format!(
                    "{{\"limit\":50,\"next_before\":null,\"sessions\":[{{\"id\":\"{}\",\"created_at\":1,\"updated_at\":2,\"message_count\":0,\"archived_count\":0}}]}}",
                    "x".repeat(300)
                );
                let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n";
                let _ = tokio::io::AsyncWriteExt::write_all(&mut stream, head.as_bytes()).await;
                let _ = tokio::io::AsyncWriteExt::write_all(&mut stream, body.as_bytes()).await;
                let _ = tokio::io::AsyncWriteExt::flush(&mut stream).await;
            }
            "/v1/sessions?limit=50&before=bad" => {
                write_json(&mut stream, 200, b"[]").await;
            }
            _ => write_error(&mut stream, 404, "not_found", "unknown route").await,
        }
    })
    .await;
    let small = ClientLimits {
        request_timeout: Duration::from_secs(2),
        connect_timeout: Duration::from_secs(2),
        max_error_body_bytes: 64,
        max_health_bytes: 64,
        max_sessions_bytes: 64,
        max_session_detail_bytes: 64,
        max_archive_bytes: 64,
        max_metrics_bytes: 64,
    };
    let client = client_for(&server, small);

    let health = client.health().await.unwrap_err();
    assert_eq!(health.kind, ErrorKind::ResponseTooLarge);
    assert!(health.message.contains("trop volumineuse"));

    let sessions = client.list_sessions(50, None).await.unwrap_err();
    assert_eq!(sessions.kind, ErrorKind::ResponseTooLarge);

    let wrong_shape = client.list_sessions(50, Some("bad")).await.unwrap_err();
    assert_eq!(wrong_shape.kind, ErrorKind::InvalidResponse);
}

#[tokio::test]
async fn offline_and_timeout_produce_clear_french_errors() {
    let offline_addr = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        addr
    };
    let offline_config = ApiConfig::parse(&format!("http://{offline_addr}")).unwrap();
    let offline_limits = ClientLimits {
        request_timeout: Duration::from_millis(500),
        connect_timeout: Duration::from_millis(200),
        ..ClientLimits::default()
    };
    let offline_client = ApiClient::with_limits(&offline_config, offline_limits).unwrap();
    let offline = offline_client.health().await.unwrap_err();
    assert_eq!(offline.kind, ErrorKind::Offline);
    assert!(offline
        .message
        .contains("Impossible de joindre le daemon local"));
    assert!(offline.message.contains("démarré"));

    let server = TestServer::start(|_request, stream| async move {
        let _hold = stream;
        std::future::pending::<()>().await;
    })
    .await;
    let timeout_limits = ClientLimits {
        request_timeout: Duration::from_millis(80),
        connect_timeout: Duration::from_millis(80),
        ..ClientLimits::default()
    };
    let timeout_client = client_for(&server, timeout_limits);
    let timeout = timeout_client.health().await.unwrap_err();
    assert_eq!(timeout.kind, ErrorKind::Timeout);
    assert!(timeout.message.contains("ne répond pas à temps"));
}
