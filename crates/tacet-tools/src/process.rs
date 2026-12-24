//! Process-group helpers so cancelled or timed-out commands do not leave
//! descendant processes behind.

use tokio::process::Command;

/// Windows process-creation flag that runs a console program without allocating
/// a visible console window.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Places the spawned command at the head of a dedicated process group.
pub fn configure_process_group(command: &mut Command) {
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(not(unix))]
    let _ = command;
}

/// Hides any console window a spawned child process would otherwise allocate.
pub fn hide_console_window(command: &mut Command) {
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    #[cfg(not(windows))]
    let _ = command;
}

/// Sends `SIGKILL` to the whole process group led by `pid`.
pub fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    {
        // Safety: `kill(-pgid, SIGKILL)` takes no pointers and has no memory
        // safety preconditions; errors such as ESRCH are expected when the
        // group already exited.
        let _ = unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    let _ = pid;
}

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
        let Ok(raw) = std::fs::read_to_string(entry.path().join("children")) else {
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

/// Kills the process group led by `pid` and all process-tree descendants found
/// before signalling, covering children such as drivers that created their own
/// process group or session.
pub fn kill_process_tree(pid: u32) {
    #[cfg(unix)]
    {
        #[cfg(target_os = "linux")]
        {
            let mut visited = std::collections::HashSet::new();
            visited.insert(pid);
            let mut descendants = Vec::new();
            collect_process_tree(pid, &mut visited, &mut descendants);
            for child in descendants {
                // Safety: plain `kill(pid, SIGKILL)`; ESRCH is expected.
                let _ = unsafe { libc::kill(child as libc::pid_t, libc::SIGKILL) };
            }
        }
        kill_process_group(pid);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Kills the process group when dropped, unless disarmed by [`Self::kill`].
///
/// This covers cancellation paths where the awaited future or monitor task is
/// dropped before an explicit cleanup can run.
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

    /// Kills the whole process tree/group now and disarms the drop guard.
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
