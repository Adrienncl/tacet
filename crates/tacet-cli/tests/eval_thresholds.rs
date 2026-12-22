use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_work_dir(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tacet_eval_thresholds_{label}_{}_{}_{ts}_{seq}",
        std::process::id(),
        seq
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct StubLlm {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl StubLlm {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !stop_for_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = handle_connection(&mut stream);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }
}

impl Drop for StubLlm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<String> {
    stream.set_nonblocking(false).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > 2_000_000 {
            return None;
        }
    };
    let headers = String::from_utf8_lossy(&buffer[..header_end]).to_lowercase();
    let content_length = headers
        .lines()
        .find_map(|line| {
            line.strip_prefix("content-length:")
                .and_then(|value| value.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    Some(String::from_utf8_lossy(&buffer[body_start..body_start + content_length]).to_string())
}

fn extract_read_path(body: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    for message in parsed["messages"].as_array()? {
        if message["role"] == "user" {
            let content = message["content"].as_str().unwrap_or("");
            if let Some(start) = content.find("Read `") {
                let rest = &content[start + "Read `".len()..];
                if let Some(end) = rest.find('`') {
                    return Some(rest[..end].to_string());
                }
            }
        }
    }
    None
}

fn handle_connection(stream: &mut TcpStream) -> std::io::Result<()> {
    let Some(body) = read_http_request(stream) else {
        return Ok(());
    };
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let has_tool_result = parsed["messages"]
        .as_array()
        .map(|messages| messages.iter().any(|message| message["role"] == "tool"))
        .unwrap_or(false);
    let streaming = parsed["stream"].as_bool().unwrap_or(false);
    if streaming {
        let (chunk, usage) = if has_tool_result {
            (
                json!({
                    "choices": [{
                        "delta": {
                            "content": "DEFAULT_MAX_RETRIES is 4; the tool budget cut the turn short after one read."
                        }
                    }]
                }),
                json!({
                    "choices": [{"delta": {}}],
                    "usage": {"prompt_tokens": 200, "completion_tokens": 50}
                }),
            )
        } else {
            let path =
                extract_read_path(&body).expect("X04 prompt must mention a config.rs path to read");
            let arguments = json!({"path": path}).to_string();
            (
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_1",
                                "function": {
                                    "name": "read_file",
                                    "arguments": arguments
                                }
                            }]
                        }
                    }]
                }),
                json!({
                    "choices": [{"delta": {}}],
                    "usage": {"prompt_tokens": 100, "completion_tokens": 20}
                }),
            )
        };
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            serde_json::to_string(&chunk).unwrap(),
            serde_json::to_string(&usage).unwrap()
        );
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse.len(),
            sse
        );
        stream.write_all(reply.as_bytes())?;
        return stream.flush();
    }
    let response = if has_tool_result {
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "DEFAULT_MAX_RETRIES is 4; the tool budget cut the turn short after one read."
                }
            }],
            "usage": {
                "prompt_tokens": 200,
                "completion_tokens": 50
            }
        })
    } else {
        let path =
            extract_read_path(&body).expect("X04 prompt must mention a config.rs path to read");
        let arguments = json!({"path": path}).to_string();
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {
                            "name": "read_file",
                            "arguments": arguments
                        }
                    }]
                }
            }],
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 20
            }
        })
    };
    let encoded = serde_json::to_string(&response).unwrap();
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        encoded.len(),
        encoded
    );
    stream.write_all(reply.as_bytes())?;
    stream.flush()
}

fn write_thresholds(dir: &Path, max_tokens: u64) -> PathBuf {
    let path = dir.join("thresholds.json");
    let config = json!({
        "schema_version": 1,
        "description": "integration test thresholds",
        "profiles": [{
            "driver": "api",
            "model": "stub-model",
            "suite": "context",
            "mode": "tacet",
            "min_pass_rate": 1.0,
            "max_tokens_per_task": max_tokens,
            "max_duration_ms_per_task": 60000,
            "tasks": {
                "X04_tool_budget_cap": {
                    "max_tokens_per_task": max_tokens,
                    "max_duration_ms_per_task": 60000
                }
            }
        }]
    });
    fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
    path
}

fn run_x04(max_tokens: u64) -> Output {
    let stub = StubLlm::start();
    let dir = temp_work_dir("x04");
    let thresholds = write_thresholds(&dir, max_tokens);
    let db_path = dir.join("sessions.sqlite");
    let output = Command::new(env!("CARGO_BIN_EXE_tacet"))
        .args([
            "eval",
            "--suite",
            "context",
            "--filter",
            "X04_tool_budget_cap",
            "--thresholds",
            thresholds.to_str().unwrap(),
            "--temp",
            "0",
        ])
        .env("TACET_API_BASE_URL", stub.base_url())
        .env("TACET_API_KEY", "synthetic-placeholder")
        .env("TACET_MODEL", "stub-model")
        .env("TACET_DB_PATH", &db_path)
        .current_dir(&dir)
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&dir);
    output
}

#[test]
fn eval_help_lists_threshold_and_context_options() {
    let output = Command::new(env!("CARGO_BIN_EXE_tacet"))
        .args(["eval", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    for needle in [
        "context",
        "--thresholds",
        "--model",
        "--driver",
        "eval-thresholds.json",
    ] {
        assert!(
            stdout.contains(needle),
            "help must mention {needle}: {stdout}"
        );
    }
}

#[test]
fn eval_context_list_exposes_four_threshold_tasks() {
    let output = Command::new(env!("CARGO_BIN_EXE_tacet"))
        .args(["eval", "--list", "--suite", "context"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    for id in [
        "X01_large_input_vault",
        "X02_history_compaction",
        "X03_repeat_read_dedup",
        "X04_tool_budget_cap",
    ] {
        assert!(stdout.contains(id), "missing {id}: {stdout}");
    }
}

#[test]
fn eval_passes_under_threshold_and_exits_nonzero_above() {
    let passing = run_x04(10_000);
    let stdout = String::from_utf8_lossy(&passing.stdout);
    let stderr = String::from_utf8_lossy(&passing.stderr);
    assert_eq!(
        passing.status.code(),
        Some(0),
        "under-threshold run must exit 0\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("THRESHOLDS [api/stub-model | suite=context | mode=tacet]"));
    assert!(stdout.contains("[PASS] suite pass@1"));
    assert!(stdout.contains("[PASS] X04_tool_budget_cap tokens/task"));
    assert!(stdout.contains("Verdict: [PASS]"));

    let failing = run_x04(10);
    let stdout = String::from_utf8_lossy(&failing.stdout);
    let stderr = String::from_utf8_lossy(&failing.stderr);
    assert_eq!(
        failing.status.code(),
        Some(1),
        "over-threshold run must exit non-zero\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("[FAIL] X04_tool_budget_cap tokens/task"));
    assert!(stdout.contains("Verdict: [FAIL]"));
    assert!(stderr.contains("measured results missed the configured green threshold"));
}
