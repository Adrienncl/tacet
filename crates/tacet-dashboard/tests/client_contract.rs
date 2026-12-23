mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use support::{write_value, Request, TestServer};
use tacet_dashboard::client::{ApiClient, ClientLimits, PR_VALIDATE_TIMEOUT};
use tacet_dashboard::config::ApiConfig;

fn client_for(server: &TestServer, limits: ClientLimits) -> ApiClient {
    let config = ApiConfig::parse(&server.base_url()).unwrap();
    ApiClient::with_limits(&config, limits).unwrap()
}

/// Asserts that a captured HTTP request matches the daemon's `read_json_body`
/// contract: exact method, path, single `Content-Type: application/json`,
/// matching `Content-Length`, no `Transfer-Encoding`, and exact JSON payload.
fn assert_json_post_contract(request: &Request, expected_path: &str, expected_body: &Value) {
    assert_eq!(
        request.method, "POST",
        "unexpected method for {expected_path}"
    );
    assert_eq!(request.path, expected_path);

    let content_types = request.header_values("content-type");
    assert_eq!(
        content_types.len(),
        1,
        "expected exactly one Content-Type header for {expected_path}, got {content_types:?}"
    );
    let media_type = content_types[0].split(';').next().unwrap_or("").trim();
    assert!(
        media_type.eq_ignore_ascii_case("application/json"),
        "expected application/json Content-Type for {expected_path}, got {:?}",
        content_types[0]
    );

    assert!(
        request.header("transfer-encoding").is_none(),
        "Transfer-Encoding must not be sent for {expected_path}"
    );

    let content_lengths = request.header_values("content-length");
    assert_eq!(
        content_lengths.len(),
        1,
        "expected exactly one Content-Length header for {expected_path}, got {content_lengths:?}"
    );
    let declared_len: usize = content_lengths[0]
        .trim()
        .parse()
        .expect("Content-Length must be a valid integer");
    assert_eq!(
        declared_len,
        request.body.len(),
        "Content-Length must match body length for {expected_path}"
    );

    let actual_body: Value = serde_json::from_slice(&request.body).unwrap_or_else(|err| {
        panic!(
            "expected valid JSON body for {expected_path}, got {:?}: {err}",
            String::from_utf8_lossy(&request.body)
        )
    });
    assert_eq!(
        &actual_body, expected_body,
        "unexpected JSON body for {expected_path}"
    );
}

#[tokio::test]
async fn write_post_methods_match_daemon_json_and_actor_contracts() {
    let captured: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&captured);
    let server = TestServer::start(move |request, mut stream| {
        let recorded = Arc::clone(&recorded);
        async move {
            recorded.lock().unwrap().push(request);
            write_value(&mut stream, 200, &json!({ "ok": true })).await;
        }
    })
    .await;

    let client = client_for(&server, ClientLimits::default());
    client.set_bearer_token(Some("synthetic_token".to_string()));

    client.emergency_stop().await.unwrap();
    client.emergency_reset().await.unwrap();
    client.interrupt_session("sess/1").await.unwrap();
    client.decide_approval("abc123", true).await.unwrap();
    client.decide_approval("abc123", false).await.unwrap();
    client.validate_pr(42).await.unwrap();
    client.stop_team().await.unwrap();
    client.stop_agent("dev agent").await.unwrap();
    client.logout().await.unwrap();

    let requests = captured.lock().unwrap().clone();
    assert_eq!(requests.len(), 9);

    assert_json_post_contract(
        &requests[0],
        "/v1/emergency-stop",
        &json!({ "source": "ui" }),
    );
    assert_json_post_contract(
        &requests[1],
        "/v1/emergency-stop/reset",
        &json!({ "source": "ui" }),
    );
    assert_json_post_contract(&requests[2], "/v1/sessions/sess%2F1/interrupt", &json!({}));
    assert_json_post_contract(&requests[3], "/v1/approvals/abc123/approve", &json!({}));
    assert_json_post_contract(&requests[4], "/v1/approvals/abc123/deny", &json!({}));
    assert_json_post_contract(&requests[5], "/v1/prs/42/validate", &json!({}));
    assert_json_post_contract(&requests[6], "/v1/team/stop", &json!({ "source": "ui" }));
    assert_json_post_contract(
        &requests[7],
        "/v1/agents/dev%20agent/stop",
        &json!({ "source": "ui" }),
    );
    assert_json_post_contract(&requests[8], "/v1/auth/logout", &json!({}));
}

