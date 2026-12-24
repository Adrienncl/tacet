//! Network restriction and per-call limit tests for `http_fetch` and MCP.
//! All HTTP fixtures are synthetic loopback servers; no external network is used.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;
use tacet_core::tool::Tool;
use tacet_tools::mcp::{McpNetworkPolicy, McpServerConfig};
use tacet_tools::web::{
    format_search_results, parse_search_results, NetworkPolicy, MAX_RESPONSE_BYTES,
    MAX_SEARCH_OUTPUT_CHARS, MAX_SEARCH_QUERY_BYTES, MAX_SEARCH_RESULTS,
};
use tacet_tools::{default_tools, HttpFetchTool, WebSearchTool};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempFile(PathBuf);

impl TempFile {
    fn new(label: &str, content: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "tacet_network_limits_{label}_{}_{}_{}.json",
            std::process::id(),
            nanos,
            seq
        ));
        fs::write(&path, content).unwrap();
        Self(path)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn ipv4_url(octets: [u8; 4], path: &str) -> String {
    format!(
        "http://{}.{}.{}.{}{path}",
        octets[0], octets[1], octets[2], octets[3]
    )
}

fn http_response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut raw = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    raw.push_str("\r\n");
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

fn serve_once(response: Vec<u8>) -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        }
    });
    (addr, handle)
}

#[test]
fn http_fetch_is_classified_as_a_network_tool() {
    let tool = HttpFetchTool::new(NetworkPolicy::default());
    assert!(tool.is_network_tool());
}

#[tokio::test]
async fn http_fetch_blocks_loopback_private_ipv6_and_metadata_addresses() {
    let tool = HttpFetchTool::new(NetworkPolicy::default());
    let urls = vec![
        "http://127.0.0.1/".to_string(),
        "http://localhost/".to_string(),
        "http://[::1]/".to_string(),
        "http://[::ffff:127.0.0.1]/".to_string(),
        "http://169.254.169.254/latest/meta-data/".to_string(),
        "http://[fe80::1]/".to_string(),
        "http://[fd00:ec2::254]/latest/meta-data/".to_string(),
        "http://224.0.0.1/".to_string(),
        "http://[ff02::1]/".to_string(),
        "http://0.0.0.0/".to_string(),
        "http://[::]/".to_string(),
        ipv4_url([10, 0, 0, 1], "/"),
        ipv4_url([172, 16, 0, 1], "/"),
        ipv4_url([192, 168, 1, 1], "/"),
    ];

    for url in urls {
        let args = json!({ "url": url }).to_string();
        let err = tool
            .execute_raw(&args)
            .await
            .expect_err(&format!("URL must be blocked: {url}"));
        assert!(
            err.contains("bloqué") || err.contains("refus"),
            "unexpected refusal for {url}: {err}"
        );
    }
}

#[tokio::test]
async fn http_fetch_rejects_embedded_credentials_and_non_http_schemes() {
    let tool = HttpFetchTool::new(NetworkPolicy::default());
    for url in [
        "http://user:secret@example.invalid/",
        "https://user@example.invalid/",
        "http://:secret@example.invalid/",
    ] {
        let args = json!({ "url": url }).to_string();
        let err = tool.execute_raw(&args).await.unwrap_err();
        assert!(err.contains("identifiants"), "{url}: {err}");
        assert!(!err.contains("secret"), "credentials leaked: {err}");
    }
    for url in ["file:///etc/passwd", "ftp://example.invalid/"] {
        let args = json!({ "url": url }).to_string();
        let err = tool.execute_raw(&args).await.unwrap_err();
        assert!(err.contains("http://"), "{url}: {err}");
    }
}

