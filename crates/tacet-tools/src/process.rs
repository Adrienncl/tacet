//! Process-group helpers so cancelled or timed-out commands do not leave
//! descendant processes behind.

use tokio::process::Command;

/// Places the spawned command at the head of a dedicated process group.
pub fn configure_process_group(command: &mut Command) {
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(not(unix))]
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

    /// Kills the whole process group now and disarms the drop guard.
    pub fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid.take() {
            kill_process_group(pid);
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill();
    }
}
