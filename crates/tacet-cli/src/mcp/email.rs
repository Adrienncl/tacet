//! Built-in email stdio MCP server (`tacet mcp email`).
//!
//! Supports:
//! - Local Maildir / JSON snapshot backend via `--maildir <dir>` (great for
//!   offline use and testing).
//! - IMAP/SMTP mode via `--imap-host <host>` and `--smtp-host <host>`.
//!
//! Credentials are read exclusively from the `TACET_EMAIL_TOKEN` environment
//! variable — passing `--token` on the command line is refused to prevent
//! secret exposure in process listings (`ps`).

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::{bounded_arg, output_cap, run_stdio_async, tool_spec};

const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const DEFAULT_LIST_LIMIT: usize = 25;
const MAX_LIST_LIMIT: usize = 100;
const DEFAULT_READ_BYTES: usize = 32 * 1024;
const MAX_READ_BYTES: usize = 128 * 1024;
const MAX_SNIPPET_CHARS: usize = 200;
const NET_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
struct EmailConfig {
    imap_host: Option<String>,
    smtp_host: Option<String>,
    account: Option<String>,
    maildir: Option<PathBuf>,
    read_only: bool,
    token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EmailMessage {
    id: String,
    folder: String,
    from: String,
    to: String,
    subject: String,
    date: String,
    body: String,
}

fn parse_args(args: &[String]) -> Result<EmailConfig, String> {
    let mut imap_host = None;
    let mut smtp_host = None;
    let mut account = None;
    let mut maildir = None;
    let mut read_only = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--imap-host" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "--imap-host requires a hostname".to_string())?;
                imap_host = Some(value.to_string());
                i += 2;
            }
            "--smtp-host" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "--smtp-host requires a hostname".to_string())?;
                smtp_host = Some(value.to_string());
                i += 2;
            }
            "--account" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "--account requires an email address".to_string())?;
                account = Some(value.to_string());
                i += 2;
            }
            "--maildir" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "--maildir requires a directory path".to_string())?;
                maildir = Some(PathBuf::from(value));
                i += 2;
            }
            "--read-only-default" => {
                read_only = true;
                i += 1;
            }
            "--token" => {
                return Err(
                    "refusing --token on argv (secrets must be passed via TACET_EMAIL_TOKEN env var)"
                        .to_string(),
                );
            }
            "-h" | "--help" => {
                return Err(
                    "Usage: tacet mcp email [--imap-host <host>] [--smtp-host <host>] [--account <addr>] [--maildir <dir>] [--read-only-default]"
                        .to_string(),
                );
            }
            other => {
                return Err(format!("unknown option `{}`", bounded_arg(other)));
            }
        }
    }

    let token = std::env::var("TACET_EMAIL_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(EmailConfig {
        imap_host,
        smtp_host,
        account,
        maildir,
        read_only,
        token,
    })
}

fn tool_definitions(read_only: bool) -> Vec<Value> {
    let send_note = if read_only {
        " (disabled in --read-only-default mode)"
    } else {
        " (requires human approval)"
    };
    vec![
        tool_spec(
            "list_messages",
            "List message summaries from a folder (bounded).",
            json!({
                "type": "object",
                "properties": {
                    "folder": { "type": "string", "description": "Folder name (default: 'INBOX')" },
                    "limit": { "type": "integer", "description": "Maximum messages to return (1-100, default: 25)" }
                }
            }),
        ),
        tool_spec(
            "search_messages",
            "Search messages by substring across subject, sender, recipient, and body.",
            json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Case-insensitive search term" },
                    "limit": { "type": "integer", "description": "Maximum matches to return (1-100, default: 25)" }
                }
            }),
        ),
        tool_spec(
            "read_message",
            "Read a single message by ID with bounded body output.",
            json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "description": "Message ID returned by list_messages or search_messages" },
                    "max_bytes": { "type": "integer", "description": "Maximum body bytes to return (1-131072, default: 32768)" }
                }
            }),
        ),
        tool_spec(
            "create_draft",
            "Save a draft email message locally without sending it.",
            json!({
                "type": "object",
                "required": ["to", "subject", "body"],
                "properties": {
                    "to": { "type": "string", "description": "Recipient email address" },
                    "subject": { "type": "string", "description": "Message subject" },
                    "body": { "type": "string", "description": "Plain-text message body" }
                }
            }),
        ),
        tool_spec(
            "send_message",
            &format!("Send an email message{send_note}."),
            json!({
                "type": "object",
                "required": ["to", "subject", "body"],
                "properties": {
                    "to": { "type": "string", "description": "Recipient email address" },
                    "subject": { "type": "string", "description": "Message subject" },
                    "body": { "type": "string", "description": "Plain-text message body" }
                }
            }),
        ),
    ]
}

