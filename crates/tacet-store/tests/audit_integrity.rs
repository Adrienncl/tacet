use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::Value;
use tacet_store::{
    AuditEventInput, AuditExportQuery, RetentionPolicy, Store, AUDIT_EXPORT_SCHEMA_VERSION,
    AUDIT_GENESIS_HASH, MAX_AUDIT_EXPORT_BYTES, MAX_AUDIT_EXPORT_LIMIT, SCHEMA_VERSION,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_db_path(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "tacet_store_audit_{label}_{}_{ts}_{seq}.sqlite",
        std::process::id()
    ))
}

fn cleanup(path: &Path) {
    let _ = fs::remove_file(path);
}

fn append(store: &mut Store, timestamp: i64, summary: &str) -> i64 {
    store
        .append_audit_event(&AuditEventInput {
            timestamp,
            actor: "api",
            action: "turn_submit",
            session_id: Some("session-1"),
            task_id: None,
            outcome: "success",
            summary,
        })
        .unwrap()
        .id
}

#[test]
fn audit_chain_links_persists_and_detects_tampering() {
    let path = temp_db_path("chain");
    cleanup(&path);
    {
        let mut store = Store::open(&path).unwrap();
        for (timestamp, summary) in [(10, "first"), (20, "second"), (30, "third")] {
            append(&mut store, timestamp, summary);
        }
        let events = store.list_audit_events(10, None).unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[2].prev_hash, AUDIT_GENESIS_HASH);
        assert_eq!(events[1].prev_hash, events[2].entry_hash);
        assert_eq!(events[0].prev_hash, events[1].entry_hash);
        for event in &events {
            assert_eq!(event.entry_hash.len(), 64);
            assert!(event
                .entry_hash
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit()));
        }
        assert_ne!(events[0].entry_hash, events[1].entry_hash);
        let verification = store.verify_audit_chain().unwrap();
        assert!(verification.valid);
        assert_eq!(verification.checked, 3);
        assert_eq!(
            (verification.first_bad_id, verification.reason.as_deref()),
            (None, None)
        );
    }
    {
        let store = Store::open(&path).unwrap();
        let verification = store.verify_audit_chain().unwrap();
        assert!(verification.valid);
        assert_eq!(verification.checked, 3);
    }
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE audit_events SET summary = 'tampered' WHERE id = 2",
            [],
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let verification = store.verify_audit_chain().unwrap();
    assert!(!verification.valid);
    assert_eq!(verification.checked, 2);
    assert_eq!(verification.first_bad_id, Some(2));
    assert_eq!(verification.reason.as_deref(), Some("entry_hash_mismatch"));
    let exported: Value = serde_json::from_str(
        &store
            .export_audit_json(&AuditExportQuery::default())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(exported["integrity"]["valid"], false);
    assert_eq!(exported["integrity"]["first_bad_id"], 2);
    drop(store);
    cleanup(&path);
}

#[test]
fn audit_chain_detects_middle_deletion_and_reordering() {
    let path = temp_db_path("deleted");
    cleanup(&path);
    {
        let mut store = Store::open(&path).unwrap();
        for (timestamp, summary) in [(10, "first"), (20, "second"), (30, "third")] {
            append(&mut store, timestamp, summary);
        }
    }
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute("DELETE FROM audit_events WHERE id = 2", [])
            .unwrap();
    }
    {
        let store = Store::open(&path).unwrap();
        let verification = store.verify_audit_chain().unwrap();
        assert!(!verification.valid);
        assert_eq!(verification.first_bad_id, Some(3));
        assert_eq!(verification.reason.as_deref(), Some("prev_hash_mismatch"));
    }
    cleanup(&path);

    let path = temp_db_path("reordered");
    cleanup(&path);
    {
        let mut store = Store::open(&path).unwrap();
        for (timestamp, summary) in [(10, "first"), (20, "second"), (30, "third")] {
            append(&mut store, timestamp, summary);
        }
    }
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "UPDATE audit_events SET id = -2 WHERE id = 2;
             UPDATE audit_events SET id = 2 WHERE id = 3;
             UPDATE audit_events SET id = 3 WHERE id = -2;",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let verification = store.verify_audit_chain().unwrap();
    assert!(!verification.valid);
    assert_eq!(verification.reason.as_deref(), Some("entry_hash_mismatch"));
    drop(store);
    cleanup(&path);
}

#[test]
fn audit_chain_survives_retention_eviction_boundary() {
    let policy = RetentionPolicy {
        max_audit_events: 2,
        ..RetentionPolicy::default()
    };
    let mut store = Store::open_in_memory_with_retention(policy).unwrap();
    let mut ids = Vec::new();
    for index in 0..4 {
        ids.push(append(
            &mut store,
            i64::from(index),
            &format!("event-{index}"),
        ));
    }
    let kept = store.list_audit_events(10, None).unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!((kept[1].id, kept[0].id), (ids[2], ids[3]));
    assert_ne!(kept[1].prev_hash, AUDIT_GENESIS_HASH);
    assert_eq!(kept[0].prev_hash, kept[1].entry_hash);
    let verification = store.verify_audit_chain().unwrap();
    assert!(verification.valid);
    assert_eq!(verification.checked, 2);

    append(&mut store, 10, "event-4");
    let verification = store.verify_audit_chain().unwrap();
    assert!(verification.valid);
    assert_eq!(verification.checked, 2);
}