#[tokio::test]
async fn http_fetch_allows_explicit_policy_override_for_internal_host() {
    let body = b"allowed-internal-marker";
    let response = http_response(
        "200 OK",
        &[
            ("Content-Type", "text/plain"),
            ("Content-Length", &body.len().to_string()),
            ("Connection", "close"),
        ],
        body,
    );
    let (addr, handle) = serve_once(response);
    let policy_file = TempFile::new("allow_override", r#"{"allow_cidrs":["127.0.0.1/32"]}"#);
    let tool = HttpFetchTool::with_policy_path(&policy_file.0).unwrap();
    let args = json!({ "url": format!("http://{addr}/") }).to_string();

    let out = tool.execute_raw(&args).await.unwrap();
    handle.join().unwrap();

    assert!(out.contains("allowed-internal-marker"), "{out}");
    assert!(out.contains("[HTTP 200"), "{out}");

    let default_tool = HttpFetchTool::new(NetworkPolicy::default());
    let err = default_tool.execute_raw(&args).await.unwrap_err();
    assert!(err.contains("bloqué"), "{err}");
}

#[tokio::test]
async fn http_fetch_allow_host_override_permits_localhost_resolution() {
    let policy = NetworkPolicy::from_json_str(r#"{"allow_hosts":["localhost"]}"#).unwrap();
    let tool = HttpFetchTool::new(policy);
    let args = json!({ "url": "http://localhost:1/" }).to_string();
    let err = tool.execute_raw(&args).await.unwrap_err();
    assert!(
        !err.contains("bloqué"),
        "explicit allow_hosts override must bypass restricted loopback: {err}"
    );
}

#[tokio::test]
async fn http_fetch_refuses_redirect_to_blocked_host() {
    let response = http_response(
        "302 Found",
        &[
            ("Location", "http://169.254.169.254/latest/meta-data/"),
            ("Content-Length", "0"),
            ("Connection", "close"),
        ],
        b"",
    );
    let (addr, handle) = serve_once(response);
    let policy_file = TempFile::new("redirect_blocked", r#"{"allow_cidrs":["127.0.0.1/32"]}"#);
    let tool = HttpFetchTool::with_policy_path(&policy_file.0).unwrap();
    let args = json!({ "url": format!("http://{addr}/redirect") }).to_string();

    let err = tool.execute_raw(&args).await.unwrap_err();
    handle.join().unwrap();

    assert!(err.contains("bloqué"), "{err}");
}

#[tokio::test]
async fn http_fetch_enforces_response_size_cap_without_leaking_body() {
    let mut body = b"SENSITIVE_BODY_MARKER".to_vec();
    while body.len() <= MAX_RESPONSE_BYTES {
        body.extend_from_slice(b"0123456789abcdef");
    }
    let response = http_response(
        "200 OK",
        &[("Content-Type", "text/plain"), ("Connection", "close")],
        &body,
    );
    let (addr, handle) = serve_once(response);
    let policy_file = TempFile::new("size_cap", r#"{"allow_cidrs":["127.0.0.1/32"]}"#);
    let tool = HttpFetchTool::with_policy_path(&policy_file.0).unwrap();
    let args = json!({ "url": format!("http://{addr}/big") }).to_string();

    let err = tool.execute_raw(&args).await.unwrap_err();
    handle.join().unwrap();

    assert!(err.contains("trop volumineuse"), "{err}");
    assert!(!err.contains("SENSITIVE_BODY_MARKER"), "{err}");
}

#[test]
fn network_policy_rejects_malformed_unknown_fields_and_unbounded_lists() {
    for raw in [
        r#"{"unknown_field":[]}"#,
        r#"{"allow_cidrs":["not-a-cidr"]}"#,
        r#"{"allow_cidrs":["127.0.0.1/99"]}"#,
        r#"{"allow_hosts":["http://example.invalid"]}"#,
        r#"{"deny_hosts":["bad host"]}"#,
        r#"{"allow_hosts":42}"#,
    ] {
        assert!(
            NetworkPolicy::from_json_str(raw).is_err(),
            "policy must be rejected: {raw}"
        );
    }
    let hosts: Vec<String> = (0..129)
        .map(|i| format!("\"h{i}.example.invalid\""))
        .collect();
    let too_many = format!(r#"{{"allow_hosts":[{}]}}"#, hosts.join(","));
    assert!(NetworkPolicy::from_json_str(&too_many).is_err());

    let malformed = TempFile::new("malformed", r#"{"unknown_field":[]}"#);
    assert!(HttpFetchTool::with_policy_path(&malformed.0).is_err());
}

#[test]
fn mcp_server_config_defaults_to_denied_network() {
    let path = TempFile::new(
        "mcp_default_deny",
        r#"{"mcpServers":{"demo":{"command":"sh","args":["-c","echo ok"]}}}"#,
    );
    let cfg = tacet_tools::load_mcp_config(&path.0).unwrap().unwrap();
    assert_eq!(cfg.mcp_servers["demo"].network, McpNetworkPolicy::None);

    let parsed: McpServerConfig =
        serde_json::from_str(r#"{"command":"sh","network":"host","max_response_bytes":1024}"#)
            .unwrap();
    assert_eq!(parsed.network, McpNetworkPolicy::Host);
    assert_eq!(parsed.max_response_bytes, 1024);
}

#[tokio::test]
async fn engine_network_quota_bounds_http_fetch_calls() {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use tacet_core::engine::{is_budget_exceeded_error, EngineConfig, TacetEngine};
    use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall};
    use tacet_core::memory::{SessionHistory, TurnScratchpad};
    use tacet_core::tool::ToolSpec;

    struct HttpLoopProvider {
        calls: Arc<AtomicUsize>,
    }
    impl LlmProvider for HttpLoopProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let step = self.calls.fetch_add(1, Ordering::SeqCst);
            let forced = tools.is_empty();
            Box::pin(async move {
                if forced {
                    return Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("forced".to_string()),
                        usage: TokenUsage::default(),
                    });
                }
                Ok(LlmResponse {
                    output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                        id: format!("http_{step}"),
                        name: "http_fetch".to_string(),
                        arguments_json: r#"{"url":"http://127.0.0.1/"}"#.to_string(),
                    }]),
                    usage: TokenUsage::default(),
                })
            })
        }
    }

    let provider_calls = Arc::new(AtomicUsize::new(0));
    let mut engine = TacetEngine::new(
        HttpLoopProvider {
            calls: Arc::clone(&provider_calls),
        },
        "Tu es Tacet.",
        vec![Box::new(HttpFetchTool::new(NetworkPolicy::default()))],
        EngineConfig {
            max_network_calls: Some(1),
            max_steps: 5,
            ..EngineConfig::default()
        },
    );
    let err = engine.run_turn("fetch", |_| {}).await.unwrap_err();
    assert!(is_budget_exceeded_error(&err), "unexpected error: {err}");
    assert!(err.contains("network_calls"), "unexpected error: {err}");
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn web_search_is_registered_and_classified_as_a_network_tool() {
    let tool = WebSearchTool::new(NetworkPolicy::default());
    assert!(tool.is_network_tool());
    assert_eq!(tool.spec().name, "web_search");
    assert!(
        default_tools()
            .iter()
            .any(|t| t.spec().name == "web_search" && t.is_network_tool()),
        "web_search must be registered in default_tools as a network tool"
    );
}