fn sanitize_header_value(raw: &str) -> String {
    raw.replace(['\r', '\n', '\0'], " ").trim().to_string()
}

fn parse_rfc5322(id: String, folder: String, raw: &str) -> EmailMessage {
    let normalized = raw.replace("\r\n", "\n");
    let (headers_raw, body) = match normalized.split_once("\n\n") {
        Some((h, b)) => (h, b),
        None => (normalized.as_str(), ""),
    };

    let mut from = String::new();
    let mut to = String::new();
    let mut subject = String::new();
    let mut date = String::new();
    let mut msg_id = id;

    let mut current_key = String::new();
    let mut current_val = String::new();

    let flush = |key: &str,
                 val: &str,
                 from: &mut String,
                 to: &mut String,
                 subject: &mut String,
                 date: &mut String,
                 msg_id: &mut String| {
        match key {
            "from" => *from = val.trim().to_string(),
            "to" => *to = val.trim().to_string(),
            "subject" => *subject = val.trim().to_string(),
            "date" => *date = val.trim().to_string(),
            "message-id" => {
                let cleaned = val.trim().trim_matches(|c| c == '<' || c == '>');
                if !cleaned.is_empty() {
                    *msg_id = cleaned.to_string();
                }
            }
            _ => {}
        }
    };

    for line in headers_raw.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            current_val.push(' ');
            current_val.push_str(line.trim());
            continue;
        }
        if !current_key.is_empty() {
            flush(
                &current_key,
                &current_val,
                &mut from,
                &mut to,
                &mut subject,
                &mut date,
                &mut msg_id,
            );
        }
        if let Some((k, v)) = line.split_once(':') {
            current_key = k.trim().to_ascii_lowercase();
            current_val = v.trim().to_string();
        } else {
            current_key.clear();
            current_val.clear();
        }
    }
    if !current_key.is_empty() {
        flush(
            &current_key,
            &current_val,
            &mut from,
            &mut to,
            &mut subject,
            &mut date,
            &mut msg_id,
        );
    }

    EmailMessage {
        id: msg_id,
        folder,
        from,
        to,
        subject,
        date,
        body: body.to_string(),
    }
}

const MAX_MAILDIR_FILE_BYTES: u64 = 512 * 1024;

fn read_bounded_maildir_file(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_MAILDIR_FILE_BYTES {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_MAILDIR_FILE_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    String::from_utf8(buf).ok()
}

fn is_loopback_host(host: &str) -> bool {
    let stripped = host.trim();
    let host_only = if stripped.starts_with('[') {
        stripped
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
    } else {
        stripped.split(':').next().unwrap_or("")
    };
    host_only.eq_ignore_ascii_case("localhost") || host_only == "127.0.0.1" || host_only == "::1"
}

fn escape_imap_quoted(label: &str, value: &str) -> Result<String, String> {
    if value.chars().any(|ch| matches!(ch, '\r' | '\n' | '\0')) {
        return Err(format!(
            "IMAP {label} must not contain CR, LF, or NUL characters"
        ));
    }
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '"') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    Ok(escaped)
}