#[test]
fn audit_export_is_bounded_filtered_redacted_and_deterministic() {
    let mut store = Store::open_in_memory().unwrap();
    let secret_summary =
        "token=verysecretvalue api_key=sk-synthetic-1234567890abcdef \"quoted\" \\ slash";
    append(&mut store, 10, "first");
    append(&mut store, 20, secret_summary);
    append(&mut store, 30, "third");
    let events = store.list_audit_events(10, None).unwrap();
    let middle_id = events[1].id;
    let newest_id = events[0].id;

    let first = store
        .export_audit_json(&AuditExportQuery::default())
        .unwrap();
    let second = store
        .export_audit_json(&AuditExportQuery::default())
        .unwrap();
    assert_eq!(first, second, "export must be deterministic");
    let parsed: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(parsed["schema_version"], AUDIT_EXPORT_SCHEMA_VERSION);
    assert_eq!(parsed["store_schema_version"], SCHEMA_VERSION);
    assert_eq!(parsed["filters"]["limit"], 100);
    assert_eq!(parsed["truncated"], false);
    assert_eq!(parsed["events"].as_array().unwrap().len(), 3);
    assert_eq!(parsed["events"][0]["id"], newest_id);
    assert_eq!(parsed["integrity"]["valid"], true);
    assert_eq!(parsed["integrity"]["checked"], 3);
    assert_eq!(
        parsed["events"][0]["prev_hash"],
        parsed["events"][1]["entry_hash"]
    );
    let exported_text = first.as_str();
    assert!(!exported_text.contains("verysecretvalue"));
    assert!(!exported_text.contains("sk-synthetic"));
    assert!(parsed["events"][1]["summary"]
        .as_str()
        .unwrap()
        .contains("[redacted]"));

    let paged: Value = serde_json::from_str(
        &store
            .export_audit_json(&AuditExportQuery {
                limit: 2,
                before_id: Some(newest_id),
                ..Default::default()
            })
            .unwrap(),
    )
    .unwrap();
    let paged_events = paged["events"].as_array().unwrap();
    assert_eq!(paged_events.len(), 2);
    assert_eq!(paged_events[0]["id"], middle_id);
    assert_eq!(paged["truncated"], false);
    assert_eq!(paged["filters"]["before_id"], newest_id);

    let range: Value = serde_json::from_str(
        &store
            .export_audit_json(&AuditExportQuery {
                timestamp_from: Some(20),
                timestamp_to: Some(20),
                ..Default::default()
            })
            .unwrap(),
    )
    .unwrap();
    let range_events = range["events"].as_array().unwrap();
    assert_eq!(range_events.len(), 1);
    assert_eq!(range_events[0]["id"], middle_id);

    let capped: Value = serde_json::from_str(
        &store
            .export_audit_json(&AuditExportQuery {
                limit: usize::MAX,
                ..Default::default()
            })
            .unwrap(),
    )
    .unwrap();
    assert_eq!(capped["events"].as_array().unwrap().len(), 3);
    assert_eq!(capped["truncated"], true);
    assert_eq!(capped["filters"]["limit"], MAX_AUDIT_EXPORT_LIMIT);

    let zero: Value = serde_json::from_str(
        &store
            .export_audit_json(&AuditExportQuery {
                limit: 0,
                ..Default::default()
            })
            .unwrap(),
    )
    .unwrap();
    assert!(zero["events"].as_array().unwrap().is_empty());

    // Byte cap drops oldest events in the page while keeping newest first.
    let mut large = Store::open_in_memory().unwrap();
    let summary = "x".repeat(200);
    for index in 0..MAX_AUDIT_EXPORT_LIMIT {
        large
            .append_audit_event(&AuditEventInput {
                timestamp: index as i64,
                actor: "scheduler",
                action: "scheduled_turn",
                session_id: Some("session-with-a-long-identifier-0123456789"),
                task_id: Some("task-with-a-long-identifier-0123456789"),
                outcome: "success",
                summary: &summary,
            })
            .unwrap();
    }
    let rendered = large
        .export_audit_json(&AuditExportQuery {
            limit: MAX_AUDIT_EXPORT_LIMIT,
            ..Default::default()
        })
        .unwrap();
    assert!(rendered.len() <= MAX_AUDIT_EXPORT_BYTES);
    let parsed: Value = serde_json::from_str(&rendered).unwrap();
    assert_eq!(parsed["truncated"], true);
    assert!(parsed["events"].as_array().unwrap().len() < MAX_AUDIT_EXPORT_LIMIT);
    assert!(!parsed["events"].as_array().unwrap().is_empty());
}
