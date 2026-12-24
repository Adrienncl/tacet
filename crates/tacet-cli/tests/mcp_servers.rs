//! End-to-end JSON-RPC 2.0 stdio integration tests for the built-in
//! `tacet mcp <files|email|calendar>` servers.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use tacet_tools::mcp::{McpClient, McpNetworkPolicy, McpServerConfig, DEFAULT_MAX_RESPONSE_BYTES};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tacet_mcp_srv_{label}_{}_{ts}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn server_cfg(args: Vec<String>, env: BTreeMap<String, String>) -> McpServerConfig {
    McpServerConfig {
        command: env!("CARGO_BIN_EXE_tacet").to_string(),
        args,
        env,
        timeout_ms: 5_000,
        network: McpNetworkPolicy::Host,
        max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        sandbox_masked_paths: Vec::new(),
    }
}

#[tokio::test]
async fn mcp_files_lists_searches_reads_and_blocks_traversal_and_symlinks() {
    let outer = temp_dir("files_outer");
    let root = outer.join("docs");
    let secret_outside = outer.join("outside.txt");
    fs::create_dir_all(root.join("notes")).unwrap();
    fs::write(&secret_outside, "TOP_SECRET_OUTSIDE").unwrap();
    fs::write(root.join("hello.txt"), "hello everyday assistant world").unwrap();
    fs::write(
        root.join("notes/todo.md"),
        "- review agenda\n- send reply\n",
    )
    .unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret_outside, root.join("escape_link.txt")).unwrap();
    }

    let mut client = McpClient::connect(server_cfg(
        vec![
            "mcp".to_string(),
            "files".to_string(),
            "--root".to_string(),
            root.to_string_lossy().into_owned(),
            "--read-only-default".to_string(),
        ],
        BTreeMap::new(),
    ))
    .await
    .expect("connect to tacet mcp files");

    let tools = client.list_tools().await.expect("tools/list");
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"list_dir"));
    assert!(names.contains(&"search_files"));
    assert!(names.contains(&"read_file"));
    assert!(names.contains(&"write_file"));
    assert!(names.contains(&"move_file"));
    assert!(names.contains(&"delete_file"));

    let listed = client.call_tool("list_dir", json!({})).await.unwrap();
    assert!(listed.contains("hello.txt"));
    assert!(listed.contains("notes"));

    let searched = client
        .call_tool("search_files", json!({ "query": "agenda" }))
        .await
        .unwrap();
    assert!(searched.contains("notes/todo.md"));

    let read = client
        .call_tool(
            "read_file",
            json!({ "path": "hello.txt", "offset_bytes": 6, "max_bytes": 8 }),
        )
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&read).unwrap();
    assert_eq!(parsed["content"], "everyday");
    assert_eq!(parsed["truncated"], true);

    // Traversal must be refused.
    assert!(client
        .call_tool("read_file", json!({ "path": "../outside.txt" }))
        .await
        .is_err());

    // Absolute path must be refused.
    assert!(client
        .call_tool(
            "read_file",
            json!({ "path": secret_outside.to_string_lossy() })
        )
        .await
        .is_err());

    // Symlink escape must be refused.
    #[cfg(unix)]
    {
        let err = client
            .call_tool("read_file", json!({ "path": "escape_link.txt" }))
            .await
            .unwrap_err();
        assert!(
            err.contains("escapes"),
            "expected symlink escape refusal, got: {err}"
        );
    }

    // Read-only mode must refuse mutating tools.
    for (tool, args) in [
        (
            "write_file",
            json!({ "path": "new.txt", "content": "nope" }),
        ),
        (
            "move_file",
            json!({ "from": "hello.txt", "to": "moved.txt" }),
        ),
        ("delete_file", json!({ "path": "hello.txt" })),
    ] {
        let err = client.call_tool(tool, args).await.unwrap_err();
        assert!(
            err.contains("read-only-default"),
            "expected read-only refusal for {tool}, got: {err}"
        );
    }
    assert!(root.join("hello.txt").is_file());
    assert!(!root.join("new.txt").exists());

    client.shutdown().await.unwrap();
    let _ = fs::remove_dir_all(&outer);
}

