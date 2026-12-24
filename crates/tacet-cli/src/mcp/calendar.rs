//! Built-in calendar stdio MCP server (`tacet mcp calendar`).
//!
//! Supports:
//! - Local `.ics` file or directory of `.ics` files via `--ics <path>`
//!   (offline/test mode).
//! - CalDAV HTTP(S) endpoints via `--caldav-url <url>` using `reqwest`.
//!
//! Credentials are read exclusively from the `TACET_CALENDAR_TOKEN` environment
//! variable — passing `--token` on the command line is refused to prevent
//! secret exposure in process listings (`ps`).

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{bounded_arg, output_cap, run_stdio_async, tool_spec};

const MAX_RESPONSE_BYTES: usize = 128 * 1024;
const MAX_ICS_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_LIST_LIMIT: usize = 50;
const MAX_LIST_LIMIT: usize = 200;
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
struct CalendarConfig {
    caldav_url: Option<String>,
    ics_path: Option<PathBuf>,
    timezone: String,
    read_only: bool,
    token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CalendarEvent {
    uid: String,
    summary: String,
    start: String,
    end: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
}

fn parse_args(args: &[String]) -> Result<CalendarConfig, String> {
    let mut caldav_url = None;
    let mut ics_path = None;
    let mut timezone = "UTC".to_string();
    let mut read_only = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--caldav-url" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "--caldav-url requires a URL".to_string())?;
                caldav_url = Some(value.to_string());
                i += 2;
            }
            "--ics" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "--ics requires a file or directory path".to_string())?;
                ics_path = Some(PathBuf::from(value));
                i += 2;
            }
            "--timezone" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "--timezone requires a timezone name".to_string())?;
                if !value.trim().is_empty() {
                    timezone = value.trim().to_string();
                }
                i += 2;
            }
            "--read-only-default" => {
                read_only = true;
                i += 1;
            }
            "--token" => {
                return Err(
                    "refusing --token on argv (secrets must be passed via TACET_CALENDAR_TOKEN env var)"
                        .to_string(),
                );
            }
            "-h" | "--help" => {
                return Err(
                    "Usage: tacet mcp calendar [--caldav-url <url>] [--ics <path>] [--timezone <tz>] [--read-only-default]"
                        .to_string(),
                );
            }
            other => {
                return Err(format!("unknown option `{}`", bounded_arg(other)));
            }
        }
    }

    let token = std::env::var("TACET_CALENDAR_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(CalendarConfig {
        caldav_url,
        ics_path,
        timezone,
        read_only,
        token,
    })
}

fn tool_definitions(read_only: bool) -> Vec<Value> {
    let create_note = if read_only {
        " (disabled in --read-only-default mode)"
    } else {
        " (requires human approval)"
    };
    vec![
        tool_spec(
            "list_events",
            "List calendar events, optionally filtered by start/end date or timestamp.",
            json!({
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": "Optional lower bound (ISO-8601 or YYYYMMDD[THHMMSSZ])" },
                    "to": { "type": "string", "description": "Optional upper bound (ISO-8601 or YYYYMMDD[THHMMSSZ])" },
                    "limit": { "type": "integer", "description": "Maximum events to return (1-200, default: 50)" }
                }
            }),
        ),
        tool_spec(
            "find_conflicts",
            "Find existing calendar events that overlap a proposed [start, end) interval.",
            json!({
                "type": "object",
                "required": ["start", "end"],
                "properties": {
                    "start": { "type": "string", "description": "Proposed start (ISO-8601 or YYYYMMDD[THHMMSSZ])" },
                    "end": { "type": "string", "description": "Proposed end (ISO-8601 or YYYYMMDD[THHMMSSZ])" }
                }
            }),
        ),
        tool_spec(
            "create_event",
            &format!("Create a new calendar event{create_note}."),
            json!({
                "type": "object",
                "required": ["summary", "start", "end"],
                "properties": {
                    "summary": { "type": "string", "description": "Event title" },
                    "start": { "type": "string", "description": "Start time (ISO-8601 or YYYYMMDDTHHMMSSZ)" },
                    "end": { "type": "string", "description": "End time (ISO-8601 or YYYYMMDDTHHMMSSZ)" },
                    "location": { "type": "string", "description": "Optional location" },
                    "description": { "type": "string", "description": "Optional description" },
                    "uid": { "type": "string", "description": "Optional explicit UID" }
                }
            }),
        ),
    ]
}