#[tokio::test]
async fn web_search_blocks_loopback_private_and_metadata_endpoints() {
    for endpoint in [
        "http://127.0.0.1/search".to_string(),
        "http://localhost/search".to_string(),
        "http://[::1]/search".to_string(),
        "http://169.254.169.254/latest/meta-data/".to_string(),
        ipv4_url([10, 0, 0, 1], "/search"),
        ipv4_url([192, 168, 1, 1], "/search"),
    ] {
        let tool = WebSearchTool::with_endpoint(NetworkPolicy::default(), endpoint.clone());
        let args = json!({ "query": "rust language" }).to_string();
        let err = tool
            .execute_raw(&args)
            .await
            .expect_err(&format!("endpoint must be blocked: {endpoint}"));
        assert!(
            err.contains("bloqué") || err.contains("refus"),
            "unexpected refusal for {endpoint}: {err}"
        );
    }
}

#[tokio::test]
async fn web_search_rejects_empty_and_oversized_queries() {
    let tool = WebSearchTool::with_endpoint(
        NetworkPolicy::default(),
        "http://127.0.0.1/search".to_string(),
    );
    let err = tool
        .execute_raw(&json!({ "query": "   " }).to_string())
        .await
        .unwrap_err();
    assert!(err.contains("vide"), "unexpected error: {err}");

    let long_query = "a".repeat(MAX_SEARCH_QUERY_BYTES + 1);
    let err = tool
        .execute_raw(&json!({ "query": long_query }).to_string())
        .await
        .unwrap_err();
    assert!(err.contains("trop longue"), "unexpected error: {err}");
}