fn smtp_dot_stuff(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len() + 16);
    for (idx, line) in normalized.split('\n').enumerate() {
        if idx > 0 {
            out.push_str("\r\n");
        }
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
    }
    out
}

fn load_maildir_messages(
    maildir: &Path,
    folder_filter: Option<&str>,
) -> Result<Vec<EmailMessage>, String> {
    if !maildir.is_dir() {
        return Err(format!(
            "maildir `{}` does not exist or is not a directory",
            maildir.display()
        ));
    }
    let mut messages = Vec::new();
    let subdirs: &[(&str, &str)] = &[
        ("INBOX", "new"),
        ("INBOX", "cur"),
        ("drafts", "drafts"),
        ("sent", "sent"),
    ];

    for (logical_folder, subdir) in subdirs {
        if let Some(filter) = folder_filter {
            if !logical_folder.eq_ignore_ascii_case(filter) && !subdir.eq_ignore_ascii_case(filter)
            {
                continue;
            }
        }
        let path = maildir.join(subdir);
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        let mut files: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        files.sort();
        for file in files {
            let Some(raw) = read_bounded_maildir_file(&file) else {
                continue;
            };
            let stem = file
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "msg".to_string());
            if file.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(mut parsed) = serde_json::from_str::<EmailMessage>(&raw) {
                    if parsed.id.is_empty() {
                        parsed.id = stem;
                    }
                    if parsed.folder.is_empty() {
                        parsed.folder = logical_folder.to_string();
                    }
                    messages.push(parsed);
                    continue;
                }
            }
            messages.push(parse_rfc5322(stem, logical_folder.to_string(), &raw));
        }
    }

    // Also allow flat .eml/.json files directly inside maildir root for simple snapshot fixtures.
    if folder_filter
        .map(|f| f.eq_ignore_ascii_case("INBOX"))
        .unwrap_or(true)
    {
        if let Ok(entries) = fs::read_dir(maildir) {
            let mut files: Vec<_> = entries.flatten().map(|e| e.path()).collect();
            files.sort();
            for file in files {
                if !file.is_file() {
                    continue;
                }
                let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
                if !matches!(ext, "eml" | "json") {
                    continue;
                }
                let Some(raw) = read_bounded_maildir_file(&file) else {
                    continue;
                };
                let stem = file
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "msg".to_string());
                if ext == "json" {
                    if let Ok(mut parsed) = serde_json::from_str::<EmailMessage>(&raw) {
                        if parsed.id.is_empty() {
                            parsed.id = stem;
                        }
                        if parsed.folder.is_empty() {
                            parsed.folder = "INBOX".to_string();
                        }
                        messages.push(parsed);
                        continue;
                    }
                }
                messages.push(parse_rfc5322(stem, "INBOX".to_string(), &raw));
            }
        }
    }

    Ok(messages)
}

fn summarize_message(msg: &EmailMessage) -> Value {
    let snippet: String = msg
        .body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_SNIPPET_CHARS)
        .collect();
    json!({
        "id": msg.id,
        "folder": msg.folder,
        "from": msg.from,
        "to": msg.to,
        "subject": msg.subject,
        "date": msg.date,
        "snippet": snippet,
    })
}

fn format_rfc5322(from: &str, to: &str, subject: &str, msg_id: &str, body: &str) -> String {
    format!(
        "From: {}\r\nTo: {}\r\nSubject: {}\r\nMessage-ID: <{}>\r\n\r\n{}",
        sanitize_header_value(from),
        sanitize_header_value(to),
        sanitize_header_value(subject),
        sanitize_header_value(msg_id),
        body
    )
}

fn generate_id(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}-{}-{nanos}", std::process::id())
}

fn host_with_default_port(host: &str, default_port: u16) -> String {
    if host.contains(':') {
        host.to_string()
    } else {
        format!("{host}:{default_port}")
    }
}