#[tokio::test]
async fn browser_write_methods_match_daemon_json_contracts() {
    let captured: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&captured);
    let server = TestServer::start(move |request, mut stream| {
        let recorded = Arc::clone(&recorded);
        async move {
            recorded.lock().unwrap().push(request);
            write_value(&mut stream, 200, &json!({ "ok": true })).await;
        }
    })
    .await;

    let client = client_for(&server, ClientLimits::default());
    client.set_bearer_token(Some("synthetic_token".to_string()));

    client
        .start_browser_session("research agent")
        .await
        .unwrap();
    let action = json!({"action": "navigate", "url": "https://example.com"});
    client
        .browser_action("research/agent", &action)
        .await
        .unwrap();
    client
        .browser_human_action("research agent", &json!({"action": "new_tab"}))
        .await
        .unwrap();
    client.browser_takeover("research agent").await.unwrap();
    client.browser_handback("research agent").await.unwrap();
    client
        .set_browser_tab_permission("research agent", "tab/1", true)
        .await
        .unwrap();
    client
        .teardown_browser_session("research agent")
        .await
        .unwrap();

    let requests = captured.lock().unwrap().clone();
    assert_eq!(requests.len(), 7);
    assert_json_post_contract(
        &requests[0],
        "/v1/browser/sessions",
        &json!({ "agent": "research agent" }),
    );
    assert_json_post_contract(
        &requests[1],
        "/v1/browser/sessions/research%2Fagent/actions",
        &action,
    );
    assert_json_post_contract(
        &requests[2],
        "/v1/browser/sessions/research%20agent/human-actions",
        &json!({ "action": "new_tab" }),
    );
    assert_json_post_contract(
        &requests[3],
        "/v1/browser/sessions/research%20agent/takeover",
        &json!({}),
    );
    assert_json_post_contract(
        &requests[4],
        "/v1/browser/sessions/research%20agent/handback",
        &json!({}),
    );
    assert_json_post_contract(
        &requests[5],
        "/v1/browser/sessions/research%20agent/tabs/tab%2F1/permission",
        &json!({ "granted": true }),
    );
    assert_json_post_contract(
        &requests[6],
        "/v1/browser/sessions/research%20agent/teardown",
        &json!({}),
    );
}

#[tokio::test]
async fn post_json_value_defaults_none_body_to_empty_json_object() {
    let captured: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&captured);
    let server = TestServer::start(move |request, mut stream| {
        let recorded = Arc::clone(&recorded);
        async move {
            recorded.lock().unwrap().push(request);
            write_value(&mut stream, 200, &json!({ "ok": true })).await;
        }
    })
    .await;

    let client = client_for(&server, ClientLimits::default());
    client
        .post_json_value("/v1/sessions/demo/interrupt", None)
        .await
        .unwrap();

    let requests = captured.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_json_post_contract(&requests[0], "/v1/sessions/demo/interrupt", &json!({}));
}

#[tokio::test]
async fn validate_pr_uses_timeout_exceeding_daemon_merge_timeout() {
    assert!(
        PR_VALIDATE_TIMEOUT >= Duration::from_secs(65),
        "PR_VALIDATE_TIMEOUT must exceed the daemon's 60s merge timeout"
    );

    let server = TestServer::start(|request, mut stream| async move {
        if request.path == "/v1/prs/77/validate" {
            tokio::time::sleep(Duration::from_millis(120)).await;
            write_value(
                &mut stream,
                200,
                &json!({ "ok": true, "number": 77, "merged": true }),
            )
            .await;
        }
    })
    .await;

    // Set a short standard request_timeout (50ms) and verify validate_pr does
    // not time out against the 120ms server delay.
    let limits = ClientLimits {
        request_timeout: Duration::from_millis(50),
        connect_timeout: Duration::from_millis(200),
        ..ClientLimits::default()
    };
    let client = client_for(&server, limits);
    let response = client.validate_pr(77).await.unwrap();
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["number"], json!(77));
}

