//! Child-process and process-group helpers for clean driver cancellation.

use std::time::Duration;
use tokio::process::Command;

/// Grace period between `SIGTERM` and `SIGKILL` when terminating a driver.
const TERMINATE_GRACE: Duration = Duration::from_millis(500);

/// Windows process-creation flag that runs a console program without allocating
/// a visible console window.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Places the spawned command at the head of a dedicated process group so that
/// grandchildren (wrappers, tool subprocesses) receive group signals too.
pub fn configure_process_group(command: &mut Command) {
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(not(unix))]
    let _ = command;
}

/// Hides any console window a spawned child process would otherwise allocate.
///
/// On Windows the desktop/daemon path has no user terminal, so console
/// programs (`tacet.exe`, `cmd.exe`, CLI drivers) must be started with
/// `CREATE_NO_WINDOW`. Other platforms have no such console windows.
pub fn hide_console_window(command: &mut Command) {
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    #[cfg(not(windows))]
    let _ = command;
}

/// Standard-library counterpart of [`hide_console_window`].
pub fn hide_console_window_std(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

#[cfg(unix)]
fn signal_process_group(pid: u32, signal: libc::c_int) {
    // Safety: `kill(-pgid, signal)` takes no pointers and has no memory safety
    // preconditions; ESRCH is expected when the group already exited.
    let _ = unsafe { libc::kill(-(pid as libc::pid_t), signal) };
}

/// Collects descendants of `pid` through `/proc` on Linux, including children
/// that moved to a different process group or session.
#[cfg(target_os = "linux")]
fn collect_process_tree(
    pid: u32,
    visited: &mut std::collections::HashSet<u32>,
    out: &mut Vec<u32>,
) {
    let task_dir = format!("/proc/{pid}/task");
    let Ok(entries) = std::fs::read_dir(task_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let children_path = entry.path().join("children");
        let Ok(raw) = std::fs::read_to_string(children_path) else {
            continue;
        };
        for token in raw.split_whitespace() {
            let Ok(child) = token.parse::<u32>() else {
                continue;
            };
            if child == 0 || !visited.insert(child) {
                continue;
            }
            out.push(child);
            collect_process_tree(child, visited, out);
        }
    }
}

#[cfg(target_os = "linux")]
fn signal_process_tree(pid: u32, signal: libc::c_int) {
    let mut visited = std::collections::HashSet::new();
    visited.insert(pid);
    let mut descendants = Vec::new();
    collect_process_tree(pid, &mut visited, &mut descendants);
    for child in descendants {
        // Safety: plain `kill(pid, signal)` call; ESRCH is expected.
        let _ = unsafe { libc::kill(child as libc::pid_t, signal) };
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn signal_process_tree(_pid: u32, _signal: libc::c_int) {}

/// Sends `SIGKILL` to the whole process group led by `pid`.
pub fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    signal_process_group(pid, libc::SIGKILL);
    #[cfg(not(unix))]
    let _ = pid;
}

/// Kills both the process group led by `pid` and every process-tree descendant
/// discovered before the signal (covers children that left the group).
pub fn kill_process_tree(pid: u32) {
    #[cfg(unix)]
    {
        signal_process_tree(pid, libc::SIGKILL);
        signal_process_group(pid, libc::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Terminates a child process and its entire process group, then reaps it.
///
/// On Unix the group receives `SIGTERM` first for a clean exit, then `SIGKILL`
/// after [`TERMINATE_GRACE`]; remaining group members are force-killed even
/// when the group leader exited early.
pub async fn terminate_child(child: &mut tokio::process::Child) -> std::io::Result<()> {
    let Some(pid) = child.id() else {
        return child.wait().await.map(|_| ());
    };
    #[cfg(unix)]
    {
        signal_process_tree(pid, libc::SIGTERM);
        signal_process_group(pid, libc::SIGTERM);
    }
    #[cfg(not(unix))]
    let _ = child.start_kill();
    if tokio::time::timeout(TERMINATE_GRACE, child.wait())
        .await
        .is_err()
    {
        #[cfg(unix)]
        {
            signal_process_tree(pid, libc::SIGKILL);
            signal_process_group(pid, libc::SIGKILL);
        }
        #[cfg(not(unix))]
        let _ = child.kill().await;
        child.wait().await.map(|_| ())?;
    }
    #[cfg(unix)]
    kill_process_tree(pid);
    Ok(())
}

/// Kills the process group on drop unless disarmed by [`Self::kill`], covering
/// cancellation paths where a run future is dropped before explicit cleanup.
#[derive(Debug)]
pub struct ProcessGroupGuard {
    #[cfg(unix)]
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    /// Creates a guard for the process group of the freshly spawned child.
    pub fn new(pid: Option<u32>) -> Self {
        Self {
            #[cfg(unix)]
            pid,
        }
    }

    /// Kills the whole process group now and disarms the drop guard.
    pub fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid.take() {
            kill_process_tree(pid);
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};

    #[cfg(unix)]
    #[tokio::test]
    async fn terminate_child_kills_process_group_and_descendants() {
        let pid_file = std::env::temp_dir().join(format!(
            "tacet-drivers-descendant-{}.pid",
            std::process::id()
        ));
        let mut command = Command::new("sh");
        command
            .args(["-c", "sleep 30 & echo $! > \"$1\"; echo ready; wait", "sh"])
            .arg(&pid_file)
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        configure_process_group(&mut command);

        let mut child = command.spawn().expect("spawn shell");
        let stdout = child.stdout.take().expect("piped stdout");
        let mut lines = BufReader::new(stdout).lines();
        assert_eq!(
            lines.next_line().await.expect("read").expect("line"),
            "ready"
        );
        let descendant_pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("read descendant pid")
            .trim()
            .parse()
            .expect("parse pid");

        terminate_child(&mut child).await.expect("terminate child");
        let _ = std::fs::remove_file(&pid_file);

        for _ in 0..100 {
            // Safety: signal 0 only checks process existence.
            if unsafe { libc::kill(descendant_pid, 0) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("descendant process survived driver cancellation");
    }
}
