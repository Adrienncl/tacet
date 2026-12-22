use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::json;
use tacet_store::{
    ArchiveSearchQuery, MessageRole, RetentionPolicy, Store,
    DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION, MAX_ARCHIVE_SEARCH_RESULTS,
    MAX_ARCHIVE_SEARCH_SNIPPET_CHARS, MAX_SESSION_SUMMARY_CHARS,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_db_path(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "tacet_store_resume_{label}_{}_{ts}_{seq}.sqlite",
        std::process::id()
    ))
}

fn cleanup(path: &Path) {
    let _ = fs::remove_file(path);
}

#[test]
fn archive_search_filters_session_date_text_wildcards_and_unicode() {
    let mut store = Store::open_in_memory().unwrap();
    for id in ["s1", "s2", "s3"] {
        store.create_session(id).unwrap();
    }
    store
        .append_archived_turn("s1", 0, &json!({"text": "Alpha 100% ready"}))
        .unwrap();
    store
        .append_archived_turn("s1", 1, &json!({"text": "snake_case marker"}))
        .unwrap();
    store
        .append_archived_turn("s2", 0, &json!({"text": "alpha café 😀 boundary"}))
        .unwrap();
    store
        .append_archived_turn("s2", 1, &json!({"text": "plain text"}))
        .unwrap();
    store
        .append_archived_turn("s3", 0, &json!({"text": "ALPHA upper"}))
        .unwrap();
    store
        .append_archived_turn("s3", 1, &json!({"text": "snakeXcase marker"}))
        .unwrap();
    store
        .append_archived_turn("s3", 2, &json!({"text": "100X ready"}))
        .unwrap();

    let by_session = store
        .search_archive(&ArchiveSearchQuery {
            session_id: Some("s1"),
            ..ArchiveSearchQuery::new("")
        })
        .unwrap();
    assert_eq!(by_session.len(), 2);
    assert!(by_session.iter().all(|hit| hit.session_id == "s1"));

    let by_text = store
        .search_archive(&ArchiveSearchQuery::new("ALPHA"))
        .unwrap();
    assert_eq!(by_text.len(), 3);
    assert!(by_text
        .iter()
        .all(|hit| hit.snippet.to_lowercase().contains("alpha")));

    let unicode = store
        .search_archive(&ArchiveSearchQuery::new("CAFÉ"))
        .unwrap();
    assert_eq!(unicode.len(), 1);
    assert_eq!(unicode[0].session_id, "s2");
    assert_eq!(unicode[0].turn_index, 0);
    assert!(unicode[0].snippet.contains("café"));

    let percent = store
        .search_archive(&ArchiveSearchQuery::new("100% ready"))
        .unwrap();
    assert_eq!(percent.len(), 1);
    assert_eq!(percent[0].session_id, "s1");
    assert_eq!(percent[0].turn_index, 0);

    let underscore = store
        .search_archive(&ArchiveSearchQuery::new("snake_case"))
        .unwrap();
    assert_eq!(underscore.len(), 1);
    assert_eq!(underscore[0].session_id, "s1");
    assert_eq!(underscore[0].turn_index, 1);

    let all_recent = store
        .search_archive(&ArchiveSearchQuery::new("   "))
        .unwrap();
    assert_eq!(all_recent.len(), 7);

    assert!(store
        .search_archive(&ArchiveSearchQuery::new("not-present-anywhere"))
        .unwrap()
        .is_empty());
    let missing_date = store
        .search_archive(&ArchiveSearchQuery {
            created_at_from: Some(i64::MAX - 1),
            created_at_to: Some(i64::MAX),
            ..ArchiveSearchQuery::new("")
        })
        .unwrap();
    assert!(missing_date.is_empty());
}

