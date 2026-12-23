use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

fn write_fake_exe(dir: &Path, name: &str, body: &str) -> PathBuf {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let path = bin.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn write_fake_gh(dir: &Path, body: &str) -> (PathBuf, PathBuf) {
    let path = write_fake_exe(dir, "gh", body);
    (path.parent().unwrap().to_path_buf(), path)
}

fn path_with_bin(bin: &Path) -> String {
    format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default())
}

fn poll_snapshot(dir: &Path, body: &str) -> Value {
    write_file(dir, "snapshot.json", body);
    let poll = run_triggers(
        dir,
        &["triggers", "poll", "--snapshot", "snapshot.json", "--json"],
        &[],
    );
    assert!(poll.status.success(), "stderr: {}", stderr(&poll));
    serde_json::from_str(&stdout(&poll)).unwrap()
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
        text.contains("tacet triggers run [--max <N>] [--json] [--dry-run]"),
        "stdout: {text}"
    );
    let run_help = run_triggers(&dir, &["triggers", "run", "--help"], &[]);
    assert!(run_help.status.success());
    assert!(stdout(&run_help).contains("tacet triggers run [--max <N>]"));
    assert!(stdout(&run_help).contains("--dry-run"));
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
    assert!(
        text.contains("Run queued triggers: tacet triggers run"),
        "stdout: {text}"
    );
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

#[test]
fn issue_ready_launches_task_records_pr_url_and_reports_json_and_text() {
    let dir = unique_dir("run_issue");
    let rules = r#"[
  {"kind":"issue_ready","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":4}
]
"#;
    write_file(&dir, ".tacet/triggers.json", rules);
    let log = dir.join("tacet.log");
    let log_str = log.display().to_string();
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf '%s\n' '{"schema_version":1,"status":"success","pr":{"url":"https://github.com/example/repo/pull/42"}}'
exit 0"#,
    );
    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","ready_issues":[42]}"#);
    assert_eq!(poll["enqueued"], 1);
    let path = path_with_bin(&dir.join("bin"));
    let overrides = [("PATH", path.as_str()), ("TACET_LOG", log_str.as_str())];
    let run = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let report: Value = serde_json::from_str(&stdout(&run)).unwrap();
    assert_eq!(report["status"], "success");
    assert_eq!(report["attempted"], 1);
    assert_eq!(report["started"], 1);
    assert_eq!(report["succeeded"], 1);
    assert_eq!(report["queue_len"], 0);
    assert_eq!(
        report["results"][0]["pr_url"],
        "https://github.com/example/repo/pull/42"
    );
    assert_eq!(report["results"][0]["outcome"], "succeeded");
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        vec!["task #42 --pr --json"]
    );
    let state: Value =
        serde_json::from_str(&fs::read_to_string(dir.join(".tacet/triggers-state.json")).unwrap())
            .unwrap();
    assert_eq!(state["queue"].as_array().unwrap().len(), 0);
    let outcomes: Vec<&str> = state["audit"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["outcome"].as_str().unwrap())
        .collect();
    assert!(outcomes.contains(&"started") && outcomes.contains(&"succeeded"));

    let again = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(again.status.success(), "stderr: {}", stderr(&again));
    let report: Value = serde_json::from_str(&stdout(&again)).unwrap();
    assert_eq!(report["attempted"], 0);
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);

    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","ready_issues":[43]}"#);
    assert_eq!(poll["enqueued"], 1);
    let text = run_triggers(&dir, &["triggers", "run"], &overrides);
    assert!(text.status.success(), "stderr: {}", stderr(&text));
    let output = stdout(&text);
    assert!(output.contains("Triggers run (max 5"), "stdout: {output}");
    assert!(output.contains("succeeded: 1"), "stdout: {output}");
    assert!(
        output.contains("https://github.com/example/repo/pull/42"),
        "stdout: {output}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn policy_denial_and_dry_run_execute_nothing_and_keep_state() {
    let dir = unique_dir("run_policy");
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[{"kind":"issue_ready","agent":"dev-agent","role":"dev","allowed_action":"read_only","max_retries":0,"max_dispatches":2}]"#,
    );
    let log = dir.join("tacet.log");
    let log_str = log.display().to_string();
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf '%s\n' '{"status":"success","pr":{"url":"https://github.com/example/repo/pull/1"}}'
exit 0"#,
    );
    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","ready_issues":[42]}"#);
    assert_eq!(poll["enqueued"], 1);
    let state_path = dir.join(".tacet/triggers-state.json");
    let before = fs::read(&state_path).unwrap();
    let path = path_with_bin(&dir.join("bin"));
    let overrides = [("PATH", path.as_str()), ("TACET_LOG", log_str.as_str())];

    let dry = run_triggers(
        &dir,
        &["triggers", "run", "--dry-run", "--json", "--max", "1"],
        &overrides,
    );
    assert!(dry.status.success(), "stderr: {}", stderr(&dry));
    let report: Value = serde_json::from_str(&stdout(&dry)).unwrap();
    assert_eq!(report["status"], "dry_run");
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["planned"], 1);
    assert_eq!(report["attempted"], 0);
    assert_eq!(report["queue_len"], 1);
    assert_eq!(report["results"][0]["outcome"], "planned");
    assert_eq!(fs::read(&state_path).unwrap(), before);
    assert!(!log.exists());

    let denied = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(denied.status.success(), "stderr: {}", stderr(&denied));
    let report: Value = serde_json::from_str(&stdout(&denied)).unwrap();
    assert_eq!(report["attempted"], 1);
    assert_eq!(report["policy_denied"], 1);
    assert_eq!(report["started"], 0);
    assert_eq!(report["queue_len"], 0);
    assert_eq!(report["results"][0]["outcome"], "policy_denied");
    assert!(!log.exists(), "policy denial must execute nothing");
    let state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(
        state["audit"].as_array().unwrap().last().unwrap()["outcome"],
        "policy_denied"
    );
    let invalid = run_triggers(&dir, &["triggers", "run", "--max", "0"], &overrides);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(stderr(&invalid).contains("invalid --max"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ci_failed_caps_retries_and_pauses_on_quota_without_discarding_queue() {
    let dir = unique_dir("run_ci");
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[{"kind":"ci_failed","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":2,"max_dispatches":2}]"#,
    );
    let log = dir.join("tacet.log");
    let log_str = log.display().to_string();
    let quota_body = r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf '%s\n' '{"status":"quota_exhausted","error_code":"quota_exhausted","reset_at":"2026-12-22T00:00:00Z","error":"usage limit reached"}'
exit 1"#;
    write_fake_exe(&dir, "tacet", quota_body);
    let first = poll_snapshot(
        &dir,
        r#"{"repo":"example/repo","ci_failures":[[9,"sha-1"]]}"#,
    );
    assert_eq!(first["enqueued"], 1);
    let second = poll_snapshot(
        &dir,
        r#"{"repo":"example/repo","ci_failures":[[9,"sha-2"]]}"#,
    );
    assert_eq!(second["enqueued"], 1);
    let path = path_with_bin(&dir.join("bin"));
    let overrides = [("PATH", path.as_str()), ("TACET_LOG", log_str.as_str())];
    let paused = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(paused.status.success(), "stderr: {}", stderr(&paused));
    let report: Value = serde_json::from_str(&stdout(&paused)).unwrap();
    assert_eq!(report["attempted"], 1);
    assert_eq!(report["quota_paused"], 1);
    assert_eq!(report["queue_len"], 1);
    assert_eq!(report["results"][0]["outcome"], "quota_paused");
    assert_eq!(report["results"][0]["error_code"], "quota_exhausted");
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().count(),
        1,
        "quota pause must not drain remaining triggers"
    );
    let state: Value =
        serde_json::from_str(&fs::read_to_string(dir.join(".tacet/triggers-state.json")).unwrap())
            .unwrap();
    assert_eq!(state["queue"].as_array().unwrap().len(), 1);
    assert_eq!(state["queue"][0]["target"], 9);
    let outcomes: Vec<&str> = state["audit"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["outcome"].as_str().unwrap())
        .collect();
    assert!(outcomes.contains(&"started") && outcomes.contains(&"quota_paused"));

    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf '%s\n' '{"status":"success","pr":{"url":"https://github.com/example/repo/pull/9"}}'
exit 0"#,
    );
    let resumed = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(resumed.status.success(), "stderr: {}", stderr(&resumed));
    let report: Value = serde_json::from_str(&stdout(&resumed)).unwrap();
    assert_eq!(report["succeeded"], 1);
    assert_eq!(report["queue_len"], 0);
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(calls.lines().count(), 2);
    assert!(calls
        .lines()
        .all(|line| line.contains("task --pr --json") && line.contains("PR #9")));

    let capped = poll_snapshot(
        &dir,
        r#"{"repo":"example/repo","ci_failures":[[9,"sha-3"]]}"#,
    );
    assert_eq!(capped["enqueued"], 0);
    assert_eq!(capped["retry_budget_exhausted"], 1);
    let after_cap = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(after_cap.status.success(), "stderr: {}", stderr(&after_cap));
    let report: Value = serde_json::from_str(&stdout(&after_cap)).unwrap();
    assert_eq!(report["attempted"], 0);
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pr_comment_posts_reply_only_when_policy_allows_and_read_only_never_posts() {
    let dir = unique_dir("run_comment");
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[{"kind":"pr_comment","agent":"reviewer-agent","role":"reviewer","allowed_action":"comment","max_retries":0,"max_dispatches":2}]"#,
    );
    let tacet_log = dir.join("tacet.log");
    let gh_log = dir.join("gh.log");
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf 'tacet > Thanks for the review!\n'
exit 0"#,
    );
    write_fake_exe(
        &dir,
        "gh",
        r#"printf '%s\n' "$*" >> "$GH_LOG"
if [ "$1" = "api" ]; then
  printf '%s\n' '{"body":"Please fix the typo"}'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "comment" ]; then
  printf '%s\n' 'https://github.com/example/repo/pull/7#issuecomment-99'
  exit 0
