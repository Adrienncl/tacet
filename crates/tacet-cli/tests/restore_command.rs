use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use tacet_store::{MessageRole, Store, SCHEMA_VERSION};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tacet_cli_restore_{label}_{}_{ts}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn contains_marker(path: &Path, marker: &str) -> bool {
    let conn = Connection::open(path).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE content = ?1",
            params![marker],
            |row| row.get(0),
        )
        .unwrap();
    count > 0
}

fn create_store(path: &Path, marker: &str) {
    let mut store = Store::open(path).unwrap();
    store.create_session("session").unwrap();
    store
        .append_message("session", MessageRole::User, marker)
        .unwrap();
}

fn create_backup(source: &Path, backup: &Path) {
    let conn = Connection::open(source).unwrap();
    conn.execute("VACUUM INTO ?1", params![backup.to_str().unwrap()])
        .unwrap();
}

fn tacet(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet"));
    command
        .args(args)
        .env_remove("TACET_API_KEY")
        .env_remove("TACET_API_BASE_URL")
        .current_dir(dir);
    command
}

#[test]
fn restore_help_and_parse_errors_are_bounded() {
    let dir = temp_dir("help");
    let output = tacet(&dir, &["restore", "--help"]).output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Usage: tacet restore"));
    assert!(stdout.contains("--backup") && stdout.contains("--database"));

    for args in [
        vec!["restore"],
        vec!["restore", "--backup", "only-backup.sqlite"],
        vec!["restore", "--database", "only-db.sqlite"],
        vec!["restore", "--backup", "a", "--database", "b", "--bogus"],
        vec!["restore", "--backup"],
    ] {
        let output = tacet(&dir, &args).output().unwrap();
        assert_eq!(output.status.code(), Some(1), "args: {args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.trim().is_empty());
        assert!(!stderr.contains('\n') || stderr.lines().count() <= 4);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_rejects_corrupt_and_newer_backups_without_touching_target() {
    let dir = temp_dir("reject");
    let target = dir.join("target.sqlite");
    create_store(&target, "target-keep");

    let corrupt = dir.join("corrupt.sqlite");
    fs::write(&corrupt, b"corrupt backup bytes").unwrap();
    let output = tacet(
        &dir,
        &[
            "restore",
            "--backup",
            corrupt.to_str().unwrap(),
            "--database",
            target.to_str().unwrap(),
            "--yes",
        ],
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("sauvegarde invalide"));
    assert!(contains_marker(&target, "target-keep"));

    let newer = dir.join("newer.sqlite");
    create_store(&newer, "newer-marker");
    {
        let conn = Connection::open(&newer).unwrap();
        conn.execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
            .unwrap();
    }
    let output = tacet(
        &dir,
        &[
            "restore",
            "--backup",
            newer.to_str().unwrap(),
            "--database",
            target.to_str().unwrap(),
            "--yes",
        ],
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("sauvegarde invalide"));
    assert!(contains_marker(&target, "target-keep"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_requires_confirmation_unless_yes_is_passed() {
    let dir = temp_dir("confirm");
    let source = dir.join("source.sqlite");
    let backup = dir.join("backup.sqlite");
    let target = dir.join("target.sqlite");
    create_store(&source, "source-marker");
    create_backup(&source, &backup);
    create_store(&target, "target-marker");

    let output = tacet(
        &dir,
        &[
            "restore",
            "--backup",
            backup.to_str().unwrap(),
            "--database",
            target.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(contains_marker(&target, "target-marker"));

    let mut child = tacet(
        &dir,
        &[
            "restore",
            "--backup",
            backup.to_str().unwrap(),
            "--database",
            target.to_str().unwrap(),
        ],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"n\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(contains_marker(&target, "target-marker"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_yes_roundtrip_prints_next_steps_and_keeps_safety_backup() {
    let dir = temp_dir("roundtrip");
    let source = dir.join("source.sqlite");
    let backup = dir.join("backup.sqlite");
    let target = dir.join("target.sqlite");
    create_store(&source, "source-restored-marker");
    create_backup(&source, &backup);
    create_store(&target, "target-before-restore");

    let output = tacet(
        &dir,
        &[
            "restore",
            "--backup",
            backup.to_str().unwrap(),
            "--database",
            target.to_str().unwrap(),
            "--yes",
        ],
    )
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Restauration terminée"));
    assert!(stdout.contains("Sauvegarde de sécurité"));
    assert!(stdout.contains("Prochaines étapes"));
    assert!(contains_marker(&target, "source-restored-marker"));
    assert!(!contains_marker(&target, "target-before-restore"));

    let safety: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("target.sqlite.pre-restore-") && name.ends_with(".bak")
                })
        })
        .collect();
    assert_eq!(safety.len(), 1);
    assert!(contains_marker(&safety[0], "target-before-restore"));
    let _ = fs::remove_dir_all(&dir);
}
