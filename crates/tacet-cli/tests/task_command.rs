use std::env;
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
use sha2::{Digest, Sha256};
use tacet_store::Store;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = env::temp_dir().join(format!(
        "tacet_task_it_{label}_{}_{}_{ts}_{seq}",
        std::process::id(),
        seq
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap()
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let output = git(dir, args);
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn init_repo(repo: &Path) {
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"task_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn answer() -> i32 {\n    0\n}\n",
    )
    .unwrap();
    git_ok(repo, &["init"]);
    git_ok(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git_ok(repo, &["config", "user.name", "Tacet Test"]);
    git_ok(repo, &["config", "user.email", "test@example.invalid"]);
    git_ok(repo, &["add", "Cargo.toml", "src/lib.rs"]);
    git_ok(repo, &["commit", "-m", "initial"]);
    git_ok(repo, &["checkout", "-b", "feat/task-test"]);
}

fn init_non_rust_repo(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    fs::write(repo.join("notes.md"), "initial\n").unwrap();
    git_ok(repo, &["init"]);
    git_ok(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git_ok(repo, &["config", "user.name", "Tacet Test"]);
    git_ok(repo, &["config", "user.email", "test@example.invalid"]);
    git_ok(repo, &["add", "notes.md"]);
    git_ok(repo, &["commit", "-m", "initial"]);
    git_ok(repo, &["checkout", "-b", "feat/task-test"]);
}

fn write_project_checks(repo: &Path, checks: &str) {
    fs::create_dir_all(repo.join(".tacet")).unwrap();
    fs::write(
        repo.join(".tacet/config.json"),
        format!("{{\"schema_version\":1,\"dry_run\":true,\"checks\":{checks}}}\n"),
    )
    .unwrap();
}

struct StubLlm {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl StubLlm {
    fn start(responses: Vec<Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut index = 0usize;
            while !stop_for_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = handle_connection(&mut stream, &responses, &mut index);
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

fn handle_connection(
    stream: &mut TcpStream,
    responses: &[Value],
    index: &mut usize,
) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > 1_000_000 {
            return Ok(());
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
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let response = responses
        .get(*index)
        .or_else(|| responses.last())
        .expect("stub must have at least one response");
    *index += 1;
    let body = serde_json::to_string(response).unwrap();
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(reply.as_bytes())?;
    stream.flush()
}

fn tool_call_response(path: &str, content: &str) -> Value {
    let arguments = json!({
        "path": path,
        "content": content,
    })
    .to_string();
    json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "write_file",
                        "arguments": arguments,
                    }
                }]
            }
        }],
        "usage": {
            "prompt_tokens": 20,
            "completion_tokens": 5,
            "prompt_tokens_details": {"cached_tokens": 2}
        }
    })
}

fn final_response(text: &str) -> Value {
    json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": text,
            }
        }],
        "usage": {
            "prompt_tokens": 30,
            "completion_tokens": 7
        }
    })
}

fn with_env_override(mut command: Command, overrides: &[(&str, String)]) -> Command {
    for (key, value) in overrides {
        command.env(key, value);
    }
    command
}

fn current_utc_day() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = now.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

fn run_task(
    repo: &Path,
    db_path: &Path,
    base_url: &str,
    target_dir: &Path,
    args: &[&str],
    env_overrides: &[(&str, String)],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet"));
    command
        .args(args)
        .current_dir(repo)
        .env("TACET_API_KEY", "synthetic-placeholder")
        .env("TACET_API_BASE_URL", base_url)
        .env("TACET_MODEL", "stub-model")
        .env("TACET_DB_PATH", db_path)
        .env("TACET_MAX_STEPS", "4")
        .env("CARGO_TARGET_DIR", target_dir)
        .env("CARGO_NET_OFFLINE", "true")
        .env("NO_PROXY", "*")
        .env_remove("TACET_GITHUB_REPO");
    command = with_env_override(command, env_overrides);
    command.output().unwrap()
}

