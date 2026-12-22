use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = env::temp_dir().join(format!(
        "tacet_triggers_it_{label}_{}_{ts}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn run_triggers(dir: &Path, args: &[&str], env_overrides: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet"));
    command
        .args(args)
        .current_dir(dir)
        .env("NO_PROXY", "*")
        .env_remove("TACET_API_KEY")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("TACET_GITHUB_REPO");
    for (key, value) in env_overrides {
        command.env(key, value);
    }
    command.output().unwrap()
}

fn write_fake_gh(dir: &Path, body: &str) -> (PathBuf, PathBuf) {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let path = bin.join("gh");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    (bin, path)
}

fn path_with_bin(bin: &Path) -> String {
    format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default())
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn triggers_help_lists_subcommands_and_options_without_writing() {
    let dir = unique_dir("help");
    let help = run_triggers(&dir, &["triggers", "--help"], &[]);
    assert!(help.status.success());
    let text = stdout(&help);
    assert!(text.contains("tacet triggers"), "stdout: {text}");
    assert!(text.contains("status [--json]"), "stdout: {text}");
    assert!(
        text.contains("poll [--repo <owner/repo>]"),
        "stdout: {text}"
    );
    assert!(text.contains("--snapshot <path>"), "stdout: {text}");
    assert!(
        text.contains(".tacet/triggers-state.json"),
        "stdout: {text}"
    );
    assert!(text.contains(".tacet/triggers.json"), "stdout: {text}");
    assert!(!dir.join(".tacet").exists());

    let poll_help = run_triggers(&dir, &["triggers", "poll", "--help"], &[]);
    assert!(poll_help.status.success());
    assert!(stdout(&poll_help).contains("--snapshot <path>"));

    let invalid = run_triggers(&dir, &["triggers", "bogus"], &[]);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(stderr(&invalid).contains("unknown triggers subcommand"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn snapshot_poll_carries_rules_persists_and_dedups_across_runs() {
    let dir = unique_dir("snapshot_full");
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[
  {"kind":"issue_ready","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":3,"session_id":"session-dev"},
  {"kind":"pr_comment","agent":"reviewer-agent","role":"reviewer","allowed_action":"comment","max_retries":0,"max_dispatches":2,"session_id":"session-review"},
  {"kind":"ci_failed","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":1,"max_dispatches":3}
]
"#,
    );
    write_file(
        &dir,
        "snapshot.json",
        r#"{"repo":"example/repo","ready_issues":[42],"pr_comments":[[7,100],[7,101]],"ci_failures":[[8,"sha-red"]]}
"#,
    );
    let first = run_triggers(
        &dir,
        &["triggers", "poll", "--snapshot", "snapshot.json", "--json"],
        &[],
    );
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    let report: Value = serde_json::from_str(&stdout(&first)).unwrap();
    assert_eq!(report["status"], "success");
    assert_eq!(report["source"], "snapshot");
    assert_eq!(report["repo"], "example/repo");
    assert_eq!(report["events"], 4);
    assert_eq!(report["enqueued"], 4);
    assert_eq!(report["duplicate"], 0);
    assert_eq!(report["queue_len"], 4);

    let state_path = dir.join(".tacet/triggers-state.json");
    let state_raw = fs::read_to_string(&state_path).unwrap();
    let state: Value = serde_json::from_str(&state_raw).unwrap();
    assert_eq!(state["queue"].as_array().unwrap().len(), 4);
    assert_eq!(state["queue"][0]["kind"], "issue_ready");
    assert_eq!(state["queue"][0]["target"], 42);
    assert_eq!(state["queue"][0]["session_id"], "session-dev");
    let reviewer = state["queue"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["kind"] == "pr_comment")
        .unwrap();
    assert_eq!(reviewer["agent"], "reviewer-agent");
    assert_eq!(reviewer["allowed_action"], "comment");
    assert_eq!(reviewer["session_id"], "session-review");
    assert_eq!(state["retries"]["ci_retry:example/repo:8"], 1);
    assert_eq!(state["audit"].as_array().unwrap().len(), 4);

    let second = run_triggers(
        &dir,
        &["triggers", "poll", "--snapshot", "snapshot.json", "--json"],
        &[],
    );
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    let report: Value = serde_json::from_str(&stdout(&second)).unwrap();
    assert_eq!(report["events"], 4);
    assert_eq!(report["enqueued"], 0);
    assert_eq!(report["duplicate"], 4);
    assert_eq!(report["queue_len"], 4);
    let persisted: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(persisted["queue"].as_array().unwrap().len(), 4);
    assert_eq!(persisted["audit"].as_array().unwrap().len(), 8);

    let before_status = fs::read(&state_path).unwrap();
    let status_json = run_triggers(&dir, &["triggers", "status", "--json"], &[]);
    assert!(
        status_json.status.success(),
        "stderr: {}",
        stderr(&status_json)
    );
    let status: Value = serde_json::from_str(&stdout(&status_json)).unwrap();
    assert_eq!(status["schema_version"], 1);
    assert_eq!(status["queue_len"], 4);
    assert_eq!(status["seen_count"], 4);
    assert_eq!(status["queue"].as_array().unwrap().len(), 4);
    assert_eq!(status["audit_len"], 8);
    assert_eq!(status["retries"]["ci_retry:example/repo:8"], 1);

    let status_text = run_triggers(&dir, &["triggers", "status"], &[]);
    assert!(status_text.status.success());
    let text = stdout(&status_text);
    assert!(
        text.contains("Triggers state (.tacet/triggers-state.json)"),
        "stdout: {text}"
    );
    assert!(text.contains("Queue: 4/16"), "stdout: {text}");
    assert!(text.contains("Queued triggers:"), "stdout: {text}");
    assert!(text.contains("session-review"), "stdout: {text}");
    assert!(text.contains("Audit tail (8 of 8):"), "stdout: {text}");
    assert_eq!(fs::read(&state_path).unwrap(), before_status);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn snapshot_budgets_survive_reopen_and_failures_leave_state_untouched() {
    let dir = unique_dir("atomic");
    let rules = r#"[
  {"kind":"pr_comment","agent":"reviewer-agent","role":"reviewer","allowed_action":"comment","max_retries":0,"max_dispatches":1,"session_id":"session-budget"},
  {"kind":"ci_failed","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":2}
]
"#;
    write_file(&dir, ".tacet/triggers.json", rules);
    write_file(
        &dir,
        "snapshot1.json",
        r#"{"repo":"example/repo","pr_comments":[[5,1]]}"#,
    );
    let first = run_triggers(
        &dir,
        &["triggers", "poll", "--snapshot", "snapshot1.json", "--json"],
        &[],
    );
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    let report: Value = serde_json::from_str(&stdout(&first)).unwrap();
    assert_eq!(
        (report["enqueued"].as_u64(), report["queue_len"].as_u64()),
        (Some(1), Some(1))
    );

    write_file(
        &dir,
        "snapshot2.json",
        r#"{"repo":"example/repo","pr_comments":[[5,2]],"ci_failures":[[6,"sha-1"]]}"#,
    );
    let second = run_triggers(
        &dir,
        &["triggers", "poll", "--snapshot", "snapshot2.json", "--json"],
        &[],
    );
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    let report: Value = serde_json::from_str(&stdout(&second)).unwrap();
    assert_eq!(report["enqueued"], 0);
    assert_eq!(report["trigger_budget_exhausted"], 1);
    assert_eq!(report["retry_budget_exhausted"], 1);
    assert_eq!(report["queue_len"], 1);
    let state_path = dir.join(".tacet/triggers-state.json");
    let state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert!(state["dispatches"]
        .as_object()
        .unwrap()
        .iter()
        .any(|(key, value)| key.ends_with(":example/repo:5") && value == 1));
    assert!(state["queue"][0]["session_id"] == "session-budget");

    let saved_state = fs::read(&state_path).unwrap();
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"{"rules":[{"kind":"issue_ready","agent":"a","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":1,"unknown":true}]}"#,
    );
    let bad_rules = run_triggers(
        &dir,
        &["triggers", "poll", "--snapshot", "snapshot1.json", "--json"],
        &[],
    );
    assert_eq!(bad_rules.status.code(), Some(1));
    assert!(
        stderr(&bad_rules).contains("invalid trigger rules"),
        "stderr: {}",
        stderr(&bad_rules)
    );
    assert_eq!(fs::read(&state_path).unwrap(), saved_state);
    fs::remove_file(dir.join(".tacet/triggers.json")).unwrap();

    write_file(&dir, "bad-snapshot.json", "{ broken");
    let bad_snapshot = run_triggers(
        &dir,
        &[
            "triggers",
            "poll",
            "--snapshot",
            "bad-snapshot.json",
            "--json",
        ],
        &[],
    );
    assert_eq!(bad_snapshot.status.code(), Some(1));
    assert!(stderr(&bad_snapshot).contains("invalid snapshot"));
    assert_eq!(fs::read(&state_path).unwrap(), saved_state);

    let (bin, _) = write_fake_gh(&dir, "echo \"boom failure\" >&2\nexit 1");
    let path = path_with_bin(&bin);
    let gh_failure = run_triggers(
        &dir,
        &["triggers", "poll", "--repo", "example/repo", "--json"],
        &[("PATH", &path)],
    );
    assert_eq!(gh_failure.status.code(), Some(1));
    let err = stderr(&gh_failure);
    assert!(err.contains("gh issue list failed"), "stderr: {err}");
    assert!(err.contains("boom failure"), "stderr: {err}");
    assert_eq!(fs::read(&state_path).unwrap(), saved_state);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn poll_fetches_ready_issues_pr_comments_and_ci_failures_via_gh() {
    let dir = unique_dir("gh_poll");
    let body = r#"printf '%s\n' "$*" >> "$GH_LOG"
if [ "$1" = "issue" ] && [ "$2" = "list" ]; then
  printf '%s\n' '[{"number":42},{"number":40}]'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "list" ]; then
  printf '%s\n' '[{"number":7,"headRefOid":"sha-red","comments":[{"id":"IC_test_1","url":"https://github.com/example/repo/pull/7#issuecomment-555"},{"databaseId":556}],"statusCheckRollup":[{"__typename":"CheckRun","conclusion":"FAILURE"},{"state":"SUCCESS"}]},{"number":8,"headRefOid":"sha-green","comments":[],"statusCheckRollup":[{"conclusion":"SUCCESS"}]}]'
  exit 0
fi
if [ "$1" = "repo" ] && [ "$2" = "view" ]; then
  printf '%s\n' '{"nameWithOwner":"example/repo"}'
  exit 0
fi
exit 1"#;
    let (bin, _) = write_fake_gh(&dir, body);
    let path = path_with_bin(&bin);
    let log = dir.join("gh.log");
    let log_str = log.display().to_string();
    let first = run_triggers(
        &dir,
        &["triggers", "poll", "--repo", "example/repo", "--json"],
        &[("PATH", &path), ("GH_LOG", &log_str)],
    );
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    let report: Value = serde_json::from_str(&stdout(&first)).unwrap();
    assert_eq!(report["source"], "gh");
    assert_eq!(report["repo"], "example/repo");
    assert_eq!(report["events"], 5);
    assert_eq!(report["enqueued"], 5);
    assert_eq!(report["queue_len"], 5);
    let state: Value =
        serde_json::from_str(&fs::read_to_string(dir.join(".tacet/triggers-state.json")).unwrap())
            .unwrap();
    let targets: Vec<u64> = state["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["target"].as_u64().unwrap())
        .collect();
    assert_eq!(targets, vec![40, 42, 7, 7, 7]);
    let kinds: Vec<&str> = state["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "issue_ready",
            "issue_ready",
            "pr_comment",
            "pr_comment",
            "ci_failed"
        ]
    );
    let calls = fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains("issue list --state open --label ready"),
        "calls: {calls}"
    );
    assert!(calls.contains("pr list --state open"), "calls: {calls}");
    assert!(calls.contains("-R example/repo"), "calls: {calls}");

    let second = run_triggers(
        &dir,
        &["triggers", "poll", "--json"],
        &[("PATH", &path), ("GH_LOG", &log_str)],
    );
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    let report: Value = serde_json::from_str(&stdout(&second)).unwrap();
    assert_eq!(report["events"], 5);
    assert_eq!(report["enqueued"], 0);
    assert_eq!(report["duplicate"], 5);
    let calls = fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains("repo view --json nameWithOwner"),
        "calls: {calls}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn poll_output_and_state_never_contain_secrets() {
    let dir = unique_dir("secrets");
    let secret = "synthetic-secret-token-never-print-987654321";
    let script = r#"if [ "$1" = "issue" ] && [ "$2" = "list" ]; then
  printf '%s\n' '[{"number":1,"title":"__SECRET__","body":"__SECRET__"}]'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "list" ]; then
  printf '%s\n' '[{"number":2,"headRefOid":"sha-1","comments":[{"id":123,"body":"__SECRET__"}],"statusCheckRollup":[]}]'
  exit 0