fi
exit 1"#,
    );
    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","pr_comments":[[7,555]]}"#);
    assert_eq!(poll["enqueued"], 1);
    let path = path_with_bin(&dir.join("bin"));
    let tacet_log_arg = tacet_log.display().to_string();
    let gh_log_arg = gh_log.display().to_string();
    let overrides = [
        ("PATH", path.as_str()),
        ("TACET_LOG", tacet_log_arg.as_str()),
        ("GH_LOG", gh_log_arg.as_str()),
    ];
    let run = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let report: Value = serde_json::from_str(&stdout(&run)).unwrap();
    assert_eq!(report["succeeded"], 1);
    assert_eq!(report["queue_len"], 0);
    let tacet_calls = fs::read_to_string(&tacet_log).unwrap();
    assert!(tacet_calls.starts_with("ask "), "calls: {tacet_calls}");
    assert!(tacet_calls.contains("TACET_UNTRUSTED_GITHUB_COMMENT"));
    assert!(tacet_calls.contains("Please fix the typo"));
    let gh_calls = fs::read_to_string(&gh_log).unwrap();
    assert!(
        gh_calls.contains("api --method GET repos/example/repo/issues/comments/555"),
        "gh calls: {gh_calls}"
    );
    assert!(
        gh_calls.contains("pr comment 7 --repo example/repo --body Thanks for the review!"),
        "gh calls: {gh_calls}"
    );
    let state_raw = fs::read_to_string(dir.join(".tacet/triggers-state.json")).unwrap();
    assert!(!state_raw.contains("Please fix the typo"));
    assert!(!state_raw.contains("Thanks for the review"));

    let ro_dir = unique_dir("run_comment_ro");
    write_file(
        &ro_dir,
        ".tacet/triggers.json",
        r#"[{"kind":"pr_comment","agent":"observer","role":"ops","allowed_action":"read_only","max_retries":0,"max_dispatches":2}]"#,
    );
    let ro_tacet_log = ro_dir.join("tacet.log");
    let ro_gh_log = ro_dir.join("gh.log");
    write_fake_exe(
        &ro_dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf 'tacet > should not be called\n'
exit 0"#,
    );
    write_fake_exe(
        &ro_dir,
        "gh",
        r#"printf '%s\n' "$*" >> "$GH_LOG"
exit 1"#,
    );
    let poll = poll_snapshot(
        &ro_dir,
        r#"{"repo":"example/repo","pr_comments":[[7,555]]}"#,
    );
    assert_eq!(poll["enqueued"], 1);
    let ro_path = path_with_bin(&ro_dir.join("bin"));
    let ro_tacet_arg = ro_tacet_log.display().to_string();
    let ro_gh_arg = ro_gh_log.display().to_string();
    let ro_overrides = [
        ("PATH", ro_path.as_str()),
        ("TACET_LOG", ro_tacet_arg.as_str()),
        ("GH_LOG", ro_gh_arg.as_str()),
    ];
    let ro_run = run_triggers(&ro_dir, &["triggers", "run", "--json"], &ro_overrides);
    assert!(ro_run.status.success(), "stderr: {}", stderr(&ro_run));
    let report: Value = serde_json::from_str(&stdout(&ro_run)).unwrap();
    assert_eq!(report["succeeded"], 1);
    assert_eq!(report["queue_len"], 0);
    assert!(report["results"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("read_only"));
    assert!(!ro_tacet_log.exists(), "read_only must not invoke agent");
    assert!(
        !ro_gh_log.exists(),
        "read_only must not post or fetch comments"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&ro_dir);
}