async fn imap_fetch_messages(cfg: &EmailConfig, limit: usize) -> Result<Vec<EmailMessage>, String> {
    let host = cfg
        .imap_host
        .as_deref()
        .ok_or_else(|| "no --maildir or --imap-host configured".to_string())?;
    let account = cfg
        .account
        .as_deref()
        .ok_or_else(|| "IMAP mode requires --account".to_string())?;
    let token = cfg
        .token
        .as_deref()
        .ok_or_else(|| "IMAP mode requires TACET_EMAIL_TOKEN environment variable".to_string())?;

    if !is_loopback_host(host) {
        return Err(
            "refusing plaintext IMAP connection to non-loopback host; use --maildir or wait for TLS support"
                .to_string(),
        );
    }

    let addr = host_with_default_port(host, 143);
    let stream = timeout(NET_TIMEOUT, TcpStream::connect(&addr))
        .await
        .map_err(|_| format!("IMAP connection to `{host}` timed out"))?
        .map_err(|err| format!("IMAP connection to `{host}` failed: {err}"))?;

    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    // Greeting
    timeout(NET_TIMEOUT, reader.read_line(&mut line))
        .await
        .map_err(|_| "IMAP greeting timed out".to_string())?
        .map_err(|err| format!("IMAP greeting failed: {err}"))?;

    // Login (reject CR/LF/NUL, escape backslash and double quote; never include token in errors)
    let escaped_account = escape_imap_quoted("account", account)?;
    let escaped_token = escape_imap_quoted("token", token)?;
    let login_cmd = format!("A1 LOGIN \"{escaped_account}\" \"{escaped_token}\"\r\n");
    write_half
        .write_all(login_cmd.as_bytes())
        .await
        .map_err(|err| format!("IMAP LOGIN write failed: {err}"))?;
    let login_resp = read_imap_tagged(&mut reader, "A1").await?;
    if !login_resp.ok {
        return Err("IMAP authentication failed".to_string());
    }

    write_half
        .write_all(b"A2 SELECT INBOX\r\n")
        .await
        .map_err(|err| format!("IMAP SELECT write failed: {err}"))?;
    let select_resp = read_imap_tagged(&mut reader, "A2").await?;
    if !select_resp.ok {
        return Err("IMAP SELECT INBOX failed".to_string());
    }

    let range = format!("1:{}", limit.max(1));
    let fetch_cmd = format!("A3 FETCH {range} (RFC822.HEADER)\r\n");
    write_half
        .write_all(fetch_cmd.as_bytes())
        .await
        .map_err(|err| format!("IMAP FETCH write failed: {err}"))?;
    let fetch_resp = read_imap_tagged(&mut reader, "A3").await?;
    let _ = write_half.write_all(b"A4 LOGOUT\r\n").await;

    let mut messages = Vec::new();
    let raw_joined = fetch_resp.lines.join("\n");
    for (idx, chunk) in raw_joined.split("* ").skip(1).enumerate() {
        if chunk.contains("FETCH") {
            let body = chunk.split_once('\n').map(|(_, rest)| rest).unwrap_or("");
            messages.push(parse_rfc5322(
                format!("imap-{}", idx + 1),
                "INBOX".to_string(),
                body,
            ));
        }
        if messages.len() >= limit {
            break;
        }
    }
    Ok(messages)
}

struct ImapTaggedResponse {
    ok: bool,
    lines: Vec<String>,
}

async fn read_imap_tagged(
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    tag: &str,
) -> Result<ImapTaggedResponse, String> {
    let mut lines = Vec::new();
    let mut total_bytes = 0usize;
    loop {
        let mut buf = String::new();
        let n = timeout(NET_TIMEOUT, reader.read_line(&mut buf))
            .await
            .map_err(|_| format!("IMAP response for {tag} timed out"))?
            .map_err(|err| format!("IMAP read error: {err}"))?;
        if n == 0 {
            return Ok(ImapTaggedResponse { ok: false, lines });
        }
        total_bytes += n;
        if total_bytes > MAX_RESPONSE_BYTES {
            return Err("IMAP response exceeded safety limit".to_string());
        }
        let trimmed = buf.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.starts_with(tag) {
            let ok = trimmed
                .strip_prefix(tag)
                .map(|rest| rest.trim_start().starts_with("OK"))
                .unwrap_or(false);
            return Ok(ImapTaggedResponse { ok, lines });
        }
        lines.push(trimmed.to_string());
    }
}

