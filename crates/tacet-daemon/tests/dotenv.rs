//! Integration tests for daemon `.env` loading, including the user-home file.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tacet_daemon_dotenv_it_{label}_{}_{ts}_{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

const ISOLATED_ENV_KEYS: &[&str] = &[
    "TACET_API_KEY",
    "TACET_API_BASE_URL",
    "TACET_MODEL",
    "TACET_DRIVER",
    "TACET_DRIVERS_CONFIG",
    "TACET_CONTEXT_TOKEN_BUDGET",
    "TACET_HISTORY_MAX_CHARS",
    "TACET_HISTORY_KEEP_RECENT_TURNS",
    "TACET_MAX_STEPS",
    "TACET_MAX_TOOL_CALLS",
    "TACET_MAX_TURN_SECS",
    "TACET_MAX_NETWORK_CALLS",
    "TACET_MAX_RETRIES",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_loads_home_dotenv_and_honors_tacet_driver_api() {
    let tmp = TempDir::new("home_driver");
    let home = tmp.path().join("home");
    let workdir = tmp.path().join("workspace").join("nested").join("cwd");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(workdir.join(".tacet")).unwrap();

    // A subscription profile that automatic selection would prefer if
    // TACET_DRIVER=api from the home .env were not honored.
    fs::write(
        workdir.join(".tacet").join("drivers.json"),
        r#"{"profiles":{"subscription-profile":{"kind":"claude","executable":"tacet-missing-claude-cli"}}}"#,
    )
    .unwrap();

    let secret = "synthetic-home-dotenv-secret-never-logged-24680";
    fs::write(
        home.join(".env"),
        format!(
            "TACET_API_KEY={secret}\nTACET_API_BASE_URL=http://127.0.0.1:1/v1\nTACET_MODEL=home-dotenv-model\nTACET_DRIVER=api\n"
        ),
    )
    .unwrap();

    let socket = tmp.path().join("daemon.sock");
    let health = tmp.path().join("daemon-health.json");
    let database = tmp.path().join("sessions.sqlite");
    let log_path = tmp.path().join("daemon-stderr.log");
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api_addr = probe.local_addr().unwrap();
    drop(probe);

    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"));
    command
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("TACET_DAEMON_SOCKET", &socket)
        .env("TACET_DAEMON_HEALTH", &health)
        .env("TACET_DB_PATH", &database)
        .env("TACET_DAEMON_API_BIND", api_addr.to_string())
        .env("TACET_DAEMON_SHUTDOWN_GRACE_SECS", "2")
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(fs::File::create(&log_path).unwrap()));
    for key in ISOLATED_ENV_KEYS {
        command.env_remove(key);
    }
    let child = command.spawn().unwrap();
    let mut guard = ChildGuard(Some(child));

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(content) = fs::read_to_string(&health) {
            if let Ok(value) = serde_json::from_str::<Value>(&content) {
                if value["state"] == "ready" {
                    break;
                }
            }
        }
        if let Some(status) = guard.0.as_mut().unwrap().try_wait().unwrap() {
            let log = fs::read_to_string(&log_path).unwrap_or_default();
            panic!("daemon exited before becoming ready ({status}): {log}");
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not become ready: {}",
            fs::read_to_string(&log_path).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let response = reqwest::Client::new()
        .get(format!("http://{api_addr}/v1/settings"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let settings_text = response.text().await.unwrap();
    let settings: Value = serde_json::from_str(&settings_text).unwrap();
    assert_eq!(settings["driver"]["active"], "api");
    assert_eq!(settings["driver"]["model"], "home-dotenv-model");
    assert_eq!(settings["driver"]["reason"], "env_override");

    if let Some(mut child) = guard.0.take() {
        let _ = child.kill();
        let _ = child.wait();
    }

    let log = fs::read_to_string(&log_path).unwrap();
    let effective = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|entry| entry["event"] == "effective_config")
        .unwrap_or_else(|| panic!("missing effective_config log: {log}"));
    let summary = effective["summary"].as_str().unwrap_or_default();
    assert!(
        summary.contains("model=home-dotenv-model (TACET_MODEL)"),
        "summary: {summary}"
    );
    assert_eq!(effective["env_file_overrides"], json!(["TACET_MODEL"]));
    assert!(!log.contains(secret), "secret leaked to daemon logs: {log}");
    assert!(
        !settings_text.contains(secret),
        "secret leaked to settings response: {settings_text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_exposes_saved_settings_selection_as_driver_kind_after_restart() {
    let tmp = TempDir::new("saved_selection_restart");
    let home = tmp.path().join("home");
    let workdir = tmp.path().join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(workdir.join(".tacet")).unwrap();
    fs::write(
        workdir.join(".tacet").join("drivers.json"),
        r#"{"profiles":{"claude-main":{"kind":"claude"},"tacet-settings-selected":{"kind":"api","model":"stub-model"}},"active":"tacet-settings-selected"}"#,
    )
    .unwrap();

    let socket = tmp.path().join("daemon.sock");
    let health = tmp.path().join("daemon-health.json");
    let database = tmp.path().join("sessions.sqlite");
    let log_path = tmp.path().join("daemon-stderr.log");
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api_addr = probe.local_addr().unwrap();
    drop(probe);

    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"));
    command
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("TACET_DAEMON_SOCKET", &socket)
        .env("TACET_DAEMON_HEALTH", &health)
        .env("TACET_DB_PATH", &database)
        .env("TACET_DAEMON_API_BIND", api_addr.to_string())
        .env("TACET_DAEMON_SHUTDOWN_GRACE_SECS", "2")
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(fs::File::create(&log_path).unwrap()));
    for key in ISOLATED_ENV_KEYS {
        command.env_remove(key);
    }
    // Restore only the synthetic key required for the saved api selection.
    command.env("TACET_API_KEY", "synthetic-saved-selection-key");
    let child = command.spawn().unwrap();
    let mut guard = ChildGuard(Some(child));

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(content) = fs::read_to_string(&health) {
            if let Ok(value) = serde_json::from_str::<Value>(&content) {
                if value["state"] == "ready" {
                    break;
                }
            }
        }
        if let Some(status) = guard.0.as_mut().unwrap().try_wait().unwrap() {
            let log = fs::read_to_string(&log_path).unwrap_or_default();
            panic!("daemon exited before becoming ready ({status}): {log}");
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not become ready: {}",
            fs::read_to_string(&log_path).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let response = reqwest::Client::new()
        .get(format!("http://{api_addr}/v1/settings"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let settings: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    assert_eq!(settings["driver"]["active"], "api");
    assert_eq!(settings["driver"]["model"], "stub-model");
    assert_eq!(settings["driver"]["reason"], "saved_selection");

    let drivers: Value = serde_json::from_str(
        &reqwest::Client::new()
            .get(format!("http://{api_addr}/v1/drivers"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
    )
    .unwrap();
    let api_card = drivers["drivers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|driver| driver["kind"] == "api")
        .expect("api driver card");
    assert_eq!(api_card["active"], true);

    if let Some(mut child) = guard.0.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn daemon_reports_missing_driver_with_path_hint_for_placeholder_api_key() {
    let tmp = TempDir::new("missing_driver_placeholder");
    let home = tmp.path().join("home");
    let empty_bin = tmp.path().join("empty-bin");
    let workdir = tmp.path().join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&empty_bin).unwrap();
    fs::create_dir_all(&workdir).unwrap();

    let socket = tmp.path().join("daemon.sock");
    let health = tmp.path().join("daemon-health.json");
    let database = tmp.path().join("sessions.sqlite");

    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"));
    command
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("PATH", &empty_bin)
        .env("TACET_API_KEY", "your_api_key_here")
        .env("TACET_DAEMON_SOCKET", &socket)
        .env("TACET_DAEMON_HEALTH", &health)
        .env("TACET_DB_PATH", &database)
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in ISOLATED_ENV_KEYS {
        if *key != "TACET_API_KEY" {
            command.env_remove(key);
        }
    }

    let output = command.output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let first_line = stderr.lines().find(|line| !line.trim().is_empty()).unwrap();
    let entry: Value = serde_json::from_str(first_line).unwrap();
    assert_eq!(entry["event"], "daemon_failed");
    assert_eq!(entry["code"], "missing_driver");
    let reason = entry["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains(&empty_bin.display().to_string()),
        "reason should include effective PATH: {reason}"
    );
    assert!(
        reason.contains("unset or contains a placeholder"),
        "{reason}"
    );
    assert!(reason.contains("~/.local/bin"), "{reason}");
    assert!(reason.contains("~/.opencode/bin"), "{reason}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_warns_after_ready_when_no_subscription_cli_found_on_path() {
    let tmp = TempDir::new("fallback_warning");
    let home = tmp.path().join("home");
    let empty_bin = tmp.path().join("empty-bin");
    let workdir = tmp.path().join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&empty_bin).unwrap();
    fs::create_dir_all(&workdir).unwrap();

    let socket = tmp.path().join("daemon.sock");
    let health = tmp.path().join("daemon-health.json");
    let database = tmp.path().join("sessions.sqlite");
    let log_path = tmp.path().join("daemon-stderr.log");
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api_addr = probe.local_addr().unwrap();
    drop(probe);

    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet-daemon"));
    command
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("PATH", &empty_bin)
        .env("TACET_API_KEY", "synthetic-fallback-key-for-warning-test")
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("TACET_MODEL", "stub-model")
        .env("TACET_DAEMON_SOCKET", &socket)
        .env("TACET_DAEMON_HEALTH", &health)
        .env("TACET_DB_PATH", &database)
        .env("TACET_DAEMON_API_BIND", api_addr.to_string())
        .env("TACET_DAEMON_SHUTDOWN_GRACE_SECS", "2")
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(fs::File::create(&log_path).unwrap()));
    for key in ISOLATED_ENV_KEYS {
        if !matches!(*key, "TACET_API_KEY" | "TACET_API_BASE_URL" | "TACET_MODEL") {
            command.env_remove(key);
        }
    }

    let child = command.spawn().unwrap();
    let mut guard = ChildGuard(Some(child));

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(content) = fs::read_to_string(&health) {
            if let Ok(value) = serde_json::from_str::<Value>(&content) {
                if value["state"] == "ready" {
                    break;
                }
            }
        }
        if let Some(status) = guard.0.as_mut().unwrap().try_wait().unwrap() {
            let log = fs::read_to_string(&log_path).unwrap_or_default();
            panic!("daemon exited before becoming ready ({status}): {log}");
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not become ready: {}",
            fs::read_to_string(&log_path).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let log = fs::read_to_string(&log_path).unwrap_or_default();
    let events: Vec<Value> = log
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let ready_idx = events
        .iter()
        .position(|entry| entry["event"] == "daemon_ready")
        .expect("daemon_ready event");
    let warn_idx = events
        .iter()
        .position(|entry| entry["event"] == "no_subscription_cli_found")
        .expect("no_subscription_cli_found warning");
    assert!(
        warn_idx > ready_idx,
        "no_subscription_cli_found must be emitted after daemon_ready: {log}"
    );
    assert_eq!(events[warn_idx]["level"], "warn");
    assert_eq!(
        events[warn_idx]["path"].as_str(),
        Some(empty_bin.to_string_lossy().as_ref())
    );

    if let Some(mut child) = guard.0.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}
