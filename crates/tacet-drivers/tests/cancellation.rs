//! Dedicated cancellation tests: every subscription driver runs a fake CLI
//! that spawns a child process, and `cancel` must kill the whole process tree
//! with a typed `DriverError::Cancelled` result and no orphan left behind.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tacet_drivers::{
    build_driver, Driver, DriverConfig, DriverError, DriverEvent, DriverKind, DriverRunRequest,
};
use tokio::sync::mpsc;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "tacet_driver_cancel_{label}_{}_{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn process_running(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let state = stat
        .rsplit_once(')')
        .map(|(_, rest)| rest.trim_start().chars().next())
        .unwrap_or(None);
    !matches!(state, Some('Z') | Some('X') | None)
}

async fn wait_for_pid_file(path: &Path) -> u32 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(pid) = content.trim().parse::<u32>() {
                return pid;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pid file {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_until_process_gone(pid: u32) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while process_running(pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "descendant process {pid} survived driver cancellation"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn emit_for(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Claude => {
            r#"printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"started"}]}}'"#
        }
        DriverKind::Codex => {
            r#"printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"started"}}'"#
        }
        DriverKind::Agy => "printf 'started\\n'",
        DriverKind::Opencode => {
            r#"printf '%s\n' '{"type":"text","part":{"type":"text","text":"started"}}'"#
        }
        DriverKind::Api => unreachable!("api driver uses a simulated LLM client"),
    }
}

async fn cancel_kills_family(kind: DriverKind) {
    let dir = TempDir::new(&format!("{kind:?}").to_ascii_lowercase());
    let pid_path = dir.0.join("child.pid");
    let escaped_pid_path = dir.0.join("escaped.pid");
    let script = format!(
        "sleep 60 &\n\
         echo $! > \"$TACET_CHILD_PID_FILE\"\n\
         if command -v setsid >/dev/null 2>&1; then setsid sleep 60 & echo $! > \"$TACET_ESCAPED_PID_FILE\"; fi\n\
         {}\n\
         wait",
        emit_for(kind)
    );
    let executable = write_script(&dir.0, "fake-driver", &script);
    let config = DriverConfig {
        kind,
        executable: executable.to_string_lossy().into_owned(),
        model: None,
        extra_args: Vec::new(),
        env: BTreeMap::from([
            (
                "TACET_CHILD_PID_FILE".to_string(),
                pid_path.to_string_lossy().into_owned(),
            ),
            (
                "TACET_ESCAPED_PID_FILE".to_string(),
                escaped_pid_path.to_string_lossy().into_owned(),
            ),
        ]),
        sandbox: None,
    };
    let driver: Arc<dyn Driver> = Arc::from(build_driver(&config).expect("build fake driver"));
    assert_eq!(driver.kind(), kind);
    let (tx, mut rx) = mpsc::channel(64);
    let runner = Arc::clone(&driver);
    let request = DriverRunRequest {
        prompt: "go".to_string(),
        workdir: dir.0.clone(),
        model: None,
        session_id: None,
    };
    let task = tokio::spawn(async move { runner.run(request, tx).await });
    let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("driver must emit an initial event")
        .expect("event channel open");
    match &first {
        DriverEvent::Output { text } => assert_eq!(text.trim(), "started"),
        other => panic!("unexpected first event: {other:?}"),
    }
    let child_pid = wait_for_pid_file(&pid_path).await;
    let escaped_pid = wait_for_pid_file(&escaped_pid_path).await;

    driver.cancel().await.expect("cancel must succeed");
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("run must finish promptly after cancel")
        .expect("driver task must not panic");
    assert_eq!(result, Err(DriverError::Cancelled));
    wait_until_process_gone(child_pid).await;
    #[cfg(target_os = "linux")]
    wait_until_process_gone(escaped_pid).await;
    let _ = escaped_pid;
    // Idle cancellation is a typed no-op.
    assert_eq!(driver.cancel().await, Ok(()));
}

#[tokio::test]
async fn cancel_claude_kills_whole_process_tree() {
    cancel_kills_family(DriverKind::Claude).await;
}

#[tokio::test]
async fn cancel_codex_kills_whole_process_tree() {
    cancel_kills_family(DriverKind::Codex).await;
}

#[tokio::test]
async fn cancel_agy_kills_whole_process_tree() {
    cancel_kills_family(DriverKind::Agy).await;
}

#[tokio::test]
async fn cancel_opencode_kills_whole_process_tree() {
    cancel_kills_family(DriverKind::Opencode).await;
}