#[test]
fn failed_trigger_does_not_discard_queue_and_state_persists_across_reopen() {
    let dir = unique_dir("run_fail_queue");
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[{"kind":"issue_ready","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":4}]"#,
    );
    let log = dir.join("tacet.log");
    let log_str = log.display().to_string();
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
if [ "$2" = '#41' ]; then
  printf '%s\n' '{"status":"failed","error_code":"preflight_failed","error":"missing provider"}'
  exit 1
fi
printf '%s\n' '{"status":"success","pr":{"url":"https://github.com/example/repo/pull/99"}}'
exit 0"#,
    );
    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","ready_issues":[41,42]}"#);
    assert_eq!(poll["enqueued"], 2);
    let path = path_with_bin(&dir.join("bin"));
    let overrides = [("PATH", path.as_str()), ("TACET_LOG", log_str.as_str())];
    let first = run_triggers(
        &dir,
        &["triggers", "run", "--max", "1", "--json"],
        &overrides,
    );
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    let report: Value = serde_json::from_str(&stdout(&first)).unwrap();
    assert_eq!(report["attempted"], 1);
    assert_eq!(report["failed"], 1);
    assert_eq!(report["queue_len"], 1);
    assert_eq!(report["results"][0]["outcome"], "failed");
    assert_eq!(report["results"][0]["error_code"], "preflight_failed");

    let status = run_triggers(&dir, &["triggers", "status", "--json"], &[]);
    assert!(status.status.success());
    let state: Value = serde_json::from_str(&stdout(&status)).unwrap();
    assert_eq!(state["queue_len"], 1);
    assert_eq!(state["queue"][0]["target"], 42);
    let outcomes: Vec<&str> = state["audit"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["outcome"].as_str().unwrap())
        .collect();
    assert_eq!(outcomes, vec!["enqueued", "enqueued", "started", "failed"]);

    let second = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    let report: Value = serde_json::from_str(&stdout(&second)).unwrap();
    assert_eq!(report["attempted"], 1);
    assert_eq!(report["succeeded"], 1);
    assert_eq!(report["queue_len"], 0);
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(calls.lines().count(), 2);
    assert_eq!(calls.lines().next().unwrap(), "task #41 --pr --json");
    assert_eq!(calls.lines().nth(1).unwrap(), "task #42 --pr --json");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_rejects_malformed_queue_and_rules_without_corrupting_state() {
    let dir = unique_dir("run_malformed");
    let state_path = dir.join(".tacet/triggers-state.json");
    write_file(
        &dir,
        ".tacet/triggers-state.json",
        r#"{"queue":[{"dedup_key":"issue_ready:example/repo:42","kind":"issue_ready","repo":"example/repo","target":0,"agent":"dev-agent","role":"dev","allowed_action":"open_pr"}]}"#,
    );
    let before = fs::read(&state_path).unwrap();
    let malformed = run_triggers(&dir, &["triggers", "run", "--json"], &[]);
    assert_eq!(malformed.status.code(), Some(1));
    assert!(
        stderr(&malformed).contains("invalid trigger queue"),
        "stderr: {}",
        stderr(&malformed)
    );
    assert_eq!(fs::read(&state_path).unwrap(), before);

    let dir2 = unique_dir("run_bad_rules");
    write_file(
        &dir2,
        ".tacet/triggers.json",
        r#"[{"kind":"issue_ready","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":2}]"#,
    );
    let poll = poll_snapshot(&dir2, r#"{"repo":"example/repo","ready_issues":[42]}"#);
    assert_eq!(poll["enqueued"], 1);
    let state2 = dir2.join(".tacet/triggers-state.json");
    let before2 = fs::read(&state2).unwrap();
    write_file(&dir2, ".tacet/triggers.json", "{ broken");
    let bad_rules = run_triggers(&dir2, &["triggers", "run", "--json"], &[]);
    assert_eq!(bad_rules.status.code(), Some(1));
    assert!(
        stderr(&bad_rules).contains("invalid trigger rules"),
        "stderr: {}",
        stderr(&bad_rules)
    );
    assert_eq!(fs::read(&state2).unwrap(), before2);
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir2);
}

