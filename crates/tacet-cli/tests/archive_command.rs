use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{json, Value};
use tacet_store::{MessageRole, Store, MAX_ARCHIVE_SEARCH_RESULTS, MAX_SESSION_SUMMARY_CHARS};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = env::temp_dir().join(format!(
        "tacet_archive_it_{label}_{}_{ts}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_archive(dir: &Path, db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tacet"))
        .arg("archive")
        .args(args)
        .env("TACET_DB_PATH", db)
        .env_remove("TACET_API_KEY")
        .current_dir(dir)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn seed_database(path: &Path) {
    let mut store = Store::open(path).unwrap();
    store.create_session("s-alpha").unwrap();
    store
        .append_message("s-alpha", MessageRole::System, "system rules")
        .unwrap();
    store
        .append_message("s-alpha", MessageRole::User, "question one")
        .unwrap();
    store
        .append_message(
            "s-alpha",
            MessageRole::Assistant,
            &format!("answer one {}", "é".repeat(400)),
        )
        .unwrap();
    store
        .append_message("s-alpha", MessageRole::User, "question two")
        .unwrap();
    store
        .append_archived_turn(
            "s-alpha",
            0,
            &json!({
                "tool": "read_file",
                "output": format!(
                    "Alpha 100% ready {} ARCHIVED_PAYLOAD_SENTINEL",
                    "x".repeat(1000)
                )
            }),
        )
        .unwrap();
    store
        .append_archived_turn(
            "s-alpha",
            1,
            &json!({"text": format!("start {} target {} end", "é".repeat(400), "😀".repeat(100))}),
        )
        .unwrap();
    store.create_session("s-beta").unwrap();
    store
        .append_archived_turn("s-beta", 0, &json!({"text": "alpha café marker"}))
        .unwrap();
    store
        .append_archived_turn("s-beta", 1, &json!({"text": "plain text"}))
        .unwrap();
    drop(store);

    let conn = Connection::open(path).unwrap();
    conn.execute(
        "UPDATE archived_turns SET created_at = 10 WHERE session_id = 's-alpha' AND turn_index = 0",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE archived_turns SET created_at = 20 WHERE session_id = 's-alpha' AND turn_index = 1",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE archived_turns SET created_at = 30 WHERE session_id = 's-beta' AND turn_index = 0",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE archived_turns SET created_at = 40 WHERE session_id = 's-beta' AND turn_index = 1",
        [],
    )
    .unwrap();
}