/// Normalizes an iCalendar or ISO-8601 timestamp into a sortable compact key
/// (`YYYYMMDDTHHMMSS` or `YYYYMMDD000000`).
fn normalize_time_key(raw: &str) -> String {
    let digits: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_digit())
        .take(14)
        .collect();
    if digits.len() >= 14 {
        format!("{}T{}", &digits[..8], &digits[8..14])
    } else if digits.len() >= 8 {
        format!("{}T000000", &digits[..8])
    } else {
        raw.trim().to_string()
    }
}

fn to_ics_timestamp(raw: &str) -> String {
    let key = normalize_time_key(raw);
    if key.len() == 15 && key.as_bytes()[8] == b'T' {
        format!("{key}Z")
    } else {
        raw.trim().to_string()
    }
}

fn unfold_ics_lines(raw: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.replace("\r\n", "\n").lines() {
        if (line.starts_with(' ') || line.starts_with('\t')) && !lines.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.push_str(&line[1..]);
            }
        } else {
            lines.push(line.to_string());
        }
    }
    lines
}

fn unescape_ics_text(value: &str) -> String {
    value
        .replace("\\n", "\n")
        .replace("\\N", "\n")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

fn escape_ics_text(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\r', "")
        .replace('\n', "\\n")
        .replace(',', "\\,")
        .replace(';', "\\;")
}

fn parse_ics(raw: &str) -> Vec<CalendarEvent> {
    let mut events = Vec::new();
    let mut in_event = false;
    let mut uid = String::new();
    let mut summary = String::new();
    let mut start = String::new();
    let mut end = String::new();
    let mut location: Option<String> = None;
    let mut description: Option<String> = None;
    let mut status: Option<String> = None;

    for line in unfold_ics_lines(raw) {
        let upper = line.trim().to_ascii_uppercase();
        if upper == "BEGIN:VEVENT" {
            in_event = true;
            uid.clear();
            summary.clear();
            start.clear();
            end.clear();
            location = None;
            description = None;
            status = None;
            continue;
        }
        if upper == "END:VEVENT" {
            if in_event && !start.is_empty() {
                if end.is_empty() {
                    end = start.clone();
                }
                if uid.is_empty() {
                    uid = format!("evt-{}-{}", start, events.len());
                }
                events.push(CalendarEvent {
                    uid,
                    summary,
                    start,
                    end,
                    location,
                    description,
                    status,
                });
                uid = String::new();
                summary = String::new();
                start = String::new();
                end = String::new();
                location = None;
                description = None;
                status = None;
            }
            in_event = false;
            continue;
        }
        if !in_event {
            continue;
        }
        let Some((lhs, value)) = line.split_once(':') else {
            continue;
        };
        let prop_name = lhs
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        match prop_name.as_str() {
            "UID" => uid = value.trim().to_string(),
            "SUMMARY" => summary = unescape_ics_text(value.trim()),
            "DTSTART" => start = value.trim().to_string(),
            "DTEND" => end = value.trim().to_string(),
            "LOCATION" => location = Some(unescape_ics_text(value.trim())),
            "DESCRIPTION" => description = Some(unescape_ics_text(value.trim())),
            "STATUS" => status = Some(value.trim().to_string()),
            _ => {}
        }
    }

    events
}

fn read_bounded_ics_file(path: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| format!("failed to inspect ICS file `{}`: {err}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to read symlink `{}`", path.display()));
    }
    if !meta.is_file() {
        return Err(format!("`{}` is not a regular file", path.display()));
    }
    let file = File::open(path)
        .map_err(|err| format!("failed to open ICS file `{}`: {err}", path.display()))?;
    let mut buf = Vec::new();
    file.take((MAX_ICS_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| format!("failed to read ICS file `{}`: {err}", path.display()))?;
    if buf.len() > MAX_ICS_BYTES {
        return Err(format!(
            "ICS file `{}` exceeds {MAX_ICS_BYTES} bytes limit",
            path.display()
        ));
    }
    String::from_utf8(buf)
        .map_err(|err| format!("ICS file `{}` is not valid UTF-8: {err}", path.display()))
}