#[test]
fn run_timeout_kills_child_process_group_and_keeps_remaining_queue() {
    let dir = unique_dir("run_timeout");
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[{"kind":"issue_ready","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":4}]"#,
    );
    let log = dir.join("tacet.log");
    let child_pid = dir.join("child.pid");
    let survived = dir.join("survived.marker");
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
( sleep 2; echo survived > "$SURVIVED_FILE" ) &
printf '%s\n' "$!" > "$CHILD_PID_FILE"
wait"#,
    );
    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","ready_issues":[41,42]}"#);
    assert_eq!(poll["enqueued"], 2);
    let path = path_with_bin(&dir.join("bin"));
    let log_arg = log.display().to_string();
    let child_pid_arg = child_pid.display().to_string();
    let survived_arg = survived.display().to_string();
    let overrides = [
        ("PATH", path.as_str()),
        ("TACET_LOG", log_arg.as_str()),
        ("CHILD_PID_FILE", child_pid_arg.as_str()),
        ("SURVIVED_FILE", survived_arg.as_str()),
        ("TACET_TRIGGERS_TASK_TIMEOUT_SECS", "1"),
    ];
    let run = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let report: Value = serde_json::from_str(&stdout(&run)).unwrap();
    assert_eq!(report["attempted"], 1);
    assert_eq!(report["failed"], 1);
    assert_eq!(report["queue_len"], 1);
    assert_eq!(report["results"][0]["outcome"], "failed");
    assert_eq!(report["results"][0]["error_code"], "timeout");
    assert!(report["results"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("timed out"));
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
    let state: Value =
        serde_json::from_str(&fs::read_to_string(dir.join(".tacet/triggers-state.json")).unwrap())
            .unwrap();
    assert_eq!(state["queue"].as_array().unwrap().len(), 1);
    assert_eq!(state["queue"][0]["target"], 42);
    assert!(child_pid.exists(), "child pid must be recorded");
    std::thread::sleep(Duration::from_millis(2600));
    assert!(
        !survived.exists(),
        "timed-out child process group must not survive"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_output_and_state_never_contain_secrets() {
    let dir = unique_dir("run_secrets_task");
    let secret = "synthetic-secret-token-never-print-987654321";
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[{"kind":"issue_ready","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":2}]"#,
    );
    write_fake_exe(
        &dir,
        "tacet",
        &format!(
            r#"printf '%s\n' '{{"status":"failed","error_code":"failed","error":"boom {secret}","pr":{{"url":"https://example.com/{secret}"}}}}'
exit 1"#
        ),
    );
    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","ready_issues":[42]}"#);
    assert_eq!(poll["enqueued"], 1);
    let path = path_with_bin(&dir.join("bin"));
    let overrides = [
        ("PATH", path.as_str()),
        ("TACET_API_KEY", secret),
        ("GH_TOKEN", secret),
        ("GITHUB_TOKEN", secret),
    ];
    let run = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let state_raw = fs::read_to_string(dir.join(".tacet/triggers-state.json")).unwrap();
    for output in [stdout(&run), stderr(&run), state_raw.clone()] {
        assert!(!output.contains(secret), "secret leaked: {output}");
    }
    assert!(state_raw.contains("[redacted]"), "state: {state_raw}");

    let dir2 = unique_dir("run_secrets_comment");
    write_file(
        &dir2,
        ".tacet/triggers.json",
        r#"[{"kind":"pr_comment","agent":"reviewer-agent","role":"reviewer","allowed_action":"comment","max_retries":0,"max_dispatches":2}]"#,
    );
    let gh_log = dir2.join("gh.log");
    let tacet_log = dir2.join("tacet.log");
    write_fake_exe(
        &dir2,
        "tacet",
        &format!(
            r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf 'tacet > reply with {secret}\n'
exit 0"#
        ),
    );
    write_fake_exe(
        &dir2,
        "gh",
        &format!(
            r#"printf '%s\n' "$*" >> "$GH_LOG"
if [ "$1" = "api" ]; then
  printf '%s\n' '{{"body":"comment with {secret}"}}'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "comment" ]; then
  printf '%s\n' 'https://github.com/example/repo/pull/7#issuecomment-99'
  exit 0
fi
exit 1"#
        ),
    );
    let poll = poll_snapshot(&dir2, r#"{"repo":"example/repo","pr_comments":[[7,555]]}"#);
    assert_eq!(poll["enqueued"], 1);
    let path2 = path_with_bin(&dir2.join("bin"));
    let tacet_log_arg2 = tacet_log.display().to_string();
    let gh_log_arg2 = gh_log.display().to_string();
    let overrides2 = [
        ("PATH", path2.as_str()),
        ("TACET_API_KEY", secret),
        ("GH_TOKEN", secret),
        ("GITHUB_TOKEN", secret),
        ("TACET_LOG", tacet_log_arg2.as_str()),
        ("GH_LOG", gh_log_arg2.as_str()),
    ];
    let run = run_triggers(&dir2, &["triggers", "run", "--json"], &overrides2);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let state_raw = fs::read_to_string(dir2.join(".tacet/triggers-state.json")).unwrap();
    let gh_calls = fs::read_to_string(&gh_log).unwrap();
    let tacet_calls = fs::read_to_string(&tacet_log).unwrap();
    for output in [
        stdout(&run),
        stderr(&run),
        state_raw,
        gh_calls.clone(),
        tacet_calls,
    ] {
        assert!(!output.contains(secret), "secret leaked: {output}");
    }
    assert!(
        gh_calls.contains("body reply with [redacted]"),
        "gh: {gh_calls}"
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir2);
}

#[test]
fn run_enforces_dispatch_budget_and_records_budget_exhausted() {
    let dir = unique_dir("run_budget");
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[{"kind":"issue_ready","agent":"dev-agent","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":1}]"#,
    );
    let log = dir.join("tacet.log");
    let log_str = log.display().to_string();
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf '%s\n' '{"status":"success","pr":{"url":"https://github.com/example/repo/pull/42"}}'
exit 0"#,
    );
    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","ready_issues":[42,43]}"#);
    assert_eq!(poll["enqueued"], 2);
    let state_path = dir.join(".tacet/triggers-state.json");
    let mut state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    state["dispatches"]["IssueReady:example/repo:42"] = Value::from(2);
    fs::write(&state_path, serde_json::to_string_pretty(&state).unwrap()).unwrap();
    let path = path_with_bin(&dir.join("bin"));
    let overrides = [("PATH", path.as_str()), ("TACET_LOG", log_str.as_str())];
    let run = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let report: Value = serde_json::from_str(&stdout(&run)).unwrap();
    assert_eq!(report["attempted"], 1);
    assert_eq!(report["budget_exhausted"], 1);
    assert_eq!(report["started"], 0);
    assert_eq!(report["queue_len"], 1);
    assert_eq!(report["results"][0]["outcome"], "budget_exhausted");
    assert!(!log.exists(), "budget exhaustion must execute nothing");
    let state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state["queue"].as_array().unwrap().len(), 1);
    assert_eq!(state["queue"][0]["target"], 43);
    assert_eq!(
        state["audit"].as_array().unwrap().last().unwrap()["outcome"],
        "budget_exhausted"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn trigger_rule_routes_through_agent_profile_and_session_with_report_and_dry_run() {
    let dir = unique_dir("route_profile");
    write_file(
        &dir,
        ".tacet/agents/deepseek-dev.json",
        r#"{"name":"deepseek-dev","role":"dev","driver":"opencode","model":"deepseek-v4","allowed_tools":["read_file","edit_file"]}"#,
    );
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[{"kind":"issue_ready","agent":"deepseek-dev","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":2,"session_id":"session-trigger"}]"#,
    );
    let log = dir.join("tacet.log");
    let log_str = log.display().to_string();
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf '%s\n' '{"status":"success","pr":{"url":"https://github.com/example/repo/pull/42"}}'
exit 0"#,
    );
    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","ready_issues":[42]}"#);
    assert_eq!(poll["enqueued"], 1);
    let state_path = dir.join(".tacet/triggers-state.json");
    let before = fs::read(&state_path).unwrap();
    let path = path_with_bin(&dir.join("bin"));
    let overrides = [("PATH", path.as_str()), ("TACET_LOG", log_str.as_str())];

    let dry = run_triggers(
        &dir,
        &["triggers", "run", "--dry-run", "--json"],
        &overrides,
    );
    assert!(dry.status.success(), "stderr: {}", stderr(&dry));
    let report: Value = serde_json::from_str(&stdout(&dry)).unwrap();
    assert_eq!(report["planned"], 1);
    assert_eq!(report["results"][0]["routing"], "profile");
    assert_eq!(report["results"][0]["profile"], "deepseek-dev");
    assert_eq!(report["results"][0]["driver"], "opencode");
    assert_eq!(report["results"][0]["model"], "deepseek-v4");
    assert_eq!(report["results"][0]["session_id"], "session-trigger");
    let detail = report["results"][0]["detail"].as_str().unwrap();
    assert!(detail.contains("route=profile"), "detail: {detail}");
    assert!(detail.contains("deepseek-dev"), "detail: {detail}");
    assert!(detail.contains("deepseek-v4"), "detail: {detail}");
    assert_eq!(fs::read(&state_path).unwrap(), before);
    assert!(!log.exists());

    let run = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let report: Value = serde_json::from_str(&stdout(&run)).unwrap();
    assert_eq!(report["succeeded"], 1);
    assert_eq!(report["results"][0]["routing"], "profile");
    assert_eq!(report["results"][0]["profile"], "deepseek-dev");
    assert_eq!(report["results"][0]["driver"], "opencode");
    assert_eq!(report["results"][0]["model"], "deepseek-v4");
    assert_eq!(report["results"][0]["session_id"], "session-trigger");
    assert_eq!(
        report["results"][0]["allowed_tools"],
        serde_json::json!(["read_file", "edit_file"])
    );
    let detail = report["results"][0]["detail"].as_str().unwrap();
    assert!(detail.contains("route=profile"), "detail: {detail}");
    assert!(
        detail.contains("session=session-trigger"),
        "detail: {detail}"
    );
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        vec!["task #42 --agent deepseek-dev --driver opencode --model deepseek-v4 --session-id session-trigger --pr --json"]
    );
    let state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    let started = state["audit"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["outcome"] == "started")
        .unwrap();
    let started_detail = started["detail"].as_str().unwrap();
    assert!(
        started_detail.contains("route=profile"),
        "detail: {started_detail}"
    );
    assert!(
        started_detail.contains("driver=opencode"),
        "detail: {started_detail}"
    );
    assert!(
        started_detail.contains("model=deepseek-v4"),
        "detail: {started_detail}"
    );
    assert!(
        started_detail.contains("session=session-trigger"),
        "detail: {started_detail}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unknown_agent_falls_back_to_legacy_default_with_audit_note() {
    let dir = unique_dir("route_legacy");
    write_file(
        &dir,
        ".tacet/agents/other.json",
        r#"{"name":"other","role":"dev","driver":"claude"}"#,
    );
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[{"kind":"issue_ready","agent":"legacy-agent","role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":2}]"#,
    );
    let log = dir.join("tacet.log");
    let log_str = log.display().to_string();
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf '%s\n' '{"status":"success"}'
exit 0"#,
    );
    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","ready_issues":[43]}"#);
    assert_eq!(poll["enqueued"], 1);
    let path = path_with_bin(&dir.join("bin"));
    let overrides = [("PATH", path.as_str()), ("TACET_LOG", log_str.as_str())];
    let dry = run_triggers(
        &dir,
        &["triggers", "run", "--dry-run", "--json"],
        &overrides,
    );
    assert!(dry.status.success(), "stderr: {}", stderr(&dry));
    let report: Value = serde_json::from_str(&stdout(&dry)).unwrap();
    assert_eq!(report["results"][0]["routing"], "legacy_default");
    assert!(report["results"][0]["profile"].is_null());
    let dry_detail = report["results"][0]["detail"].as_str().unwrap();
    assert!(
        dry_detail.contains("legacy_default"),
        "detail: {dry_detail}"
    );
    assert!(
        dry_detail.contains("legacy default routing"),
        "detail: {dry_detail}"
    );

    let run = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let report: Value = serde_json::from_str(&stdout(&run)).unwrap();
    assert_eq!(report["succeeded"], 1);
    assert_eq!(report["results"][0]["routing"], "legacy_default");
    assert!(report["results"][0]["profile"].is_null());
    assert!(report["results"][0]["driver"].is_null());
    let detail = report["results"][0]["detail"].as_str().unwrap();
    assert!(detail.contains("legacy_default"), "detail: {detail}");
    assert!(
        detail.contains("legacy default routing"),
        "detail: {detail}"
    );
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        vec!["task #43 --pr --json"]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn profile_routes_pr_comment_reply_with_driver_model_and_session() {
    let dir = unique_dir("route_comment_profile");
    write_file(
        &dir,
        ".tacet/agents/gemini-reviewer.json",
        r#"{"name":"gemini-reviewer","role":"reviewer","driver":"agy","model":"gemini-2.5-pro","allowed_tools":["read_file"]}"#,
    );
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"[{"kind":"pr_comment","agent":"gemini-reviewer","role":"reviewer","allowed_action":"comment","max_retries":0,"max_dispatches":2,"session_id":"session-review"}]"#,
    );
    let tacet_log = dir.join("tacet.log");
    let gh_log = dir.join("gh.log");
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf 'tacet > Thanks for the review!\n'
exit 0"#,
    );
    write_fake_exe(
        &dir,
        "gh",
        r#"printf '%s\n' "$*" >> "$GH_LOG"
if [ "$1" = "api" ]; then
  printf '%s\n' '{"body":"Please fix the typo"}'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "comment" ]; then
  printf '%s\n' 'https://github.com/example/repo/pull/7#issuecomment-99'
  exit 0