#[tokio::test]
async fn mcp_files_allows_write_move_delete_when_not_read_only() {
    let root = temp_dir("files_rw");

    let mut client = McpClient::connect(server_cfg(
        vec![
            "mcp".to_string(),
            "files".to_string(),
            "--root".to_string(),
            root.to_string_lossy().into_owned(),
        ],
        BTreeMap::new(),
    ))
    .await
    .unwrap();

    client
        .call_tool(
            "write_file",
            json!({ "path": "sub/note.txt", "content": "draft content" }),
        )
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(root.join("sub/note.txt")).unwrap(),
        "draft content"
    );

    client
        .call_tool(
            "move_file",
            json!({ "from": "sub/note.txt", "to": "sub/renamed.txt" }),
        )
        .await
        .unwrap();
    assert!(root.join("sub/renamed.txt").is_file());
    assert!(!root.join("sub/note.txt").exists());

    client
        .call_tool("delete_file", json!({ "path": "sub/renamed.txt" }))
        .await
        .unwrap();
    assert!(!root.join("sub/renamed.txt").exists());

    client.shutdown().await.unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn mcp_email_and_calendar_refuse_token_on_argv() {
    for sub in ["email", "calendar"] {
        let out = Command::new(env!("CARGO_BIN_EXE_tacet"))
            .args(["mcp", sub, "--token", "should-be-refused"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{sub} must refuse --token on argv");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("TACET_"),
            "expected env var hint for {sub}, got: {stderr}"
        );
    }
}

#[tokio::test]
async fn mcp_email_maildir_lists_searches_reads_drafts_and_gates_send() {
    let maildir = temp_dir("email_maildir");
    fs::create_dir_all(maildir.join("new")).unwrap();
    fs::write(
        maildir.join("new/msg1.eml"),
        "From: alice@example.com\r\nTo: assistant@example.com\r\nSubject: Weekly sync notes\r\nMessage-ID: <sync-1@example.com>\r\nDate: Mon, 01 Dec 2026 09:00:00 +0000\r\n\r\nPlease prepare the project summary before Friday.\r\n",
    )
    .unwrap();
    fs::write(
        maildir.join("new/msg2.json"),
        serde_json::to_string_pretty(&json!({
            "id": "invoice-42",
            "folder": "INBOX",
            "from": "billing@example.com",
            "to": "assistant@example.com",
            "subject": "Invoice #42",
            "date": "2026-12-02",
            "body": "Total due: 42.00"
        }))
        .unwrap(),
    )
    .unwrap();

    let secret = "synthetic-email-env-secret";
    let env = BTreeMap::from([("TACET_EMAIL_TOKEN".to_string(), secret.to_string())]);

    let mut client = McpClient::connect(server_cfg(
        vec![
            "mcp".to_string(),
            "email".to_string(),
            "--maildir".to_string(),
            maildir.to_string_lossy().into_owned(),
            "--account".to_string(),
            "assistant@example.com".to_string(),
            "--read-only-default".to_string(),
        ],
        env,
    ))
    .await
    .unwrap();

    let listed = client.call_tool("list_messages", json!({})).await.unwrap();
    assert!(listed.contains("Weekly sync notes"));
    assert!(listed.contains("Invoice #42"));
    assert!(!listed.contains(secret));

    let searched = client
        .call_tool("search_messages", json!({ "query": "friday" }))
        .await
        .unwrap();
    assert!(searched.contains("sync-1@example.com"));
    assert!(!searched.contains("invoice-42"));

    let read = client
        .call_tool("read_message", json!({ "id": "invoice-42" }))
        .await
        .unwrap();
    assert!(read.contains("Total due: 42.00"));

    let draft = client
        .call_tool(
            "create_draft",
            json!({
                "to": "alice@example.com",
                "subject": "Re: Weekly sync notes",
                "body": "Draft attached."
            }),
        )
        .await
        .unwrap();
    assert!(draft.contains("draft_created"));
    assert!(maildir.join("drafts").is_dir());

    let send_err = client
        .call_tool(
            "send_message",
            json!({
                "to": "alice@example.com",
                "subject": "Blocked",
                "body": "Should fail in read-only mode."
            }),
        )
        .await
        .unwrap_err();
    assert!(send_err.contains("read-only-default"));

    client.shutdown().await.unwrap();
    let _ = fs::remove_dir_all(&maildir);
}

#[tokio::test]
async fn mcp_calendar_ics_lists_finds_conflicts_and_gates_create() {
    let dir = temp_dir("calendar_ics");
    let ics_file = dir.join("events.ics");
    fs::write(
        &ics_file,
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n\
BEGIN:VEVENT\r\nUID:evt-1\r\nSUMMARY:Morning Standup\r\nDTSTART:20261224T090000Z\r\nDTEND:20261224T093000Z\r\nLOCATION:Room A\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:evt-2\r\nSUMMARY:Design Review\r\nDTSTART:20261224T140000Z\r\nDTEND:20261224T150000Z\r\nEND:VEVENT\r\n\
END:VCALENDAR\r\n",
    )
    .unwrap();

    let env = BTreeMap::from([(
        "TACET_CALENDAR_TOKEN".to_string(),
        "synthetic-cal-env-secret".to_string(),
    )]);

    // Read-only mode
    let mut ro_client = McpClient::connect(server_cfg(
        vec![
            "mcp".to_string(),
            "calendar".to_string(),
            "--ics".to_string(),
            ics_file.to_string_lossy().into_owned(),
            "--timezone".to_string(),
            "UTC".to_string(),
            "--read-only-default".to_string(),
        ],
        env.clone(),
    ))
    .await
    .unwrap();

    let listed = ro_client.call_tool("list_events", json!({})).await.unwrap();
    assert!(listed.contains("Morning Standup"));
    assert!(listed.contains("Design Review"));
    assert!(!listed.contains("synthetic-cal-env-secret"));

    let conflict = ro_client
        .call_tool(
            "find_conflicts",
            json!({ "start": "2026-12-24T09:15:00Z", "end": "2026-12-24T10:00:00Z" }),
        )
        .await
        .unwrap();
    let conflict_json: serde_json::Value = serde_json::from_str(&conflict).unwrap();
    assert_eq!(conflict_json["has_conflicts"], true);
    assert_eq!(conflict_json["count"], 1);
    assert_eq!(conflict_json["conflicts"][0]["uid"], "evt-1");

    let clear = ro_client
        .call_tool(
            "find_conflicts",
            json!({ "start": "2026-12-24T11:00:00Z", "end": "2026-12-24T12:00:00Z" }),
        )
        .await
        .unwrap();
    let clear_json: serde_json::Value = serde_json::from_str(&clear).unwrap();
    assert_eq!(clear_json["has_conflicts"], false);

    let err = ro_client
        .call_tool(
            "create_event",
            json!({
                "summary": "Blocked",
                "start": "2026-12-24T16:00:00Z",
                "end": "2026-12-24T17:00:00Z"
            }),
        )
        .await
        .unwrap_err();
    assert!(err.contains("read-only-default"));
    ro_client.shutdown().await.unwrap();

    // Writable mode persists a new VEVENT
    let mut rw_client = McpClient::connect(server_cfg(
        vec![
            "mcp".to_string(),
            "calendar".to_string(),
            "--ics".to_string(),
            ics_file.to_string_lossy().into_owned(),
        ],
        env,
    ))
    .await
    .unwrap();

    let created = rw_client
        .call_tool(
            "create_event",
            json!({
                "uid": "evt-3",
                "summary": "Coffee Chat",
                "start": "2026-12-24T16:00:00Z",
                "end": "2026-12-24T16:30:00Z"
            }),
        )
        .await
        .unwrap();
    assert!(created.contains("created"));

    let updated = rw_client.call_tool("list_events", json!({})).await.unwrap();
    assert!(updated.contains("Coffee Chat"));
    assert!(updated.contains("evt-3"));

    // UID injection must be refused.
    let bad_uid = rw_client
        .call_tool(
            "create_event",
            json!({
                "uid": "evt-bad\r\nSUMMARY:Injected",
                "summary": "Blocked",
                "start": "2026-12-24T17:00:00Z",
                "end": "2026-12-24T17:30:00Z"
            }),
        )
        .await
        .unwrap_err();
    assert!(bad_uid.contains("control") || bad_uid.contains("CR"));

    // Append path preserves location and description.
    rw_client
        .call_tool(
            "create_event",
            json!({
                "uid": "evt-4",
                "summary": "Sync",
                "start": "2026-12-24T18:00:00Z",
                "end": "2026-12-24T18:30:00Z",
                "location": "Room 42",
                "description": "Quarterly planning"
            }),
        )
        .await
        .unwrap();
    let updated_with_meta = rw_client.call_tool("list_events", json!({})).await.unwrap();
    assert!(updated_with_meta.contains("Room 42"));
    assert!(updated_with_meta.contains("Quarterly planning"));
    rw_client.shutdown().await.unwrap();

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mcp_files_blocks_sensitive_files_and_dangling_symlinks() {
    let outer = temp_dir("files_sensitive_outer");
    let root = outer.join("docs");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join(".tacet")).unwrap();
    fs::write(root.join(".env"), "API_KEY=synthetic-secret").unwrap();
    fs::write(root.join(".env.local"), "LOCAL_KEY=synthetic-secret").unwrap();
    fs::write(root.join(".git/config"), "[core]").unwrap();
    fs::write(root.join(".tacet/mcp.json"), "{}").unwrap();
    fs::write(root.join("public.txt"), "visible content").unwrap();

    #[cfg(unix)]
    {
        let nonexistent_outside = outer.join("never_existed_dir");
        std::os::unix::fs::symlink(&nonexistent_outside, root.join("dangling_dir")).unwrap();
    }

    let mut client = McpClient::connect(server_cfg(
        vec![
            "mcp".to_string(),
            "files".to_string(),
            "--root".to_string(),
            root.to_string_lossy().into_owned(),
        ],
        BTreeMap::new(),
    ))
    .await
    .unwrap();

    let listed = client.call_tool("list_dir", json!({})).await.unwrap();
    assert!(listed.contains("public.txt"));
    assert!(!listed.contains(".env"));
    assert!(!listed.contains(".git"));
    assert!(!listed.contains(".tacet"));

    let searched = client
        .call_tool("search_files", json!({ "query": "synthetic-secret" }))
        .await
        .unwrap();
    assert!(!searched.contains(".env"));

    for bad_path in [".env", ".env.local", ".git/config", ".tacet/mcp.json"] {
        assert!(
            client
                .call_tool("read_file", json!({ "path": bad_path }))
                .await
                .is_err(),
            "expected read_file refusal for {bad_path}"
        );
        assert!(
            client
                .call_tool("write_file", json!({ "path": bad_path, "content": "x" }))
                .await
                .is_err(),
            "expected write_file refusal for {bad_path}"
        );
        assert!(
            client
                .call_tool("delete_file", json!({ "path": bad_path }))
                .await
                .is_err(),
            "expected delete_file refusal for {bad_path}"
        );
    }
    assert!(client
        .call_tool("move_file", json!({ "from": "public.txt", "to": ".env" }))
        .await
        .is_err());

    #[cfg(unix)]
    {
        let err = client
            .call_tool(
                "write_file",
                json!({ "path": "dangling_dir/escape.txt", "content": "nope" }),
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("symlink"),
            "expected dangling symlink refusal, got: {err}"
        );
    }

    client.shutdown().await.unwrap();
    let _ = fs::remove_dir_all(&outer);
}

#[tokio::test]
async fn mcp_email_and_calendar_refuse_remote_plaintext_credentials() {
    let mut email_client = McpClient::connect(server_cfg(
        vec![
            "mcp".to_string(),
            "email".to_string(),
            "--imap-host".to_string(),
            "imap.example.com".to_string(),
            "--smtp-host".to_string(),
            "smtp.example.com".to_string(),
            "--account".to_string(),
            "assistant@example.com".to_string(),
        ],
        BTreeMap::from([(
            "TACET_EMAIL_TOKEN".to_string(),
            "synthetic-secret".to_string(),
        )]),
    ))
    .await
    .unwrap();
    let imap_err = email_client
        .call_tool("list_messages", json!({}))
        .await
        .unwrap_err();
    assert!(imap_err.contains("plaintext IMAP"));
    let smtp_err = email_client
        .call_tool(
            "send_message",
            json!({ "to": "bob@example.com", "subject": "hi", "body": "test" }),
        )
        .await
        .unwrap_err();
    assert!(smtp_err.contains("plaintext SMTP"));
    email_client.shutdown().await.unwrap();

    let mut cal_client = McpClient::connect(server_cfg(
        vec![
            "mcp".to_string(),
            "calendar".to_string(),
            "--caldav-url".to_string(),
            "http://caldav.example.com/dav/".to_string(),
        ],
        BTreeMap::from([(
            "TACET_CALENDAR_TOKEN".to_string(),
            "synthetic-secret".to_string(),
        )]),
    ))
    .await
    .unwrap();
    let cal_err = cal_client
        .call_tool("list_events", json!({}))
        .await
        .unwrap_err();
    assert!(cal_err.contains("plaintext HTTP"));
    cal_client.shutdown().await.unwrap();
}