async fn smtp_send(
    cfg: &EmailConfig,
    to: &str,
    subject: &str,
    body: &str,
) -> Result<String, String> {
    let host = cfg
        .smtp_host
        .as_deref()
        .ok_or_else(|| "no --smtp-host configured".to_string())?;
    let from = cfg.account.as_deref().unwrap_or("assistant@example.com");
    if !is_loopback_host(host) {
        return Err(
            "refusing plaintext SMTP connection to non-loopback host; use --maildir or wait for TLS support"
                .to_string(),
        );
    }

    let addr = host_with_default_port(host, 25);

    let stream = timeout(NET_TIMEOUT, TcpStream::connect(&addr))
        .await
        .map_err(|_| format!("SMTP connection to `{host}` timed out"))?
        .map_err(|err| format!("SMTP connection to `{host}` failed: {err}"))?;

    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let expect_prefix = |line: &str, prefix: &str, step: &str| -> Result<(), String> {
        if line.starts_with(prefix) {
            Ok(())
        } else {
            Err(format!("SMTP {step} failed"))
        }
    };

    let mut line = String::new();
    timeout(NET_TIMEOUT, reader.read_line(&mut line))
        .await
        .map_err(|_| "SMTP greeting timed out".to_string())?
        .map_err(|err| format!("SMTP greeting error: {err}"))?;
    expect_prefix(&line, "220", "greeting")?;

    let cmds = [
        ("EHLO tacet.local\r\n".to_string(), "250", "EHLO"),
        (
            format!("MAIL FROM:<{}>\r\n", sanitize_header_value(from)),
            "250",
            "MAIL FROM",
        ),
        (
            format!("RCPT TO:<{}>\r\n", sanitize_header_value(to)),
            "250",
            "RCPT TO",
        ),
        ("DATA\r\n".to_string(), "354", "DATA"),
    ];
    for (cmd, code, step) in cmds {
        write_half
            .write_all(cmd.as_bytes())
            .await
            .map_err(|err| format!("SMTP {step} write failed: {err}"))?;
        line.clear();
        timeout(NET_TIMEOUT, reader.read_line(&mut line))
            .await
            .map_err(|_| format!("SMTP {step} timed out"))?
            .map_err(|err| format!("SMTP {step} read failed: {err}"))?;
        expect_prefix(&line, code, step)?;
    }

    let msg_id = generate_id("sent");
    let message = format_rfc5322(from, to, subject, &msg_id, body);
    let payload = format!("{}\r\n.\r\n", smtp_dot_stuff(&message));
    write_half
        .write_all(payload.as_bytes())
        .await
        .map_err(|err| format!("SMTP body write failed: {err}"))?;
    line.clear();
    timeout(NET_TIMEOUT, reader.read_line(&mut line))
        .await
        .map_err(|_| "SMTP DATA end timed out".to_string())?
        .map_err(|err| format!("SMTP DATA end read failed: {err}"))?;
    expect_prefix(&line, "250", "DATA completion")?;

    let _ = write_half.write_all(b"QUIT\r\n").await;
    Ok(msg_id)
}