fi
exit 1"#,
    );
    let poll = poll_snapshot(&dir, r#"{"repo":"example/repo","pr_comments":[[7,555]]}"#);
    assert_eq!(poll["enqueued"], 1);
    let path = path_with_bin(&dir.join("bin"));
    let tacet_arg = tacet_log.display().to_string();
    let gh_arg = gh_log.display().to_string();
    let overrides = [
        ("PATH", path.as_str()),
        ("TACET_LOG", tacet_arg.as_str()),
        ("GH_LOG", gh_arg.as_str()),
    ];
    let run = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let report: Value = serde_json::from_str(&stdout(&run)).unwrap();
    assert_eq!(report["succeeded"], 1);
    assert_eq!(report["results"][0]["profile"], "gemini-reviewer");
    assert_eq!(report["results"][0]["driver"], "agy");
    assert_eq!(report["results"][0]["model"], "gemini-2.5-pro");
    let tacet_calls = fs::read_to_string(&tacet_log).unwrap();
    assert!(
        tacet_calls
            .starts_with("ask --agent gemini-reviewer --driver agy --model gemini-2.5-pro --session-id session-review "),
        "calls: {tacet_calls}"
    );
    assert!(tacet_calls.contains("TACET_UNTRUSTED_GITHUB_COMMENT"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn invalid_agent_and_session_fields_are_rejected_at_load_and_queue_validation() {
    let base = r#""role":"dev","allowed_action":"open_pr","max_retries":0,"max_dispatches":1"#;
    let bad_rules = [
        format!(r#"[{{"kind":"issue_ready","agent":"a/b",{base}}}]"#),
        format!(r#"[{{"kind":"issue_ready","agent":"../escape",{base}}}]"#),
        format!(r#"[{{"kind":"issue_ready","agent":"a\\b",{base}}}]"#),
        format!(r#"[{{"kind":"issue_ready","agent":"a","session_id":"../escape",{base}}}]"#),
        format!(r#"[{{"kind":"issue_ready","agent":"a","session_id":"s/t",{base}}}]"#),
        format!(r#"[{{"kind":"issue_ready","agent":"a","session_id":"s\u0007t",{base}}}]"#),
        format!(r#"[{{"kind":"issue_ready","agent":"a\u0001b",{base}}}]"#),
    ];
    for (index, rules) in bad_rules.iter().enumerate() {
        let dir = unique_dir(&format!("route_invalid_rules_{index}"));
        write_file(&dir, ".tacet/triggers.json", rules);
        write_file(
            &dir,
            "snapshot.json",
            r#"{"repo":"example/repo","ready_issues":[44]}"#,
        );
        let bad = run_triggers(
            &dir,
            &["triggers", "poll", "--snapshot", "snapshot.json", "--json"],
            &[],
        );
        assert_eq!(bad.status.code(), Some(1), "rules: {rules}");
        assert!(
            stderr(&bad).contains("invalid trigger rules"),
            "stderr: {}",
            stderr(&bad)
        );
        assert!(!dir.join(".tacet/triggers-state.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    for (index, (agent, session)) in [
        ("dev-agent", Some("../escape")),
        ("a/b", None),
        ("dev-agent", Some("s\u{7}t")),
    ]
    .iter()
    .enumerate()
    {
        let dir = unique_dir(&format!("route_queue_invalid_{index}"));
        let mut entry = serde_json::json!({
            "dedup_key": "issue_ready:example/repo:44",
            "kind": "issue_ready",
            "repo": "example/repo",
            "target": 44,
            "agent": agent,
            "role": "dev",
            "allowed_action": "open_pr"
        });
        if let Some(session) = session {
            entry["session_id"] = Value::String((*session).to_string());
        }
        let state_path = dir.join(".tacet/triggers-state.json");
        write_file(
            &dir,
            ".tacet/triggers-state.json",
            &serde_json::to_string_pretty(&serde_json::json!({"queue": [entry]})).unwrap(),
        );
        let before = fs::read(&state_path).unwrap();
        let bad = run_triggers(&dir, &["triggers", "run", "--json"], &[]);
        assert_eq!(bad.status.code(), Some(1));
        assert!(
            stderr(&bad).contains("invalid trigger queue"),
            "stderr: {}",
            stderr(&bad)
        );
        assert_eq!(fs::read(&state_path).unwrap(), before);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn email_poll_dedups_enforces_budget_runs_task_and_records_sqlite_audit() {
    let dir = unique_dir("email_source");
    write_file(
        &dir,
        ".tacet/agents/inbox-assistant.json",
        r#"{"name":"inbox-assistant","role":"ops","driver":"opencode","model":"deepseek-v4","allowed_tools":["read_file"]}"#,
    );
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"{
  "rules": [
    {"kind":"email_received","agent":"inbox-assistant","role":"ops","allowed_action":"run_task","max_retries":0,"max_dispatches":2,"session_id":"session-inbox"}
  ],
  "sources": {
    "email": {"path":"fixtures/email.json","max_items":10}
  }
}"#,
    );
    write_file(
        &dir,
        "fixtures/email.json",
        r#"{"messages":[
  {"id":"msg-1","from":"sender@example.com","subject":"Private subject should not leak","body":"synthetic-email-body-never-store"},
  {"id":"msg-2","from":"sender@example.com","subject":"Second","body":"synthetic-email-body-never-store"},
  {"id":"msg-3","from":"sender@example.com","subject":"Third","body":"synthetic-email-body-never-store"}
]}"#,
    );
    let db = dir.join("audit.sqlite");
    let db_str = db.display().to_string();
    let poll_overrides = [("TACET_DB_PATH", db_str.as_str())];
    let first = run_triggers(
        &dir,
        &["triggers", "poll", "--source", "email", "--json"],
        &poll_overrides,
    );
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    let report: Value = serde_json::from_str(&stdout(&first)).unwrap();
    assert_eq!(report["source"], "email");
    assert_eq!(report["trigger_source"], "email");
    assert_eq!(report["events"], 3);
    assert_eq!(report["enqueued"], 3);
    assert_eq!(report["trigger_budget_exhausted"], 0);
    assert_eq!(report["queue_len"], 3);

    let second = run_triggers(
        &dir,
        &["triggers", "poll", "--source", "email", "--json"],
        &poll_overrides,
    );
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    let report: Value = serde_json::from_str(&stdout(&second)).unwrap();
    assert_eq!(report["events"], 3);
    assert_eq!(report["enqueued"], 0);
    assert_eq!(report["duplicate"], 3);
    assert_eq!(report["queue_len"], 3);

    let state_path = dir.join(".tacet/triggers-state.json");
    let state_raw = fs::read_to_string(&state_path).unwrap();
    assert!(!state_raw.contains("synthetic-email-body-never-store"));
    assert!(!state_raw.contains("Private subject should not leak"));
    let state: Value = serde_json::from_str(&state_raw).unwrap();
    assert_eq!(state["queue"][0]["kind"], "email_received");
    assert_eq!(state["queue"][0]["source"], "email");
    assert_eq!(state["queue"][0]["repo"], "email");
    assert_eq!(
        state["queue"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["resource"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["msg-1", "msg-2", "msg-3"]
    );

    let status = run_triggers(&dir, &["triggers", "status", "--json"], &[]);
    assert!(status.status.success(), "stderr: {}", stderr(&status));
    let status: Value = serde_json::from_str(&stdout(&status)).unwrap();
    let sources = status["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 5);
    let email = sources
        .iter()
        .find(|entry| entry["source"] == "email")
        .unwrap();
    assert_eq!(email["configured"], true);
    assert_eq!(email["rules"], 1);
    let local_files = sources
        .iter()
        .find(|entry| entry["source"] == "local_files")
        .unwrap();
    assert_eq!(local_files["configured"], false);
    assert!(
        stdout(&run_triggers(&dir, &["triggers", "status"], &[])).contains("Sources:"),
        "status text must list sources"
    );

    let log = dir.join("tacet.log");
    let log_str = log.display().to_string();
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" | tr '\n' ' ' >> "$TACET_LOG"
printf '\n' >> "$TACET_LOG"
printf '%s\n' '{"status":"success"}'
exit 0"#,
    );
    let path = path_with_bin(&dir.join("bin"));
    let overrides = [
        ("PATH", path.as_str()),
        ("TACET_LOG", log_str.as_str()),
        ("TACET_DB_PATH", db_str.as_str()),
    ];
    let run = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let report: Value = serde_json::from_str(&stdout(&run)).unwrap();
    assert_eq!(report["attempted"], 3);
    assert_eq!(report["succeeded"], 3);
    assert_eq!(report["queue_len"], 0);
    assert_eq!(report["results"][0]["source"], "email");
    assert_eq!(report["results"][0]["kind"], "email_received");
    assert_eq!(report["results"][0]["resource"], "msg-1");
    assert_eq!(report["results"][0]["routing"], "profile");
    assert_eq!(report["results"][0]["profile"], "inbox-assistant");
    assert!(report["results"][0]["detail"]
        .as_str()
        .unwrap()
        .contains("route=profile"));

    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(calls.lines().count(), 3);
    for call in calls.lines() {
        assert!(call.contains("--agent inbox-assistant"), "call: {call}");
        assert!(call.contains("--driver opencode"), "call: {call}");
        assert!(call.contains("--model deepseek-v4"), "call: {call}");
        assert!(call.contains("--session-id session-inbox"), "call: {call}");
        assert!(call.contains("--json"), "call: {call}");
        assert!(
            !call.contains("--pr"),
            "local trigger must not push/PR: {call}"
        );
        assert!(
            call.contains("TACET_UNTRUSTED_TRIGGER_EVENT"),
            "call: {call}"
        );
        assert!(call.contains("email_received"), "call: {call}");
        assert!(
            !call.contains("synthetic-email-body-never-store"),
            "call: {call}"
        );
    }

    let connection = rusqlite::Connection::open(&db).unwrap();
    let mut statement = connection
        .prepare("SELECT action, outcome, actor, summary FROM audit_events ORDER BY id")
        .unwrap();
    let rows: Vec<(String, String, String, String)> = statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        rows.iter().any(|(action, outcome, actor, summary)| {
            action == "trigger_poll"
                && outcome == "enqueued"
                && actor == "cli"
                && summary.contains("email_received")
        }),
        "rows: {rows:?}"
    );
    assert_eq!(
        rows.iter()
            .filter(|(action, outcome, _, _)| action == "trigger_run" && outcome == "succeeded")
            .count(),
        3,
        "rows: {rows:?}"
    );
    for (_, _, _, summary) in &rows {
        assert!(!summary.contains("synthetic-email-body-never-store"));
        assert!(!summary.contains("Private subject should not leak"));
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn calendar_poll_keeps_only_upcoming_events_and_dedups() {
    let dir = unique_dir("calendar_source");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"{
  "rules": [
    {"kind":"calendar_upcoming","agent":"calendar-agent","role":"ops","allowed_action":"run_task","max_retries":0,"max_dispatches":2}
  ],
  "sources": {
    "calendar": {"path":"fixtures/calendar.json","horizon_secs":3600,"lookback_secs":0,"max_items":10}
  }
}"#,
    );
    let snapshot = serde_json::json!({
        "events": [
            {"id": "evt-soon", "title": "Soon", "starts_at": now + 120},
            {"id": "evt-late", "title": "Late", "starts_at": now + 7200},
            {"id": "evt-past", "title": "Past", "starts_at": now - 120}
        ]
    });
    write_file(&dir, "fixtures/calendar.json", &snapshot.to_string());
    let first = run_triggers(
        &dir,
        &["triggers", "poll", "--source", "calendar", "--json"],
        &[],
    );
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    let report: Value = serde_json::from_str(&stdout(&first)).unwrap();
    assert_eq!(report["source"], "calendar");
    assert_eq!(report["trigger_source"], "calendar");
    assert_eq!(report["events"], 1);
    assert_eq!(report["enqueued"], 1);
    assert_eq!(report["queue_len"], 1);
    let state: Value =
        serde_json::from_str(&fs::read_to_string(dir.join(".tacet/triggers-state.json")).unwrap())
            .unwrap();
    assert_eq!(state["queue"][0]["kind"], "calendar_upcoming");
    assert_eq!(state["queue"][0]["resource"], "evt-soon");
    assert!(state["queue"][0]["target"].as_u64().unwrap() >= 1);

    let second = run_triggers(
        &dir,
        &["triggers", "poll", "--source", "calendar", "--json"],
        &[],
    );
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    let report: Value = serde_json::from_str(&stdout(&second)).unwrap();
    assert_eq!(report["events"], 1);
    assert_eq!(report["enqueued"], 0);
    assert_eq!(report["duplicate"], 1);
    assert_eq!(report["queue_len"], 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn local_files_poll_detects_changes_deletions_skips_sensitive_and_runs_read_only() {
    let dir = unique_dir("local_files_source");
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"{
  "rules": [
    {"kind":"local_file_changed","agent":"files-agent","role":"ops","allowed_action":"read_only","max_retries":0,"max_dispatches":2}
  ],
  "sources": {
    "local_files": {"paths":["notes"],"extensions":["md"],"max_files":10}
  }
}"#,
    );
    write_file(&dir, "notes/a.md", "hello");
    write_file(&dir, "notes/b.txt", "ignored txt");
    write_file(&dir, "notes/.env", "SECRET_SHOULD_NOT_BE_WATCHED");
    let poll = |json: bool| {
        let args: Vec<&str> = if json {
            vec!["triggers", "poll", "--source", "local_files", "--json"]
        } else {
            vec!["triggers", "poll", "--source", "local_files"]
        };
        run_triggers(&dir, &args, &[])
    };
    let first = poll(true);
    assert!(first.status.success(), "stderr: {}", stderr(&first));
    let report: Value = serde_json::from_str(&stdout(&first)).unwrap();
    assert_eq!(report["source"], "local_files");
    assert_eq!(report["trigger_source"], "local_files");
    assert_eq!(report["events"], 1);
    assert_eq!(report["enqueued"], 1);
    let state_path = dir.join(".tacet/triggers-state.json");
    let state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state["queue"][0]["resource"], "notes/a.md");
    assert!(state["observed"]["local_files:notes/a.md"].is_string());
    assert!(state["observed"].get("local_files:notes/b.txt").is_none());
    assert!(state["observed"].get("local_files:notes/.env").is_none());
    assert!(!fs::read_to_string(&state_path)
        .unwrap()
        .contains("SECRET_SHOULD_NOT_BE_WATCHED"));

    let unchanged = poll(true);
    assert!(unchanged.status.success(), "stderr: {}", stderr(&unchanged));
    let report: Value = serde_json::from_str(&stdout(&unchanged)).unwrap();
    assert_eq!(report["events"], 0);
    assert_eq!(report["enqueued"], 0);
    assert_eq!(report["queue_len"], 1);

    write_file(&dir, "notes/a.md", "hello changed");
    let changed = poll(true);
    assert!(changed.status.success(), "stderr: {}", stderr(&changed));
    let report: Value = serde_json::from_str(&stdout(&changed)).unwrap();
    assert_eq!(report["events"], 1);
    assert_eq!(report["enqueued"], 1);
    assert_eq!(report["queue_len"], 2);

    fs::remove_file(dir.join("notes/a.md")).unwrap();
    let removed = poll(true);
    assert!(removed.status.success(), "stderr: {}", stderr(&removed));
    let report: Value = serde_json::from_str(&stdout(&removed)).unwrap();
    assert_eq!(report["events"], 1);
    assert_eq!(report["enqueued"], 0);
    assert_eq!(report["trigger_budget_exhausted"], 1);
    assert_eq!(report["queue_len"], 2);
    let state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert!(state["observed"].get("local_files:notes/a.md").is_none());

    let log = dir.join("tacet.log");
    let log_str = log.display().to_string();
    write_fake_exe(
        &dir,
        "tacet",
        r#"printf '%s\n' "$*" >> "$TACET_LOG"
printf '%s\n' '{"status":"success"}'
exit 0"#,
    );
    let path = path_with_bin(&dir.join("bin"));
    let overrides = [("PATH", path.as_str()), ("TACET_LOG", log_str.as_str())];
    let run = run_triggers(&dir, &["triggers", "run", "--json"], &overrides);
    assert!(run.status.success(), "stderr: {}", stderr(&run));
    let report: Value = serde_json::from_str(&stdout(&run)).unwrap();
    assert_eq!(report["succeeded"], 2);
    assert_eq!(report["queue_len"], 0);
    assert!(report["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|result| result["detail"].as_str().unwrap().contains("read_only")));
    assert!(
        !log.exists(),
        "read_only local trigger must not invoke the agent"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn web_watch_polls_baseline_and_changes_from_local_snapshots() {
    let dir = unique_dir("web_watch_source");
    write_file(
        &dir,
        ".tacet/triggers.json",
        r#"{
  "rules": [
    {"kind":"web_page_changed","agent":"watch-agent","role":"ops","allowed_action":"run_task","max_retries":0,"max_dispatches":3}
  ],
  "sources": {
    "web_watch": {
      "urls": ["https://example.com/feed"],
      "snapshot": "fixtures/web.json",
      "timeout_secs": 5,
      "max_bytes": 4096
    }
  }
}"#,
    );
    write_file(
        &dir,
        "fixtures/web.json",
        r#"{"pages":[{"url":"https://example.com/feed","content":"version one"}]}"#,
    );
    let poll = |args: &[&str]| run_triggers(&dir, args, &[]);

    let baseline = poll(&["triggers", "poll", "--source", "web_watch", "--json"]);
    assert!(baseline.status.success(), "stderr: {}", stderr(&baseline));
    let report: Value = serde_json::from_str(&stdout(&baseline)).unwrap();
    assert_eq!(report["source"], "web_watch");
    assert_eq!(report["trigger_source"], "web_watch");
    assert_eq!(report["events"], 0);
    assert_eq!(report["enqueued"], 0);
    let state_path = dir.join(".tacet/triggers-state.json");
    let state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert!(state["observed"]["web_watch:https://example.com/feed"].is_string());

    write_file(
        &dir,
        "fixtures/web.json",
        r#"{"pages":[{"url":"https://example.com/feed","content":"version two"}]}"#,
    );
    let changed = poll(&["triggers", "poll", "--source", "web_watch", "--json"]);
    assert!(changed.status.success(), "stderr: {}", stderr(&changed));
    let report: Value = serde_json::from_str(&stdout(&changed)).unwrap();
    assert_eq!(report["events"], 1);
    assert_eq!(report["enqueued"], 1);
    assert_eq!(report["queue_len"], 1);
    let state: Value = serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state["queue"][0]["kind"], "web_page_changed");
    assert_eq!(state["queue"][0]["resource"], "https://example.com/feed");

    let unchanged = poll(&["triggers", "poll", "--source", "web_watch", "--json"]);
    assert!(unchanged.status.success(), "stderr: {}", stderr(&unchanged));
    let report: Value = serde_json::from_str(&stdout(&unchanged)).unwrap();
    assert_eq!(report["events"], 0);
    assert_eq!(report["enqueued"], 0);
    assert_eq!(report["queue_len"], 1);

    write_file(
        &dir,
        "override.json",
        r#"{"pages":[{"url":"https://example.com/feed","content":"version three"}]}"#,
    );
    let override_poll = poll(&[
        "triggers",
        "poll",
        "--source",
        "web_watch",
        "--snapshot",
        "override.json",
        "--json",
    ]);
    assert!(
        override_poll.status.success(),
        "stderr: {}",
        stderr(&override_poll)
    );
    let report: Value = serde_json::from_str(&stdout(&override_poll)).unwrap();
    assert_eq!(report["events"], 1);
    assert_eq!(report["enqueued"], 1);
    assert_eq!(report["queue_len"], 2);
    let _ = fs::remove_dir_all(&dir);
}
