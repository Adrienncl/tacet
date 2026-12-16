use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_work_dir(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tacet_cli_startup_{label}_{}_{ts}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn clean_command(dir: &PathBuf) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet"));
    command
        .current_dir(dir)
        .env_remove("TACET_API_KEY")
        .env_remove("TACET_API_BASE_URL")
        .env_remove("TACET_MODEL")
        .env_remove("TACET_CONTEXT_TOKEN_BUDGET")
        .env_remove("TACET_MAX_STEPS")
        .env_remove("TACET_MAX_TOOL_CALLS")
        .env_remove("TACET_HISTORY_MAX_CHARS")
        .env_remove("TACET_HISTORY_KEEP_RECENT_TURNS")
        .env_remove("TACET_DB_PATH");
    command
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn interactive_banner_shows_effective_limits_and_env_file_override_names_without_secret() {
    let dir = temp_work_dir("interactive_banner");
    let secret = "synthetic-secret-startup-config-never-print-987654321";
    fs::write(
        dir.join(".env"),
        format!(
            "TACET_API_KEY={secret}\nTACET_API_BASE_URL=http://127.0.0.1:1/v1\nTACET_MODEL=dotenv-model\nTACET_HISTORY_MAX_CHARS=12345\n"
        ),
    )
    .unwrap();
    let output = clean_command(&dir)
        .env("TACET_DB_PATH", dir.join("state.sqlite"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let out = stdout(&output);
    let err = stderr(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {out}\nstderr: {err}"
    );
    assert!(out.contains("=== TACET v0.1.0"), "stdout: {out}");
    assert!(out.contains("Configuration Tacet :"), "stdout: {out}");
    assert!(
        out.contains("model=dotenv-model (TACET_MODEL)"),
        "stdout: {out}"
    );
    assert!(
        out.contains("history_max_chars=12345 (TACET_HISTORY_MAX_CHARS)"),
        "stdout: {out}"
    );
    assert!(
        out.contains("context_token_budget=8192 (default)"),
        "stdout: {out}"
    );
    assert!(
        out.contains("max_tool_calls=unset (default)"),
        "stdout: {out}"
    );
    assert!(
        out.contains(".env overrides: TACET_MODEL, TACET_HISTORY_MAX_CHARS"),
        "stdout: {out}"
    );
    assert!(!out.contains(secret), "secret leaked to stdout: {out}");
    assert!(!err.contains(secret), "secret leaked to stderr: {err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ask_prints_the_effective_config_summary_on_stderr() {
    let dir = temp_work_dir("ask_summary");
    let output = clean_command(&dir)
        .args(["ask", "bonjour"])
        .env("TACET_API_KEY", "synthetic-placeholder")
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("TACET_CONTEXT_TOKEN_BUDGET", "2048")
        .env("TACET_DB_PATH", dir.join("state.sqlite"))
        .env("NO_PROXY", "*")
        .output()
        .unwrap();
    let err = stderr(&output);
    let out = stdout(&output);
    assert!(
        err.contains("Configuration Tacet :")
            && err.contains("context_token_budget=2048 (TACET_CONTEXT_TOKEN_BUDGET)"),
        "stderr: {err}"
    );
    assert!(!out.contains("Configuration Tacet :"), "stdout: {out}");
    let _ = fs::remove_dir_all(&dir);
}