#[test]
fn archive_search_date_range_snippet_bounds_and_result_caps() {
    let path = temp_db_path("archive-range");
    cleanup(&path);
    {
        let mut store = Store::open(&path).unwrap();
        store.create_session("s-range").unwrap();
        store
            .append_archived_turn("s-range", 0, &json!({"text": "first unique"}))
            .unwrap();
        store
            .append_archived_turn("s-range", 1, &json!({"text": "second unique"}))
            .unwrap();
        store
            .append_archived_turn("s-range", 2, &json!({"text": "third unique"}))
            .unwrap();

        let long_payload = json!({
            "text": format!("start {} target {} end", "é".repeat(400), "😀".repeat(100))
        });
        store.create_session("s-snippet").unwrap();
        store
            .append_archived_turn("s-snippet", 0, &long_payload)
            .unwrap();
    }
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE archived_turns SET created_at = 10 WHERE session_id = 's-range' AND turn_index = 0",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE archived_turns SET created_at = 20 WHERE session_id = 's-range' AND turn_index = 1",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE archived_turns SET created_at = 30 WHERE session_id = 's-range' AND turn_index = 2",
            [],
        )
        .unwrap();
    }

    let store = Store::open(&path).unwrap();
    let ranged = store
        .search_archive(&ArchiveSearchQuery {
            created_at_from: Some(20),
            created_at_to: Some(30),
            ..ArchiveSearchQuery::new("")
        })
        .unwrap();
    assert_eq!(
        ranged
            .iter()
            .map(|hit| (hit.turn_index, hit.created_at))
            .collect::<Vec<_>>(),
        vec![(2, 30), (1, 20)]
    );

    let exact_date = store
        .search_archive(&ArchiveSearchQuery {
            session_id: Some("s-range"),
            created_at_from: Some(20),
            created_at_to: Some(20),
            ..ArchiveSearchQuery::new("")
        })
        .unwrap();
    assert_eq!(exact_date.len(), 1);
    assert_eq!(exact_date[0].turn_index, 1);

    assert!(store
        .search_archive(&ArchiveSearchQuery {
            created_at_from: Some(11),
            created_at_to: Some(19),
            ..ArchiveSearchQuery::new("")
        })
        .unwrap()
        .is_empty());

    let tiny = store
        .search_archive(&ArchiveSearchQuery {
            snippet_chars: 12,
            ..ArchiveSearchQuery::new("target")
        })
        .unwrap();
    assert_eq!(tiny.len(), 1);
    assert!(tiny[0].snippet.chars().count() <= 12);
    assert!(tiny[0].snippet.contains("target"));

    let huge_snippet = store
        .search_archive(&ArchiveSearchQuery {
            snippet_chars: usize::MAX,
            ..ArchiveSearchQuery::new("start")
        })
        .unwrap();
    assert_eq!(huge_snippet.len(), 1);
    assert!(huge_snippet[0].snippet.chars().count() <= MAX_ARCHIVE_SEARCH_SNIPPET_CHARS);

    let zero_snippet = store
        .search_archive(&ArchiveSearchQuery {
            session_id: Some("s-range"),
            snippet_chars: 0,
            limit: 1,
            ..ArchiveSearchQuery::new("")
        })
        .unwrap();
    assert_eq!(zero_snippet.len(), 1);
    assert!(zero_snippet[0].snippet.is_empty());

    drop(store);
    cleanup(&path);

    let policy = RetentionPolicy::new(32, 200, DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION).unwrap();
    let mut many = Store::open_in_memory_with_retention(policy).unwrap();
    many.create_session("s-many").unwrap();
    let total_rows = MAX_ARCHIVE_SEARCH_RESULTS as u32 + 3;
    for turn in 0..total_rows {
        many.append_archived_turn("s-many", turn, &json!({"n": turn}))
            .unwrap();
    }
    let capped = many
        .search_archive(&ArchiveSearchQuery {
            session_id: Some("s-many"),
            limit: usize::MAX,
            ..ArchiveSearchQuery::new("")
        })
        .unwrap();
    assert_eq!(capped.len(), MAX_ARCHIVE_SEARCH_RESULTS);
    assert_eq!(capped[0].turn_index, total_rows - 1);

    let limited = many
        .search_archive(&ArchiveSearchQuery {
            session_id: Some("s-many"),
            limit: 2,
            ..ArchiveSearchQuery::new("")
        })
        .unwrap();
    assert_eq!(limited.len(), 2);
    assert_eq!(
        limited.iter().map(|hit| hit.turn_index).collect::<Vec<_>>(),
        vec![total_rows - 1, total_rows - 2]
    );
}