fn load_ics_from_path(path: &Path) -> Result<Vec<CalendarEvent>, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| format!("ICS path `{}` does not exist: {err}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to access symlink `{}`", path.display()));
    }
    if meta.is_file() {
        let raw = read_bounded_ics_file(path)?;
        return Ok(parse_ics(&raw));
    }
    if meta.is_dir() {
        let mut events = Vec::new();
        let mut entries: Vec<_> = fs::read_dir(path)
            .map_err(|err| format!("failed to read ICS dir `{}`: {err}", path.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("ics"))
            .collect();
        entries.sort();
        for file in entries {
            let Ok(raw) = read_bounded_ics_file(&file) else {
                continue;
            };
            events.extend(parse_ics(&raw));
        }
        return Ok(events);
    }
    Err(format!("ICS path `{}` does not exist", path.display()))
}

fn is_loopback_url(url: &reqwest::Url) -> bool {
    match url.host_str() {
        Some(host) => {
            host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]"
        }
        None => false,
    }
}

fn ensure_caldav_url_safe(raw_url: &str, has_token: bool) -> Result<(), String> {
    let parsed =
        reqwest::Url::parse(raw_url).map_err(|err| format!("invalid CalDAV URL: {err}"))?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if !has_token || is_loopback_url(&parsed) => Ok(()),
        "http" => Err(
            "refusing to send TACET_CALENDAR_TOKEN over plaintext HTTP to a non-loopback CalDAV URL"
                .to_string(),
        ),
        other => Err(format!("unsupported CalDAV URL scheme `{other}`")),
    }
}

async fn read_bounded_response_text(mut resp: reqwest::Response) -> Result<String, String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| "failed to read CalDAV response body".to_string())?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_ICS_BYTES {
            return Err(format!(
                "CalDAV response exceeds {MAX_ICS_BYTES} bytes limit"
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|_| "CalDAV response is not valid UTF-8".to_string())
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|err| format!("failed to build HTTP client: {err}"))
}

async fn load_caldav_events(cfg: &CalendarConfig) -> Result<Vec<CalendarEvent>, String> {
    let url = cfg
        .caldav_url
        .as_deref()
        .ok_or_else(|| "no --ics or --caldav-url configured".to_string())?;
    ensure_caldav_url_safe(url, cfg.token.is_some())?;
    let client = http_client()?;
    let mut req = client.get(url);
    if let Some(token) = &cfg.token {
        req = req.bearer_auth(token);
    }
    let resp = req
        .send()
        .await
        .map_err(|_| "CalDAV request failed".to_string())?;
    if !resp.status().is_success() {
        return Err(format!("CalDAV server returned HTTP {}", resp.status()));
    }
    let body = read_bounded_response_text(resp).await?;
    Ok(parse_ics(&body))
}

async fn load_events(cfg: &CalendarConfig) -> Result<Vec<CalendarEvent>, String> {
    let mut events = if let Some(path) = &cfg.ics_path {
        load_ics_from_path(path)?
    } else if cfg.caldav_url.is_some() {
        load_caldav_events(cfg).await?
    } else {
        return Err(
            "calendar server requires either --ics <path> or --caldav-url <url>".to_string(),
        );
    };
    events.sort_by_key(|a| normalize_time_key(&a.start));
    Ok(events)
}

fn intervals_overlap(a_start: &str, a_end: &str, b_start: &str, b_end: &str) -> bool {
    let as_ = normalize_time_key(a_start);
    let ae = normalize_time_key(a_end);
    let bs = normalize_time_key(b_start);
    let be = normalize_time_key(b_end);
    as_ < be && bs < ae
}