#[test]
fn task_success_json_runs_checks_commits_only_changed_files_and_persists_state() {
    let dir = unique_dir("success_json");
    let repo = dir.join("repo");
    init_repo(&repo);
    fs::write(repo.join("unrelated.txt"), "pre-existing untracked file\n").unwrap();
    let stub = StubLlm::start(vec![
        tool_call_response("src/lib.rs", "pub fn answer() -> i32 {\n    42\n}\n"),
        final_response("Updated the answer."),
    ]);
    let db_path = repo.join(".tacet").join("tacet.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Update", "answer"],
        &[("TACET_DB_PATH", String::new())],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "task failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(!stdout.contains("Configuration Tacet"));
    assert!(stderr.contains("Configuration Tacet :"), "stderr: {stderr}");
    assert!(
        stderr.contains("max_steps=4 (TACET_MAX_STEPS)"),
        "effective startup config must report the env override on stderr: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).expect("stdout must be valid JSON");
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["status"], "success");
    assert!(!report["session_id"].as_str().unwrap().is_empty());
    let task_id = report["task_id"].as_str().unwrap().to_string();
    let session_id = report["session_id"].as_str().unwrap().to_string();
    assert_eq!(report["tokens"]["prompt"], 50);
    assert_eq!(report["tokens"]["completion"], 12);
    assert_eq!(report["tokens"]["cached"], 2);
    assert_eq!(report["tokens"]["total"], 62);
    assert!(report["duration_ms"].is_u64());
    assert_eq!(report["changed_files"], json!(["src/lib.rs"]));
    assert_eq!(report["diff_summary"]["files_changed"], 1);
    assert!(report["diff_summary"]["insertions"].as_u64().unwrap() > 0);
    let checks = report["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 3);
    for (check, name) in checks.iter().zip(["fmt", "clippy", "test"]) {
        assert_eq!(check["name"], name);
        assert_eq!(check["status"], "success");
        assert_eq!(check["exit_code"], 0);
    }
    assert_eq!(report["commit"]["branch"], "feat/task-test");
    assert_eq!(report["commit"]["sha"].as_str().unwrap().len(), 40);
    assert!(report["commit"]["message"]
        .as_str()
        .unwrap()
        .starts_with("tacet task:"));
    assert!(report["pr"].is_null());
    assert!(report["error_step"].is_null());
    assert!(report["error"].is_null());
    let steps = report["steps"].as_array().unwrap();
    assert_eq!(steps[0]["status"], "success");
    assert_eq!(steps[1]["status"], "success");
    assert_eq!(steps[2]["status"], "success");
    assert_eq!(steps[3]["status"], "skipped");
    assert_eq!(steps[4]["status"], "skipped");

    let log = git_ok(&repo, &["log", "--oneline"]);
    assert_eq!(log.lines().count(), 2, "exactly one new commit expected");
    let committed = git_ok(&repo, &["show", "--name-only", "--format=", "HEAD"]);
    let committed: Vec<&str> = committed.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(committed, vec!["src/lib.rs"]);
    let shown = git_ok(&repo, &["show", "HEAD:src/lib.rs"]);
    assert!(shown.contains("42"));
    let status = git_ok(&repo, &["status", "--porcelain"]);
    assert!(
        status.contains("?? unrelated.txt"),
        "unrelated pre-existing file must stay untracked: {status}"
    );
    assert!(
        status.contains("?? .tacet/"),
        "default task store must stay untracked in the target repo: {status}"
    );
    assert!(
        !status.contains("src/lib.rs"),
        "changed file must be clean after commit: {status}"
    );
    assert!(
        db_path.exists(),
        "default task store must exist in the repo"
    );

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let (status, stored_session, payload): (String, String, String) = conn
        .query_row(
            "SELECT status, session_id, payload FROM task_runs WHERE task_id = ?1",
            [task_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(status, "success");
    assert_eq!(stored_session, session_id);
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["status"], "success");
    let message_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        message_count >= 3,
        "system, user and assistant must be stored"
    );

    drop(conn);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_default_reports_text_and_never_pushes_or_calls_gh() {
    let dir = unique_dir("success_text");
    let repo = dir.join("repo");
    init_repo(&repo);
    let remote = dir.join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    git_ok(&remote, &["init", "--bare"]);
    git_ok(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    let fake_bin = dir.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let fake_gh = fake_bin.join("gh");
    fs::write(
        &fake_gh,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$GH_LOG\"\nexit 1\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&fake_gh).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake_gh, permissions).unwrap();
    }
    let gh_log = dir.join("gh.log");
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        env::var("PATH").unwrap_or_default()
    );
    let stub = StubLlm::start(vec![
        tool_call_response("src/lib.rs", "pub fn answer() -> i32 {\n    7\n}\n"),
        final_response("Updated the answer to 7."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "Make answer 7"],
        &[("PATH", path), ("GH_LOG", gh_log.display().to_string())],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "task failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("Status: success"), "stdout: {stdout}");
    assert!(
        stdout.contains("Changed files: src/lib.rs"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("Commit:"), "stdout: {stdout}");
    assert!(stdout.contains("push: skipped"), "stdout: {stdout}");
    assert!(stdout.contains("pr: skipped"), "stdout: {stdout}");
    assert!(
        !gh_log.exists() || fs::read_to_string(&gh_log).unwrap().trim().is_empty(),
        "gh must not be called by default"
    );
    let remote_refs = git(&remote, &["show-ref"]);
    assert!(
        !remote_refs.status.success() || remote_refs.stdout.is_empty(),
        "default task must not push to origin"
    );
    let log = git_ok(&repo, &["log", "--oneline"]);
    assert_eq!(log.lines().count(), 2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_check_failure_exits_nonzero_and_reports_failing_step_in_json() {
    let dir = unique_dir("check_failure");
    let repo = dir.join("repo");
    init_repo(&repo);
    let failing_source = "pub fn answer() -> i32 {\n    0\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn broken() {\n        let value = std::hint::black_box(1);\n        assert_eq!(value, 3);\n    }\n}\n";
    let stub = StubLlm::start(vec![
        tool_call_response("src/lib.rs", failing_source),
        final_response("Broke the test."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Break the test"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: Value = serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!("stdout must be valid JSON: {err}\nstdout: {stdout}\nstderr: {stderr}")
    });
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "checks");
    assert!(report["error"]
        .as_str()
        .unwrap()
        .contains("cargo test --workspace"));
    assert_eq!(report["changed_files"], json!(["src/lib.rs"]));
    let checks = report["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 3);
    assert_eq!(checks[0]["name"], "fmt");
    assert_eq!(checks[0]["status"], "success");
    assert_eq!(checks[1]["name"], "clippy");
    assert_eq!(checks[1]["status"], "success");
    assert_eq!(checks[2]["name"], "test");
    assert_eq!(checks[2]["status"], "failed");
    assert_ne!(checks[2]["exit_code"], 0);
    assert!(report["commit"].is_null());
    assert!(report["pr"].is_null());
    let steps = report["steps"].as_array().unwrap();
    assert_eq!(steps[0]["status"], "success");
    assert_eq!(steps[1]["status"], "failed");
    assert_eq!(steps[2]["status"], "skipped");
    let log = git_ok(&repo, &["log", "--oneline"]);
    assert_eq!(log.lines().count(), 1, "failed checks must not commit");
    let task_id = report["task_id"].as_str().unwrap();
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let (status, payload): (String, String) = conn
        .query_row(
            "SELECT status, payload FROM task_runs WHERE task_id = ?1",
            [task_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(status, "failed");
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["error_step"], "checks");
    drop(conn);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_refuses_main_with_json_preflight_report() {
    let dir = unique_dir("main_refusal");
    let repo = dir.join("repo");
    init_repo(&repo);
    git_ok(&repo, &["checkout", "main"]);
    let stub = StubLlm::start(vec![final_response("unused")]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Update", "answer"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report: Value = serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!("stdout must be valid JSON: {err}\nstdout: {stdout}\nstderr: {stderr}")
    });
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "preflight");
    assert!(report["error"].as_str().unwrap().contains("main"));
    assert!(report["commit"].is_null());
    let steps = report["steps"].as_array().unwrap();
    assert!(steps.iter().all(|step| step["status"] == "skipped"));
    let log = git_ok(&repo, &["log", "--oneline"]);
    assert_eq!(log.lines().count(), 1, "main refusal must not commit");
    assert!(
        !db_path.exists(),
        "main refusal must not open the session store"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_dry_run_refuses_push_and_pr_until_explicit_opt_out() {
    let dir = unique_dir("dry_run_refusal");
    let repo = dir.join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".tacet")).unwrap();
    fs::write(
        repo.join(".tacet/config.json"),
        "{\"schema_version\":1,\"dry_run\":true}\n",
    )
    .unwrap();
    let stub = StubLlm::start(vec![final_response("unused")]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    for flag in ["--push", "--pr"] {
        let output = run_task(
            &repo,
            &db_path,
            &stub.base_url(),
            &target_dir,
            &["task", "--json", flag, "Update", "answer"],
            &[],
        );
        assert_eq!(output.status.code(), Some(1));
        let stdout = String::from_utf8_lossy(&output.stdout);
        let report: Value = serde_json::from_str(&stdout).unwrap_or_else(|err| {
            panic!("stdout must be valid JSON: {err}\nstdout: {stdout}");
        });
        assert_eq!(report["status"], "failed");
        assert_eq!(report["error_step"], "preflight");
        let message = report["error"].as_str().unwrap();
        assert!(message.contains("dry-run"), "error: {message}");
        assert!(message.contains(flag), "error: {message}");
        assert!(report["commit"].is_null());
        assert!(
            !db_path.exists(),
            "dry-run refusal must happen before opening the session store"
        );
        let log = git_ok(&repo, &["log", "--oneline"]);
        assert_eq!(log.lines().count(), 1, "dry-run refusal must not commit");
    }

    // Explicit one-shot --no-dry-run bypasses the refusal and reaches the agent
    // step (which fails fast on the unreachable synthetic provider URL).
    let output = Command::new(env!("CARGO_BIN_EXE_tacet"))
        .args([
            "task",
            "--json",
            "--no-dry-run",
            "--push",
            "Update",
            "answer",
        ])
        .current_dir(&repo)
        .env("TACET_API_KEY", "synthetic-placeholder")
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("TACET_DB_PATH", &db_path)
        .env("TACET_MAX_STEPS", "1")
        .env("NO_PROXY", "*")
        .env_remove("TACET_GITHUB_REPO")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let report: Value = serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_ne!(report["error_step"], "preflight");
    assert!(!report["error"].as_str().unwrap_or("").contains("dry-run"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_pr_pushes_branch_and_opens_pr_through_gh() {
    let dir = unique_dir("pr_push");
    let repo = dir.join("repo");
    init_repo(&repo);
    // Explicit persistent opt-out: dry_run is enabled by default for tasks.
    fs::create_dir_all(repo.join(".tacet")).unwrap();
    fs::write(
        repo.join(".tacet/config.json"),
        "{\"schema_version\":1,\"dry_run\":false}\n",
    )
    .unwrap();
    let remote = dir.join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    git_ok(&remote, &["init", "--bare"]);
    git_ok(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    let fake_bin = dir.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let fake_gh = fake_bin.join("gh");
    fs::write(
        &fake_gh,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$GH_LOG\"\nif [ \"$1\" = \"pr\" ] && [ \"$2\" = \"create\" ]; then\n  printf '%s\\n' \"https://github.com/example/task-fixture/pull/42\"\n  exit 0\nfi\nexit 1\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&fake_gh).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake_gh, permissions).unwrap();
    }
    let gh_log = dir.join("gh.log");
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        env::var("PATH").unwrap_or_default()
    );
    let stub = StubLlm::start(vec![
        tool_call_response("src/lib.rs", "pub fn answer() -> i32 {\n    9\n}\n"),
        final_response("Updated the answer to 9."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "--pr", "Update", "answer"],
        &[("PATH", path), ("GH_LOG", gh_log.display().to_string())],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "task failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).expect("stdout must be valid JSON");
    assert_eq!(report["status"], "success");
    assert_eq!(
        report["pr"]["url"],
        "https://github.com/example/task-fixture/pull/42"
    );
    let steps = report["steps"].as_array().unwrap();
    assert_eq!(steps[3]["status"], "success");
    assert_eq!(steps[4]["status"], "success");
    let commit_sha = report["commit"]["sha"].as_str().unwrap();
    let remote_ref = git_ok(&remote, &["rev-parse", "refs/heads/feat/task-test"]);
    assert_eq!(remote_ref.trim(), commit_sha);
    let gh_calls = fs::read_to_string(&gh_log).unwrap();
    assert!(
        gh_calls.contains("pr create --base main --head feat/task-test"),
        "gh calls: {gh_calls}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_daily_run_budget_and_emergency_stop_block_with_structured_errors() {
    let dir = unique_dir("task_budget_guard");
    let repo = dir.join("repo");
    init_repo(&repo);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let caps = [
        ("TACET_TASK_MAX_RUNS_PER_DAY", "1".to_string()),
        ("TACET_TASK_MAX_TOKENS_PER_DAY", "1000".to_string()),
    ];

    // First run is reserved in the shared SQLite counter and fails at the
    // unreachable synthetic provider (fast, no real network).
    let first = run_task(
        &repo,
        &db_path,
        "http://127.0.0.1:1/v1",
        &target_dir,
        &["task", "--json", "First", "budgeted", "run"],
        &caps,
    );
    assert_eq!(first.status.code(), Some(1));
    let first_report: Value =
        serde_json::from_str(&String::from_utf8_lossy(&first.stdout)).unwrap();
    assert_eq!(first_report["status"], "failed");
    assert_ne!(first_report["error_step"], "preflight");

    // Second run is refused before any provider call, with a structured error.
    let stub = StubLlm::start(vec![final_response("unused")]);
    let second = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Second", "run"],
        &caps,
    );
    assert_eq!(second.status.code(), Some(1));
    let report: Value = serde_json::from_str(&String::from_utf8_lossy(&second.stdout)).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "preflight");
    assert_eq!(report["error_code"], "task_budget_exceeded");
    assert!(report["error"]
        .as_str()
        .unwrap()
        .contains("daily task run limit reached"));

    // The SQLite audit trail records task lifecycle events without the prompt.
    let audit = {
        let store = Store::open(&db_path).unwrap();
        store.list_audit_events(50, None).unwrap()
    };
    let actions: Vec<&str> = audit.iter().map(|event| event.action.as_str()).collect();
    assert!(actions.contains(&"task_launch"), "{actions:?}");
    assert!(actions.contains(&"task_fail"), "{actions:?}");
    assert!(audit
        .iter()
        .all(|event| !event.summary.contains("budgeted")));

    // Emergency stop persisted in SQLite also blocks direct CLI tasks.
    {
        let mut store = Store::open(&db_path).unwrap();
        store.set_emergency_stop(true, 123).unwrap();
    }
    let stopped = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Blocked", "by", "stop"],
        &[
            ("TACET_TASK_MAX_RUNS_PER_DAY", "0".to_string()),
            ("TACET_TASK_MAX_TOKENS_PER_DAY", "0".to_string()),
        ],
    );
    assert_eq!(stopped.status.code(), Some(1));
    let report: Value = serde_json::from_str(&String::from_utf8_lossy(&stopped.stdout)).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "preflight");
    assert_eq!(report["error_code"], "emergency_stop_active");
    assert!(report["error"].as_str().unwrap().contains("emergency stop"));
    let log = git_ok(&repo, &["log", "--oneline"]);
    assert_eq!(log.lines().count(), 1, "blocked tasks must not commit");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_daily_token_budget_reports_structured_limit_after_turn() {
    let dir = unique_dir("task_token_budget");
    let repo = dir.join("repo");
    init_repo(&repo);
    let stub = StubLlm::start(vec![final_response(
        "This answer is computed but over budget.",
    )]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Consume", "tokens"],
        &[
            ("TACET_TASK_MAX_TOKENS_PER_DAY", "10".to_string()),
            ("TACET_TASK_MAX_RUNS_PER_DAY", "5".to_string()),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let report: Value = serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "agent");
    assert_eq!(report["error_code"], "task_budget_exceeded");
    assert!(report["error"]
        .as_str()
        .unwrap()
        .contains("daily task token limit reached"));
    assert_eq!(report["tokens"]["total"], 37);
    assert!(report["commit"].is_null());
    let log = git_ok(&repo, &["log", "--oneline"]);
    assert_eq!(log.lines().count(), 1, "over-budget task must not commit");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = now.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    let day = format!("{year:04}-{month:02}-{day:02}");
    let store = Store::open(&db_path).unwrap();
    let usage = store.load_task_daily_usage(&day).unwrap().unwrap();
    assert_eq!(usage.runs, 1);
    assert_eq!(usage.tokens, 37);
    let audit = store.list_audit_events(10, None).unwrap();
    assert!(audit.iter().any(|event| event.action == "task_fail"));
    assert!(audit.iter().any(|event| event.action == "task_launch"));
    drop(store);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_over_budget_response_persists_tokens_before_tools_run() {
    let dir = unique_dir("task_token_budget_tools");
    let repo = dir.join("repo");
    init_repo(&repo);
    let stub = StubLlm::start(vec![
        tool_call_response("src/blocked.rs", "pub fn blocked() {}\n"),
        final_response("should never be requested"),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Consume", "tokens", "with", "tools"],
        &[
            ("TACET_TASK_MAX_TOKENS_PER_DAY", "20".to_string()),
            ("TACET_TASK_MAX_RUNS_PER_DAY", "5".to_string()),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let report: Value = serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "agent");
    assert_eq!(report["error_code"], "task_budget_exceeded");
    assert_eq!(report["tokens"]["total"], 25);
    assert!(
        !repo.join("src/blocked.rs").exists(),
        "over-budget tool calls must not run"
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = now.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    let day = format!("{year:04}-{month:02}-{day:02}");
    let store = Store::open(&db_path).unwrap();
    let usage = store.load_task_daily_usage(&day).unwrap().unwrap();
    assert_eq!(usage.tokens, 25);
    drop(store);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_per_task_token_budget_fails_before_tools_run_and_persists_tokens() {
    let dir = unique_dir("task_per_task_budget");
    let repo = dir.join("repo");
    init_repo(&repo);
    let stub = StubLlm::start(vec![
        tool_call_response("src/blocked.rs", "pub fn blocked() {}\n"),
        final_response("should never be requested"),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Cross", "per-task", "cap"],
        &[
            ("TACET_TASK_MAX_TOKENS_PER_TASK", "20".to_string()),
            ("TACET_TASK_MAX_TOKENS_PER_DAY", "1000".to_string()),
            ("TACET_TASK_MAX_RUNS_PER_DAY", "5".to_string()),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let report: Value = serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "agent");
    assert_eq!(report["error_code"], "task_budget_exceeded");
    let error = report["error"].as_str().unwrap();
    assert!(error.contains("per-task"), "error: {error}");
    assert!(error.contains("limit: 20"), "error: {error}");
    assert_eq!(report["tokens"]["total"], 25);
    assert!(report["commit"].is_null());
    assert!(
        !repo.join("src/blocked.rs").exists(),
        "over-budget tool calls must not run"
    );
    let log = git_ok(&repo, &["log", "--oneline"]);
    assert_eq!(log.lines().count(), 1, "over-budget task must not commit");
    let store = Store::open(&db_path).unwrap();
    let usage = store
        .load_task_daily_usage(&current_utc_day())
        .unwrap()
        .unwrap();
    assert_eq!(usage.runs, 1);
    assert_eq!(usage.tokens, 25);
    drop(store);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_per_task_token_budget_resets_for_next_task() {
    let dir = unique_dir("task_per_task_reset");
    let repo = dir.join("repo");
    init_repo(&repo);
    let stub = StubLlm::start(vec![
        final_response("first task done"),
        final_response("second task done"),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let caps = [
        ("TACET_TASK_MAX_TOKENS_PER_TASK", "50".to_string()),
        ("TACET_TASK_MAX_TOKENS_PER_DAY", "1000".to_string()),
        ("TACET_TASK_MAX_RUNS_PER_DAY", "5".to_string()),
    ];
    for (label, args) in [
        ("first", ["task", "--json", "First", "task"]),
        ("second", ["task", "--json", "Second", "task"]),
    ] {
        let output = run_task(&repo, &db_path, &stub.base_url(), &target_dir, &args, &caps);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{label} task failed\nstdout: {stdout}\nstderr: {stderr}"
        );
        let report: Value = serde_json::from_str(&stdout).expect("stdout must be valid JSON");
        assert_eq!(report["status"], "success");
        assert_eq!(report["tokens"]["total"], 37);
    }
    let store = Store::open(&db_path).unwrap();
    let usage = store
        .load_task_daily_usage(&current_utc_day())
        .unwrap()
        .unwrap();
    assert_eq!(usage.runs, 2);
    assert_eq!(usage.tokens, 74);
    drop(store);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_non_rust_repo_without_checks_skips_with_reason_and_commits() {
    let dir = unique_dir("non_rust_skipped_json");
    let repo = dir.join("repo");
    init_non_rust_repo(&repo);
    let stub = StubLlm::start(vec![
        tool_call_response("notes.md", "updated\n"),
        final_response("Updated notes."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Update", "notes"],
        &[],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "task failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).expect("stdout must be valid JSON");
    assert_eq!(report["status"], "success");
    assert_eq!(report["checks"], json!([]));
    let reason = report["checks_skipped_reason"].as_str().unwrap();
    assert!(reason.contains("no Cargo.toml"), "reason: {reason}");
    assert!(reason.contains("no checks configured"), "reason: {reason}");
    let steps = report["steps"].as_array().unwrap();
    assert_eq!(steps[1]["status"], "skipped");
    assert!(steps[1]["detail"]
        .as_str()
        .unwrap()
        .contains("no Cargo.toml"));
    assert_eq!(steps[2]["status"], "success");
    assert_eq!(report["changed_files"], json!(["notes.md"]));
    assert_eq!(report["commit"]["sha"].as_str().unwrap().len(), 40);
    assert!(report["error_step"].is_null());
    let log = git_ok(&repo, &["log", "--oneline"]);
    assert_eq!(log.lines().count(), 2);
    let committed = git_ok(&repo, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(committed.trim(), "notes.md");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_non_rust_repo_text_report_shows_skipped_checks() {
    let dir = unique_dir("non_rust_skipped_text");
    let repo = dir.join("repo");
    init_non_rust_repo(&repo);
    let stub = StubLlm::start(vec![
        tool_call_response("notes.md", "updated again\n"),
        final_response("Updated notes."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "Update", "notes"],
        &[],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "task failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("checks: skipped"), "stdout: {stdout}");
    assert!(stdout.contains("Checks:\n  - skipped:"), "stdout: {stdout}");
    assert!(stdout.contains("no Cargo.toml"), "stdout: {stdout}");
    assert!(stdout.contains("Commit:"), "stdout: {stdout}");
    assert_eq!(git_ok(&repo, &["log", "--oneline"]).lines().count(), 2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_non_rust_repo_configured_passing_check_runs_without_shell_and_commits() {
    let dir = unique_dir("non_rust_configured_pass");
    let repo = dir.join("repo");
    init_non_rust_repo(&repo);
    write_project_checks(
        &repo,
        r#"[{"name":"lint","program":"echo","args":["safe;touch","$(touch should-not-exist)"]}]"#,
    );
    let marker = repo.join("should-not-exist");
    let stub = StubLlm::start(vec![
        tool_call_response("notes.md", "checked\n"),
        final_response("Updated notes."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Update", "notes"],
        &[],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "task failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["status"], "success");
    assert!(report["checks_skipped_reason"].is_null());
    let checks = report["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["name"], "lint");
    assert_eq!(
        checks[0]["command"],
        "echo safe;touch $(touch should-not-exist)"
    );
    assert_eq!(checks[0]["status"], "success");
    assert_eq!(checks[0]["exit_code"], 0);
    let check_output = checks[0]["output"].as_str().unwrap();
    assert!(
        check_output.contains("safe;touch $(touch should-not-exist)"),
        "check output must be literal (no shell execution): {check_output}"
    );
    assert!(
        !marker.exists(),
        "configured checks must not invoke a shell"
    );
    let steps = report["steps"].as_array().unwrap();
    assert_eq!(steps[1]["status"], "success");
    assert_eq!(steps[1]["detail"], "1 checks passed");
    assert_eq!(report["commit"]["sha"].as_str().unwrap().len(), 40);
    assert_eq!(git_ok(&repo, &["log", "--oneline"]).lines().count(), 2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_non_rust_repo_cli_check_overrides_config_checks() {
    let dir = unique_dir("non_rust_cli_check");
    let repo = dir.join("repo");
    init_non_rust_repo(&repo);
    write_project_checks(&repo, r#"[{"name":"broken","program":"false","args":[]}]"#);
    let stub = StubLlm::start(vec![
        tool_call_response("notes.md", "from flag\n"),
        final_response("Updated notes."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let flag = r#"{"name":"flagcheck","program":"echo","args":["from","flag"]}"#;
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "--check", flag, "Update", "notes"],
        &[],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "task failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["status"], "success");
    let checks = report["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["name"], "flagcheck");
    assert_eq!(checks[0]["command"], "echo from flag");
    assert_eq!(checks[0]["status"], "success");
    assert_eq!(git_ok(&repo, &["log", "--oneline"]).lines().count(), 2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_non_rust_repo_failing_check_blocks_commit() {
    let dir = unique_dir("non_rust_check_fail");
    let repo = dir.join("repo");
    init_non_rust_repo(&repo);
    write_project_checks(&repo, r#"[{"name":"lint","program":"false","args":[]}]"#);
    let stub = StubLlm::start(vec![
        tool_call_response("notes.md", "broken\n"),
        final_response("Updated notes."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Update", "notes"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "checks");
    assert!(report["error"]
        .as_str()
        .unwrap()
        .contains("check failed: false"));
    let checks = report["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["name"], "lint");
    assert_eq!(checks[0]["status"], "failed");
    assert_ne!(checks[0]["exit_code"], 0);
    assert!(report["commit"].is_null());
    let steps = report["steps"].as_array().unwrap();
    assert_eq!(steps[1]["status"], "failed");
    assert_eq!(steps[2]["status"], "skipped");
    assert_eq!(git_ok(&repo, &["log", "--oneline"]).lines().count(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_non_rust_repo_invalid_checks_rejected_before_agent_turn() {
    let dir = unique_dir("non_rust_invalid_checks");
    let repo = dir.join("repo");
    init_non_rust_repo(&repo);
    let stub = StubLlm::start(vec![final_response("unused")]);
    let target_dir = dir.join("target");
    let invalid_configs = [
        r#"{"schema_version":1,"checks":"not-an-array"}"#,
        r#"{"schema_version":1,"checks":[{"name":"lint","program":"","args":[]}]}"#,
        r#"{"schema_version":1,"checks":[{"name":"lint","program":"sh","args":["-c","echo hi"]}]}"#,
        r#"{"schema_version":1,"checks":[{"name":"lint","program":"../escape.sh","args":[]}]}"#,
        r#"{"schema_version":1,"checks":[{"name":"lint","program":"echo;rm","args":[]}]}"#,
        r#"{"schema_version":1,"checks":[{"name":"lint","program":"echo","args":[],"command":"echo"}]}"#,
    ];
    for (index, config) in invalid_configs.iter().enumerate() {
        fs::create_dir_all(repo.join(".tacet")).unwrap();
        fs::write(repo.join(".tacet/config.json"), format!("{config}\n")).unwrap();
        let db_path = dir.join(format!("state-{index}.sqlite"));
        let output = run_task(
            &repo,
            &db_path,
            &stub.base_url(),
            &target_dir,
            &["task", "--json", "Update", "notes"],
            &[],
        );
        assert_eq!(
            output.status.code(),
            Some(1),
            "config must be rejected: {config}"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let report: Value = serde_json::from_str(&stdout).unwrap_or_else(|err| {
            panic!("stdout must be valid JSON: {err}\nstdout: {stdout}\nconfig: {config}")
        });
        assert_eq!(report["status"], "failed");
        assert_eq!(report["error_step"], "preflight", "config: {config}");
        assert_eq!(report["steps"][1]["name"], "checks");
        assert!(
            !db_path.exists(),
            "invalid checks must fail before opening the session store: {config}"
        );
        assert!(report["commit"].is_null());
        assert_eq!(git_ok(&repo, &["log", "--oneline"]).lines().count(), 1);
    }

    fs::remove_file(repo.join(".tacet/config.json")).unwrap();
    let db_path = dir.join("state-cli.sqlite");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &[
            "task",
            "--json",
            "--check",
            r#"{"name":"lint","program":"sh","args":["-c","echo hi"]}"#,
            "Update",
            "notes",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let report: Value = serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["error_step"], "preflight");
    assert!(report["error"]
        .as_str()
        .unwrap()
        .contains("shell wrappers are not allowed"));
    assert!(!db_path.exists());
    assert_eq!(git_ok(&repo, &["log", "--oneline"]).lines().count(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_retry_fixes_check_failure_and_commits() {
    let dir = unique_dir("retry_fixes");
    let repo = dir.join("repo");
    init_repo(&repo);
    let failing_source = "pub fn answer() -> i32 {\n    0\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn broken() {\n        let value = std::hint::black_box(1);\n        assert_eq!(value, 3);\n    }\n}\n";
    let fixed_source = "pub fn answer() -> i32 {\n    42\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn broken() {\n        let value = std::hint::black_box(1);\n        assert_eq!(value, 1);\n    }\n}\n";
    let stub = StubLlm::start(vec![
        tool_call_response("src/lib.rs", failing_source),
        final_response("Initial attempt."),
        tool_call_response("src/lib.rs", fixed_source),
        final_response("Fixed the failing test."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Fix", "the", "test"],
        &[],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "task should succeed after repair retry\nstdout: {stdout}\nstderr: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).expect("stdout must be valid JSON");
    assert_eq!(report["status"], "success");
    assert_eq!(report["retries_used"], 1);
    assert_eq!(report["max_retries"], 1);
    assert!(report["commit"]["sha"].as_str().is_some());
    let log = git_ok(&repo, &["log", "--oneline"]);
    assert_eq!(log.lines().count(), 2, "commit must succeed after retry");
    let shown = git_ok(&repo, &["show", "HEAD:src/lib.rs"]);
    assert!(shown.contains("42"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_max_retries_zero_fails_immediately_without_repair_turn() {
    let dir = unique_dir("max_retries_zero");
    let repo = dir.join("repo");
    init_repo(&repo);
    let failing_source = "pub fn answer() -> i32 {\n    0\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn broken() {\n        let value = std::hint::black_box(1);\n        assert_eq!(value, 3);\n    }\n}\n";
    let fixed_source = "pub fn answer() -> i32 {\n    42\n}\n";
    let stub = StubLlm::start(vec![
        tool_call_response("src/lib.rs", failing_source),
        final_response("Initial attempt."),
        tool_call_response("src/lib.rs", fixed_source),
        final_response("Should never run."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &[
            "task",
            "--json",
            "--max-retries",
            "0",
            "Break",
            "the",
            "test",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report: Value = serde_json::from_str(&stdout).expect("stdout must be valid JSON");
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "checks");
    assert_eq!(report["error_code"], "budget_exceeded");
    assert_eq!(report["retries_used"], 0);
    assert_eq!(report["max_retries"], 0);
    assert!(report["commit"].is_null());
    assert_eq!(git_ok(&repo, &["log", "--oneline"]).lines().count(), 1);
    let session_id = report["session_id"].as_str().unwrap();
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let message_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        message_count, 3,
        "only system + initial user + initial assistant messages expected"
    );
    drop(conn);
    let store = Store::open(&db_path).unwrap();
    let audit = store.list_audit_events(20, None).unwrap();
    assert!(
        audit.iter().any(|event| event.action == "task_fail"
            && event.summary.contains("error_code=budget_exceeded")
            && event.summary.contains("marker=TACET_BUDGET_EXCEEDED")),
        "missing budget audit marker: {audit:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

fn fake_driver(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("fake-driver-cli");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

#[test]
fn task_subscription_driver_runs_without_api_key_and_records_events() {
    let dir = unique_dir("driver_success");
    let repo = dir.join("repo");
    init_non_rust_repo(&repo);
    let fake = fake_driver(
        &dir,
        r#"printf '%s\n' '{"type":"text","part":{"type":"text","text":"driver done"}}' '{"type":"step_finish","part":{"tokens":{"input":5,"output":2}}}'
printf 'driver update\n' > notes.md
exit 0"#,
    );
    let bin = fake.to_str().unwrap();
    let args = [
        "task",
        "--driver",
        "opencode",
        "--driver-bin",
        bin,
        "--json",
        "go",
    ];
    let output = run_task(
        &repo,
        &dir.join("state.sqlite"),
        "http://127.0.0.1:1/v1",
        &dir.join("target"),
        &args,
        &[("TACET_API_KEY", String::new())],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "success");
    assert_eq!(report["changed_files"], json!(["notes.md"]));
    let events = report["driver_events"].as_array().unwrap();
    assert!(events
        .iter()
        .any(|e| e["type"] == "output" && e["text"] == "driver done"));
    assert!(events
        .iter()
        .any(|e| e["type"] == "completed" && e["exit_code"] == 0));
    assert_eq!(git_ok(&repo, &["log", "--oneline"]).lines().count(), 2);
    assert_eq!(
        fs::read_to_string(repo.join("notes.md")).unwrap(),
        "driver update\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_subscription_driver_quota_exhausted_stops_cleanly_without_retry() {
    let dir = unique_dir("driver_quota");
    let repo = dir.join("repo");
    init_non_rust_repo(&repo);
    let fake = fake_driver(
        &dir,
        r#"printf '%s\n' hit >> "$DRIVER_CALL_LOG"
echo 'Error: usage limit reached. Resets at 2026-12-22T00:00:00Z' >&2
exit 1"#,
    );
    let bin = fake.to_str().unwrap();
    let args = [
        "task",
        "--driver",
        "opencode",
        "--driver-bin",
        bin,
        "--json",
        "go",
    ];
    let call_log = dir.join("driver-calls.log");
    let output = run_task(
        &repo,
        &dir.join("state.sqlite"),
        "http://127.0.0.1:1/v1",
        &dir.join("target"),
        &args,
        &[
            ("TACET_API_KEY", String::new()),
            ("DRIVER_CALL_LOG", call_log.display().to_string()),
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&output.stdout).expect("valid JSON report");
    assert_eq!(report["status"], "quota_exhausted");
    assert_eq!(report["error_code"], "quota_exhausted");
    assert_eq!(report["reset_at"], "2026-12-22T00:00:00Z");
    assert!(report["commit"].is_null());
    assert!(report["driver_events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["type"] == "failed"));
    let calls = fs::read_to_string(&call_log).unwrap();
    assert_eq!(calls.lines().count(), 1, "quota must not retry: {calls}");
    assert_eq!(git_ok(&repo, &["log", "--oneline"]).lines().count(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_recovers_stale_branch_lock_and_refuses_live_owner() {
    let dir = unique_dir("branch_lock");
    let repo = dir.join("repo");
    init_non_rust_repo(&repo);
    let key = Sha256::digest(b"feat/task-test");
    let mut hex = String::new();
    for byte in key {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    let lock_path = repo.join(".tacet/locks").join(format!("{hex}.lock"));
    fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    let mut holder = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    writeln!(holder, "pid={}", std::process::id()).unwrap();
    holder.flush().unwrap();
    holder.try_lock().unwrap();

    let stub = StubLlm::start(vec![
        tool_call_response("notes.md", "updated\n"),
        final_response("Updated notes."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let refused = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Update", "notes"],
        &[],
    );
    assert_eq!(refused.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "preflight");
    assert!(
        report["error"].as_str().unwrap().contains("already locked"),
        "report: {report}"
    );
    assert!(!db_path.exists(), "lock refusal must precede store opening");
    drop(holder);

    fs::write(&lock_path, "pid=4294967295\n").unwrap();
    let accepted = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &["task", "--json", "Update", "notes"],
        &[],
    );
    let stdout = String::from_utf8_lossy(&accepted.stdout);
    let stderr = String::from_utf8_lossy(&accepted.stderr);
    assert!(
        accepted.status.success(),
        "task failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["status"], "success");
    assert_eq!(fs::read_to_string(&lock_path).unwrap(), "");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_never_commits_tacet_artifacts_created_by_checks() {
    let dir = unique_dir("tacet_artifacts_commit");
    let repo = dir.join("repo");
    init_non_rust_repo(&repo);
    write_project_checks(
        &repo,
        r#"[{"name":"mkdir","program":"mkdir","args":["-p",".tacet/locks",".tacet/cargo-target"]},{"name":"touch","program":"touch","args":[".tacet/locks/run.lock",".tacet/cargo-target/out"]}]"#,
    );
    let stub = StubLlm::start(vec![
        tool_call_response("notes.md", "checked\n"),
        final_response("Updated notes."),
    ]);
    let output = run_task(
        &repo,
        &dir.join("state.sqlite"),
        &stub.base_url(),
        &dir.join("target"),
        &["task", "--json", "Update", "notes"],
        &[],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "task failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["changed_files"], json!(["notes.md"]));
    let committed = git_ok(&repo, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(committed.trim(), "notes.md");
    let tracked = git_ok(&repo, &["ls-files"]);
    assert!(!tracked.contains(".tacet"), "tracked: {tracked}");
    assert!(repo.join(".tacet/locks/run.lock").exists());
    assert!(repo.join(".tacet/cargo-target/out").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn task_exhausting_retries_fails_cleanly_without_committing() {
    let dir = unique_dir("exhaust_retries");
    let repo = dir.join("repo");
    init_repo(&repo);
    let failing_source = "pub fn answer() -> i32 {\n    0\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn broken() {\n        let value = std::hint::black_box(1);\n        assert_eq!(value, 3);\n    }\n}\n";
    let stub = StubLlm::start(vec![
        tool_call_response("src/lib.rs", failing_source),
        final_response("Initial broken attempt."),
        final_response("Repair attempt 1 did not fix it."),
        final_response("Repair attempt 2 did not fix it."),
    ]);
    let db_path = dir.join("state.sqlite");
    let target_dir = dir.join("target");
    let output = run_task(
        &repo,
        &db_path,
        &stub.base_url(),
        &target_dir,
        &[
            "task",
            "--json",
            "--max-retries",
            "2",
            "Break",
            "the",
            "test",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report: Value = serde_json::from_str(&stdout).expect("stdout must be valid JSON");
    assert_eq!(report["status"], "failed");
    assert_eq!(report["error_step"], "checks");
    assert_eq!(report["retries_used"], 2);
    assert_eq!(report["max_retries"], 2);
    assert!(report["commit"].is_null());
    assert_eq!(git_ok(&repo, &["log", "--oneline"]).lines().count(), 1);
    let session_id = report["session_id"].as_str().unwrap();
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let message_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        message_count, 7,
        "system + 3 turns (initial + 2 repairs) expected"
    );
    drop(conn);
    let _ = fs::remove_dir_all(&dir);
}