#[tokio::test]
async fn web_search_refuses_redirect_to_metadata_endpoint() {
    let response = http_response(
        "302 Found",
        &[
            ("Location", "http://169.254.169.254/latest/meta-data/"),
            ("Content-Length", "0"),
            ("Connection", "close"),
        ],
        b"",
    );
    let (addr, handle) = serve_once(response);
    let policy = NetworkPolicy::from_json_str(r#"{"allow_cidrs":["127.0.0.1/32"]}"#).unwrap();
    let tool = WebSearchTool::with_endpoint(policy, format!("http://{addr}/search"));
    let err = tool
        .execute_raw(&json!({ "query": "metadata test" }).to_string())
        .await
        .unwrap_err();
    handle.join().unwrap();
    assert!(err.contains("bloqué"), "unexpected error: {err}");
}

#[tokio::test]
async fn web_search_enforces_response_size_cap_without_leaking_body() {
    let mut body = b"SENSITIVE_SEARCH_BODY".to_vec();
    while body.len() <= MAX_RESPONSE_BYTES {
        body.extend_from_slice(b"0123456789abcdef");
    }
    let response = http_response(
        "200 OK",
        &[("Content-Type", "text/html"), ("Connection", "close")],
        &body,
    );
    let (addr, handle) = serve_once(response);
    let policy = NetworkPolicy::from_json_str(r#"{"allow_cidrs":["127.0.0.1/32"]}"#).unwrap();
    let tool = WebSearchTool::with_endpoint(policy, format!("http://{addr}/search"));
    let err = tool
        .execute_raw(&json!({ "query": "big response" }).to_string())
        .await
        .unwrap_err();
    handle.join().unwrap();
    assert!(err.contains("trop volumineuse"), "{err}");
    assert!(!err.contains("SENSITIVE_SEARCH_BODY"), "{err}");
}

#[test]
fn parse_search_results_extracts_structured_ddg_fixture_and_clamps() {
    let mut html = String::from(
        r##"<html><body>
        <div class="result">
          <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Frust&amp;rut=abc">Rust &amp; Cargo Guide</a>
          <a class="result__snippet" href="#">Fast &amp; safe systems programming with <b>Rust</b>.</a>
        </div>
        <div class="result">
          <a class="result__a" href="javascript:alert(1)">Bad Script Result</a>
          <div class="result__snippet">Should be skipped</div>
        </div>
        <div class="result">
          <a class="result__a" href="https://example.org/docs">Example Docs &amp; API</a>
          <div class="result__snippet">Documentation &#39;overview&#39; and guides.</div>
        </div>"##,
    );
    for i in 0..12 {
        html.push_str(&format!(
            r#"<div class="result"><a class="result__a" href="https://example.com/{i}">Item {i}</a><div class="result__snippet">{}</div></div>"#,
            "word ".repeat(120)
        ));
    }
    html.push_str("</body></html>");

    let results = parse_search_results(&html, 50);
    assert_eq!(results.len(), MAX_SEARCH_RESULTS);
    assert_eq!(results[0].title, "Rust & Cargo Guide");
    assert_eq!(results[0].url, "https://example.com/rust");
    assert_eq!(
        results[0].snippet,
        "Fast & safe systems programming with Rust."
    );
    assert_eq!(results[1].title, "Example Docs & API");
    assert_eq!(results[1].url, "https://example.org/docs");
    assert_eq!(results[1].snippet, "Documentation 'overview' and guides.");
    assert!(results[2].snippet.chars().count() <= 320);

    let formatted = format_search_results("rust", &results);
    assert!(formatted.chars().count() <= MAX_SEARCH_OUTPUT_CHARS + 64);
    assert!(formatted.contains("1. Rust & Cargo Guide"));
    assert!(formatted.contains("URL: https://example.com/rust"));
}

#[tokio::test]
async fn web_search_parses_loopback_fixture_end_to_end() {
    let html = br#"<html><body>
        <div class="result">
          <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fhello">Hello World</a>
          <a class="result__snippet">A concise snippet about hello world.</a>
        </div>
        <div class="result">
          <a class="result__a" href="https://example.org/second">Second Hit</a>
          <div class="result__snippet">Second snippet.</div>
        </div>
    </body></html>"#;
    let response = http_response(
        "200 OK",
        &[
            ("Content-Type", "text/html; charset=utf-8"),
            ("Content-Length", &html.len().to_string()),
            ("Connection", "close"),
        ],
        html,
    );
    let (addr, handle) = serve_once(response);
    let policy = NetworkPolicy::from_json_str(r#"{"allow_cidrs":["127.0.0.1/32"]}"#).unwrap();
    let tool = WebSearchTool::with_endpoint(policy, format!("http://{addr}/html/"));
    let out = tool
        .execute_raw(&json!({ "query": "hello", "max_results": 1 }).to_string())
        .await
        .unwrap();
    handle.join().unwrap();

    assert!(out.contains("Search results for 'hello' (1):"), "{out}");
    assert!(out.contains("Hello World"), "{out}");
    assert!(out.contains("https://example.com/hello"), "{out}");
    assert!(
        !out.contains("Second Hit"),
        "max_results=1 must clamp: {out}"
    );
}

#[tokio::test]
async fn engine_network_quota_bounds_web_search_calls() {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use tacet_core::engine::{is_budget_exceeded_error, EngineConfig, TacetEngine};
    use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall};
    use tacet_core::memory::{SessionHistory, TurnScratchpad};
    use tacet_core::tool::ToolSpec;

    struct SearchLoopProvider {
        calls: Arc<AtomicUsize>,
    }
    impl LlmProvider for SearchLoopProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let step = self.calls.fetch_add(1, Ordering::SeqCst);
            let forced = tools.is_empty();
            Box::pin(async move {
                if forced {
                    return Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("forced".to_string()),
                        usage: TokenUsage::default(),
                    });
                }
                Ok(LlmResponse {
                    output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                        id: format!("search_{step}"),
                        name: "web_search".to_string(),
                        arguments_json: r#"{"query":"test"}"#.to_string(),
                    }]),
                    usage: TokenUsage::default(),
                })
            })
        }
    }

    let provider_calls = Arc::new(AtomicUsize::new(0));
    let mut engine = TacetEngine::new(
        SearchLoopProvider {
            calls: Arc::clone(&provider_calls),
        },
        "Tu es Tacet.",
        vec![Box::new(WebSearchTool::new(NetworkPolicy::default()))],
        EngineConfig {
            max_network_calls: Some(1),
            max_steps: 5,
            ..EngineConfig::default()
        },
    );
    let err = engine.run_turn("search", |_| {}).await.unwrap_err();
    assert!(is_budget_exceeded_error(&err), "unexpected error: {err}");
    assert!(err.contains("network_calls"), "unexpected error: {err}");
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
}