#[tokio::test]
async fn auth_sessions_audit_export_archive_search_and_summary_contracts() {
    let captured: Arc<Mutex<Vec<Request>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&captured);
    let server = TestServer::start(move |request, mut stream| {
        let recorded = Arc::clone(&recorded);
        async move {
            recorded.lock().unwrap().push(request.clone());
            match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/v1/auth/sessions") => {
                    write_value(
                        &mut stream,
                        200,
                        &json!({
                            "sessions": [{ "id": "auth-1", "created_at": 1700000000 }],
                            "current_session_id": "auth-1"
                        }),
                    )
                    .await;
                }
                ("POST", "/v1/auth/sessions/revoke") => {
                    write_value(
                        &mut stream,
                        200,
                        &json!({ "ok": true, "revoked": 1, "remaining": 0 }),
                    )
                    .await;
                }
                ("GET", "/v1/audit/export?limit=500") => {
                    write_value(
                        &mut stream,
                        200,
                        &json!({ "events": [], "truncated": false }),
                    )
                    .await;
                }
                ("GET", "/v1/archive/search?limit=100&query=rust%20test&session_id=sess%2F1") => {
                    write_value(
                        &mut stream,
                        200,
                        &json!({
                            "count": 1,
                            "matches": [{
                                "session_id": "sess/1",
                                "turn_index": 2,
                                "created_at": 1700000200,
                                "snippet": "cargo test ok"
                            }]
                        }),
                    )
                    .await;
                }
                ("GET", "/v1/sessions/sess%2F1/summary?max_chars=4000") => {
                    write_value(
                        &mut stream,
                        200,
                        &json!({
                            "session_id": "sess/1",
                            "message_count": 4,
                            "text": "User: hi\nAssistant: hello"
                        }),
                    )
                    .await;
                }
                _ => {
                    write_value(&mut stream, 404, &json!({ "error": "unexpected_route" })).await;
                }
            }
        }
    })
    .await;

    let client = client_for(&server, ClientLimits::default());
    client.set_bearer_token(Some("synthetic_token".to_string()));

    let sessions = client.auth_sessions().await.unwrap();
    assert_eq!(sessions["current_session_id"], json!("auth-1"));

    let revoked = client.revoke_auth_session("auth-1").await.unwrap();
    assert_eq!(revoked["revoked"], json!(1));

    let exported = client.export_audit(999).await.unwrap();
    assert_eq!(exported["truncated"], json!(false));

    let search = client
        .search_archive(Some("rust test"), Some("sess/1"), 999)
        .await
        .unwrap();
    assert_eq!(search["count"], json!(1));

    let summary = client.session_summary("sess/1", Some(9_999)).await.unwrap();
    assert_eq!(summary["session_id"], json!("sess/1"));

    let requests = captured.lock().unwrap().clone();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/v1/auth/sessions");
    assert_json_post_contract(
        &requests[1],
        "/v1/auth/sessions/revoke",
        &json!({ "session_id": "auth-1" }),
    );
    assert_eq!(requests[2].method, "GET");
    assert_eq!(requests[2].path, "/v1/audit/export?limit=500");
    assert_eq!(requests[3].method, "GET");
    assert_eq!(
        requests[3].path,
        "/v1/archive/search?limit=100&query=rust%20test&session_id=sess%2F1"
    );
    assert_eq!(requests[4].method, "GET");
    assert_eq!(
        requests[4].path,
        "/v1/sessions/sess%2F1/summary?max_chars=4000"
    );
}
