use std::fs;
use std::path::PathBuf;
use std::process::Command;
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
        "tacet_cli_commands_{label}_{}_{ts}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn eval_list_does_not_create_the_session_database() {
    let dir = temp_work_dir("eval_list");
    let db_path = dir.join("sessions.sqlite");
    let output = Command::new(env!("CARGO_BIN_EXE_tacet"))
        .args(["eval", "--list", "--suite", "quick"])
        .env("TACET_DB_PATH", &db_path)
        .env_remove("TACET_API_KEY")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!db_path.exists());
    assert!(!dir.join(".tacet").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn models_does_not_create_the_session_database() {
    let dir = temp_work_dir("models");
    let db_path = dir.join("sessions.sqlite");
    let output = Command::new(env!("CARGO_BIN_EXE_tacet"))
        .arg("models")
        .env("TACET_DB_PATH", &db_path)
        .env("TACET_API_KEY", "synthetic-placeholder")
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("NO_PROXY", "*")
        .current_dir(&dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Récupération des modèles"),
        "models branch was not reached; stdout: {stdout}; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(!db_path.exists());
    assert!(!dir.join(".tacet").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unknown_resume_id_creates_no_database_or_session() {
    let dir = temp_work_dir("resume_unknown");
    let db_path = dir.join("sessions.sqlite");
    let output = Command::new(env!("CARGO_BIN_EXE_tacet"))
        .args(["resume", "missing-session-id"])
        .env("TACET_DB_PATH", &db_path)
        .env("TACET_API_KEY", "synthetic-placeholder")
        .env("TACET_API_BASE_URL", "http://127.0.0.1:1/v1")
        .env("NO_PROXY", "*")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("session inconnue"));
    assert!(!db_path.exists());
    assert!(!dir.join(".tacet").exists());
    let _ = fs::remove_dir_all(&dir);
}
