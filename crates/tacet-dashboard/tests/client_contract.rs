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
