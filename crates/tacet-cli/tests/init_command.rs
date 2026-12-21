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
        "tacet_init_it_{label}_{}_{ts}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn path_without_subscription_clis() -> String {
    let current = env::var("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = env::split_paths(&current)
        .filter(|dir| {
            !["claude", "codex", "agy", "opencode"]
                .iter()
                .any(|binary| dir.join(binary).exists())
        })
        .collect();
    env::join_paths(dirs)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or(current)
}

fn write_fake_bin(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn run_init(dir: &Path, args: &[&str], env_overrides: &[(&str, &str)]) -> Output {
    let default_path = path_without_subscription_clis();
    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet"));
    command
        .arg("init")
        .args(args)
        .current_dir(dir)
        .env("PATH", default_path)
        .env_remove("TACET_API_KEY")
        .env_remove("TACET_API_BASE_URL")
        .env_remove("TACET_MODEL")
        .env_remove("TACET_DB_PATH")
        .env_remove("TACET_DAEMON_SOCKET")
        .env_remove("TACET_DAEMON_HEALTH")
        .env_remove("TACET_DAEMON_API_TOKEN_PATH");
    for (key, value) in env_overrides {
        command.env(key, value);
    }
    command.output().unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn check_names(report: &Value) -> Vec<String> {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|check| check["name"].as_str().unwrap().to_string())
        .collect()
}

fn check_by_name<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["name"] == name)
        .unwrap_or_else(|| panic!("missing check {name} in {report}"))
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn init_check_makes_no_writes_and_reports_missing_key_as_failure() {
    let dir = unique_dir("check");
    let output = run_init(
        &dir,
        &["--check", "--json"],
        &[("TACET_DB_PATH", "custom/store.sqlite")],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        !dir.join(".tacet").exists(),
        "--check must not create .tacet/"
    );
    assert!(
        !dir.join(".gitignore").exists(),
        "--check must not create .gitignore"
    );
    assert!(
        fs::read_dir(&dir).unwrap().next().is_none(),
        "--check must not write any file"
    );
    let report: Value = serde_json::from_str(&stdout(&output)).expect("valid JSON");
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["status"], "failed");
    assert_eq!(report["check_only"], true);
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["writes"], serde_json::json!([]));
    assert_eq!(report["error"], "one or more required checks failed");
    assert_eq!(
        check_names(&report),
        vec![
            "subscription_clis",
            "llm_config",
            "github_cli",
            "local_config",
            "gitignore",
            "repository"
        ]
    );
    let llm = check_by_name(&report, "llm_config");
    assert_eq!(llm["status"], "failure");
    assert!(llm["message"].as_str().unwrap().contains("TACET_API_KEY"));
    assert!(llm["fix"].as_str().unwrap().contains(".env"));
    let local_config = check_by_name(&report, "local_config");
    assert_eq!(local_config["status"], "warning");
    assert!(local_config["fix"].as_str().is_some());
    assert_eq!(report["paths"]["store"], "custom/store.sqlite");
    assert_eq!(report["paths"]["tasks"], "custom/store.sqlite");
    assert_eq!(report["paths"]["config"], ".tacet/config.json");
    assert!(report["paths"]["api_token"].is_string());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn init_creates_config_and_gitignore_and_still_fails_without_key() {
    let dir = unique_dir("create");
    let output = run_init(&dir, &[], &[]);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    assert!(text.contains("[FAILURE] llm_config"), "stdout: {text}");
    assert!(text.contains("[OK] local_config"), "stdout: {text}");
    assert!(text.contains("[OK] gitignore"), "stdout: {text}");
    assert!(text.contains("Status: failed"), "stdout: {text}");
    assert!(text.contains(".tacet/config.json"), "stdout: {text}");
    assert!(text.contains(".tacet/tacet.sqlite"), "stdout: {text}");

    let config = fs::read_to_string(dir.join(".tacet/config.json")).unwrap();
    let parsed: Value = serde_json::from_str(&config).unwrap();
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["dry_run"], true);
    assert_eq!(
        fs::read_to_string(dir.join(".gitignore")).unwrap(),
        ".tacet/\n.env\n"
    );
    let entries: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries.len(),
        2,
        "only .tacet/ and .gitignore may be created: {entries:?}"
    );
    assert!(entries.contains(&".tacet".to_string()));
    assert!(entries.contains(&".gitignore".to_string()));

    // Re-running preserves the config and does not duplicate .gitignore entries.
    let again = run_init(&dir, &["--json"], &[]);
    assert_eq!(again.status.code(), Some(1));
    let report: Value = serde_json::from_str(&stdout(&again)).unwrap();
    assert_eq!(report["writes"], serde_json::json!([]));
    assert_eq!(
        fs::read_to_string(dir.join(".tacet/config.json")).unwrap(),
        config
    );
    assert_eq!(
        fs::read_to_string(dir.join(".gitignore")).unwrap(),
        ".tacet/\n.env\n"
    );
    let store = tacet_store::Store::open(dir.join(".tacet/tacet.sqlite")).unwrap();
    let audit = store.list_audit_events(10, None).unwrap();
    assert_eq!(
        audit
            .iter()
            .filter(|event| event.action == "config_update")
            .count(),
        1,
        "config write is audited once and no-op rerun adds nothing"
    );
    assert!(audit[0].summary.contains("dry_run=true"));
    assert!(!audit[0].summary.contains("synthetic"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn init_reports_base_url_and_model_without_leaking_the_api_key() {
    let dir = unique_dir("redaction");
    let secret = "synthetic-env-secret-key-never-print-987654321";
    let output = run_init(
        &dir,
        &["--json"],
        &[
            ("TACET_API_KEY", secret),
            ("TACET_API_BASE_URL", "http://127.0.0.1:9/v1"),
            ("TACET_MODEL", "stub-model"),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    let text_out = stdout(&output);
    let err_out = stderr(&output);
    assert!(!text_out.contains(secret));
    assert!(!err_out.contains(secret));
    let report: Value = serde_json::from_str(&text_out).unwrap();
    assert_eq!(report["status"], "success");
    let llm = check_by_name(&report, "llm_config");
    assert_eq!(llm["status"], "ok");
    let message = llm["message"].as_str().unwrap();
    assert!(message.contains("http://127.0.0.1:9/v1"));
    assert!(message.contains("stub-model"));
    assert!(message.contains("masquée"));
    assert!(!message.contains(secret));
    assert_eq!(
        report["writes"],
        serde_json::json!([".tacet/config.json", ".gitignore"])
    );

    // Text mode also reports base URL/model and never the key; .env loading works.
    let dir2 = unique_dir("dotenv");
    fs::write(
        dir2.join(".env"),
        format!(
            "TACET_API_KEY={secret}\nTACET_API_BASE_URL=http://127.0.0.1:9/v1\nTACET_MODEL=dotenv-model\n"
        ),
    )
    .unwrap();
    let output2 = run_init(&dir2, &[], &[]);
    assert_eq!(
        output2.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&output2)
    );
    let text2 = stdout(&output2);
    assert!(!text2.contains(secret));
    assert!(text2.contains("http://127.0.0.1:9/v1"));
    assert!(text2.contains("dotenv-model"));
    assert!(text2.contains("[OK] llm_config"));
    assert!(text2.contains("Status: success"));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir2);
}

#[test]
fn init_preserves_existing_values_and_gitignore_entries() {
    let dir = unique_dir("preserve");
    fs::create_dir_all(dir.join(".tacet")).unwrap();
    fs::write(
        dir.join(".tacet/config.json"),
        "{\n  \"schema_version\": 1,\n  \"dry_run\": true,\n  \"custom\": \"keep\"\n}\n",
    )
    .unwrap();
    let existing_gitignore = "# custom\n/dist\n.tacet/\n.env.local\n";
    fs::write(dir.join(".gitignore"), existing_gitignore).unwrap();
    let key = "synthetic-placeholder";

    let output = run_init(&dir, &["--json"], &[("TACET_API_KEY", key)]);
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    let report: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(report["writes"], serde_json::json!([".gitignore"]));
    assert_eq!(report["dry_run"], true);
    let config = fs::read_to_string(dir.join(".tacet/config.json")).unwrap();
    assert!(config.contains("\"custom\": \"keep\""));
    let gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
    assert_eq!(gitignore, format!("{existing_gitignore}.env\n"));
    assert!(gitignore.starts_with("# custom\n/dist\n.tacet/\n.env.local\n"));

    // No flags: second run is a no-op and report lists no writes.
    let again = run_init(&dir, &["--json"], &[("TACET_API_KEY", key)]);
    assert_eq!(again.status.code(), Some(0));
    let report: Value = serde_json::from_str(&stdout(&again)).unwrap();
    assert_eq!(report["writes"], serde_json::json!([]));
    assert_eq!(
        fs::read_to_string(dir.join(".gitignore")).unwrap(),
        gitignore
    );

    // Explicit --no-dry-run persists false while preserving extra fields.
    let opt_out = run_init(&dir, &["--no-dry-run", "--json"], &[("TACET_API_KEY", key)]);
    assert_eq!(opt_out.status.code(), Some(0));
    let report: Value = serde_json::from_str(&stdout(&opt_out)).unwrap();
    assert_eq!(report["dry_run"], false);
    assert_eq!(report["writes"], serde_json::json!([".tacet/config.json"]));
    let merged: Value =
        serde_json::from_str(&fs::read_to_string(dir.join(".tacet/config.json")).unwrap()).unwrap();
    assert_eq!(merged["dry_run"], false);
    assert_eq!(merged["custom"], "keep");

    let opt_in = run_init(&dir, &["--dry-run", "--json"], &[("TACET_API_KEY", key)]);
    assert_eq!(opt_in.status.code(), Some(0));
    let report: Value = serde_json::from_str(&stdout(&opt_in)).unwrap();
    assert_eq!(report["dry_run"], true);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn init_never_overwrites_invalid_non_empty_config_without_force() {
    let dir = unique_dir("invalid");
    fs::create_dir_all(dir.join(".tacet")).unwrap();
    fs::write(dir.join(".tacet/config.json"), "{ broken json").unwrap();
    let key = "synthetic-placeholder";
    let output = run_init(&dir, &["--json"], &[("TACET_API_KEY", key)]);
    assert_eq!(output.status.code(), Some(1));
    let report: Value = serde_json::from_str(&stdout(&output)).unwrap();
    let local = check_by_name(&report, "local_config");
    assert_eq!(local["status"], "failure");
    assert!(local["fix"].as_str().unwrap().contains("--force"));
    assert_eq!(
        fs::read_to_string(dir.join(".tacet/config.json")).unwrap(),
        "{ broken json"
    );

    let forced = run_init(
        &dir,
        &["--force", "--no-dry-run", "--json"],
        &[("TACET_API_KEY", key)],
    );
    assert_eq!(forced.status.code(), Some(0), "stderr: {}", stderr(&forced));
    let report: Value = serde_json::from_str(&stdout(&forced)).unwrap();
    assert_eq!(report["dry_run"], false);
    let replaced: Value =
        serde_json::from_str(&fs::read_to_string(dir.join(".tacet/config.json")).unwrap()).unwrap();
    assert_eq!(replaced["dry_run"], false);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn init_reports_git_repository_and_github_cli_status() {
    let dir = unique_dir("repo");
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init"]);
    let fake_bin = dir.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let fake_gh = fake_bin.join("gh");
    fs::write(&fake_gh, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&fake_gh, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        env::var("PATH").unwrap_or_default()
    );
    let output = run_init(
        &repo,
        &["--check", "--json"],
        &[("TACET_API_KEY", "synthetic-placeholder"), ("PATH", &path)],
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    let report: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(check_by_name(&report, "github_cli")["status"], "ok");
    assert_eq!(check_by_name(&report, "repository")["status"], "ok");

    let failing_bin = dir.join("bin-fail");
    fs::create_dir_all(&failing_bin).unwrap();
    let fake_gh_fail = failing_bin.join("gh");
    fs::write(&fake_gh_fail, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&fake_gh_fail, fs::Permissions::from_mode(0o755)).unwrap();
    let path_fail = format!(
        "{}:{}",
        failing_bin.display(),
        env::var("PATH").unwrap_or_default()
    );
    let output = run_init(
        &repo,
        &["--check", "--json"],
        &[
            ("TACET_API_KEY", "synthetic-placeholder"),
            ("PATH", &path_fail),
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    let report: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(check_by_name(&report, "github_cli")["status"], "warning");
    assert!(report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|check| check["status"] != "failure"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn init_detects_authenticated_subscription_cli_before_api_key() {
    let dir = unique_dir("subscription");
    let fake_bin = dir.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    write_fake_bin(&fake_bin, "claude", "exit 0");
    write_fake_bin(&fake_bin, "opencode", "exit 1");
    let path = fake_bin.display().to_string();
    let output = run_init(&dir, &["--check", "--json"], &[("PATH", &path)]);
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    let report: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(
        check_names(&report),
        vec![
            "subscription_clis",
            "llm_config",
            "github_cli",
            "local_config",
            "gitignore",
            "repository"
        ]
    );
    let subscription = check_by_name(&report, "subscription_clis");
    assert_eq!(subscription["status"], "ok");
    let message = subscription["message"].as_str().unwrap();
    assert!(message.contains("claude") && message.contains("Claude Max"));
    assert!(
        !message.contains("opencode"),
        "unauthenticated CLI listed: {message}"
    );
    assert_eq!(check_by_name(&report, "llm_config")["status"], "warning");

    // Text output presents the detected subscription before the API-key path.
    let text = stdout(&output);
    let subscription_pos = text.find("subscription_clis").unwrap();
    let llm_pos = text.find("llm_config").unwrap();
    assert!(subscription_pos < llm_pos, "stdout: {text}");
    assert!(!text.contains(&fake_bin.display().to_string()));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn init_help_and_invalid_options() {
    let dir = unique_dir("help");
    let help = run_init(&dir, &["--help"], &[]);
    assert!(help.status.success());
    let text = stdout(&help);
    assert!(text.contains("Usage: tacet init [OPTIONS]"));
    assert!(text.contains("--check"));
    assert!(text.contains("--no-dry-run"));
    assert!(text.contains("--json"));
    assert!(!dir.join(".tacet").exists());

    let invalid = run_init(&dir, &["--json", "--check", "--force"], &[]);
    assert_eq!(invalid.status.code(), Some(1));
    let report: Value = serde_json::from_str(&stdout(&invalid)).unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["writes"], serde_json::json!([]));
    assert_eq!(report["checks"], serde_json::json!([]));
    assert!(report["paths"]["api_token"].is_string());
    assert!(report["error"].as_str().unwrap().contains("--check"));
    assert!(!dir.join(".tacet").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn init_hides_base_url_credentials_and_covers_custom_token_and_negations() {
    let dir = unique_dir("hardening");
    let key = "synthetic-placeholder";
    let output = run_init(
        &dir,
        &["--json"],
        &[
            ("TACET_API_KEY", key),
            (
                "TACET_API_BASE_URL",
                "https://user:url-secret@example.com/v1?api_key=query-secret#frag",
            ),
            ("TACET_DAEMON_API_TOKEN_PATH", ".daemon/token"),
        ],
    );
    let text_out = stdout(&output);
    assert!(!text_out.contains("url-secret"));
    assert!(!text_out.contains("query-secret"));
    let report: Value = serde_json::from_str(&text_out).unwrap();
    let llm = check_by_name(&report, "llm_config");
    assert!(llm["message"]
        .as_str()
        .unwrap()
        .contains("https://example.com/v1"));

    let gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
    assert_eq!(gitignore, ".tacet/\n.env\n.daemon/token\n");
    let _ = fs::remove_dir_all(&dir);

    let negated = unique_dir("negation");
    fs::write(negated.join(".gitignore"), ".tacet/\n.env\n!.env\n").unwrap();
    let output = run_init(&negated, &["--check", "--json"], &[("TACET_API_KEY", key)]);
    let report: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(check_by_name(&report, "gitignore")["status"], "warning");
    assert!(!negated.join(".tacet").exists());

    let output = run_init(&negated, &["--json"], &[("TACET_API_KEY", key)]);
    assert_eq!(output.status.code(), Some(0));
    let gitignore = fs::read_to_string(negated.join(".gitignore")).unwrap();
    assert_eq!(gitignore, ".tacet/\n.env\n!.env\n.env\n");
    let _ = fs::remove_dir_all(&negated);

    // An anchored root pattern must not be mistaken for an unanchored basename.
    let anchored = unique_dir("anchored");
    fs::write(anchored.join(".gitignore"), ".env\n/config.json\n").unwrap();
    let output = run_init(&anchored, &["--check", "--json"], &[("TACET_API_KEY", key)]);
    assert_eq!(output.status.code(), Some(0));
    let report: Value = serde_json::from_str(&stdout(&output)).unwrap();
    let gitignore = check_by_name(&report, "gitignore");
    assert_eq!(gitignore["status"], "warning");
    assert!(gitignore["message"].as_str().unwrap().contains(".tacet/"));
    let output = run_init(&anchored, &["--json"], &[("TACET_API_KEY", key)]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(anchored.join(".gitignore")).unwrap(),
        ".env\n/config.json\n.tacet/\n"
    );
    let _ = fs::remove_dir_all(&anchored);
}