async fn handle_list_events(cfg: &CalendarConfig, args: &Value) -> Result<String, String> {
    let from = args
        .get("from")
        .and_then(Value::as_str)
        .map(normalize_time_key);
    let to = args
        .get("to")
        .and_then(Value::as_str)
        .map(normalize_time_key);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(1, MAX_LIST_LIMIT))
        .unwrap_or(DEFAULT_LIST_LIMIT);

    let all = load_events(cfg).await?;
    let mut filtered: Vec<CalendarEvent> = all
        .into_iter()
        .filter(|evt| {
            let start_key = normalize_time_key(&evt.start);
            let end_key = normalize_time_key(&evt.end);
            if let Some(ref f) = from {
                if end_key < *f {
                    return false;
                }
            }
            if let Some(ref t) = to {
                if start_key > *t {
                    return false;
                }
            }
            true
        })
        .collect();
    let total = filtered.len();
    filtered.truncate(limit);

    serde_json::to_string_pretty(&json!({
        "timezone": cfg.timezone,
        "total": total,
        "truncated": total > limit,
        "events": filtered,
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

async fn handle_find_conflicts(cfg: &CalendarConfig, args: &Value) -> Result<String, String> {
    let start = args
        .get("start")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "find_conflicts requires 'start'".to_string())?;
    let end = args
        .get("end")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "find_conflicts requires 'end'".to_string())?;

    let events = load_events(cfg).await?;
    let conflicts: Vec<CalendarEvent> = events
        .into_iter()
        .filter(|evt| intervals_overlap(start, end, &evt.start, &evt.end))
        .collect();

    serde_json::to_string_pretty(&json!({
        "start": start,
        "end": end,
        "has_conflicts": !conflicts.is_empty(),
        "count": conflicts.len(),
        "conflicts": conflicts,
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

fn sanitize_ics_uid(raw: &str) -> Result<String, String> {
    if raw.chars().any(|ch| ch.is_control() || ch == '\0') {
        return Err("event UID must not contain CR, LF, or control characters".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("event UID must not be empty".to_string());
    }
    Ok(trimmed.to_string())
}

fn format_vevent_block(event: &CalendarEvent) -> String {
    let mut lines = vec![
        "BEGIN:VEVENT".to_string(),
        format!("UID:{}", escape_ics_text(&event.uid)),
        format!("SUMMARY:{}", escape_ics_text(&event.summary)),
        format!("DTSTART:{}", to_ics_timestamp(&event.start)),
        format!("DTEND:{}", to_ics_timestamp(&event.end)),
    ];
    if let Some(ref loc) = event.location {
        lines.push(format!("LOCATION:{}", escape_ics_text(loc)));
    }
    if let Some(ref desc) = event.description {
        lines.push(format!("DESCRIPTION:{}", escape_ics_text(desc)));
    }
    lines.push("STATUS:CONFIRMED".to_string());
    lines.push("END:VEVENT".to_string());
    lines.join("\r\n") + "\r\n"
}

fn format_vevent(event: &CalendarEvent) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Tacet//Calendar MCP//EN\r\n{}END:VCALENDAR\r\n",
        format_vevent_block(event)
    )
}

fn sanitize_uid_filename(uid: &str) -> String {
    uid.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .take(80)
        .collect()
}

async fn handle_create_event(cfg: &CalendarConfig, args: &Value) -> Result<String, String> {
    if cfg.read_only {
        return Err(
            "create_event refused: server is running in --read-only-default mode".to_string(),
        );
    }
    let summary = args
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "create_event requires 'summary'".to_string())?;
    let start = args
        .get("start")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "create_event requires 'start'".to_string())?;
    let end = args
        .get("end")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "create_event requires 'end'".to_string())?;

    let uid = match args.get("uid").and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => sanitize_ics_uid(raw)?,
        _ => {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("tacet-{}-{nanos}", std::process::id())
        }
    };

    let event = CalendarEvent {
        uid: uid.clone(),
        summary: summary.to_string(),
        start: start.to_string(),
        end: end.to_string(),
        location: args
            .get("location")
            .and_then(Value::as_str)
            .map(str::to_string),
        description: args
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string),
        status: Some("CONFIRMED".to_string()),
    };
    let ics = format_vevent(&event);

    if let Some(path) = &cfg.ics_path {
        if path.is_dir() {
            let file_name = format!("{}.ics", sanitize_uid_filename(&uid));
            let target = path.join(file_name);
            fs::write(&target, ics.as_bytes())
                .map_err(|err| format!("failed to write ICS event: {err}"))?;
        } else {
            let existing = if path.exists() {
                read_bounded_ics_file(path)?
            } else {
                String::new()
            };
            let updated = if let Some(pos) = existing.rfind("END:VCALENDAR") {
                format!(
                    "{}{}{}",
                    &existing[..pos],
                    format_vevent_block(&event),
                    &existing[pos..]
                )
            } else {
                ics
            };
            fs::write(path, updated.as_bytes())
                .map_err(|err| format!("failed to update ICS file: {err}"))?;
        }
        return serde_json::to_string_pretty(&json!({
            "status": "created",
            "transport": "ics",
            "event": event,
        }))
        .map_err(|err| format!("serialization error: {err}"));
    }

    let base_url = cfg
        .caldav_url
        .as_deref()
        .ok_or_else(|| "create_event requires --ics or --caldav-url".to_string())?;
    ensure_caldav_url_safe(base_url, cfg.token.is_some())?;
    let target_url = format!(
        "{}/{}.ics",
        base_url.trim_end_matches('/'),
        sanitize_uid_filename(&uid)
    );
    let client = http_client()?;
    let mut req = client
        .put(&target_url)
        .header("content-type", "text/calendar; charset=utf-8")
        .body(ics);
    if let Some(token) = &cfg.token {
        req = req.bearer_auth(token);
    }
    let resp = req
        .send()
        .await
        .map_err(|_| "CalDAV PUT request failed".to_string())?;
    if !resp.status().is_success() {
        return Err(format!("CalDAV server returned HTTP {}", resp.status()));
    }

    serde_json::to_string_pretty(&json!({
        "status": "created",
        "transport": "caldav",
        "event": event,
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

pub(crate) async fn run(args: &[String]) -> Result<(), String> {
    let cfg = parse_args(args)?;
    let tools = tool_definitions(cfg.read_only);
    run_stdio_async(
        "tacet-mcp-calendar",
        output_cap(MAX_RESPONSE_BYTES),
        tools,
        |name, call_args| {
            let cfg = cfg.clone();
            async move {
                match name.as_str() {
                    "list_events" => handle_list_events(&cfg, &call_args).await,
                    "find_conflicts" => handle_find_conflicts(&cfg, &call_args).await,
                    "create_event" => handle_create_event(&cfg, &call_args).await,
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
    fn sanitize_ics_uid_rejects_injection_chars() {
        assert_eq!(sanitize_ics_uid("evt-123").unwrap(), "evt-123");
        assert!(sanitize_ics_uid("evt\r\nSUMMARY:injected").is_err());
        assert!(sanitize_ics_uid("evt\nUID:bad").is_err());
        assert!(sanitize_ics_uid("evt\0bad").is_err());
        assert!(sanitize_ics_uid("   ").is_err());
    }

    #[test]
    fn caldav_url_safety_blocks_remote_http_with_token() {
        assert!(ensure_caldav_url_safe("https://caldav.example.com/dav/", true).is_ok());
        assert!(ensure_caldav_url_safe("http://127.0.0.1:8080/dav/", true).is_ok());
        assert!(ensure_caldav_url_safe("http://localhost:8080/dav/", true).is_ok());
        assert!(ensure_caldav_url_safe("http://[::1]:8080/dav/", true).is_ok());
        assert!(ensure_caldav_url_safe("http://caldav.example.com/dav/", false).is_ok());
        assert!(ensure_caldav_url_safe("http://caldav.example.com/dav/", true).is_err());
    }

    #[test]
    fn format_vevent_block_preserves_location_and_description() {
        let evt = CalendarEvent {
            uid: "evt-9".to_string(),
            summary: "Demo".to_string(),
            start: "2026-12-24T10:00:00Z".to_string(),
            end: "2026-12-24T11:00:00Z".to_string(),
            location: Some("Room B".to_string()),
            description: Some("Notes, line 1\nline 2".to_string()),
            status: Some("CONFIRMED".to_string()),
        };
        let block = format_vevent_block(&evt);
        assert!(block.contains("LOCATION:Room B\r\n"));
        assert!(block.contains("DESCRIPTION:Notes\\, line 1\\nline 2\r\n"));
    }
}
