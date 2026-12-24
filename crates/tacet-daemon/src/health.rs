//! Atomic health snapshots for the daemon.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::DaemonError;

/// Lifecycle states exposed in the health snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Starting,
    Ready,
    Busy,
    ShuttingDown,
    Stopped,
}

/// Secret-free scheduler summary exposed in health snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SchedulerHealth {
    pub enabled_jobs: usize,
    pub next_due_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub last_run_job_id: Option<String>,
    pub last_run_outcome: Option<String>,
    pub last_run_tokens: u64,
    pub max_turns_per_day: u64,
    pub max_tokens_per_day: u64,
}

/// Secret-free UTC-day task budget summary exposed in health snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TaskBudgetHealth {
    pub day: String,
    pub runs_used: u64,
    pub runs_limit: u64,
    pub tokens_used: u64,
    pub tokens_limit: u64,
    pub tokens_per_task_limit: u64,
}

/// Persisted emergency-stop indicator exposed in health snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct EmergencyStopHealth {
    pub active: bool,
    pub stopped_at: Option<i64>,
}

/// Secret-free health snapshot persisted to disk and returned by `{"op":"health"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthSnapshot {
    pub pid: u32,
    pub started_at: i64,
    pub state: HealthState,
    pub turns_completed: u64,
    pub turns_failed: u64,
    pub last_turn_at: Option<i64>,
    pub scheduler: SchedulerHealth,
    pub task_budget: TaskBudgetHealth,
    pub emergency_stop: EmergencyStopHealth,
}

pub(crate) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) struct HealthManager {
    path: PathBuf,
    snapshot: HealthSnapshot,
    active_turns: usize,
}

impl HealthManager {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            snapshot: HealthSnapshot {
                pid: std::process::id(),
                started_at: now_unix(),
                state: HealthState::Starting,
                turns_completed: 0,
                turns_failed: 0,
                last_turn_at: None,
                scheduler: SchedulerHealth::default(),
                task_budget: TaskBudgetHealth::default(),
                emergency_stop: EmergencyStopHealth::default(),
            },
            active_turns: 0,
        }
    }

    pub(crate) fn snapshot(&self) -> HealthSnapshot {
        self.snapshot.clone()
    }

    pub(crate) fn set_scheduler(&mut self, scheduler: SchedulerHealth) -> Result<(), DaemonError> {
        self.snapshot.scheduler = scheduler;
        self.write()
    }

    pub(crate) fn set_task_budget(&mut self, task_budget: TaskBudgetHealth) {
        self.snapshot.task_budget = task_budget;
    }

    pub(crate) fn set_emergency_stop(&mut self, emergency_stop: EmergencyStopHealth) {
        self.snapshot.emergency_stop = emergency_stop;
    }

    pub(crate) fn write_snapshot(&self) -> Result<(), DaemonError> {
        self.write()
    }

    pub(crate) fn set_state(&mut self, state: HealthState) -> Result<HealthSnapshot, DaemonError> {
        self.snapshot.state = state;
        self.write()?;
        Ok(self.snapshot())
    }

    /// Transitions to `busy` unless shutdown has already started.
    pub(crate) fn begin_turn(&mut self) -> Result<bool, DaemonError> {
        if matches!(
            self.snapshot.state,
            HealthState::Starting | HealthState::ShuttingDown | HealthState::Stopped
        ) {
            return Ok(false);
        }
        self.snapshot.state = HealthState::Busy;
        self.active_turns = self.active_turns.saturating_add(1);
        self.write()?;
        Ok(true)
    }

    /// Records a finished turn while preserving `shutting_down` if shutdown began in flight.
    pub(crate) fn finish_turn(&mut self, success: bool) -> Result<HealthSnapshot, DaemonError> {
        if success {
            self.snapshot.turns_completed = self.snapshot.turns_completed.saturating_add(1);
        } else {
            self.snapshot.turns_failed = self.snapshot.turns_failed.saturating_add(1);
        }
        self.snapshot.last_turn_at = Some(now_unix());
        self.active_turns = self.active_turns.saturating_sub(1);
        if !matches!(
            self.snapshot.state,
            HealthState::ShuttingDown | HealthState::Stopped
        ) {
            self.snapshot.state = if self.active_turns == 0 {
                HealthState::Ready
            } else {
                HealthState::Busy
            };
        }
        self.write()?;
        Ok(self.snapshot())
    }

    fn write(&self) -> Result<(), DaemonError> {
        atomic_write_json(&self.path, &self.snapshot)
    }
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), DaemonError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let bytes = serde_json::to_vec(value)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            DaemonError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "health path has no file name",
            ))
        })?;
    let temp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));

    let write_result = (|| -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&temp_path)?;
        file.write_all(&bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&temp_path, path)?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_result.map_err(DaemonError::Io)
}