#[test]
fn archive_help_lists_subcommands_and_rejects_unknown_input_with_usage() {
    let dir = unique_dir("help");
    let db = dir.join("missing.sqlite");
    let help = run_archive(&dir, &db, &["--help"]);
    assert!(help.status.success());
    let help_text = stdout(&help);
    assert!(help_text.contains("tacet archive search"));
    assert!(help_text.contains("tacet archive summary <session_id>"));
    assert!(help_text.contains("--snippet-chars"));
    assert!(help_text.contains("--max-chars"));
    assert!(!db.exists());

    let unknown_sub = run_archive(&dir, &db, &["bogus"]);
    assert_eq!(unknown_sub.status.code(), Some(1));
    assert!(stderr(&unknown_sub).contains("Usage: tacet archive"));
    assert!(stderr(&unknown_sub).contains("unknown archive subcommand"));

    let unknown_flag = run_archive(&dir, &db, &["search", "--bogus"]);
    assert_eq!(unknown_flag.status.code(), Some(1));
    assert!(stderr(&unknown_flag).contains("Usage: tacet archive"));
    assert!(stderr(&unknown_flag).contains("unknown search option"));

    let bad_summary = run_archive(&dir, &db, &["summary"]);
    assert_eq!(bad_summary.status.code(), Some(1));
    assert!(stderr(&bad_summary).contains("Usage: tacet archive"));

    let bad_number = run_archive(&dir, &db, &["search", "--limit", "many"]);
    assert_eq!(bad_number.status.code(), Some(1));
    assert!(stderr(&bad_number).contains("invalid --limit"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn archive_search_json_clamps_bounds_filters_and_never_returns_raw_payloads() {
    let dir = unique_dir("search_json");
    let db = dir.join("sessions.sqlite");
    seed_database(&db);

    let all = run_archive(
        &dir,
        &db,
        &[
            "search",
            "--limit",
            "9999",
            "--snippet-chars",
            "9999",
            "--json",
        ],
    );
    assert!(all.status.success(), "stderr: {}", stderr(&all));
    let report: Value = serde_json::from_str(&stdout(&all)).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["limit"], MAX_ARCHIVE_SEARCH_RESULTS);
    assert_eq!(report["snippet_chars"], 512);
    assert_eq!(report["count"], 4);
    let matches = report["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 4);
    assert_eq!(matches[0]["session_id"], "s-beta");
    assert_eq!(matches[0]["turn_index"], 1);
    assert_eq!(matches[0]["created_at"], 40);
    assert!(matches
        .iter()
        .all(|hit| hit["snippet"].as_str().unwrap().chars().count() <= 512));
    assert!(!stdout(&all).contains("ARCHIVED_PAYLOAD_SENTINEL"));
    assert!(!stdout(&all).contains("tool_output"));

    let filtered = run_archive(
        &dir,
        &db,
        &[
            "search",
            "ALPHA",
            "--session",
            "s-alpha",
            "--from",
            "10",
            "--to",
            "10",
            "--snippet-chars",
            "12",
            "--json",
        ],
    );
    assert!(filtered.status.success(), "stderr: {}", stderr(&filtered));
    let report: Value = serde_json::from_str(&stdout(&filtered)).unwrap();
    assert_eq!(report["session_id"], "s-alpha");
    assert_eq!(report["created_at_from"], 10);
    assert_eq!(report["created_at_to"], 10);
    assert_eq!(report["count"], 1);
    assert_eq!(report["matches"][0]["turn_index"], 0);
    let snippet = report["matches"][0]["snippet"].as_str().unwrap();
    assert!(snippet.chars().count() <= 12);
    assert!(snippet.to_lowercase().contains("alpha"));

    let unicode = run_archive(&dir, &db, &["search", "CAFÉ", "--json"]);
    assert!(unicode.status.success(), "stderr: {}", stderr(&unicode));
    let report: Value = serde_json::from_str(&stdout(&unicode)).unwrap();
    assert_eq!(report["count"], 1);
    assert_eq!(report["matches"][0]["session_id"], "s-beta");
    assert_eq!(report["matches"][0]["turn_index"], 0);

    let literal = run_archive(&dir, &db, &["search", "100%", "--json"]);
    assert!(literal.status.success());
    let report: Value = serde_json::from_str(&stdout(&literal)).unwrap();
    assert_eq!(report["count"], 1);

    let text = run_archive(&dir, &db, &["search", "café"]);
    assert!(text.status.success(), "stderr: {}", stderr(&text));
    let rendered = stdout(&text);
    assert!(rendered.contains("s-beta"));
    assert!(rendered.contains("turn 0"));
    assert!(rendered.contains("café"));

    let empty_page = run_archive(&dir, &db, &["search", "--limit", "0", "--json"]);
    assert!(
        empty_page.status.success(),
        "stderr: {}",
        stderr(&empty_page)
    );
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&empty_page)).unwrap()["count"],
        0
    );

    let invalid_range = run_archive(&dir, &db, &["search", "--from", "20", "--to", "10"]);
    assert_eq!(invalid_range.status.code(), Some(1));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn archive_summary_json_and_text_are_bounded_and_ignore_archived_payloads() {
    let dir = unique_dir("summary");
    let db = dir.join("sessions.sqlite");
    seed_database(&db);

    let json_output = run_archive(
        &dir,
        &db,
        &["summary", "s-alpha", "--max-chars", "999999", "--json"],
    );
    assert!(
        json_output.status.success(),
        "stderr: {}",
        stderr(&json_output)
    );
    let raw = stdout(&json_output);
    let report: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["session_id"], "s-alpha");
    assert_eq!(report["max_chars"], MAX_SESSION_SUMMARY_CHARS);
    assert_eq!(report["message_count"], 4);
    assert_eq!(report["system_messages"], 1);
    assert_eq!(report["user_messages"], 2);
    assert_eq!(report["assistant_messages"], 1);
    assert_eq!(
        report["included_messages"].as_u64().unwrap()
            + report["omitted_messages"].as_u64().unwrap(),
        4
    );
    assert_eq!(report["truncated"], true);
    let text = report["text"].as_str().unwrap();
    assert!(text.chars().count() <= MAX_SESSION_SUMMARY_CHARS);
    assert!(text.contains("session s-alpha: 4 messages"));
    assert!(!raw.contains("ARCHIVED_PAYLOAD_SENTINEL"));

    let repeat = run_archive(
        &dir,
        &db,
        &["summary", "s-alpha", "--max-chars", "999999", "--json"],
    );
    assert_eq!(stdout(&repeat), raw);

    let tiny = run_archive(
        &dir,
        &db,
        &["summary", "s-alpha", "--max-chars", "60", "--json"],
    );
    assert!(tiny.status.success(), "stderr: {}", stderr(&tiny));
    let report: Value = serde_json::from_str(&stdout(&tiny)).unwrap();
    assert_eq!(report["max_chars"], 60);
    assert!(report["text"].as_str().unwrap().chars().count() <= 60);
    assert_eq!(report["truncated"], true);

    let zero = run_archive(
        &dir,
        &db,
        &["summary", "s-alpha", "--max-chars", "0", "--json"],
    );
    assert!(zero.status.success(), "stderr: {}", stderr(&zero));
    let report: Value = serde_json::from_str(&stdout(&zero)).unwrap();
    assert_eq!(report["text"], "");
    assert_eq!(report["included_messages"], 0);
    assert_eq!(report["omitted_messages"], 4);
    assert_eq!(report["truncated"], true);

    let missing = run_archive(&dir, &db, &["summary", "missing", "--json"]);
    assert!(missing.status.success(), "stderr: {}", stderr(&missing));
    let report: Value = serde_json::from_str(&stdout(&missing)).unwrap();
    assert_eq!(report["message_count"], 0);
    assert_eq!(report["truncated"], false);

    let text_output = run_archive(&dir, &db, &["summary", "s-alpha", "--max-chars", "200"]);
    assert!(
        text_output.status.success(),
        "stderr: {}",
        stderr(&text_output)
    );
    let rendered = stdout(&text_output);
    assert!(rendered.contains("Session s-alpha: 4 messages"));
    assert!(rendered.contains("Included:"));
    assert!(rendered.contains("Truncated: yes"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn archive_commands_do_not_create_a_missing_database() {
    let dir = unique_dir("missing_db");
    let db = dir.join("sessions.sqlite");
    let search = run_archive(&dir, &db, &["search", "text"]);
    assert_eq!(search.status.code(), Some(1));
    assert!(stderr(&search).contains("session database not found"));
    assert!(!db.exists());
    let summary = run_archive(&dir, &db, &["summary", "s-alpha"]);
    assert_eq!(summary.status.code(), Some(1));
    assert!(stderr(&summary).contains("session database not found"));
    assert!(!db.exists());
    assert!(!dir.join(".tacet").exists());
    let _ = fs::remove_dir_all(&dir);
}