async fn load_all_messages(
    cfg: &EmailConfig,
    folder_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<EmailMessage>, String> {
    if let Some(maildir) = &cfg.maildir {
        load_maildir_messages(maildir, folder_filter)
    } else if cfg.imap_host.is_some() {
        imap_fetch_messages(cfg, limit).await
    } else {
        Err("email server requires either --maildir <dir> or --imap-host <host>".to_string())
    }
}

async fn handle_list_messages(cfg: &EmailConfig, args: &Value) -> Result<String, String> {
    let folder = args
        .get("folder")
        .and_then(Value::as_str)
        .unwrap_or("INBOX");
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(1, MAX_LIST_LIMIT))
        .unwrap_or(DEFAULT_LIST_LIMIT);

    let mut messages = load_all_messages(cfg, Some(folder), limit).await?;
    let total = messages.len();
    messages.truncate(limit);
    let summaries: Vec<Value> = messages.iter().map(summarize_message).collect();

    serde_json::to_string_pretty(&json!({
        "folder": folder,
        "total": total,
        "truncated": total > limit,
        "messages": summaries,
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

async fn handle_search_messages(cfg: &EmailConfig, args: &Value) -> Result<String, String> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .ok_or_else(|| "search_messages requires a non-empty 'query'".to_string())?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(1, MAX_LIST_LIMIT))
        .unwrap_or(DEFAULT_LIST_LIMIT);

    let needle = query.to_lowercase();
    let messages = load_all_messages(cfg, None, MAX_LIST_LIMIT).await?;
    let mut matches = Vec::new();
    for msg in &messages {
        let hit = msg.subject.to_lowercase().contains(&needle)
            || msg.from.to_lowercase().contains(&needle)
            || msg.to.to_lowercase().contains(&needle)
            || msg.body.to_lowercase().contains(&needle);
        if hit {
            matches.push(summarize_message(msg));
            if matches.len() >= limit {
                break;
            }
        }
    }

    serde_json::to_string_pretty(&json!({
        "query": query,
        "count": matches.len(),
        "messages": matches,
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

async fn handle_read_message(cfg: &EmailConfig, args: &Value) -> Result<String, String> {
    let id = args
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "read_message requires 'id'".to_string())?;
    let max_bytes = args
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(1, MAX_READ_BYTES))
        .unwrap_or(DEFAULT_READ_BYTES);

    let messages = load_all_messages(cfg, None, MAX_LIST_LIMIT).await?;
    let msg = messages
        .into_iter()
        .find(|m| m.id == id)
        .ok_or_else(|| format!("message `{}` not found", bounded_arg(id)))?;

    let (body, truncated) = super::truncate_utf8(&msg.body, max_bytes);
    serde_json::to_string_pretty(&json!({
        "id": msg.id,
        "folder": msg.folder,
        "from": msg.from,
        "to": msg.to,
        "subject": msg.subject,
        "date": msg.date,
        "truncated": truncated,
        "body": body,
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

fn handle_create_draft(cfg: &EmailConfig, args: &Value) -> Result<String, String> {
    let to = args
        .get("to")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "create_draft requires 'to'".to_string())?;
    let subject = args
        .get("subject")
        .and_then(Value::as_str)
        .ok_or_else(|| "create_draft requires 'subject'".to_string())?;
    let body = args
        .get("body")
        .and_then(Value::as_str)
        .ok_or_else(|| "create_draft requires 'body'".to_string())?;

    let maildir = cfg
        .maildir
        .as_deref()
        .ok_or_else(|| "create_draft requires --maildir <dir>".to_string())?;
    let drafts_dir = maildir.join("drafts");
    fs::create_dir_all(&drafts_dir)
        .map_err(|err| format!("failed to create drafts directory: {err}"))?;

    let id = generate_id("draft");
    let from = cfg.account.as_deref().unwrap_or("assistant@example.com");
    let raw = format_rfc5322(from, to, subject, &id, body);
    let path = drafts_dir.join(format!("{id}.eml"));
    fs::write(&path, raw.as_bytes()).map_err(|err| format!("failed to write draft: {err}"))?;

    serde_json::to_string_pretty(&json!({
        "status": "draft_created",
        "id": id,
        "folder": "drafts",
        "to": sanitize_header_value(to),
        "subject": sanitize_header_value(subject),
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

async fn handle_send_message(cfg: &EmailConfig, args: &Value) -> Result<String, String> {
    if cfg.read_only {
        return Err(
            "send_message refused: server is running in --read-only-default mode".to_string(),
        );
    }
    let to = args
        .get("to")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "send_message requires 'to'".to_string())?;
    let subject = args
        .get("subject")
        .and_then(Value::as_str)
        .ok_or_else(|| "send_message requires 'subject'".to_string())?;
    let body = args
        .get("body")
        .and_then(Value::as_str)
        .ok_or_else(|| "send_message requires 'body'".to_string())?;

    if cfg.smtp_host.is_some() {
        let id = smtp_send(cfg, to, subject, body).await?;
        return serde_json::to_string_pretty(&json!({
            "status": "sent",
            "transport": "smtp",
            "id": id,
            "to": sanitize_header_value(to),
            "subject": sanitize_header_value(subject),
        }))
        .map_err(|err| format!("serialization error: {err}"));
    }

    let maildir = cfg
        .maildir
        .as_deref()
        .ok_or_else(|| "send_message requires --smtp-host or --maildir".to_string())?;
    let sent_dir = maildir.join("sent");
    fs::create_dir_all(&sent_dir)
        .map_err(|err| format!("failed to create sent directory: {err}"))?;
    let id = generate_id("sent");
    let from = cfg.account.as_deref().unwrap_or("assistant@example.com");
    let raw = format_rfc5322(from, to, subject, &id, body);
    let path = sent_dir.join(format!("{id}.eml"));
    fs::write(&path, raw.as_bytes())
        .map_err(|err| format!("failed to store sent message: {err}"))?;

    serde_json::to_string_pretty(&json!({
        "status": "sent",
        "transport": "maildir",
        "id": id,
        "to": sanitize_header_value(to),
        "subject": sanitize_header_value(subject),
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

pub(crate) async fn run(args: &[String]) -> Result<(), String> {
    let cfg = parse_args(args)?;
    let tools = tool_definitions(cfg.read_only);
    run_stdio_async(
        "tacet-mcp-email",
        output_cap(MAX_RESPONSE_BYTES),
        tools,
        |name, call_args| {
            let cfg = cfg.clone();
            async move {
                match name.as_str() {
                    "list_messages" => handle_list_messages(&cfg, &call_args).await,
                    "search_messages" => handle_search_messages(&cfg, &call_args).await,
                    "read_message" => handle_read_message(&cfg, &call_args).await,
                    "create_draft" => handle_create_draft(&cfg, &call_args),
                    "send_message" => handle_send_message(&cfg, &call_args).await,
                    other => Err(format!("unknown tool `{}`", bounded_arg(other))),
                }
            }
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imap_quoted_escapes_and_rejects_control_chars() {
        assert_eq!(
            escape_imap_quoted("token", r#"a\b"c"#).unwrap(),
            r#"a\\b\"c"#
        );
        assert!(escape_imap_quoted("account", "user\r\nA2 LOGOUT").is_err());
        assert!(escape_imap_quoted("token", "tok\nen").is_err());
        assert!(escape_imap_quoted("token", "tok\0en").is_err());
    }

    #[test]
    fn smtp_dot_stuff_normalizes_crlf_and_doubles_leading_dots() {
        let raw = "line1\n.\n.hidden\r\n..double\rend";
        let stuffed = smtp_dot_stuff(raw);
        assert_eq!(stuffed, "line1\r\n..\r\n..hidden\r\n...double\r\nend");
    }

    #[test]
    fn loopback_host_detection_distinguishes_remote_hosts() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("127.0.0.1:1143"));
        assert!(is_loopback_host("[::1]:1025"));
        assert!(!is_loopback_host("imap.example.com"));
        assert!(!is_loopback_host("smtp.example.com:25"));
    }
}
