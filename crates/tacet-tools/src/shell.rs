//! `run_shell` tool: runs a short system command with a timeout (10 s)
//! and a guard against destructive commands.

use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tacet_core::tool::{Tool, ToolSpec};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::process::{configure_process_group, ProcessGroupGuard};

const SHELL_TIMEOUT: Duration = Duration::from_secs(10);

pub struct RunShellTool;

impl Tool for RunShellTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "run_shell",
            short_description:
                "Run shell command (10s timeout; only if file/search/http tools cannot).",
            parameters_json_schema: r#"{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value =
                serde_json::from_str(arguments_json).map_err(|e| format!("JSON invalide: {e}"))?;
            let command = args
                .get("command")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Paramètre 'command' manquant".to_string())?;

            if let Some(reason) = check_safety(command) {
                return Err(format!(
                    "Commande bloquée par le garde-fou Tacet : {reason}"
                ));
            }

            run_shell_command(command, SHELL_TIMEOUT).await
        })
    }
}

async fn run_shell_command(command: &str, limit: Duration) -> Result<String, String> {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-Command", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure_process_group(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Impossible de lancer le shell: {e}"))?;
    let mut group = ProcessGroupGuard::new(child.id());
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut stdout_task = tokio::spawn(read_all(stdout));
    let mut stderr_task = tokio::spawn(read_all(stderr));

    let status = match timeout(limit, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => {
            group.kill();
            let _ = child.start_kill();
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(format!("Impossible d'attendre le shell: {err}"));
        }
        Err(_) => {
            // Kill the whole group so descendants do not outlive the timeout
            // or keep the output pipes open.
            group.kill();
            let _ = child.start_kill();
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err("Timeout dépassé (10s)".to_string());
        }
    };

    // Clean up any lingering descendant even after a normal shell exit.
    group.kill();
    let stdout = collect_output(&mut stdout_task).await;
    let stderr = collect_output(&mut stderr_task).await;
    let stdout = String::from_utf8_lossy(&stdout);
    let stderr = String::from_utf8_lossy(&stderr);
    let code = status.code().unwrap_or(-1);

    let mut combined = format!("[exit={code}]\n");
    if !stdout.trim().is_empty() {
        combined.push_str(stdout.trim());
    }
    if !stderr.trim().is_empty() {
        if !stdout.trim().is_empty() {
            combined.push('\n');
        }
        combined.push_str("[stderr] ");
        combined.push_str(stderr.trim());
    }
    Ok(combined)
}

async fn read_all<R: AsyncRead + Unpin>(reader: Option<R>) -> Vec<u8> {
    let Some(mut reader) = reader else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    let _ = reader.read_to_end(&mut bytes).await;
    bytes
}

async fn collect_output(handle: &mut JoinHandle<Vec<u8>>) -> Vec<u8> {
    match timeout(Duration::from_secs(2), &mut *handle).await {
        Ok(Ok(bytes)) => bytes,
        _ => {
            handle.abort();
            Vec::new()
        }
    }
}

/// Simple guard against obviously destructive commands.
pub fn check_safety(command: &str) -> Option<&'static str> {
    let low = command.to_lowercase();
    let blocked = [
        ("rm -rf /", "suppression racine interdite"),
        ("format ", "formatage disque interdit"),
        ("shutdown", "extinction système interdite"),
        ("restart-computer", "redémarrage système interdit"),
        ("stop-computer", "extinction système interdite"),
        (
            "remove-item -recurse -force c:\\",
            "suppression récursive C:\\ interdite",
        ),
        ("del /f /s /q c:\\", "suppression récursive C:\\ interdite"),
    ];
    for (pattern, reason) in blocked {
        if low.contains(pattern) {
            return Some(reason);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{check_safety, run_shell_command};
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn safety_guard_blocks_destructive_commands() {
        assert!(check_safety("rm -rf /").is_some());
        assert!(check_safety("Stop-Computer -Force").is_some());
        assert!(check_safety("git status").is_none());
    }

    #[cfg(target_os = "linux")]
    fn process_running(pid: u32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let state = stat
            .rsplit_once(')')
            .map(|(_, rest)| rest.trim_start().chars().next())
            .unwrap_or(None);
        !matches!(state, Some('Z') | Some('X') | None)
    }

    #[cfg(target_os = "linux")]
    async fn wait_until_gone(pid: u32) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while process_running(pid) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "descendant process {pid} is still running"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(target_os = "linux")]
    fn test_pid_path(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tacet_shell_{label}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("child.pid")
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn timeout_kills_shell_descendants() {
        let pid_path = test_pid_path("timeout");
        let command = format!("sleep 30 & echo $! > '{}'; wait", pid_path.display());
        let result = run_shell_command(&command, Duration::from_millis(200)).await;
        assert!(result.unwrap_err().contains("Timeout"));
        let pid: u32 = std::fs::read_to_string(&pid_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        wait_until_gone(pid).await;
        let _ = std::fs::remove_dir_all(pid_path.parent().unwrap());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn normal_exit_kills_lingering_descendants() {
        let pid_path = test_pid_path("exit");
        let command = format!(
            "sleep 30 >/dev/null 2>&1 & echo $! > '{}'; echo done",
            pid_path.display()
        );
        let result = run_shell_command(&command, Duration::from_secs(2))
            .await
            .unwrap();
        assert!(result.contains("done"));
        let pid: u32 = std::fs::read_to_string(&pid_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        wait_until_gone(pid).await;
        let _ = std::fs::remove_dir_all(pid_path.parent().unwrap());
    }
}
