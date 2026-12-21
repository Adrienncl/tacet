use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
pub(crate) const STATE_PATH: &str = ".tacet/queue-state.json";
pub(crate) const QUEUE_LABEL: &str = "ready";
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QueueStatus {
    Pending,
    Completed,
    QuotaPaused,
    Failed,
}
impl QueueStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Completed => "completed",
            Self::QuotaPaused => "quota_paused",
            Self::Failed => "failed",
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct QueuedIssue {
    pub number: u64,
    pub status: QueueStatus,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct QueueState {
    #[serde(default)]
    pub reset_at: Option<String>,
    #[serde(default)]
    pub issues: Vec<QueuedIssue>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IssueOutcome {
    Completed,
    Failed,
    QuotaPaused { reset_at: Option<String> },
}
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct QueueSummary {
    pub attempted: usize,
    pub completed: usize,
    pub failed: usize,
    pub quota_paused: bool,
    pub reached_max_issues: bool,
    pub reset_at: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct QueueOptions {
    pub max_issues: usize,
    pub dry_run: bool,
    pub status: bool,
}
pub(crate) fn print_help() {
    println!(
        "Usage: tacet queue [OPTIONS]\n  --max-issues <N>  Maximum issues processed in this run (default: 5)\n  --dry-run         List ready issues that would run without executing tasks\n  --status          Print persisted queue state and exit\n  -h, --help        Show this help\nFetches open GitHub issues labelled `{QUEUE_LABEL}`, runs them one at a time via `tacet task --pr`, and persists state in {STATE_PATH}. Completed issues are skipped on resume; quota exhaustion pauses the queue. Never merges PRs."
    );
}
pub(crate) fn parse_options(args: &[String]) -> Result<QueueOptions, String> {
    let mut options = QueueOptions {
        max_issues: 5,
        ..Default::default()
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--max-issues" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "--max-issues expects a positive integer".to_string())?;
                let parsed = raw
                    .parse::<usize>()
                    .ok()
                    .filter(|value| *value > 0)
                    .ok_or_else(|| format!("invalid --max-issues '{raw}': expected >= 1"))?;
                options.max_issues = parsed;
            }
            "--dry-run" => options.dry_run = true,
            "--status" => options.status = true,
            value if value.starts_with('-') => return Err(format!("unknown option '{value}'")),
            value => return Err(format!("unexpected argument '{value}'")),
        }
    }
    Ok(options)
}
pub(crate) fn load_state(path: &Path) -> Result<QueueState, String> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| format!("invalid queue state: {e}")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(QueueState::default()),
        Err(e) => Err(format!("read queue state `{}`: {e}", path.display())),
    }
}
pub(crate) fn save_state(path: &Path, state: &QueueState) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("create queue dir: {e}"))?;
    }
    let serialized =
        serde_json::to_string_pretty(state).map_err(|e| format!("serialize queue state: {e}"))?;
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, format!("{serialized}\n")).map_err(|e| format!("write queue: {e}"))?;
    fs::rename(&temp, path).map_err(|e| format!("replace queue state: {e}"))
}
pub(crate) fn merge_issues(state: &mut QueueState, numbers: &[u64]) {
    for &number in numbers {
        if !state.issues.iter().any(|issue| issue.number == number) {
            state.issues.push(QueuedIssue {
                number,
                status: QueueStatus::Pending,
            });
        }
    }
    state.issues.sort_by_key(|issue| issue.number);
}
/// Runs queued issues one at a time, skipping completed ones and persisting
/// state after each outcome. Stops on quota pause or after `max_issues` attempts.
pub(crate) fn run_sequential<F>(
    state: &mut QueueState,
    state_path: &Path,
    max_issues: usize,
    mut run_issue: F,
) -> Result<QueueSummary, String>
where
    F: FnMut(u64) -> IssueOutcome,
{
    let mut summary = QueueSummary::default();
    let count = state.issues.len();
    for index in 0..count {
        if state.issues[index].status == QueueStatus::Completed {
            continue;
        }
        if summary.attempted >= max_issues {
            summary.reached_max_issues = true;
            break;
        }
        let number = state.issues[index].number;
        summary.attempted += 1;
        match run_issue(number) {
            IssueOutcome::Completed => {
                state.issues[index].status = QueueStatus::Completed;
                state.reset_at = None;
                summary.completed += 1;
                save_state(state_path, state)?;
            }
            IssueOutcome::Failed => {
                state.issues[index].status = QueueStatus::Failed;
                state.reset_at = None;
                summary.failed += 1;
                save_state(state_path, state)?;
            }
            IssueOutcome::QuotaPaused { reset_at } => {
                state.issues[index].status = QueueStatus::QuotaPaused;
                state.reset_at = reset_at.clone();
                save_state(state_path, state)?;
                summary.quota_paused = true;
                summary.reset_at = reset_at;
                break;
            }
        }
    }
    Ok(summary)
}
fn render_status(state: &QueueState) -> String {
    let mut out = format!("Queue state ({STATE_PATH})\n");
    if let Some(reset_at) = &state.reset_at {
        let _ = writeln!(out, "Quota reset at: {reset_at}");
    }
    for issue in &state.issues {
        let _ = writeln!(out, "  #{:<6} {}", issue.number, issue.status.label());
    }
    out
}
fn discover_ready_issues(cwd: &Path) -> Result<Vec<u64>, String> {
    let mut cmd = Command::new("gh");
    cmd.arg("issue")
        .arg("list")
        .args(["--state", "open", "--label", QUEUE_LABEL]);
    cmd.args(["--limit", "100", "--json", "number"]);
    let output = cmd
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .current_dir(cwd)
        .output()
        .map_err(|err| format!("failed to launch gh: {err}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("gh issue list failed: {}", err.trim()));
    }
    let values: Vec<Value> = serde_json::from_slice(&output.stdout)
        .map_err(|err| format!("invalid JSON returned by gh issue list: {err}"))?;
    let mut numbers: Vec<u64> = values
        .iter()
        .filter_map(|value| value.get("number").and_then(Value::as_u64))
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    Ok(numbers)
}
fn run_task_issue(number: u64) -> IssueOutcome {
    let executable = env::current_exe().unwrap_or_else(|_| PathBuf::from("tacet"));
    let Ok(output) = Command::new(executable)
        .args(["task", &format!("#{number}"), "--pr", "--json"])
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .output()
    else {
        return IssueOutcome::Failed;
    };
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    let status = report.get("status").and_then(Value::as_str);
    if status == Some("quota_exhausted") {
        let reset_at = report["reset_at"].as_str().map(str::to_string);
        IssueOutcome::QuotaPaused { reset_at }
    } else if output.status.success() && status == Some("success") {
        IssueOutcome::Completed
    } else {
        IssueOutcome::Failed
    }
}
fn run_inner(args: &[String]) -> Result<(), String> {
    let options =
        parse_options(args).map_err(|err| format!("{err}\nUsage: tacet queue [OPTIONS]"))?;
    let cwd = env::current_dir().map_err(|err| format!("cannot read current directory: {err}"))?;
    let state_path = cwd.join(STATE_PATH);
    if options.status {
        print!("{}", render_status(&load_state(&state_path)?));
        return Ok(());
    }
    let ready = discover_ready_issues(&cwd)?;
    let mut state = load_state(&state_path)?;
    merge_issues(&mut state, &ready);
    if options.dry_run {
        println!("[dry-run] Issues that would be processed:");
        print!("{}", render_status(&state));
        return Ok(());
    }
    save_state(&state_path, &state)?;
    let summary = run_sequential(&mut state, &state_path, options.max_issues, run_task_issue)?;
    let counts = (summary.attempted, summary.completed, summary.failed);
    println!("Queue run (attempted, completed, failed): {counts:?}");
    if summary.quota_paused {
        match &summary.reset_at {
            Some(at) => println!("Paused on quota exhaustion; resume after reset at {at}."),
            None => println!("Paused on quota exhaustion; resume after quota reset."),
        }
    } else if summary.reached_max_issues {
        println!("Stopped at --max-issues cap ({}).", options.max_issues);
    } else {
        println!("Queue drained.");
    }
    Ok(())
}
pub(crate) fn run(args: &[String]) -> i32 {
    if let Err(err) = run_inner(args) {
        eprintln!("Error: {err}");
        return 1;
    }
    0
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use IssueOutcome as O;
    use QueueStatus as S;
    fn temp_state_path(label: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("tacet_queue_{label}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("queue-state.json")
    }
    fn statuses(state: &QueueState) -> Vec<S> {
        state.issues.iter().map(|issue| issue.status).collect()
    }
    #[test]
    fn sequential_execution_processes_issues_in_order() {
        let path = temp_state_path("sequential");
        let mut state = QueueState::default();
        merge_issues(&mut state, &[3, 1, 2]);
        let mut seen = Vec::new();
        let summary = run_sequential(&mut state, &path, 10, |number| {
            seen.push(number);
            O::Completed
        })
        .unwrap();
        assert_eq!(
            (seen.as_slice(), summary.attempted, summary.completed),
            (&[1, 2, 3][..], 3, 3)
        );
        assert!(!summary.reached_max_issues);
        assert_eq!(statuses(&load_state(&path).unwrap()), vec![S::Completed; 3]);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
    #[test]
    fn idempotent_resume_skips_completed_issues_after_crash() {
        let path = temp_state_path("resume");
        let mut state = QueueState::default();
        merge_issues(&mut state, &[1, 2, 3]);
        let mut first_run = Vec::new();
        let crashed = catch_unwind(AssertUnwindSafe(|| {
            let _ = run_sequential(&mut state, &path, 10, |number| {
                first_run.push(number);
                if number == 2 {
                    panic!("simulated crash");
                }
                O::Completed
            });
        }));
        assert!(crashed.is_err());
        assert_eq!(first_run, vec![1, 2]);
        let mut resumed = load_state(&path).unwrap();
        assert_eq!(
            statuses(&resumed),
            vec![S::Completed, S::Pending, S::Pending]
        );
        let mut resumed_run = Vec::new();
        let summary = run_sequential(&mut resumed, &path, 10, |number| {
            resumed_run.push(number);
            O::Completed
        })
        .unwrap();
        assert_eq!(
            (resumed_run.as_slice(), summary.completed),
            (&[2, 3][..], 2)
        );
        assert_eq!(statuses(&load_state(&path).unwrap()), vec![S::Completed; 3]);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
    #[test]
    fn quota_exhaustion_pauses_queue_and_records_reset() {
        let path = temp_state_path("quota");
        let mut state = QueueState::default();
        merge_issues(&mut state, &[1, 2, 3]);
        let mut seen = Vec::new();
        let reset_at = Some("2026-12-22T00:00:00Z".to_string());
        let summary = run_sequential(&mut state, &path, 10, |number| {
            seen.push(number);
            if number == 1 {
                O::Completed
            } else {
                O::QuotaPaused {
                    reset_at: reset_at.clone(),
                }
            }
        })
        .unwrap();
        assert_eq!(
            (seen.as_slice(), summary.attempted, summary.completed),
            (&[1, 2][..], 2, 1)
        );
        assert!(summary.quota_paused);
        assert_eq!(summary.reset_at, reset_at);
        let persisted = load_state(&path).unwrap();
        assert_eq!(persisted.reset_at, reset_at);
        assert_eq!(
            statuses(&persisted),
            vec![S::Completed, S::QuotaPaused, S::Pending]
        );
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
    #[test]
    fn max_issues_caps_attempts_and_persists_remaining_pending() {
        let path = temp_state_path("max");
        let mut state = QueueState::default();
        merge_issues(&mut state, &[1, 2, 3, 4]);
        let mut seen = Vec::new();
        let summary = run_sequential(&mut state, &path, 2, |number| {
            seen.push(number);
            O::Completed
        })
        .unwrap();
        assert_eq!((seen.as_slice(), summary.attempted), (&[1, 2][..], 2));
        assert!(summary.reached_max_issues);
        assert_eq!(
            statuses(&load_state(&path).unwrap()),
            vec![S::Completed, S::Completed, S::Pending, S::Pending]
        );
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