#[test]
fn deterministic_session_summary_is_bounded_and_ignores_archive_payloads() {
    let mut store = Store::open_in_memory().unwrap();
    store.create_session("empty").unwrap();
    let empty = store.summarize_session("empty", 500).unwrap();
    assert_eq!(empty.message_count, 0);
    assert_eq!(empty.system_messages, 0);
    assert_eq!(empty.user_messages, 0);
    assert_eq!(empty.assistant_messages, 0);
    assert_eq!(empty.included_messages, 0);
    assert_eq!(empty.omitted_messages, 0);
    assert!(!empty.truncated);
    assert!(empty.text.chars().count() <= 500);
    assert!(empty.text.contains("0 messages"));

    let missing = store.summarize_session("does-not-exist", 500).unwrap();
    assert_eq!(missing.message_count, 0);
    assert_eq!(
        missing.text,
        "session does-not-exist: 0 messages (system=0, user=0, assistant=0)"
    );
    assert!(store.summarize_session("empty", 0).unwrap().text.is_empty());

    store.create_session("s-sum").unwrap();
    store
        .append_message("s-sum", MessageRole::System, "system rules\nsecond line")
        .unwrap();
    store
        .append_message("s-sum", MessageRole::User, "question one")
        .unwrap();
    store
        .append_message(
            "s-sum",
            MessageRole::Assistant,
            &format!("answer one {}", "é".repeat(300)),
        )
        .unwrap();
    store
        .append_message("s-sum", MessageRole::User, "question two")
        .unwrap();
    store
        .append_message("s-sum", MessageRole::Assistant, "answer two")
        .unwrap();
    store
        .append_archived_turn(
            "s-sum",
            0,
            &json!({"tool_output": "ARCHIVED_SECRET_MARKER should never leak"}),
        )
        .unwrap();

    let first = store.summarize_session("s-sum", 400).unwrap();
    let second = store.summarize_session("s-sum", 400).unwrap();
    assert_eq!(first, second);
    assert_eq!(first.message_count, 5);
    assert_eq!(first.system_messages, 1);
    assert_eq!(first.user_messages, 2);
    assert_eq!(first.assistant_messages, 2);
    assert_eq!(first.included_messages + first.omitted_messages, 5);
    assert!(first.omitted_messages > 0);
    assert!(first.truncated);
    assert!(first.text.chars().count() <= 400);
    assert!(first.text.contains("session s-sum: 5 messages"));
    assert!(first.text.contains("[0 system]"));
    assert!(first.text.contains("…"));
    assert!(first.text.contains("[omitted "));
    assert!(!first.text.contains("ARCHIVED_SECRET_MARKER"));
    assert!(first.text.contains('\n'));

    let zero_budget = store.summarize_session("s-sum", 0).unwrap();
    assert_eq!(zero_budget.message_count, 5);
    assert_eq!(zero_budget.included_messages, 0);
    assert_eq!(zero_budget.omitted_messages, 5);
    assert!(zero_budget.truncated);
    assert!(zero_budget.text.is_empty());

    store.create_session("s-huge").unwrap();
    for index in 0..30 {
        store
            .append_message(
                "s-huge",
                MessageRole::User,
                &format!("{index} {}", "x".repeat(500)),
            )
            .unwrap();
    }
    let huge = store.summarize_session("s-huge", usize::MAX).unwrap();
    assert!(huge.text.chars().count() <= MAX_SESSION_SUMMARY_CHARS);
    assert!(huge.included_messages < huge.message_count);
    assert!(huge.truncated);
    assert!(huge.omitted_messages > 0);
}

#[test]
fn archive_search_and_summary_persist_across_reopen() {
    let path = temp_db_path("persist");
    cleanup(&path);
    let before_summary;
    {
        let mut store = Store::open(&path).unwrap();
        store.create_session("persist").unwrap();
        store
            .append_message("persist", MessageRole::System, "rules")
            .unwrap();
        store
            .append_message("persist", MessageRole::User, "persisted question")
            .unwrap();
        store
            .append_message("persist", MessageRole::Assistant, "persisted answer")
            .unwrap();
        store
            .append_archived_turn(
                "persist",
                0,
                &json!({"tool": "read_file", "output": "persisted search token"}),
            )
            .unwrap();
        let hits = store
            .search_archive(&ArchiveSearchQuery {
                session_id: Some("persist"),
                ..ArchiveSearchQuery::new("PERSISTED SEARCH")
            })
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "persist");
        assert_eq!(hits[0].turn_index, 0);
        assert!(hits[0].created_at > 0);
        before_summary = store.summarize_session("persist", 300).unwrap();
    }
    let store = Store::open(&path).unwrap();
    let reopened_hits = store
        .search_archive(&ArchiveSearchQuery {
            session_id: Some("persist"),
            ..ArchiveSearchQuery::new("PERSISTED SEARCH")
        })
        .unwrap();
    assert_eq!(reopened_hits.len(), 1);
    assert_eq!(reopened_hits[0].turn_index, 0);
    let after_summary = store.summarize_session("persist", 300).unwrap();
    assert_eq!(after_summary, before_summary);
    assert!(after_summary.text.contains("persisted question"));
    assert!(after_summary.text.contains("persisted answer"));
    drop(store);
    cleanup(&path);
}