fi
exit 1"#
        .replace("__SECRET__", secret);
    let (bin, _) = write_fake_gh(&dir, &script);
    let path = path_with_bin(&bin);
    let overrides = [
        ("PATH", path.as_str()),
        ("TACET_API_KEY", secret),
        ("GH_TOKEN", secret),
        ("GITHUB_TOKEN", secret),
    ];
    let poll = run_triggers(
        &dir,
        &["triggers", "poll", "--repo", "example/repo", "--json"],
        &overrides,
    );
    assert!(poll.status.success(), "stderr: {}", stderr(&poll));
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&poll)).unwrap()["queue_len"],
        2
    );
    let status = run_triggers(&dir, &["triggers", "status", "--json"], &overrides);
    assert!(status.status.success());
    let saved = fs::read_to_string(dir.join(".tacet/triggers-state.json")).unwrap();
    for output in [stdout(&poll), stderr(&poll), stdout(&status), saved] {
        assert!(!output.contains(secret), "secret leaked: {output}");
    }

    let (fail_bin, _) = write_fake_gh(&dir, "echo \"$GH_TOKEN\" >&2\nexit 1");
    let fail_path = path_with_bin(&fail_bin);
    let failed = run_triggers(
        &dir,
        &["triggers", "poll", "--repo", "example/repo", "--json"],
        &[
            ("PATH", fail_path.as_str()),
            ("GH_TOKEN", secret),
            ("GITHUB_TOKEN", secret),
        ],
    );
    assert_eq!(failed.status.code(), Some(1));
    let err = stderr(&failed);
    assert!(!err.contains(secret), "secret leaked in error: {err}");
    assert!(err.contains("[redacted]"), "stderr: {err}");
    assert!(!stdout(&failed).contains(secret));
    let _ = fs::remove_dir_all(&dir);
}
