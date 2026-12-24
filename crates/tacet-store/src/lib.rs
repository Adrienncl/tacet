//! `tacet-store` — synchronous SQLite persistence layer for Tacet.
//!
//! This crate is deliberately standalone: it does not depend on `tacet-core`.
//! It stores sessions, permanent messages (only the three conversation roles),
//! out-of-context archived turns as JSON, safe persisted turn metrics and
//! explicit non-secret settings. Sessions, archived turns and turn metrics
//! have bounded FIFO retention enforced in the same transaction as their writes.
//! Pending schema migrations are preceded by a verified, owner-only backup.

mod backup;
mod error;
mod models;
mod retention;
mod schema;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Transaction};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub use backup::{
    restore_backup, verify_backup, BackupInfo, RestoreReport, PRE_MIGRATION_BACKUP_RETENTION,
    PRE_RESTORE_BACKUP_RETENTION,
};
pub use error::StoreError;
pub use models::{
    ArchiveSearchMatch, ArchiveSearchQuery, ArchivedTurn, AuditChainVerification, AuditEvent,
    AuditEventInput, AuditExportQuery, AuthSessionRecord, CompletedTurn, ConnectorBinding,
    ConnectorBindingDraft, DailyAgentUsage, DailySessionUsage, DailyTaskUsage, MemoryCategory,
    MemoryEntry, Message, MessageRole, MessageStats, MissionCheckpoint, Routine, RoutineRun,
    RoutineScheduleState, RoutineStep, RoutineTriggerMode, SchedulerJobState, SchedulerRun,
    SchedulerRunUpdate, Session, SessionDigest, SessionSummary, StoredHandoff, StoredTurnMetrics,
    TaskBudgetKind, TaskRunState, TurnAccounting, TurnMetricsRecord, AUDIT_EXPORT_SCHEMA_VERSION,
    DEFAULT_ARCHIVE_SEARCH_LIMIT, DEFAULT_ARCHIVE_SEARCH_SNIPPET_CHARS, DEFAULT_AUDIT_EXPORT_LIMIT,
    DEFAULT_SESSION_SUMMARY_CHARS, MAX_ARCHIVE_SEARCH_RESULTS, MAX_ARCHIVE_SEARCH_SNIPPET_CHARS,
    MAX_AUDIT_ACTION_CHARS, MAX_AUDIT_ACTOR_CHARS, MAX_AUDIT_EXPORT_BYTES, MAX_AUDIT_EXPORT_LIMIT,
    MAX_AUDIT_OUTCOME_CHARS, MAX_AUDIT_SUMMARY_CHARS, MAX_SESSION_SUMMARY_CHARS,
};
pub use retention::{
    RetentionPolicy, DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION,
    DEFAULT_MAX_ARCHIVED_TURNS_PER_SESSION, DEFAULT_MAX_AUDIT_BYTES, DEFAULT_MAX_AUDIT_EVENTS,
    DEFAULT_MAX_SCHEDULER_RUNS, DEFAULT_MAX_SCHEDULER_RUN_BYTES, DEFAULT_MAX_SESSIONS,
    DEFAULT_MAX_TURN_METRICS_BYTES_PER_SESSION, DEFAULT_MAX_TURN_METRICS_PER_SESSION,
    MAX_DAILY_AGENT_USAGE_DAYS, MAX_DAILY_AGENT_USAGE_ROWS,
};
pub use schema::SCHEMA_VERSION;

/// Relative default database path, already covered by `.gitignore` (`.tacet/`, `*.sqlite`).
pub const DEFAULT_DATABASE_PATH: &str = ".tacet/tacet.sqlite";
/// Deterministic chain value preceding the first retained audit event.
pub const AUDIT_GENESIS_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";
/// Default maximum `tacet task` runs per UTC day (`0` disables the cap).
pub const DEFAULT_TASK_MAX_RUNS_PER_DAY: u64 = 50;
/// Default maximum `tacet task` tokens per UTC day (`0` disables the cap).
pub const DEFAULT_TASK_MAX_TOKENS_PER_DAY: u64 = 2_000_000;
/// Default maximum `tacet task` tokens per single task run (`0` disables the cap).
pub const DEFAULT_TASK_MAX_TOKENS_PER_TASK: u64 = 250_000;

/// Returns the default local database path (`.tacet/tacet.sqlite`).
pub fn default_path() -> PathBuf {
    PathBuf::from(DEFAULT_DATABASE_PATH)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn push_audit_hash_field(buffer: &mut Vec<u8>, bytes: &[u8]) {
    buffer.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    buffer.extend_from_slice(bytes);
}

fn push_audit_hash_optional(buffer: &mut Vec<u8>, value: Option<&str>) {
    match value {
        Some(text) => {
            buffer.push(1);
            push_audit_hash_field(buffer, text.as_bytes());
        }
        None => buffer.push(0),
    }
}

/// Computes one deterministic SHA-256 audit-chain entry hash over canonical
/// length-prefixed fields and the event's `prev_hash`.
pub(crate) fn compute_audit_hash(event: &AuditEvent) -> String {
    let mut buffer = Vec::with_capacity(256);
    push_audit_hash_field(&mut buffer, b"tacet-audit-chain-v1");
    push_audit_hash_field(&mut buffer, &event.id.to_be_bytes());
    push_audit_hash_field(&mut buffer, &event.timestamp.to_be_bytes());
    push_audit_hash_field(&mut buffer, event.actor.as_bytes());
    push_audit_hash_field(&mut buffer, event.action.as_bytes());
    push_audit_hash_optional(&mut buffer, event.session_id.as_deref());
    push_audit_hash_optional(&mut buffer, event.task_id.as_deref());
    push_audit_hash_field(&mut buffer, event.outcome.as_bytes());
    push_audit_hash_field(&mut buffer, event.summary.as_bytes());
    push_audit_hash_field(&mut buffer, event.prev_hash.as_bytes());
    let digest = Sha256::digest(&buffer);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn audit_event_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuditEvent> {
    Ok(AuditEvent {
        id: row.get(0)?,
        timestamp: row.get(1)?,
        actor: row.get(2)?,
        action: row.get(3)?,
        session_id: row.get(4)?,
        task_id: row.get(5)?,
        outcome: row.get(6)?,
        summary: row.get(7)?,
        prev_hash: row.get(8)?,
        entry_hash: row.get(9)?,
    })
}

fn audit_event_json(event: &AuditEvent) -> Value {
    json!({
        "id": event.id,
        "timestamp": event.timestamp,
        "actor": event.actor,
        "action": event.action,
        "session_id": event.session_id,
        "task_id": event.task_id,
        "outcome": event.outcome,
        "summary": event.summary,
        "prev_hash": event.prev_hash,
        "entry_hash": event.entry_hash,
    })
}

fn next_message_position(tx: &Transaction<'_>, session_id: &str) -> Result<u32, StoreError> {
    let next_position: i64 = tx.query_row(
        "SELECT COALESCE(MAX(position), -1) + 1 FROM messages WHERE session_id = ?1",
        params![session_id],
        |row| row.get(0),
    )?;
    u32::try_from(next_position).map_err(|_| {
        StoreError::InvalidStoredValue(format!("message position out of range: {next_position}"))
    })
}

fn insert_message(
    tx: &Transaction<'_>,
    session_id: &str,
    position: u32,
    role: MessageRole,
    content: &str,
    agent: Option<&str>,
    now: i64,
) -> Result<Message, StoreError> {
    tx.execute(
        "INSERT INTO messages (session_id, position, role, content, agent, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            session_id,
            i64::from(position),
            role.as_str(),
            content,
            agent,
            now
        ],
    )?;
    Ok(Message {
        id: tx.last_insert_rowid(),
        session_id: session_id.to_string(),
        position,
        role,
        content: content.to_string(),
        agent: agent.map(str::to_string),
        created_at: now,
    })
}

fn serialize_archived_payload(
    archived_turn: Option<(u32, &Value)>,
    max_archived_bytes: usize,
) -> Result<Option<(u32, String)>, StoreError> {
    match archived_turn {
        Some((turn_index, payload)) => {
            let payload_json = serde_json::to_string(payload)?;
            let payload_bytes = payload_json.len();
            if payload_bytes > max_archived_bytes {
                return Err(StoreError::ArchivedPayloadTooLarge {
                    bytes: payload_bytes,
                    max_bytes: max_archived_bytes,
                });
            }
            Ok(Some((turn_index, payload_json)))
        }
        None => Ok(None),
    }
}

fn insert_archived_turn(
    tx: &Transaction<'_>,
    session_id: &str,
    turn_index: u32,
    payload_json: &str,
    now: i64,
    max_archived_turns: usize,
    max_archived_bytes: usize,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO archived_turns (session_id, turn_index, payload, created_at) \
         VALUES (?1, ?2, ?3, ?4)",
        params![session_id, i64::from(turn_index), payload_json, now],
    )?;
    let id = tx.last_insert_rowid();
    retention::evict_excess_archived_turns(
        tx,
        session_id,
        id,
        max_archived_turns,
        max_archived_bytes,
    )?;
    Ok(())
}

fn serialize_turn_metrics(
    metrics: Option<TurnMetricsRecord<'_>>,
    max_metrics_bytes: usize,
) -> Result<Option<(u32, String)>, StoreError> {
    match metrics {
        Some(record) => {
            let payload_json = serde_json::to_string(record.summary)?;
            let payload_bytes = payload_json.len();
            if payload_bytes > max_metrics_bytes {
                return Err(StoreError::MetricsPayloadTooLarge {
                    bytes: payload_bytes,
                    max_bytes: max_metrics_bytes,
                });
            }
            Ok(Some((record.turn_index, payload_json)))
        }
        None => Ok(None),
    }
}

fn insert_turn_metrics(
    tx: &Transaction<'_>,
    session_id: &str,
    turn_index: u32,
    payload_json: &str,
    now: i64,
    max_metrics_per_session: usize,
    max_metrics_bytes: usize,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO turn_metrics (session_id, turn_index, payload, created_at) \
         VALUES (?1, ?2, ?3, ?4)",
        params![session_id, i64::from(turn_index), payload_json, now],
    )?;
    let id = tx.last_insert_rowid();
    retention::evict_excess_turn_metrics(
        tx,
        session_id,
        id,
        max_metrics_per_session,
        max_metrics_bytes,
    )?;
    Ok(())
}

fn stored_u64(value: i64, label: &str) -> Result<u64, StoreError> {
    u64::try_from(value)
        .map_err(|_| StoreError::InvalidStoredValue(format!("{label} out of range: {value}")))
}

fn limit_to_i64_saturating(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn i64_from_u64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

const MAX_SESSION_MESSAGE_EXCERPT_CHARS: usize = 240;

fn sanitized_char(ch: char) -> char {
    if ch.is_control() {
        ' '
    } else {
        ch
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Finds the first case-insensitive match of a pre-lowercased needle and
/// returns its byte offset in the original `content`.
fn case_insensitive_match_byte(content: &str, needle_lower: &str) -> Option<usize> {
    if needle_lower.is_empty() {
        return Some(0);
    }
    let mut lowered = String::with_capacity(content.len());
    let mut origin_bytes = Vec::with_capacity(content.len());
    for (byte_index, ch) in content.char_indices() {
        for lower_ch in ch.to_lowercase() {
            lowered.push(lower_ch);
            for _ in 0..lower_ch.len_utf8() {
                origin_bytes.push(byte_index);
            }
        }
    }
    let found = lowered.find(needle_lower)?;
    origin_bytes.get(found).copied()
}

/// Builds a UTF-8-safe snippet around the first match, bounded to `max_chars`
/// Unicode scalar values including ellipsis markers.
fn bounded_snippet(content: &str, needle_lower: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let total_chars = content.chars().count();
    if total_chars <= max_chars {
        return content.chars().map(sanitized_char).collect();
    }
    let match_byte = if needle_lower.is_empty() {
        0
    } else {
        case_insensitive_match_byte(content, needle_lower).unwrap_or(0)
    };
    let match_char = content
        .get(..match_byte)
        .map_or(0, |prefix| prefix.chars().count());
    if max_chars == 1 {
        return "…".to_string();
    }
    let start = match_char.saturating_sub(max_chars / 3);
    let mut content_budget = max_chars;
    if start > 0 {
        content_budget -= 1;
    }
    if start.saturating_add(content_budget) < total_chars && content_budget > 1 {
        content_budget -= 1;
    }
    let end = start.saturating_add(content_budget).min(total_chars);
    if end <= start {
        return content
            .chars()
            .take(max_chars)
            .map(sanitized_char)
            .collect();
    }
    let mut snippet = String::new();
    if start > 0 {
        snippet.push('…');
    }
    snippet.extend(
        content
            .chars()
            .skip(start)
            .take(end - start)
            .map(sanitized_char),
    );
    if end < total_chars {
        snippet.push('…');
    }
    if snippet.chars().count() > max_chars {
        snippet = truncate_chars(&snippet, max_chars);
    }
    snippet
}

fn render_summary_excerpt(raw: &str, content_truncated: bool, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let raw_chars = raw.chars().count();
    let needs_marker = content_truncated || raw_chars > max_chars;
    if needs_marker && max_chars == 1 {
        return "…".to_string();
    }
    let cap = if needs_marker {
        max_chars - 1
    } else {
        max_chars
    };
    let mut excerpt: String = raw.chars().map(sanitized_char).take(cap).collect();
    if needs_marker {
        excerpt.push('…');
    }
    excerpt
}

fn audit_word_looks_secret(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    let trimmed = lower.trim_matches(|ch: char| {
        matches!(
            ch,
            ',' | ';' | ':' | ')' | ']' | '}' | '"' | '\'' | '.' | '(' | '[' | '{'
        )
    });
    if [
        "api_key=",
        "apikey=",
        "token=",
        "secret=",
        "password=",
        "authorization:",
        "authorization=",
        "bearer ",
        "x-api-key:",
        "x-api-key=",
    ]
    .iter()
    .any(|marker| trimmed.contains(marker))
    {
        return true;
    }
    if ["sk-", "ghp_", "gho_", "github_pat_", "xai-", "aiza"]
        .iter()
        .any(|prefix| {
            trimmed.starts_with(prefix) || word.trim_start_matches('"').starts_with(prefix)
        })
    {
        return true;
    }
    // Long opaque values (API keys, bearer tokens, hex secrets) are redacted
    // even when they are not attached to a recognizable key name.
    trimmed.len() >= 32
        && trimmed.chars().any(|ch| ch.is_ascii_digit())
        && trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

/// Removes control characters, redacts secret-like words and truncates a free
/// text audit field to `max_chars` Unicode scalar values.
fn sanitize_audit_field(raw: &str, max_chars: usize) -> String {
    let mut sanitized = String::new();
    let mut redact_next = false;
    for word in raw.split_whitespace() {
        let lowered = word
            .trim_matches(|ch: char| matches!(ch, ',' | ';' | ')' | ']' | '}' | '"' | '\''))
            .to_ascii_lowercase();
        let marker = matches!(
            lowered.as_str(),
            "bearer" | "authorization" | "authorization:" | "token" | "secret"
        );
        if redact_next || audit_word_looks_secret(word) {
            sanitized.push_str("[redacted]");
            redact_next = false;
        } else {
            let cleaned: String = word
                .chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect();
            sanitized.push_str(&cleaned);
            redact_next = marker;
        }
        sanitized.push(' ');
    }
    let trimmed = sanitized.trim_end();
    trimmed.chars().take(max_chars).collect()
}

/// Cleans an audit identifier (session or task id) without redacting it: ids
/// are opaque links, not secrets, and long UUIDs must stay readable.
fn sanitize_audit_id(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

fn apply_scheduler_update(
    tx: &Transaction<'_>,
    update: &SchedulerRunUpdate<'_>,
    now: i64,
) -> Result<(), StoreError> {
    let tokens = i64::try_from(update.tokens).map_err(|_| {
        StoreError::InvalidStoredValue(format!(
            "scheduler token count out of range: {}",
            update.tokens
        ))
    })?;
    let last_outcome = update.error_code.unwrap_or(update.outcome);
    tx.execute(
        "INSERT INTO scheduler_jobs (
            job_id, session_id, next_run_at, last_due_at, last_run_at,
            last_outcome, last_tokens, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?5)
         ON CONFLICT(job_id) DO UPDATE SET
            session_id = excluded.session_id,
            next_run_at = excluded.next_run_at,
            last_due_at = excluded.last_due_at,
            last_run_at = excluded.last_run_at,
            last_outcome = excluded.last_outcome,
            last_tokens = excluded.last_tokens,
            updated_at = excluded.updated_at",
        params![
            update.job_id,
            update.session_id,
            update.next_run_at,
            update.due_at,
            now,
            last_outcome,
            tokens,
        ],
    )?;
    tx.execute(
        "INSERT INTO scheduler_runs (
            job_id, session_id, due_at, ran_at, outcome, tokens, error_code
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            update.job_id,
            update.session_id,
            update.due_at,
            now,
            update.outcome,
            tokens,
            update.error_code,
        ],
    )?;
    let run_id = tx.last_insert_rowid();
    retention::evict_excess_scheduler_runs(
        tx,
        run_id,
        DEFAULT_MAX_SCHEDULER_RUNS,
        DEFAULT_MAX_SCHEDULER_RUN_BYTES,
    )?;
    Ok(())
}

fn apply_turn_accounting(
    tx: &Transaction<'_>,
    session_id: &str,
    accounting: &TurnAccounting<'_>,
    agent: Option<&str>,
    now: i64,
) -> Result<(), StoreError> {
    let tokens = i64::try_from(accounting.tokens).map_err(|_| {
        StoreError::InvalidStoredValue(format!(
            "daily token count out of range: {}",
            accounting.tokens
        ))
    })?;
    tx.execute(
        "DELETE FROM daily_session_usage WHERE session_id = ?1 AND day <> ?2",
        params![session_id, accounting.day],
    )?;
    tx.execute(
        "INSERT INTO daily_session_usage (session_id, day, turns, tokens, updated_at) \
         VALUES (?1, ?2, 1, ?3, ?4) \
         ON CONFLICT(session_id, day) DO UPDATE SET \
            turns = daily_session_usage.turns + 1, \
            tokens = daily_session_usage.tokens + excluded.tokens, \
            updated_at = excluded.updated_at",
        params![session_id, accounting.day, tokens, now],
    )?;
    if let Some(agent) = agent {
        apply_agent_usage_delta(tx, agent, accounting.day, 1, 0, accounting.tokens, now)?;
        retention::evict_excess_daily_agent_usage(tx, agent, accounting.day)?;
    }
    if let Some(update) = accounting.scheduler.as_ref() {
        apply_scheduler_update(tx, update, now)?;
    }
    Ok(())
}

const MAX_AGENT_USAGE_AGENT_BYTES: usize = 128;

fn validate_agent_usage_key(agent: &str, day: &str) -> Result<(), StoreError> {
    if agent.trim().is_empty()
        || agent.len() > MAX_AGENT_USAGE_AGENT_BYTES
        || agent
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
    {
        return Err(StoreError::InvalidStoredValue(
            "agent name must be non-empty, bounded and free of control characters".to_string(),
        ));
    }
    if day.trim().is_empty() || day.len() > 32 || day.chars().any(char::is_control) {
        return Err(StoreError::InvalidStoredValue(
            "daily agent usage day must be non-empty and bounded".to_string(),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_agent_usage_delta(
    tx: &Transaction<'_>,
    agent: &str,
    day: &str,
    turns_delta: u64,
    tasks_delta: u64,
    tokens_delta: u64,
    now: i64,
) -> Result<(), StoreError> {
    validate_agent_usage_key(agent, day)?;
    let (turns, tasks, tokens): (i64, i64, i64) = tx
        .query_row(
            "SELECT turns, tasks, tokens FROM daily_agent_usage \
             WHERE agent = ?1 AND day = ?2",
            params![agent, day],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .unwrap_or((0, 0, 0));
    let turns = stored_u64(turns, "daily agent turn count")?.saturating_add(turns_delta);
    let tasks = stored_u64(tasks, "daily agent task count")?.saturating_add(tasks_delta);
    let tokens = stored_u64(tokens, "daily agent token count")?.saturating_add(tokens_delta);
    tx.execute(
        "INSERT INTO daily_agent_usage (agent, day, turns, tasks, tokens, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT(agent, day) DO UPDATE SET \
            turns = excluded.turns, tasks = excluded.tasks, tokens = excluded.tokens, \
            updated_at = excluded.updated_at",
        params![
            agent,
            day,
            i64_from_u64(turns),
            i64_from_u64(tasks),
            i64_from_u64(tokens),
            now
        ],
    )?;
    Ok(())
}

/// Normalizes a setting key to snake_case so `x-api-key`, `apiKey`, `APIKey`
/// and `TACET_API_KEY` all end in the same secret-like word boundary.
fn normalize_setting_key(key: &str) -> String {
    let mut normalized = String::with_capacity(key.len() + 4);
    let mut chars = key.chars().peekable();
    let mut prev_was_lower_or_digit = false;
    while let Some(ch) = chars.next() {
        if ch.is_ascii_alphanumeric() {
            let next_is_lower = chars.peek().is_some_and(|next| next.is_ascii_lowercase());
            if ch.is_ascii_uppercase()
                && (prev_was_lower_or_digit || next_is_lower)
                && !normalized.is_empty()
                && !normalized.ends_with('_')
            {
                normalized.push('_');
            }
            normalized.push(ch.to_ascii_lowercase());
            prev_was_lower_or_digit = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        } else {
            if !normalized.is_empty() && !normalized.ends_with('_') {
                normalized.push('_');
            }
            prev_was_lower_or_digit = false;
        }
    }
    normalized.trim_matches('_').to_string()
}

fn ends_with_secret_word(normalized: &str, word: &str) -> bool {
    match normalized.strip_suffix(word) {
        Some(prefix) => prefix.is_empty() || prefix.ends_with('_'),
        None => false,
    }
}

fn is_secret_like_setting_key(key: &str) -> bool {
    let normalized = normalize_setting_key(key);
    const SECRET_WORDS: [&str; 5] = ["api_key", "key", "token", "secret", "password"];
    SECRET_WORDS
        .iter()
        .any(|word| ends_with_secret_word(&normalized, word))
}

/// Synchronous SQLite store for sessions, messages, archived turns and settings.
#[derive(Debug)]
pub struct Store {
    conn: Connection,
    retention: RetentionPolicy,
}

fn validate_task_run_fields(
    task_id: &str,
    session_id: &str,
    status: &str,
) -> Result<(), StoreError> {
    if task_id.trim().is_empty()
        || session_id.trim().is_empty()
        || status.trim().is_empty()
        || task_id.len() > 128
        || session_id.len() > 128
        || status.len() > 32
    {
        return Err(StoreError::InvalidStoredValue(
            "task run id, session id and status must be non-empty and bounded".to_string(),
        ));
    }
    Ok(())
}

fn save_task_run_tx(
    tx: &Transaction<'_>,
    task_id: &str,
    session_id: &str,
    status: &str,
    payload_json: &str,
    now: i64,
) -> Result<(), StoreError> {
    validate_task_run_fields(task_id, session_id, status)?;
    tx.execute(
        "INSERT INTO task_runs (task_id, session_id, status, payload, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
         ON CONFLICT(task_id) DO UPDATE SET \
         session_id = excluded.session_id, status = excluded.status, \
         payload = excluded.payload, updated_at = excluded.updated_at",
        params![task_id, session_id, status, payload_json, now],
    )?;
    Ok(())
}

impl Store {
    /// Opens (or creates) a SQLite database at `path` with the default retention policy.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::open_with_retention(path, RetentionPolicy::default())
    }

    /// Opens (or creates) a SQLite database at `path` with an explicit retention policy.
    pub fn open_with_retention(
        path: impl AsRef<Path>,
        policy: RetentionPolicy,
    ) -> Result<Self, StoreError> {
        policy.validate()?;
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        schema::configure_and_initialize(&mut conn)?;
        Ok(Self {
            conn,
            retention: policy,
        })
    }

    /// Opens an existing current-schema database through a read-only SQLite
    /// connection (`PRAGMA query_only = ON`), used by the read-only HTTP API.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let conn = Connection::open_with_flags(
            path.as_ref(),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_millis(2000))?;
        schema::configure_read_only(&conn)?;
        conn.execute_batch("PRAGMA query_only = ON;")?;
        Ok(Self {
            conn,
            retention: RetentionPolicy::default(),
        })
    }

    /// Opens an in-memory SQLite database with the default retention policy.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::open_in_memory_with_retention(RetentionPolicy::default())
    }

    /// Opens an in-memory SQLite database with an explicit retention policy.
    pub fn open_in_memory_with_retention(policy: RetentionPolicy) -> Result<Self, StoreError> {
        policy.validate()?;
        let mut conn = Connection::open_in_memory()?;
        schema::configure_and_initialize(&mut conn)?;
        Ok(Self {
            conn,
            retention: policy,
        })
    }

    /// Creates a new session and evicts the oldest sessions beyond `max_sessions` atomically.
    pub fn create_session(&mut self, id: &str) -> Result<Session, StoreError> {
        let now = now_unix();
        let max_sessions = self.retention.max_sessions;
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES (?1, ?2, ?2)",
            params![id, now],
        )?;
        retention::evict_excess_sessions(&tx, id, max_sessions)?;
        tx.commit()?;
        Ok(Session {
            id: id.to_string(),
            created_at: now,
            updated_at: now,
        })
    }

    /// Appends one permanent message and touches the session `updated_at` atomically.
    pub fn append_message(
        &mut self,
        session_id: &str,
        role: MessageRole,
        content: &str,
    ) -> Result<Message, StoreError> {
        let now = now_unix();
        let tx = self.conn.transaction()?;
        let position = next_message_position(&tx, session_id)?;
        let message = insert_message(&tx, session_id, position, role, content, None, now)?;
        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, session_id],
        )?;
        tx.commit()?;
        Ok(message)
    }

    /// Creates a new session with its initial `System` prompt and first
    /// successful turn (`User`, `Assistant` and optional archived-turn payload)
    /// in one transaction, applying session and archive retention atomically.
    /// An oversized archive is rejected before any write, and any SQL failure
    /// rolls back the session creation as well as any evicted sessions.
    pub fn create_session_with_turn(
        &mut self,
        session_id: &str,
        system_content: &str,
        user_content: &str,
        assistant_content: &str,
        archived_turn: Option<(u32, &Value)>,
    ) -> Result<(Message, Message, Message), StoreError> {
        self.create_session_with_turn_internal(
            session_id,
            system_content,
            user_content,
            assistant_content,
            archived_turn,
            None,
            None,
            None,
        )
    }

    /// Same as [`Store::create_session_with_turn`], and also records daily
    /// usage and optional scheduler job/run state in the same transaction.
    pub fn create_session_with_turn_accounted(
        &mut self,
        session_id: &str,
        system_content: &str,
        user_content: &str,
        assistant_content: &str,
        archived_turn: Option<(u32, &Value)>,
        accounting: &TurnAccounting<'_>,
    ) -> Result<(Message, Message, Message), StoreError> {
        self.create_session_with_turn_internal(
            session_id,
            system_content,
            user_content,
            assistant_content,
            archived_turn,
            Some(accounting),
            None,
            None,
        )
    }

    /// Creates a new session with its `System` prompt, first successful turn
    /// (`User`, `Assistant`, optional archive), daily/scheduler accounting and
    /// safe persisted turn metrics in one transaction. Any validation or SQL
    /// failure rolls back every write, including session eviction.
    pub fn create_session_with_completed_turn(
        &mut self,
        session_id: &str,
        system_content: &str,
        user_content: &str,
        assistant_content: &str,
        completion: CompletedTurn<'_, '_>,
    ) -> Result<(Message, Message, Message), StoreError> {
        self.create_session_with_turn_internal(
            session_id,
            system_content,
            user_content,
            assistant_content,
            completion.archived_turn,
            Some(completion.accounting),
            Some(completion.metrics),
            None,
        )
    }

    /// Same as [`Store::create_session_with_completed_turn`], additionally
    /// attributing the completed turn's counts to an optional agent in the
    /// same transaction.
    pub fn create_session_with_completed_turn_attributed(
        &mut self,
        session_id: &str,
        system_content: &str,
        user_content: &str,
        assistant_content: &str,
        completion: CompletedTurn<'_, '_>,
        agent: Option<&str>,
    ) -> Result<(Message, Message, Message), StoreError> {
        self.create_session_with_turn_internal(
            session_id,
            system_content,
            user_content,
            assistant_content,
            completion.archived_turn,
            Some(completion.accounting),
            Some(completion.metrics),
            agent,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create_session_with_turn_internal(
        &mut self,
        session_id: &str,
        system_content: &str,
        user_content: &str,
        assistant_content: &str,
        archived_turn: Option<(u32, &Value)>,
        accounting: Option<&TurnAccounting<'_>>,
        metrics: Option<TurnMetricsRecord<'_>>,
        agent: Option<&str>,
    ) -> Result<(Message, Message, Message), StoreError> {
        let now = now_unix();
        let max_sessions = self.retention.max_sessions;
        let max_archived_turns = self.retention.max_archived_turns_per_session;
        let max_archived_bytes = self.retention.max_archived_bytes_per_session;
        let max_metrics_per_session = self.retention.max_turn_metrics_per_session;
        let max_metrics_bytes = self.retention.max_turn_metrics_bytes_per_session;
        let archived_payload = serialize_archived_payload(archived_turn, max_archived_bytes)?;
        let metrics_payload = serialize_turn_metrics(metrics, max_metrics_bytes)?;

        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES (?1, ?2, ?2)",
            params![session_id, now],
        )?;
        let system = insert_message(
            &tx,
            session_id,
            0,
            MessageRole::System,
            system_content,
            None,
            now,
        )?;
        let user = insert_message(
            &tx,
            session_id,
            1,
            MessageRole::User,
            user_content,
            None,
            now,
        )?;
        let assistant = insert_message(
            &tx,
            session_id,
            2,
            MessageRole::Assistant,
            assistant_content,
            agent,
            now,
        )?;
        if let Some((turn_index, payload_json)) = archived_payload {
            insert_archived_turn(
                &tx,
                session_id,
                turn_index,
                &payload_json,
                now,
                max_archived_turns,
                max_archived_bytes,
            )?;
        }
        if let Some((turn_index, payload_json)) = metrics_payload {
            insert_turn_metrics(
                &tx,
                session_id,
                turn_index,
                &payload_json,
                now,
                max_metrics_per_session,
                max_metrics_bytes,
            )?;
        }
        if let Some(accounting) = accounting {
            apply_turn_accounting(&tx, session_id, accounting, agent, now)?;
        }
        retention::evict_excess_sessions(&tx, session_id, max_sessions)?;
        tx.commit()?;
        Ok((system, user, assistant))
    }

    /// Appends a successful turn's `User` and `Assistant` messages, plus its
    /// optional archived-turn payload, in one transaction. An oversized archive
    /// is rejected before any write, and any SQL failure rolls back the whole
    /// turn, leaving the session timestamp and message positions unchanged.
    pub fn append_turn(
        &mut self,
        session_id: &str,
        user_content: &str,
        assistant_content: &str,
        archived_turn: Option<(u32, &Value)>,
    ) -> Result<(Message, Message), StoreError> {
        self.append_turn_internal(
            session_id,
            user_content,
            assistant_content,
            archived_turn,
            None,
            None,
            None,
        )
    }

    /// Same as [`Store::append_turn`], and also records daily usage and
    /// optional scheduler job/run state in the same transaction.
    pub fn append_turn_accounted(
        &mut self,
        session_id: &str,
        user_content: &str,
        assistant_content: &str,
        archived_turn: Option<(u32, &Value)>,
        accounting: &TurnAccounting<'_>,
    ) -> Result<(Message, Message), StoreError> {
        self.append_turn_internal(
            session_id,
            user_content,
            assistant_content,
            archived_turn,
            Some(accounting),
            None,
            None,
        )
    }

    /// Appends a completed turn's `User`/`Assistant` messages, optional
    /// archive, daily/scheduler accounting and safe turn metrics in one
    /// transaction. A validation or SQL failure rolls back every write.
    pub fn append_completed_turn(
        &mut self,
        session_id: &str,
        user_content: &str,
        assistant_content: &str,
        completion: CompletedTurn<'_, '_>,
    ) -> Result<(Message, Message), StoreError> {
        self.append_turn_internal(
            session_id,
            user_content,
            assistant_content,
            completion.archived_turn,
            Some(completion.accounting),
            Some(completion.metrics),
            None,
        )
    }

    /// Same as [`Store::append_completed_turn`], additionally attributing the
    /// completed turn's counts to an optional agent in the same transaction.
    pub fn append_completed_turn_attributed(
        &mut self,
        session_id: &str,
        user_content: &str,
        assistant_content: &str,
        completion: CompletedTurn<'_, '_>,
        agent: Option<&str>,
    ) -> Result<(Message, Message), StoreError> {
        self.append_turn_internal(
            session_id,
            user_content,
            assistant_content,
            completion.archived_turn,
            Some(completion.accounting),
            Some(completion.metrics),
            agent,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_turn_internal(
        &mut self,
        session_id: &str,
        user_content: &str,
        assistant_content: &str,
        archived_turn: Option<(u32, &Value)>,
        accounting: Option<&TurnAccounting<'_>>,
        metrics: Option<TurnMetricsRecord<'_>>,
        agent: Option<&str>,
    ) -> Result<(Message, Message), StoreError> {
        let now = now_unix();
        let max_archived_turns = self.retention.max_archived_turns_per_session;
        let max_archived_bytes = self.retention.max_archived_bytes_per_session;
        let max_metrics_per_session = self.retention.max_turn_metrics_per_session;
        let max_metrics_bytes = self.retention.max_turn_metrics_bytes_per_session;
        let archived_payload = serialize_archived_payload(archived_turn, max_archived_bytes)?;
        let metrics_payload = serialize_turn_metrics(metrics, max_metrics_bytes)?;

        let tx = self.conn.transaction()?;
        let user_position = next_message_position(&tx, session_id)?;
        let assistant_position = user_position.checked_add(1).ok_or_else(|| {
            StoreError::InvalidStoredValue(format!(
                "message position out of range: {}",
                u64::from(user_position) + 1
            ))
        })?;
        let user = insert_message(
            &tx,
            session_id,
            user_position,
            MessageRole::User,
            user_content,
            None,
            now,
        )?;
        let assistant = insert_message(
            &tx,
            session_id,
            assistant_position,
            MessageRole::Assistant,
            assistant_content,
            agent,
            now,
        )?;
        if let Some((turn_index, payload_json)) = archived_payload {
            insert_archived_turn(
                &tx,
                session_id,
                turn_index,
                &payload_json,
                now,
                max_archived_turns,
                max_archived_bytes,
            )?;
        }
        if let Some((turn_index, payload_json)) = metrics_payload {
            insert_turn_metrics(
                &tx,
                session_id,
                turn_index,
                &payload_json,
                now,
                max_metrics_per_session,
                max_metrics_bytes,
            )?;
        }
        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, session_id],
        )?;
        if let Some(accounting) = accounting {
            apply_turn_accounting(&tx, session_id, accounting, agent, now)?;
        }
        tx.commit()?;
        Ok((user, assistant))
    }

    /// Loads a session's permanent messages in insertion order.
    pub fn load_messages(&self, session_id: &str) -> Result<Vec<Message>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, position, role, content, agent, created_at \
             FROM messages WHERE session_id = ?1 ORDER BY position ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;
        let mut messages = Vec::new();
        for row in rows {
            let (id, session_id, position, role, content, agent, created_at) = row?;
            let position = u32::try_from(position).map_err(|_| {
                StoreError::InvalidStoredValue(format!("message position out of range: {position}"))
            })?;
            let role = MessageRole::from_db(&role)?;
            messages.push(Message {
                id,
                session_id,
                position,
                role,
                content,
                agent,
                created_at,
            });
        }
        Ok(messages)
    }

    /// Loads one session's metadata, if it exists.
    pub fn load_session(&self, session_id: &str) -> Result<Option<Session>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, created_at, updated_at FROM sessions WHERE id = ?1",
                params![session_id],
                |row| {
                    Ok(Session {
                        id: row.get(0)?,
                        created_at: row.get(1)?,
                        updated_at: row.get(2)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Lists bounded session summaries ordered newest `updated_at` first
    /// (ties broken by ascending `id`). `before_updated_at` is exclusive; when
    /// both cursor fields are supplied, rows with the same timestamp and a
    /// larger id continue after the previous page.
    pub fn list_sessions(
        &self,
        limit: usize,
        before_updated_at: Option<i64>,
        before_id: Option<&str>,
    ) -> Result<Vec<SessionSummary>, StoreError> {
        let limit = limit_to_i64_saturating(limit);
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.created_at, s.updated_at, \
                (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id), \
                (SELECT COUNT(*) FROM archived_turns a WHERE a.session_id = s.id) \
             FROM sessions s \
             WHERE ?1 IS NULL \
                OR s.updated_at < ?1 \
                OR (s.updated_at = ?1 AND ?2 IS NOT NULL AND s.id > ?2) \
             ORDER BY s.updated_at DESC, s.id ASC \
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![before_updated_at, before_id, limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut summaries = Vec::new();
        for row in rows {
            let (id, created_at, updated_at, message_count, archived_count) = row?;
            summaries.push(SessionSummary {
                id,
                created_at,
                updated_at,
                message_count: stored_u64(message_count, "message count")?,
                archived_count: stored_u64(archived_count, "archived count")?,
            });
        }
        Ok(summaries)
    }

    /// Returns the message count and total content byte size for one session.
    pub fn message_stats(&self, session_id: &str) -> Result<MessageStats, StoreError> {
        let (count, bytes): (i64, i64) = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(content AS BLOB))), 0) \
             FROM messages WHERE session_id = ?1",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(MessageStats {
            count: stored_u64(count, "message count")?,
            bytes: stored_u64(bytes, "message byte size")?,
        })
    }

    /// Searches archived turns newest first and returns bounded metadata-only
    /// matches (never raw payloads).
    ///
    /// Filters by exact `session_id`, inclusive `created_at_from` /
    /// `created_at_to` bounds and a trimmed case-insensitive literal substring
    /// of the archived payload. SQL wildcard characters (`%`, `_`, `\`) are
    /// matched literally. An empty or whitespace-only text query performs no
    /// text filtering and lists the newest turns matching the other filters.
    /// Each match carries a UTF-8-safe snippet capped to
    /// `min(snippet_chars, MAX_ARCHIVE_SEARCH_SNIPPET_CHARS)` characters, and
    /// the result count is capped to `min(limit, MAX_ARCHIVE_SEARCH_RESULTS)`
    /// (`limit == 0` returns no matches).
    pub fn search_archive(
        &self,
        query: &ArchiveSearchQuery<'_>,
    ) -> Result<Vec<ArchiveSearchMatch>, StoreError> {
        let limit = query.limit.min(MAX_ARCHIVE_SEARCH_RESULTS);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let snippet_chars = query.snippet_chars.min(MAX_ARCHIVE_SEARCH_SNIPPET_CHARS);
        let needle = query.text.trim().to_lowercase();
        let mut stmt = self.conn.prepare(
            "SELECT session_id, turn_index, payload, created_at \
             FROM archived_turns \
             WHERE (?1 IS NULL OR session_id = ?1) \
               AND (?2 IS NULL OR created_at >= ?2) \
               AND (?3 IS NULL OR created_at <= ?3) \
             ORDER BY created_at DESC, id DESC",
        )?;
        let mut rows = stmt.query(params![
            query.session_id,
            query.created_at_from,
            query.created_at_to
        ])?;
        let mut matches = Vec::new();
        while let Some(row) = rows.next()? {
            let payload: String = row.get(2)?;
            if !needle.is_empty() && case_insensitive_match_byte(&payload, &needle).is_none() {
                continue;
            }
            let turn_index_raw: i64 = row.get(1)?;
            let turn_index = u32::try_from(turn_index_raw).map_err(|_| {
                StoreError::InvalidStoredValue(format!(
                    "archived turn index out of range: {turn_index_raw}"
                ))
            })?;
            matches.push(ArchiveSearchMatch {
                session_id: row.get(0)?,
                turn_index,
                created_at: row.get(3)?,
                snippet: bounded_snippet(&payload, &needle, snippet_chars),
            });
            if matches.len() >= limit {
                break;
            }
        }
        Ok(matches)
    }

    /// Builds a deterministic, bounded prompt-seed summary of one session from
    /// the permanent `messages` table only; archived turns and tool payloads
    /// are never read.
    ///
    /// Messages are ordered by `position ASC, id ASC`. The rendered `text`
    /// contains role counts, bounded per-message excerpts and an omission
    /// marker when not every message fits. The character budget is clamped to
    /// `MAX_SESSION_SUMMARY_CHARS`; repeated calls on the same database return
    /// identical output, and an empty or unknown session yields zero counts.
    pub fn summarize_session(
        &self,
        session_id: &str,
        max_chars: usize,
    ) -> Result<SessionDigest, StoreError> {
        let budget = max_chars.min(MAX_SESSION_SUMMARY_CHARS);
        let (total, system, user, assistant): (i64, i64, i64, i64) = self.conn.query_row(
            "SELECT COUNT(*), \
                    COALESCE(SUM(CASE WHEN role = 'system' THEN 1 ELSE 0 END), 0), \
                    COALESCE(SUM(CASE WHEN role = 'user' THEN 1 ELSE 0 END), 0), \
                    COALESCE(SUM(CASE WHEN role = 'assistant' THEN 1 ELSE 0 END), 0) \
                 FROM messages WHERE session_id = ?1",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let message_count = stored_u64(total, "message count")?;
        let system_messages = stored_u64(system, "system message count")?;
        let user_messages = stored_u64(user, "user message count")?;
        let assistant_messages = stored_u64(assistant, "assistant message count")?;
        let header = format!(
            "session {session_id}: {message_count} messages \
             (system={system_messages}, user={user_messages}, assistant={assistant_messages})"
        );
        if budget == 0 {
            return Ok(SessionDigest {
                session_id: session_id.to_string(),
                message_count,
                system_messages,
                user_messages,
                assistant_messages,
                included_messages: 0,
                omitted_messages: message_count,
                truncated: message_count > 0,
                text: String::new(),
            });
        }
        let mut text = truncate_chars(&header, budget);
        let used = text.chars().count();
        let mut included_messages = 0u64;
        let mut excerpt_truncated = false;
        let footer_reserve = if message_count > 0 {
            format!("\n[omitted {message_count} messages]")
                .chars()
                .count()
        } else {
            0
        };
        let mut entries_budget = budget.saturating_sub(used).saturating_sub(footer_reserve);
        if message_count > 0 && entries_budget > 0 {
            let excerpt_fetch_chars = limit_to_i64_saturating(MAX_SESSION_MESSAGE_EXCERPT_CHARS);
            let mut stmt = self.conn.prepare(
                "SELECT position, role, substr(content, 1, ?2), length(content) > ?2 \
                 FROM messages WHERE session_id = ?1 ORDER BY position ASC, id ASC",
            )?;
            let mut rows = stmt.query(params![session_id, excerpt_fetch_chars])?;
            while let Some(row) = rows.next()? {
                let position_raw: i64 = row.get(0)?;
                let position = u32::try_from(position_raw).map_err(|_| {
                    StoreError::InvalidStoredValue(format!(
                        "message position out of range: {position_raw}"
                    ))
                })?;
                let role = MessageRole::from_db(&row.get::<_, String>(1)?)?;
                let raw_excerpt: String = row.get(2)?;
                let content_truncated: bool = row.get(3)?;
                let prefix = format!("\n[{position} {role}] ");
                let prefix_chars = prefix.chars().count();
                if entries_budget <= prefix_chars {
                    break;
                }
                let room = entries_budget - prefix_chars;
                if content_truncated || raw_excerpt.chars().count() > room {
                    excerpt_truncated = true;
                }
                let excerpt = render_summary_excerpt(&raw_excerpt, content_truncated, room);
                let entry_chars = prefix_chars + excerpt.chars().count();
                if entry_chars > entries_budget {
                    break;
                }
                text.push_str(&prefix);
                text.push_str(&excerpt);
                entries_budget -= entry_chars;
                included_messages += 1;
            }
        }
        let omitted_messages = message_count.saturating_sub(included_messages);
        if omitted_messages > 0 {
            let marker = format!("\n[omitted {omitted_messages} messages]");
            let projected = text.chars().count() + marker.chars().count();
            if projected <= budget {
                text.push_str(&marker);
            }
        }
        if text.chars().count() > budget {
            text = truncate_chars(&text, budget);
        }
        Ok(SessionDigest {
            session_id: session_id.to_string(),
            message_count,
            system_messages,
            user_messages,
            assistant_messages,
            included_messages,
            omitted_messages,
            truncated: omitted_messages > 0 || excerpt_truncated,
            text,
        })
    }

    /// Loads one bounded page of archived turns ordered newest `turn_index`
    /// first. `before_turn_index` is exclusive.
    pub fn load_archived_turns_page(
        &self,
        session_id: &str,
        limit: usize,
        before_turn_index: Option<u32>,
    ) -> Result<Vec<ArchivedTurn>, StoreError> {
        let limit = limit_to_i64_saturating(limit);
        let before = before_turn_index.map(i64::from);
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, turn_index, payload, created_at \
             FROM archived_turns \
             WHERE session_id = ?1 AND (?2 IS NULL OR turn_index < ?2) \
             ORDER BY turn_index DESC, id DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![session_id, before, limit], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut turns = Vec::new();
        for row in rows {
            let (id, session_id, turn_index, payload_json, created_at) = row?;
            let turn_index = u32::try_from(turn_index).map_err(|_| {
                StoreError::InvalidStoredValue(format!(
                    "archived turn index out of range: {turn_index}"
                ))
            })?;
            let payload: Value = serde_json::from_str(&payload_json)?;
            turns.push(ArchivedTurn {
                id,
                session_id,
                turn_index,
                payload,
                created_at,
            });
        }
        Ok(turns)
    }

    /// Loads one bounded page of persisted turn metrics ordered newest
    /// `turn_index` first, with no prompts or tool output.
    pub fn load_turn_metrics(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<StoredTurnMetrics>, StoreError> {
        let limit = limit_to_i64_saturating(limit);
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, turn_index, payload, created_at \
             FROM turn_metrics WHERE session_id = ?1 \
             ORDER BY turn_index DESC, id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![session_id, limit], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut metrics = Vec::new();
        for row in rows {
            let (id, session_id, turn_index, payload_json, created_at) = row?;
            let turn_index = u32::try_from(turn_index).map_err(|_| {
                StoreError::InvalidStoredValue(format!(
                    "turn metrics index out of range: {turn_index}"
                ))
            })?;
            let summary: Value = serde_json::from_str(&payload_json)?;
            metrics.push(StoredTurnMetrics {
                id,
                session_id,
                turn_index,
                summary,
                created_at,
            });
        }
        Ok(metrics)
    }

    /// Appends one archived turn (JSON payload), touches the session `updated_at`,
    /// and evicts the oldest turns of that session beyond the entry or byte caps
    /// atomically. The fresh turn is always kept, and a payload larger than the
    /// per-session byte cap is rejected before anything is written.
    pub fn append_archived_turn(
        &mut self,
        session_id: &str,
        turn_index: u32,
        payload: &Value,
    ) -> Result<ArchivedTurn, StoreError> {
        let now = now_unix();
        let max_archived_turns = self.retention.max_archived_turns_per_session;
        let max_archived_bytes = self.retention.max_archived_bytes_per_session;
        let payload_json = serde_json::to_string(payload)?;
        let payload_bytes = payload_json.len();
        if payload_bytes > max_archived_bytes {
            return Err(StoreError::ArchivedPayloadTooLarge {
                bytes: payload_bytes,
                max_bytes: max_archived_bytes,
            });
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO archived_turns (session_id, turn_index, payload, created_at) \
             VALUES (?1, ?2, ?3, ?4)",
            params![session_id, i64::from(turn_index), payload_json, now],
        )?;
        let id = tx.last_insert_rowid();
        retention::evict_excess_archived_turns(
            &tx,
            session_id,
            id,
            max_archived_turns,
            max_archived_bytes,
        )?;
        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![now, session_id],
        )?;
        tx.commit()?;
        Ok(ArchivedTurn {
            id,
            session_id: session_id.to_string(),
            turn_index,
            payload: payload.clone(),
            created_at: now,
        })
    }

    /// Loads a session's archived turns by `turn_index`; never mixed with messages.
    pub fn load_archived_turns(&self, session_id: &str) -> Result<Vec<ArchivedTurn>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, turn_index, payload, created_at \
             FROM archived_turns WHERE session_id = ?1 ORDER BY turn_index ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut turns = Vec::new();
        for row in rows {
            let (id, session_id, turn_index, payload_json, created_at) = row?;
            let turn_index = u32::try_from(turn_index).map_err(|_| {
                StoreError::InvalidStoredValue(format!(
                    "archived turn index out of range: {turn_index}"
                ))
            })?;
            let payload: Value = serde_json::from_str(&payload_json)?;
            turns.push(ArchivedTurn {
                id,
                session_id,
                turn_index,
                payload,
                created_at,
            });
        }
        Ok(turns)
    }

    /// Loads persisted UTC-day usage for a session, or `None` when untouched.
    pub fn load_daily_usage(
        &self,
        session_id: &str,
        day: &str,
    ) -> Result<Option<DailySessionUsage>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT turns, tokens, updated_at FROM daily_session_usage \
                 WHERE session_id = ?1 AND day = ?2",
                params![session_id, day],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        match row {
            Some((turns, tokens, updated_at)) => Ok(Some(DailySessionUsage {
                session_id: session_id.to_string(),
                day: day.to_string(),
                turns: stored_u64(turns, "daily turn count")?,
                tokens: stored_u64(tokens, "daily token count")?,
                updated_at,
            })),
            None => Ok(None),
        }
    }

    /// Records a scheduler run and advances the job state in one transaction.
    /// Run history is bounded by FIFO entry and byte caps.
    pub fn record_scheduler_run(
        &mut self,
        update: &SchedulerRunUpdate<'_>,
    ) -> Result<(), StoreError> {
        let now = now_unix();
        let tx = self.conn.transaction()?;
        apply_scheduler_update(&tx, update, now)?;
        tx.commit()?;
        Ok(())
    }

    /// Loads one scheduler job's persisted state, if it has ever been scheduled.
    pub fn load_scheduler_job(
        &self,
        job_id: &str,
    ) -> Result<Option<SchedulerJobState>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT job_id, session_id, next_run_at, last_due_at, last_run_at, \
                        last_outcome, last_tokens, updated_at \
                 FROM scheduler_jobs WHERE job_id = ?1",
                params![job_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, i64>(7)?,
                    ))
                },
            )
            .optional()?;
        match row {
            Some((
                job_id,
                session_id,
                next_run_at,
                last_due_at,
                last_run_at,
                last_outcome,
                last_tokens,
                updated_at,
            )) => Ok(Some(SchedulerJobState {
                job_id,
                session_id,
                next_run_at,
                last_due_at,
                last_run_at,
                last_outcome,
                last_tokens: stored_u64(last_tokens, "scheduler token count")?,
                updated_at,
            })),
            None => Ok(None),
        }
    }

    /// Inserts initial state for a job, or refreshes its session binding while
    /// preserving an existing `next_run_at` so restarts do not lose progress.
    pub fn initialize_scheduler_job(
        &mut self,
        job_id: &str,
        session_id: &str,
        next_run_at: i64,
        now: i64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO scheduler_jobs (
                job_id, session_id, next_run_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(job_id) DO UPDATE SET session_id = excluded.session_id",
            params![job_id, session_id, next_run_at, now],
        )?;
        Ok(())
    }

    /// Removes persisted state for jobs that are no longer present in config.
    pub fn prune_scheduler_jobs(&mut self, active_job_ids: &[String]) -> Result<(), StoreError> {
        if active_job_ids.is_empty() {
            self.conn.execute("DELETE FROM scheduler_jobs", [])?;
            return Ok(());
        }
        let placeholders = vec!["?"; active_job_ids.len()].join(", ");
        let sql = format!("DELETE FROM scheduler_jobs WHERE job_id NOT IN ({placeholders})");
        self.conn
            .execute(&sql, rusqlite::params_from_iter(active_job_ids.iter()))?;
        Ok(())
    }

    /// Loads bounded scheduler run history in insertion order (oldest first).
    pub fn load_scheduler_runs(&self) -> Result<Vec<SchedulerRun>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, job_id, session_id, due_at, ran_at, outcome, tokens, error_code \
             FROM scheduler_runs ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })?;
        let mut runs = Vec::new();
        for row in rows {
            let (id, job_id, session_id, due_at, ran_at, outcome, tokens, error_code) = row?;
            runs.push(SchedulerRun {
                id,
                job_id,
                session_id,
                due_at,
                ran_at,
                outcome,
                tokens: stored_u64(tokens, "scheduler token count")?,
                error_code,
            });
        }
        Ok(runs)
    }

    /// Stores an explicit non-secret setting; secret-like keys are rejected.
    pub fn set_setting(&mut self, key: &str, value: &str) -> Result<(), StoreError> {
        if is_secret_like_setting_key(key) {
            return Err(StoreError::SecretSettingKey(key.to_string()));
        }
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Returns a stored setting value, or `None` when the key is absent.
    pub fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        let value = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value)
    }

    /// Inserts or updates the persisted state of a non-interactive task run.
    pub fn save_task_run(
        &mut self,
        task_id: &str,
        session_id: &str,
        status: &str,
        payload: &Value,
    ) -> Result<(), StoreError> {
        let payload_json = serde_json::to_string(payload)?;
        let now = now_unix();
        self.save_task_run_raw(task_id, session_id, status, &payload_json, now)?;
        Ok(())
    }

    /// Saves a task run and, when attributed, counts one daily task for the
    /// agent in the same transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn save_task_run_attributed(
        &mut self,
        task_id: &str,
        session_id: &str,
        status: &str,
        payload: &Value,
        agent: Option<&str>,
        day: &str,
    ) -> Result<(), StoreError> {
        let payload_json = serde_json::to_string(payload)?;
        let now = now_unix();
        let tx = self.conn.transaction()?;
        save_task_run_tx(&tx, task_id, session_id, status, &payload_json, now)?;
        if let Some(agent) = agent {
            apply_agent_usage_delta(&tx, agent, day, 0, 1, 0, now)?;
            retention::evict_excess_daily_agent_usage(&tx, agent, day)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Saves a terminal task report and, when attributed, adds its consumed
    /// tokens to the agent's UTC-day usage in the same transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn save_task_run_attributed_tokens(
        &mut self,
        task_id: &str,
        session_id: &str,
        status: &str,
        payload: &Value,
        agent: Option<&str>,
        day: &str,
        tokens: u64,
    ) -> Result<(), StoreError> {
        let payload_json = serde_json::to_string(payload)?;
        let now = now_unix();
        let tx = self.conn.transaction()?;
        save_task_run_tx(&tx, task_id, session_id, status, &payload_json, now)?;
        if let Some(agent) = agent {
            apply_agent_usage_delta(&tx, agent, day, 0, 0, tokens, now)?;
            retention::evict_excess_daily_agent_usage(&tx, agent, day)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn save_task_run_raw(
        &self,
        task_id: &str,
        session_id: &str,
        status: &str,
        payload_json: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        validate_task_run_fields(task_id, session_id, status)?;
        self.conn.execute(
            "INSERT INTO task_runs (task_id, session_id, status, payload, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
             ON CONFLICT(task_id) DO UPDATE SET \
             session_id = excluded.session_id, status = excluded.status, \
             payload = excluded.payload, updated_at = excluded.updated_at",
            params![task_id, session_id, status, payload_json, now],
        )?;
        Ok(())
    }

    /// Adds a completed turn and its token count to one agent's UTC-day usage.
    pub fn add_agent_turn_usage(
        &mut self,
        agent: &str,
        day: &str,
        tokens: u64,
    ) -> Result<(), StoreError> {
        self.apply_agent_usage(agent, day, 1, 0, tokens)
    }

    /// Adds one task and its token count to one agent's UTC-day usage.
    pub fn add_agent_task_usage(
        &mut self,
        agent: &str,
        day: &str,
        tokens: u64,
    ) -> Result<(), StoreError> {
        self.apply_agent_usage(agent, day, 0, 1, tokens)
    }

    /// Adds only consumed task tokens to one agent's UTC-day usage.
    pub fn add_agent_task_tokens(
        &mut self,
        agent: &str,
        day: &str,
        tokens: u64,
    ) -> Result<(), StoreError> {
        self.apply_agent_usage(agent, day, 0, 0, tokens)
    }

    fn apply_agent_usage(
        &mut self,
        agent: &str,
        day: &str,
        turns: u64,
        tasks: u64,
        tokens: u64,
    ) -> Result<(), StoreError> {
        validate_agent_usage_key(agent, day)?;
        let now = now_unix();
        let tx = self.conn.transaction()?;
        apply_agent_usage_delta(&tx, agent, day, turns, tasks, tokens, now)?;
        retention::evict_excess_daily_agent_usage(&tx, agent, day)?;
        tx.commit()?;
        Ok(())
    }

    /// Loads one agent's UTC-day usage, or `None` when untouched.
    pub fn load_agent_daily_usage(
        &self,
        agent: &str,
        day: &str,
    ) -> Result<Option<DailyAgentUsage>, StoreError> {
        validate_agent_usage_key(agent, day)?;
        let row = self
            .conn
            .query_row(
                "SELECT turns, tasks, tokens, updated_at FROM daily_agent_usage \
                 WHERE agent = ?1 AND day = ?2",
                params![agent, day],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        match row {
            Some((turns, tasks, tokens, updated_at)) => Ok(Some(DailyAgentUsage {
                agent: agent.to_string(),
                day: day.to_string(),
                turns: stored_u64(turns, "daily agent turn count")?,
                tasks: stored_u64(tasks, "daily agent task count")?,
                tokens: stored_u64(tokens, "daily agent token count")?,
                updated_at,
            })),
            None => Ok(None),
        }
    }

    /// Returns a persisted task run state by id, or `None` when it is absent.
    pub fn load_task_run(&self, task_id: &str) -> Result<Option<TaskRunState>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT task_id, session_id, status, payload, created_at, updated_at \
                 FROM task_runs WHERE task_id = ?1",
                params![task_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()?;
        match row {
            None => Ok(None),
            Some((task_id, session_id, status, payload, created_at, updated_at)) => {
                let payload: Value = serde_json::from_str(&payload)?;
                Ok(Some(TaskRunState {
                    task_id,
                    session_id,
                    status,
                    payload,
                    created_at,
                    updated_at,
                }))
            }
        }
    }

    /// Lists persisted task runs newest `updated_at` first (ties by `task_id`).
    pub fn list_task_runs(&self, limit: usize) -> Result<Vec<TaskRunState>, StoreError> {
        let limit = limit_to_i64_saturating(limit);
        let mut stmt = self.conn.prepare(
            "SELECT task_id, session_id, status, payload, created_at, updated_at \
             FROM task_runs ORDER BY updated_at DESC, task_id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        let mut tasks = Vec::new();
        for row in rows {
            let (task_id, session_id, status, payload, created_at, updated_at) = row?;
            let payload: Value = serde_json::from_str(&payload)?;
            tasks.push(TaskRunState {
                task_id,
                session_id,
                status,
                payload,
                created_at,
                updated_at,
            });
        }
        Ok(tasks)
    }

    /// Marks every task run still marked `running` as failed after a daemon
    /// restart, preserving its last known session id and report fields.
    pub fn mark_orphaned_task_runs_failed(&mut self, now: i64) -> Result<usize, StoreError> {
        let orphaned: Vec<(String, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT task_id, payload FROM task_runs WHERE status = 'running'")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut collected = Vec::new();
            for row in rows {
                collected.push(row?);
            }
            collected
        };
        if orphaned.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        for (task_id, payload_json) in &orphaned {
            let mut payload: Value = serde_json::from_str(payload_json).unwrap_or_else(|_| {
                let mut map = serde_json::Map::new();
                map.insert("task_id".to_string(), Value::String(task_id.clone()));
                map.insert("status".to_string(), Value::String("failed".to_string()));
                Value::Object(map)
            });
            if let Some(object) = payload.as_object_mut() {
                object.insert("status".to_string(), Value::String("failed".to_string()));
                object.insert(
                    "error_step".to_string(),
                    Value::String("startup".to_string()),
                );
                object.insert(
                    "error".to_string(),
                    Value::String("daemon restarted before task completed".to_string()),
                );
            }
            let updated_payload = serde_json::to_string(&payload)?;
            tx.execute(
                "UPDATE task_runs SET status = 'failed', payload = ?1, updated_at = ?2 \
                 WHERE task_id = ?3",
                params![updated_payload, now, task_id],
            )?;
        }
        tx.commit()?;
        Ok(orphaned.len())
    }

    /// Appends one redacted, bounded audit event and enforces FIFO retention.
    pub fn append_audit_event(
        &mut self,
        input: &AuditEventInput<'_>,
    ) -> Result<AuditEvent, StoreError> {
        let actor = sanitize_audit_field(input.actor, MAX_AUDIT_ACTOR_CHARS);
        let action = sanitize_audit_field(input.action, MAX_AUDIT_ACTION_CHARS);
        let outcome = sanitize_audit_field(input.outcome, MAX_AUDIT_OUTCOME_CHARS);
        let summary = sanitize_audit_field(input.summary, MAX_AUDIT_SUMMARY_CHARS);
        if actor.is_empty() || action.is_empty() || outcome.is_empty() {
            return Err(StoreError::InvalidStoredValue(
                "audit actor, action and outcome must be non-empty".to_string(),
            ));
        }
        let session_id = input
            .session_id
            .map(|value| sanitize_audit_id(value, 128))
            .filter(|value| !value.is_empty());
        let task_id = input
            .task_id
            .map(|value| sanitize_audit_id(value, 128))
            .filter(|value| !value.is_empty());
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO audit_events (timestamp, actor, action, session_id, task_id, outcome, summary) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                input.timestamp,
                actor,
                action,
                session_id,
                task_id,
                outcome,
                summary
            ],
        )?;
        let id = tx.last_insert_rowid();
        let prev_hash = tx
            .query_row(
                "SELECT entry_hash FROM audit_events WHERE id < ?1 ORDER BY id DESC LIMIT 1",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or_else(|| AUDIT_GENESIS_HASH.to_string());
        let mut event = AuditEvent {
            id,
            timestamp: input.timestamp,
            actor,
            action,
            session_id,
            task_id,
            outcome,
            summary,
            prev_hash,
            entry_hash: String::new(),
        };
        event.entry_hash = compute_audit_hash(&event);
        tx.execute(
            "UPDATE audit_events SET prev_hash = ?1, entry_hash = ?2 WHERE id = ?3",
            params![event.prev_hash, event.entry_hash, event.id],
        )?;
        retention::evict_excess_audit_events(
            &tx,
            id,
            self.retention.max_audit_events,
            self.retention.max_audit_bytes,
        )?;
        tx.commit()?;
        Ok(event)
    }

    /// Lists audit events newest first, optionally older than `before_id`.
    pub fn list_audit_events(
        &self,
        limit: usize,
        before_id: Option<i64>,
    ) -> Result<Vec<AuditEvent>, StoreError> {
        let limit = limit_to_i64_saturating(limit);
        let mut stmt = self.conn.prepare(
            "SELECT id, timestamp, actor, action, session_id, task_id, outcome, summary, \
                    prev_hash, entry_hash \
             FROM audit_events WHERE (?2 IS NULL OR id < ?2) \
             ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit, before_id], audit_event_from_row)?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row?);
        }
        Ok(events)
    }

    /// Verifies the retained audit hash chain in ascending id order.
    ///
    /// Detects content tampering, link breaks (middle deletion, insertion or
    /// reordering) and malformed hashes. Retention eviction may drop the oldest
    /// rows: the first retained row is treated as the chain boundary and its
    /// `prev_hash` is not compared with an evicted predecessor.
    pub fn verify_audit_chain(&self) -> Result<AuditChainVerification, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, timestamp, actor, action, session_id, task_id, outcome, summary, \
                    prev_hash, entry_hash \
             FROM audit_events ORDER BY id ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut checked = 0usize;
        let mut previous_entry_hash: Option<String> = None;
        while let Some(row) = rows.next()? {
            let event = audit_event_from_row(row)?;
            checked += 1;
            let expected = compute_audit_hash(&event);
            if event.entry_hash != expected {
                return Ok(AuditChainVerification {
                    valid: false,
                    checked,
                    first_bad_id: Some(event.id),
                    reason: Some("entry_hash_mismatch".to_string()),
                });
            }
            match previous_entry_hash.as_deref() {
                Some(previous) if event.prev_hash != previous => {
                    return Ok(AuditChainVerification {
                        valid: false,
                        checked,
                        first_bad_id: Some(event.id),
                        reason: Some("prev_hash_mismatch".to_string()),
                    });
                }
                None if event.prev_hash.len() != 64
                    || !event.prev_hash.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
                {
                    return Ok(AuditChainVerification {
                        valid: false,
                        checked,
                        first_bad_id: Some(event.id),
                        reason: Some("invalid_prev_hash".to_string()),
                    });
                }
                _ => {}
            }
            previous_entry_hash = Some(event.entry_hash);
        }
        Ok(AuditChainVerification {
            valid: true,
            checked,
            first_bad_id: None,
            reason: None,
        })
    }

    /// Returns a bounded, deterministic JSON export of filtered audit events
    /// (newest first) together with the current chain verification result.
    ///
    /// `limit` is clamped to `MAX_AUDIT_EXPORT_LIMIT`; if the serialized payload
    /// would exceed `MAX_AUDIT_EXPORT_BYTES`, oldest events in the page are
    /// dropped and `truncated` is set. No timestamp is generated so identical
    /// database state produces identical JSON.
    pub fn export_audit_json(&self, query: &AuditExportQuery) -> Result<String, StoreError> {
        let effective_limit = query.limit.min(MAX_AUDIT_EXPORT_LIMIT);
        let fetch_limit = limit_to_i64_saturating(effective_limit.saturating_add(1));
        let mut stmt = self.conn.prepare(
            "SELECT id, timestamp, actor, action, session_id, task_id, outcome, summary, \
                    prev_hash, entry_hash \
             FROM audit_events \
             WHERE (?1 IS NULL OR id < ?1) \
               AND (?2 IS NULL OR timestamp >= ?2) \
               AND (?3 IS NULL OR timestamp <= ?3) \
             ORDER BY id DESC LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![
                query.before_id,
                query.timestamp_from,
                query.timestamp_to,
                fetch_limit
            ],
            audit_event_from_row,
        )?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row?);
        }
        let has_more = events.len() > effective_limit;
        if has_more {
            events.truncate(effective_limit);
        }
        let mut truncated = has_more || query.limit > MAX_AUDIT_EXPORT_LIMIT;
        let integrity = self.verify_audit_chain()?;
        loop {
            let value = json!({
                "schema_version": AUDIT_EXPORT_SCHEMA_VERSION,
                "store_schema_version": SCHEMA_VERSION,
                "filters": {
                    "limit": effective_limit,
                    "before_id": query.before_id,
                    "timestamp_from": query.timestamp_from,
                    "timestamp_to": query.timestamp_to,
                },
                "events": events.iter().map(audit_event_json).collect::<Vec<_>>(),
                "integrity": {
                    "valid": integrity.valid,
                    "checked": integrity.checked,
                    "first_bad_id": integrity.first_bad_id,
                    "reason": integrity.reason,
                },
                "truncated": truncated,
            });
            let rendered = serde_json::to_string(&value)?;
            if rendered.len() <= MAX_AUDIT_EXPORT_BYTES || events.is_empty() {
                return Ok(rendered);
            }
            events.pop();
            truncated = true;
        }
    }

    /// Loads persisted UTC-day task usage, or `None` when untouched.
    pub fn load_task_daily_usage(&self, day: &str) -> Result<Option<DailyTaskUsage>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT runs, tokens, updated_at FROM daily_task_usage WHERE day = ?1",
                params![day],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        match row {
            Some((runs, tokens, updated_at)) => Ok(Some(DailyTaskUsage {
                day: day.to_string(),
                runs: stored_u64(runs, "daily task run count")?,
                tokens: stored_u64(tokens, "daily task token count")?,
                updated_at,
            })),
            None => Ok(None),
        }
    }

    /// Atomically checks the UTC-day task caps and reserves one run. Returns
    /// the hit cap without incrementing when a limit is already reached.
    pub fn reserve_task_run(
        &mut self,
        day: &str,
        max_runs: u64,
        max_tokens: u64,
    ) -> Result<Option<TaskBudgetKind>, StoreError> {
        if day.trim().is_empty() || day.len() > 32 {
            return Err(StoreError::InvalidStoredValue(
                "task usage day must be non-empty and bounded".to_string(),
            ));
        }
        let now = now_unix();
        let tx = self.conn.transaction()?;
        let (runs, tokens): (i64, i64) = tx
            .query_row(
                "SELECT runs, tokens FROM daily_task_usage WHERE day = ?1",
                params![day],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .unwrap_or((0, 0));
        let runs = stored_u64(runs, "daily task run count")?;
        let tokens = stored_u64(tokens, "daily task token count")?;
        if max_runs != 0 && runs >= max_runs {
            tx.commit()?;
            return Ok(Some(TaskBudgetKind::Runs));
        }
        if max_tokens != 0 && tokens >= max_tokens {
            tx.commit()?;
            return Ok(Some(TaskBudgetKind::Tokens));
        }
        let next_runs = runs.saturating_add(1);
        tx.execute(
            "INSERT INTO daily_task_usage (day, runs, tokens, updated_at) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(day) DO UPDATE SET runs = excluded.runs, updated_at = excluded.updated_at",
            params![day, i64_from_u64(next_runs), i64_from_u64(tokens), now],
        )?;
        tx.commit()?;
        Ok(None)
    }

    /// Adds consumed task tokens to the UTC-day counter and reports whether the
    /// daily token cap is now exceeded.
    pub fn add_task_tokens(
        &mut self,
        day: &str,
        tokens_used: u64,
        max_tokens: u64,
    ) -> Result<Option<TaskBudgetKind>, StoreError> {
        if day.trim().is_empty() || day.len() > 32 {
            return Err(StoreError::InvalidStoredValue(
                "task usage day must be non-empty and bounded".to_string(),
            ));
        }
        let now = now_unix();
        let tx = self.conn.transaction()?;
        let (runs, tokens): (i64, i64) = tx
            .query_row(
                "SELECT runs, tokens FROM daily_task_usage WHERE day = ?1",
                params![day],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .unwrap_or((0, 0));
        let runs = stored_u64(runs, "daily task run count")?;
        let tokens = stored_u64(tokens, "daily task token count")?;
        let next_tokens = tokens.saturating_add(tokens_used);
        tx.execute(
            "INSERT INTO daily_task_usage (day, runs, tokens, updated_at) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(day) DO UPDATE SET tokens = excluded.tokens, updated_at = excluded.updated_at",
            params![day, i64_from_u64(runs), i64_from_u64(next_tokens), now],
        )?;
        tx.commit()?;
        if max_tokens != 0 && next_tokens > max_tokens {
            Ok(Some(TaskBudgetKind::Tokens))
        } else {
            Ok(None)
        }
    }

    /// Persists the emergency-stop flag and timestamp in the settings table so
    /// it survives daemon and CLI restarts.
    pub fn set_emergency_stop(&mut self, stopped: bool, timestamp: i64) -> Result<(), StoreError> {
        if stopped {
            self.set_setting("emergency_stop", "stopped")?;
            self.set_setting("emergency_stopped_at", &timestamp.to_string())
        } else {
            self.set_setting("emergency_stop", "clear")?;
            self.set_setting("emergency_stopped_at", "")
        }
    }

    /// Returns the timestamp of the active emergency stop, if any.
    pub fn emergency_stopped_at(&self) -> Result<Option<i64>, StoreError> {
        let active = self.get_setting("emergency_stop")?;
        if active.as_deref() != Some("stopped") {
            return Ok(None);
        }
        self.get_setting("emergency_stopped_at")?
            .and_then(|raw| raw.parse::<i64>().ok())
            .map(Some)
            .ok_or_else(|| {
                StoreError::InvalidStoredValue("emergency stop timestamp is invalid".to_string())
            })
    }

    /// Inserts one classified long-term memory entry in the default
    /// `general` scope and returns it.
    pub fn insert_memory(
        &mut self,
        category: MemoryCategory,
        content: &str,
        source: &str,
    ) -> Result<MemoryEntry, StoreError> {
        self.insert_memory_scoped(category, content, source, DEFAULT_MEMORY_SCOPE)
    }

    /// Inserts one classified long-term memory entry in a dedicated scope.
    pub fn insert_memory_scoped(
        &mut self,
        category: MemoryCategory,
        content: &str,
        source: &str,
        scope: &str,
    ) -> Result<MemoryEntry, StoreError> {
        validate_memory_fields(content, source)?;
        validate_memory_scope(scope)?;
        let now = now_unix();
        self.conn.execute(
            "INSERT INTO long_term_memory (category, content, source, scope, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![category.as_str(), content, source, scope, now],
        )?;
        Ok(MemoryEntry {
            id: self.conn.last_insert_rowid(),
            category,
            content: content.to_string(),
            source: source.to_string(),
            scope: scope.to_string(),
            created_at: now,
        })
    }

    /// Returns one long-term memory entry by id, or `None` when it is absent.
    pub fn load_memory(&self, id: i64) -> Result<Option<MemoryEntry>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, category, content, source, scope, created_at \
                 FROM long_term_memory WHERE id = ?1",
                params![id],
                memory_row,
            )
            .optional()?;
        row.map(memory_entry_from_tuple).transpose()
    }

    /// Updates the category, content and source of an existing memory entry.
    pub fn update_memory(
        &mut self,
        id: i64,
        category: MemoryCategory,
        content: &str,
        source: &str,
    ) -> Result<bool, StoreError> {
        validate_memory_fields(content, source)?;
        let affected = self.conn.execute(
            "UPDATE long_term_memory SET category = ?1, content = ?2, source = ?3 \
             WHERE id = ?4",
            params![category.as_str(), content, source, id],
        )?;
        Ok(affected > 0)
    }

    /// Updates an existing memory entry including its dedicated scope.
    pub fn update_memory_scoped(
        &mut self,
        id: i64,
        category: MemoryCategory,
        content: &str,
        source: &str,
        scope: &str,
    ) -> Result<bool, StoreError> {
        validate_memory_fields(content, source)?;
        validate_memory_scope(scope)?;
        let affected = self.conn.execute(
            "UPDATE long_term_memory SET category = ?1, content = ?2, source = ?3, scope = ?4 \
             WHERE id = ?5",
            params![category.as_str(), content, source, scope, id],
        )?;
        Ok(affected > 0)
    }

    /// Searches memory by case-insensitive substring in content or source,
    /// optionally filtered by category, across every scope, newest first.
    pub fn search_memory(
        &self,
        query: &str,
        category: Option<MemoryCategory>,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>, StoreError> {
        self.search_memory_scoped(query, category, None, limit)
    }

    /// Searches memory optionally filtered by category and dedicated scope.
    pub fn search_memory_scoped(
        &self,
        query: &str,
        category: Option<MemoryCategory>,
        scope: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>, StoreError> {
        if let Some(scope) = scope {
            validate_memory_scope(scope)?;
        }
        let limit = limit_to_i64_saturating(limit);
        let needle = query.trim().to_lowercase();
        let mut stmt = self.conn.prepare(
            "SELECT id, category, content, source, scope, created_at FROM long_term_memory \
             WHERE (?1 IS NULL OR category = ?1) \
             AND (?2 IS NULL OR scope = ?2) \
             AND (instr(lower(content), ?3) > 0 OR instr(lower(source), ?3) > 0) \
             ORDER BY created_at DESC, id DESC LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![category.map(MemoryCategory::as_str), scope, needle, limit],
            memory_row,
        )?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(memory_entry_from_tuple(row?)?);
        }
        Ok(entries)
    }

    /// Deletes one long-term memory entry, reporting whether it existed.
    pub fn delete_memory(&mut self, id: i64) -> Result<bool, StoreError> {
        let deleted = self
            .conn
            .execute("DELETE FROM long_term_memory WHERE id = ?1", params![id])?;
        Ok(deleted > 0)
    }

    /// Deletes all long-term memory entries, optionally restricted to one category.
    pub fn purge_memory(&mut self, category: Option<MemoryCategory>) -> Result<usize, StoreError> {
        self.purge_memory_scoped(category, None)
    }

    /// Deletes memory entries filtered by optional category and scope.
    pub fn purge_memory_scoped(
        &mut self,
        category: Option<MemoryCategory>,
        scope: Option<&str>,
    ) -> Result<usize, StoreError> {
        let deleted = match (category, scope) {
            (Some(category), Some(scope)) => self.conn.execute(
                "DELETE FROM long_term_memory WHERE category = ?1 AND scope = ?2",
                params![category.as_str(), scope],
            )?,
            (Some(category), None) => self.conn.execute(
                "DELETE FROM long_term_memory WHERE category = ?1",
                params![category.as_str()],
            )?,
            (None, Some(scope)) => self.conn.execute(
                "DELETE FROM long_term_memory WHERE scope = ?1",
                params![scope],
            )?,
            (None, None) => self.conn.execute("DELETE FROM long_term_memory", [])?,
        };
        Ok(deleted)
    }

    /// Inserts or updates a connector binding bound to one agent. Secret
    /// credential values are never stored in this table; only the bound
    /// non-secret configuration and the names of credential fields are kept.
    pub fn upsert_connector_binding(
        &mut self,
        draft: &ConnectorBindingDraft<'_>,
    ) -> Result<ConnectorBinding, StoreError> {
        let ConnectorBindingDraft {
            id,
            template,
            name,
            agent,
            network,
            config_json,
            credential_fields,
        } = *draft;
        for (label, value) in [
            ("connector id", id),
            ("connector template", template),
            ("connector name", name),
            ("connector agent", agent),
            ("connector network", network),
        ] {
            if value.trim().is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
                return Err(StoreError::InvalidStoredValue(format!(
                    "{label} must be non-empty, bounded and control-free"
                )));
            }
        }
        if credential_fields.len() > 32
            || credential_fields
                .iter()
                .any(|field| field.trim().is_empty() || field.len() > 128)
        {
            return Err(StoreError::InvalidStoredValue(
                "connector credential field names must be bounded".to_string(),
            ));
        }
        let credential_fields_json = serde_json::to_string(credential_fields)?;
        let now = now_unix();
        let tx = self.conn.transaction()?;
        let existing_id: Option<String> = tx
            .query_row(
                "SELECT id FROM connector_bindings WHERE agent = ?1 AND name = ?2",
                params![agent, name],
                |row| row.get(0),
            )
            .optional()?;
        let effective_id = match existing_id {
            Some(existing) => {
                tx.execute(
                    "UPDATE connector_bindings SET template = ?1, network = ?2, \
                     config_json = ?3, credential_fields_json = ?4, updated_at = ?5 \
                     WHERE id = ?6",
                    params![
                        template,
                        network,
                        config_json,
                        credential_fields_json,
                        now,
                        existing
                    ],
                )?;
                existing
            }
            None => {
                tx.execute(
                    "INSERT INTO connector_bindings \
                     (id, template, name, agent, network, config_json, credential_fields_json, \
                      created_at, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                    params![
                        id,
                        template,
                        name,
                        agent,
                        network,
                        config_json,
                        credential_fields_json,
                        now
                    ],
                )?;
                id.to_string()
            }
        };
        let binding = tx.query_row(
            "SELECT id, template, name, agent, network, config_json, \
             credential_fields_json, created_at, updated_at \
             FROM connector_bindings WHERE id = ?1",
            params![effective_id],
            connector_binding_row,
        )?;
        tx.commit()?;
        connector_binding_from_tuple(binding)
    }

    /// Returns one connector binding by id, if present.
    pub fn load_connector_binding(&self, id: &str) -> Result<Option<ConnectorBinding>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, template, name, agent, network, config_json, \
                 credential_fields_json, created_at, updated_at \
                 FROM connector_bindings WHERE id = ?1",
                params![id],
                connector_binding_row,
            )
            .optional()?;
        row.map(connector_binding_from_tuple).transpose()
    }

    /// Lists every connector binding ordered by agent and name.
    pub fn list_connector_bindings(&self) -> Result<Vec<ConnectorBinding>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, template, name, agent, network, config_json, \
             credential_fields_json, created_at, updated_at \
             FROM connector_bindings ORDER BY agent ASC, name ASC, id ASC",
        )?;
        let rows = stmt.query_map([], connector_binding_row)?;
        let mut bindings = Vec::new();
        for row in rows {
            bindings.push(connector_binding_from_tuple(row?)?);
        }
        Ok(bindings)
    }

    /// Deletes one connector binding, reporting whether it existed.
    pub fn delete_connector_binding(&mut self, id: &str) -> Result<bool, StoreError> {
        let deleted = self
            .conn
            .execute("DELETE FROM connector_bindings WHERE id = ?1", params![id])?;
        Ok(deleted > 0)
    }

    /// Persists a bounded structured handoff artifact for a shared session.
    /// The newest 64 handoffs per session are retained.
    pub fn append_handoff(
        &mut self,
        session_id: &str,
        payload: &Value,
    ) -> Result<StoredHandoff, StoreError> {
        let payload_json = serde_json::to_string(payload)?;
        if payload_json.len() > MAX_HANDOFF_PAYLOAD_BYTES {
            return Err(StoreError::InvalidStoredValue(
                "handoff payload is too large".to_string(),
            ));
        }
        let now = now_unix();
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO handoffs (session_id, from_agent, to_agent, payload, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                session_id,
                payload
                    .get("from_agent")
                    .and_then(Value::as_str)
                    .unwrap_or("user"),
                payload
                    .get("to_agent")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown"),
                payload_json,
                now
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "DELETE FROM handoffs WHERE session_id = ?1 AND id NOT IN ( \
             SELECT id FROM handoffs WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2)",
            params![session_id, MAX_HANDOFFS_PER_SESSION],
        )?;
        tx.commit()?;
        Ok(StoredHandoff {
            id,
            session_id: session_id.to_string(),
            payload: payload.clone(),
            created_at: now,
        })
    }

    /// Loads persisted handoff payloads for a session, newest first.
    pub fn load_handoffs(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<StoredHandoff>, StoreError> {
        let limit = limit_to_i64_saturating(limit);
        let mut stmt = self.conn.prepare(
            "SELECT id, payload, created_at FROM handoffs \
             WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![session_id, limit], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut handoffs = Vec::new();
        for row in rows {
            let (id, payload_json, created_at) = row?;
            let payload: Value = serde_json::from_str(&payload_json).map_err(|_| {
                StoreError::InvalidStoredValue("invalid stored handoff payload".to_string())
            })?;
            handoffs.push(StoredHandoff {
                id,
                session_id: session_id.to_string(),
                payload,
                created_at,
            });
        }
        Ok(handoffs)
    }

    /// Inserts or updates the crash-resume checkpoint of an interrupted task.
    pub fn save_mission_checkpoint(
        &mut self,
        task_id: &str,
        stage: &str,
        diff_summary: &str,
        interrupted_turn: u32,
    ) -> Result<MissionCheckpoint, StoreError> {
        if task_id.trim().is_empty()
            || task_id.len() > 128
            || stage.trim().is_empty()
            || stage.len() > 128
            || diff_summary.len() > 16 * 1024
        {
            return Err(StoreError::InvalidStoredValue(
                "mission checkpoint fields must be non-empty and bounded".to_string(),
            ));
        }
        let now = now_unix();
        self.conn.execute(
            "INSERT INTO mission_checkpoints \
             (task_id, stage, diff_summary, interrupted_turn, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(task_id) DO UPDATE SET stage = excluded.stage, \
             diff_summary = excluded.diff_summary, \
             interrupted_turn = excluded.interrupted_turn, \
             updated_at = excluded.updated_at",
            params![
                task_id,
                stage,
                diff_summary,
                i64::from(interrupted_turn),
                now
            ],
        )?;
        Ok(MissionCheckpoint {
            task_id: task_id.to_string(),
            stage: stage.to_string(),
            diff_summary: diff_summary.to_string(),
            interrupted_turn,
            updated_at: now,
        })
    }

    /// Loads the saved mission checkpoint for a task, if any.
    pub fn load_mission_checkpoint(
        &self,
        task_id: &str,
    ) -> Result<Option<MissionCheckpoint>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT task_id, stage, diff_summary, interrupted_turn, updated_at \
                 FROM mission_checkpoints WHERE task_id = ?1",
                params![task_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        match row {
            None => Ok(None),
            Some((task_id, stage, diff_summary, interrupted_turn, updated_at)) => {
                let interrupted_turn = u32::try_from(interrupted_turn).map_err(|_| {
                    StoreError::InvalidStoredValue(format!(
                        "interrupted turn out of range: {interrupted_turn}"
                    ))
                })?;
                Ok(Some(MissionCheckpoint {
                    task_id,
                    stage,
                    diff_summary,
                    interrupted_turn,
                    updated_at,
                }))
            }
        }
    }

    /// Clears the checkpoint of a task once it resumed or finished.
    pub fn clear_mission_checkpoint(&mut self, task_id: &str) -> Result<bool, StoreError> {
        let deleted = self.conn.execute(
            "DELETE FROM mission_checkpoints WHERE task_id = ?1",
            params![task_id],
        )?;
        Ok(deleted > 0)
    }

    /// Inserts a reusable routine with its ordered steps, trigger metadata and
    /// optional agent attribution.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_routine(
        &mut self,
        id: &str,
        name: &str,
        description: &str,
        steps: &[RoutineStep],
        trigger_mode: RoutineTriggerMode,
        trigger_config: &str,
        agent: Option<&str>,
    ) -> Result<Routine, StoreError> {
        validate_routine_fields(id, name, description, steps, trigger_config, agent)?;
        let steps_json = serialize_routine_steps(steps)?;
        let now = now_unix();
        self.conn.execute(
            "INSERT INTO routines \
             (id, name, description, steps, trigger_mode, trigger_config, agent, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![
                id,
                name,
                description,
                steps_json,
                trigger_mode.as_str(),
                trigger_config,
                agent,
                now
            ],
        )?;
        Ok(Routine {
            id: id.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            steps: steps.to_vec(),
            trigger_mode,
            trigger_config: trigger_config.to_string(),
            agent: agent.map(str::to_string),
            created_at: now,
            updated_at: now,
        })
    }

    /// Loads one routine by id, or `None` when absent.
    pub fn load_routine(&self, id: &str) -> Result<Option<Routine>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, name, description, steps, trigger_mode, trigger_config, agent, \
                        created_at, updated_at \
                 FROM routines WHERE id = ?1",
                params![id],
                routine_row,
            )
            .optional()?;
        row.map(routine_from_tuple).transpose()
    }

    /// Lists routines newest `updated_at` first (ties broken by ascending id).
    pub fn list_routines(&self, limit: usize) -> Result<Vec<Routine>, StoreError> {
        let limit = limit_to_i64_saturating(limit);
        let mut stmt = self.conn.prepare(
            "SELECT id, name, description, steps, trigger_mode, trigger_config, agent, \
                    created_at, updated_at \
             FROM routines ORDER BY updated_at DESC, id ASC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], routine_row)?;
        let mut routines = Vec::new();
        for row in rows {
            routines.push(routine_from_tuple(row?)?);
        }
        Ok(routines)
    }

    /// Updates one routine's definition and trigger metadata, returning `None`
    /// when the id does not exist.
    #[allow(clippy::too_many_arguments)]
    pub fn update_routine(
        &mut self,
        id: &str,
        name: &str,
        description: &str,
        steps: &[RoutineStep],
        trigger_mode: RoutineTriggerMode,
        trigger_config: &str,
        agent: Option<&str>,
    ) -> Result<Option<Routine>, StoreError> {
        validate_routine_fields(id, name, description, steps, trigger_config, agent)?;
        let steps_json = serialize_routine_steps(steps)?;
        let now = now_unix();
        let affected = self.conn.execute(
            "UPDATE routines SET name = ?1, description = ?2, steps = ?3, \
             trigger_mode = ?4, trigger_config = ?5, agent = ?6, updated_at = ?7 \
             WHERE id = ?8",
            params![
                name,
                description,
                steps_json,
                trigger_mode.as_str(),
                trigger_config,
                agent,
                now,
                id
            ],
        )?;
        if affected == 0 {
            Ok(None)
        } else {
            self.load_routine(id)
        }
    }

    /// Deletes one routine and cascades its persisted run history.
    pub fn delete_routine(&mut self, id: &str) -> Result<bool, StoreError> {
        let deleted = self
            .conn
            .execute("DELETE FROM routines WHERE id = ?1", params![id])?;
        Ok(deleted > 0)
    }

    /// Loads one routine's persisted schedule cursor, if any.
    pub fn load_routine_schedule(
        &self,
        routine_id: &str,
    ) -> Result<Option<RoutineScheduleState>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT routine_id, expression, next_run_at, last_due_at, last_run_at, updated_at \
                 FROM routine_schedules WHERE routine_id = ?1",
                params![routine_id],
                |row| {
                    Ok(RoutineScheduleState {
                        routine_id: row.get(0)?,
                        expression: row.get(1)?,
                        next_run_at: row.get(2)?,
                        last_due_at: row.get(3)?,
                        last_run_at: row.get(4)?,
                        updated_at: row.get(5)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Inserts or updates a routine's cron expression and next due timestamp
    /// without clearing `last_due_at` or `last_run_at`.
    pub fn set_routine_schedule_next(
        &mut self,
        routine_id: &str,
        expression: &str,
        next_run_at: i64,
        now: i64,
    ) -> Result<(), StoreError> {
        validate_routine_id(routine_id)?;
        self.conn.execute(
            "INSERT INTO routine_schedules (routine_id, expression, next_run_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(routine_id) DO UPDATE SET \
                expression = excluded.expression, \
                next_run_at = excluded.next_run_at, \
                updated_at = excluded.updated_at",
            params![routine_id, expression, next_run_at, now],
        )?;
        Ok(())
    }

    /// Records that a scheduled routine slot was fired and advances `next_run_at`
    /// atomically so restarts never double-fire the same slot.
    pub fn record_routine_schedule_fire(
        &mut self,
        routine_id: &str,
        expression: &str,
        due_at: i64,
        next_run_at: i64,
        now: i64,
    ) -> Result<(), StoreError> {
        validate_routine_id(routine_id)?;
        self.conn.execute(
            "INSERT INTO routine_schedules \
                (routine_id, expression, next_run_at, last_due_at, last_run_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
             ON CONFLICT(routine_id) DO UPDATE SET \
                expression = excluded.expression, \
                next_run_at = excluded.next_run_at, \
                last_due_at = excluded.last_due_at, \
                last_run_at = excluded.last_run_at, \
                updated_at = excluded.updated_at",
            params![routine_id, expression, next_run_at, due_at, now],
        )?;
        Ok(())
    }

    /// Removes a routine's persisted schedule cursor (for example when its
    /// trigger mode changes away from `schedule`).
    pub fn delete_routine_schedule(&mut self, routine_id: &str) -> Result<bool, StoreError> {
        let deleted = self.conn.execute(
            "DELETE FROM routine_schedules WHERE routine_id = ?1",
            params![routine_id],
        )?;
        Ok(deleted > 0)
    }

    /// Inserts one routine run with a bounded per-routine history.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_routine_run(
        &mut self,
        id: &str,
        routine_id: &str,
        status: &str,
        trigger: &str,
        current_step: u32,
        payload: &Value,
    ) -> Result<RoutineRun, StoreError> {
        validate_routine_run_fields(id, routine_id, status, trigger)?;
        let payload_json = serde_json::to_string(payload)?;
        let now = now_unix();
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO routine_runs \
             (id, routine_id, status, trigger, current_step, payload, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                id,
                routine_id,
                status,
                trigger,
                i64::from(current_step),
                payload_json,
                now
            ],
        )?;
        tx.execute(
            "DELETE FROM routine_runs WHERE routine_id = ?1 AND id NOT IN (\
                 SELECT id FROM routine_runs WHERE routine_id = ?1 \
                 ORDER BY created_at DESC, id DESC LIMIT ?2)",
            params![
                routine_id,
                limit_to_i64_saturating(MAX_ROUTINE_RUNS_PER_ROUTINE)
            ],
        )?;
        tx.commit()?;
        Ok(RoutineRun {
            id: id.to_string(),
            routine_id: routine_id.to_string(),
            status: status.to_string(),
            trigger: trigger.to_string(),
            current_step,
            payload: payload.clone(),
            created_at: now,
            updated_at: now,
        })
    }

    /// Updates a routine run's status, current step and safe payload.
    pub fn update_routine_run(
        &mut self,
        id: &str,
        status: &str,
        current_step: u32,
        payload: &Value,
    ) -> Result<bool, StoreError> {
        validate_routine_run_fields(id, id, status, "manual")?;
        let payload_json = serde_json::to_string(payload)?;
        let now = now_unix();
        let affected = self.conn.execute(
            "UPDATE routine_runs SET status = ?1, current_step = ?2, payload = ?3, \
             updated_at = ?4 WHERE id = ?5",
            params![status, i64::from(current_step), payload_json, now, id],
        )?;
        Ok(affected > 0)
    }

    /// Loads one routine run by id, or `None` when absent.
    pub fn load_routine_run(&self, id: &str) -> Result<Option<RoutineRun>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, routine_id, status, trigger, current_step, payload, \
                        created_at, updated_at \
                 FROM routine_runs WHERE id = ?1",
                params![id],
                routine_run_row,
            )
            .optional()?;
        row.map(routine_run_from_tuple).transpose()
    }

    /// Lists one routine's runs newest first.
    pub fn list_routine_runs(
        &self,
        routine_id: &str,
        limit: usize,
    ) -> Result<Vec<RoutineRun>, StoreError> {
        let limit = limit_to_i64_saturating(limit);
        let mut stmt = self.conn.prepare(
            "SELECT id, routine_id, status, trigger, current_step, payload, \
                    created_at, updated_at \
             FROM routine_runs WHERE routine_id = ?1 \
             ORDER BY created_at DESC, id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![routine_id, limit], routine_run_row)?;
        let mut runs = Vec::new();
        for row in rows {
            runs.push(routine_run_from_tuple(row?)?);
        }
        Ok(runs)
    }

    /// Marks every routine run still active after a daemon restart as failed,
    /// preserving its safe payload with an explicit startup error.
    pub fn mark_orphaned_routine_runs_failed(&mut self, now: i64) -> Result<usize, StoreError> {
        let orphaned: Vec<(String, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, payload FROM routine_runs \
                 WHERE status IN ('running', 'awaiting_approval')",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut collected = Vec::new();
            for row in rows {
                collected.push(row?);
            }
            collected
        };
        if orphaned.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        for (run_id, payload_json) in &orphaned {
            let mut payload: Value = serde_json::from_str(payload_json)
                .unwrap_or_else(|_| json!({"steps": [], "error": null, "error_code": null}));
            if let Some(object) = payload.as_object_mut() {
                object.insert("error_code".to_string(), json!("startup"));
                object.insert(
                    "error".to_string(),
                    json!("daemon restarted before routine run completed"),
                );
                object.insert("finished_at".to_string(), json!(now));
            }
            if let Some(steps) = payload.get_mut("steps").and_then(Value::as_array_mut) {
                for step in steps {
                    let status = step.get("status").and_then(Value::as_str).unwrap_or("");
                    if matches!(status, "running" | "awaiting_approval") {
                        step["status"] = json!("failed");
                        step["error"] = json!("daemon restarted before routine run completed");
                    }
                }
            }
            let updated_payload = serde_json::to_string(&payload)?;
            tx.execute(
                "UPDATE routine_runs SET status = 'failed', payload = ?1, updated_at = ?2 \
                 WHERE id = ?3",
                params![updated_payload, now, run_id],
            )?;
        }
        tx.commit()?;
        Ok(orphaned.len())
    }

    /// Deletes a session, its optional title setting, and cascades its messages
    /// and archived turns.
    pub fn delete_session(&mut self, session_id: &str) -> Result<bool, StoreError> {
        let tx = self.conn.transaction()?;
        let affected = tx.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        tx.execute(
            "DELETE FROM settings WHERE key = ?1",
            params![format!("session.title.{session_id}")],
        )?;
        tx.execute(
            "DELETE FROM settings WHERE key = ?1",
            params![format!("session.members.{session_id}")],
        )?;
        tx.commit()?;
        Ok(affected > 0)
    }
}

/// Maximum persisted handoffs retained per session.
const MAX_HANDOFFS_PER_SESSION: i64 = 64;
/// Maximum serialized handoff payload size in bytes.
const MAX_HANDOFF_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_MEMORY_CONTENT_BYTES: usize = 16 * 1024;
const MAX_MEMORY_SOURCE_BYTES: usize = 512;
const MAX_MEMORY_SCOPE_BYTES: usize = 128;
/// Default long-term memory scope shared by unattributed entries.
pub const DEFAULT_MEMORY_SCOPE: &str = "general";

type MemoryRow = (i64, String, String, String, String, i64);

type ConnectorBindingTuple = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
);

fn connector_binding_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ConnectorBindingTuple> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
    ))
}

fn connector_binding_from_tuple(
    tuple: ConnectorBindingTuple,
) -> Result<ConnectorBinding, StoreError> {
    let (
        id,
        template,
        name,
        agent,
        network,
        config_json,
        credential_fields_json,
        created_at,
        updated_at,
    ) = tuple;
    let credential_fields: Vec<String> =
        serde_json::from_str(&credential_fields_json).map_err(|_| {
            StoreError::InvalidStoredValue("invalid connector credential fields".to_string())
        })?;
    let _: Value = serde_json::from_str(&config_json)
        .map_err(|_| StoreError::InvalidStoredValue("invalid connector config JSON".to_string()))?;
    Ok(ConnectorBinding {
        id,
        template,
        name,
        agent,
        network,
        config_json,
        credential_fields,
        created_at,
        updated_at,
    })
}

fn memory_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

fn memory_entry_from_tuple(
    (id, category, content, source, scope, created_at): MemoryRow,
) -> Result<MemoryEntry, StoreError> {
    Ok(MemoryEntry {
        id,
        category: MemoryCategory::from_db(&category)?,
        content,
        source,
        scope,
        created_at,
    })
}

/// Validates a dedicated memory scope identifier (`general` or a teammate
/// scope). Rejects empty values, separators and control characters.
pub fn validate_memory_scope(scope: &str) -> Result<(), StoreError> {
    let trimmed = scope.trim();
    if trimmed.is_empty()
        || trimmed != scope
        || trimmed.len() > MAX_MEMORY_SCOPE_BYTES
        || matches!(trimmed, "." | "..")
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
    {
        return Err(StoreError::InvalidStoredValue(
            "memory scope must be non-empty, bounded and free of separators or control characters"
                .to_string(),
        ));
    }
    Ok(())
}

fn validate_memory_fields(content: &str, source: &str) -> Result<(), StoreError> {
    let valid = !content.trim().is_empty()
        && content.len() <= MAX_MEMORY_CONTENT_BYTES
        && !source.trim().is_empty()
        && source.len() <= MAX_MEMORY_SOURCE_BYTES;
    if valid {
        Ok(())
    } else {
        Err(StoreError::InvalidStoredValue(
            "memory content and source must be non-empty and bounded".to_string(),
        ))
    }
}

const MAX_ROUTINE_ID_BYTES: usize = 128;
const MAX_ROUTINE_NAME_BYTES: usize = 128;
const MAX_ROUTINE_DESCRIPTION_BYTES: usize = 2048;
const MAX_ROUTINE_TRIGGER_CONFIG_BYTES: usize = 256;
const MAX_ROUTINE_STEPS: usize = 50;
const MAX_ROUTINE_STEP_TITLE_BYTES: usize = 128;
const MAX_ROUTINE_STEP_INSTRUCTION_BYTES: usize = 4096;
const MAX_ROUTINE_AGENT_BYTES: usize = 128;
/// Maximum persisted run history entries retained per routine (newest kept).
pub const MAX_ROUTINE_RUNS_PER_ROUTINE: usize = 100;

type RoutineRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    i64,
    i64,
);

fn routine_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoutineRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
    ))
}

fn routine_from_tuple(row: RoutineRow) -> Result<Routine, StoreError> {
    let (
        id,
        name,
        description,
        steps_json,
        trigger_mode,
        trigger_config,
        agent,
        created_at,
        updated_at,
    ) = row;
    Ok(Routine {
        id,
        name,
        description,
        steps: parse_routine_steps(&steps_json)?,
        trigger_mode: RoutineTriggerMode::from_db(&trigger_mode)?,
        trigger_config,
        agent,
        created_at,
        updated_at,
    })
}

type RoutineRunRow = (String, String, String, String, i64, String, i64, i64);

fn routine_run_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RoutineRunRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
    ))
}

fn routine_run_from_tuple(row: RoutineRunRow) -> Result<RoutineRun, StoreError> {
    let (id, routine_id, status, trigger, current_step, payload_json, created_at, updated_at) = row;
    let current_step = u32::try_from(current_step).map_err(|_| {
        StoreError::InvalidStoredValue(format!(
            "routine run current_step out of range: {current_step}"
        ))
    })?;
    let payload: Value = serde_json::from_str(&payload_json)?;
    Ok(RoutineRun {
        id,
        routine_id,
        status,
        trigger,
        current_step,
        payload,
        created_at,
        updated_at,
    })
}

fn serialize_routine_steps(steps: &[RoutineStep]) -> Result<String, StoreError> {
    let value = Value::Array(
        steps
            .iter()
            .map(|step| {
                json!({
                    "title": step.title,
                    "instruction": step.instruction,
                    "requires_approval": step.requires_approval,
                })
            })
            .collect(),
    );
    Ok(serde_json::to_string(&value)?)
}

fn parse_routine_steps(raw: &str) -> Result<Vec<RoutineStep>, StoreError> {
    let value: Value = serde_json::from_str(raw)?;
    let Some(items) = value.as_array() else {
        return Err(StoreError::InvalidStoredValue(
            "routine steps must be a JSON array".to_string(),
        ));
    };
    let mut steps = Vec::with_capacity(items.len());
    for item in items {
        let Some(object) = item.as_object() else {
            return Err(StoreError::InvalidStoredValue(
                "routine step must be a JSON object".to_string(),
            ));
        };
        let title = object.get("title").and_then(Value::as_str).ok_or_else(|| {
            StoreError::InvalidStoredValue("routine step title must be a string".to_string())
        })?;
        let instruction = object
            .get("instruction")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                StoreError::InvalidStoredValue(
                    "routine step instruction must be a string".to_string(),
                )
            })?;
        let requires_approval = object
            .get("requires_approval")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        steps.push(RoutineStep {
            title: title.to_string(),
            instruction: instruction.to_string(),
            requires_approval,
        });
    }
    Ok(steps)
}

fn has_forbidden_routine_control(value: &str, allow_layout: bool) -> bool {
    value
        .chars()
        .any(|ch| ch.is_control() && !(allow_layout && matches!(ch, '\n' | '\r' | '\t')))
}

fn validate_routine_id(id: &str) -> Result<(), StoreError> {
    if id.trim().is_empty()
        || id.len() > MAX_ROUTINE_ID_BYTES
        || id
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
    {
        return Err(StoreError::InvalidStoredValue(
            "routine id must be non-empty, bounded and free of path/control characters".to_string(),
        ));
    }
    Ok(())
}

fn validate_routine_fields(
    id: &str,
    name: &str,
    description: &str,
    steps: &[RoutineStep],
    trigger_config: &str,
    agent: Option<&str>,
) -> Result<(), StoreError> {
    validate_routine_id(id)?;
    if name.trim().is_empty()
        || name.len() > MAX_ROUTINE_NAME_BYTES
        || has_forbidden_routine_control(name, false)
    {
        return Err(StoreError::InvalidStoredValue(
            "routine name must be non-empty, bounded and free of control characters".to_string(),
        ));
    }
    if description.len() > MAX_ROUTINE_DESCRIPTION_BYTES
        || has_forbidden_routine_control(description, true)
    {
        return Err(StoreError::InvalidStoredValue(
            "routine description is too long or contains forbidden control characters".to_string(),
        ));
    }
    if steps.is_empty() || steps.len() > MAX_ROUTINE_STEPS {
        return Err(StoreError::InvalidStoredValue(format!(
            "routine must define between 1 and {MAX_ROUTINE_STEPS} steps"
        )));
    }
    for step in steps {
        if step.title.len() > MAX_ROUTINE_STEP_TITLE_BYTES
            || has_forbidden_routine_control(&step.title, false)
        {
            return Err(StoreError::InvalidStoredValue(
                "routine step title is too long or contains control characters".to_string(),
            ));
        }
        if step.instruction.trim().is_empty()
            || step.instruction.len() > MAX_ROUTINE_STEP_INSTRUCTION_BYTES
            || has_forbidden_routine_control(&step.instruction, true)
        {
            return Err(StoreError::InvalidStoredValue(
                "routine step instruction must be non-empty and bounded".to_string(),
            ));
        }
    }
    if trigger_config.len() > MAX_ROUTINE_TRIGGER_CONFIG_BYTES
        || has_forbidden_routine_control(trigger_config, false)
    {
        return Err(StoreError::InvalidStoredValue(
            "routine trigger configuration is too long or contains control characters".to_string(),
        ));
    }
    if let Some(agent) = agent {
        if agent.trim().is_empty()
            || agent.len() > MAX_ROUTINE_AGENT_BYTES
            || has_forbidden_routine_control(agent, false)
            || agent.contains('/')
            || agent.contains('\\')
        {
            return Err(StoreError::InvalidStoredValue(
                "routine agent must be non-empty, bounded and free of control/path characters"
                    .to_string(),
            ));
        }
    }
    Ok(())
}

fn validate_routine_run_fields(
    id: &str,
    routine_id: &str,
    status: &str,
    trigger: &str,
) -> Result<(), StoreError> {
    validate_routine_id(id)?;
    validate_routine_id(routine_id)?;
    if !matches!(
        status,
        "running" | "awaiting_approval" | "success" | "failed" | "denied"
    ) {
        return Err(StoreError::InvalidStoredValue(format!(
            "invalid routine run status: {status}"
        )));
    }
    RoutineTriggerMode::from_db(trigger)?;
    Ok(())
}

/// Returns the lowercase hex SHA-256 digest of a raw HTTP session cookie token.
/// Only this digest is persisted in SQLite so database dumps never expose live cookies.
pub fn hash_auth_session_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

impl Store {
    /// Deletes expired persisted HTTP sessions (`expires_at <= now`).
    pub fn prune_expired_auth_sessions(&self, now: i64) -> Result<usize, StoreError> {
        let changed = self
            .conn
            .execute("DELETE FROM auth_sessions WHERE expires_at <= ?1", [now])?;
        Ok(changed)
    }

    /// Persists a hashed HTTP session token while enforcing `max_sessions` FIFO eviction.
    pub fn create_auth_session(
        &mut self,
        id: &str,
        token_hash: &str,
        now: i64,
        expires_at: i64,
        max_sessions: usize,
    ) -> Result<(), StoreError> {
        let cap = max_sessions.max(1) as i64;
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM auth_sessions WHERE expires_at <= ?1", [now])?;
        loop {
            let count: i64 =
                tx.query_row("SELECT COUNT(*) FROM auth_sessions", [], |row| row.get(0))?;
            if count < cap {
                break;
            }
            let oldest: Option<String> = tx
                .query_row(
                    "SELECT id FROM auth_sessions \
                     ORDER BY created_at ASC, last_seen_at ASC, id ASC LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(oldest_id) = oldest else {
                break;
            };
            tx.execute("DELETE FROM auth_sessions WHERE id = ?1", [oldest_id])?;
        }
        tx.execute(
            "INSERT INTO auth_sessions (id, token_hash, created_at, last_seen_at, expires_at) \
             VALUES (?1, ?2, ?3, ?3, ?4)",
            params![id, token_hash, now, expires_at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Validates a hashed session token, pruning expired sessions and sliding `expires_at`
    /// forward when `now > last_seen_at`.
    pub fn validate_auth_session_hash(
        &self,
        token_hash: &str,
        now: i64,
        sliding_ttl_secs: i64,
    ) -> Result<Option<String>, StoreError> {
        self.prune_expired_auth_sessions(now)?;
        let row: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT id, last_seen_at FROM auth_sessions \
                 WHERE token_hash = ?1 AND expires_at > ?2",
                params![token_hash, now],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((id, last_seen_at)) = row else {
            return Ok(None);
        };
        if now > last_seen_at {
            let next_expires = now.saturating_add(sliding_ttl_secs.max(1));
            self.conn.execute(
                "UPDATE auth_sessions SET last_seen_at = ?1, expires_at = ?2 WHERE id = ?3",
                params![now, next_expires, id],
            )?;
        }
        Ok(Some(id))
    }

    /// Lists active persisted HTTP sessions newest-first without exposing token hashes.
    pub fn list_auth_sessions(
        &self,
        now: i64,
        limit: usize,
    ) -> Result<Vec<AuthSessionRecord>, StoreError> {
        self.prune_expired_auth_sessions(now)?;
        let mut stmt = self.conn.prepare(
            "SELECT id, created_at, last_seen_at, expires_at FROM auth_sessions \
             ORDER BY created_at DESC, id ASC LIMIT ?1",
        )?;
        let mapped = stmt.query_map([limit as i64], |row| {
            Ok(AuthSessionRecord {
                id: row.get(0)?,
                created_at: row.get(1)?,
                last_seen_at: row.get(2)?,
                expires_at: row.get(3)?,
            })
        })?;
        let mut sessions = Vec::new();
        for item in mapped {
            sessions.push(item?);
        }
        Ok(sessions)
    }

    /// Returns the safe session ID for an unexpired hashed token.
    pub fn auth_session_id_by_hash(
        &self,
        token_hash: &str,
        now: i64,
    ) -> Result<Option<String>, StoreError> {
        self.prune_expired_auth_sessions(now)?;
        let id = self
            .conn
            .query_row(
                "SELECT id FROM auth_sessions WHERE token_hash = ?1 AND expires_at > ?2",
                params![token_hash, now],
                |row| row.get(0),
            )
            .optional()?;
        Ok(id)
    }

    /// Deletes one persisted session by its hashed token.
    pub fn delete_auth_session_by_hash(&self, token_hash: &str) -> Result<bool, StoreError> {
        let changed = self.conn.execute(
            "DELETE FROM auth_sessions WHERE token_hash = ?1",
            [token_hash],
        )?;
        Ok(changed > 0)
    }

    /// Revokes one persisted session by its safe public ID.
    pub fn revoke_auth_session_by_id(&self, id: &str) -> Result<usize, StoreError> {
        let changed = self
            .conn
            .execute("DELETE FROM auth_sessions WHERE id = ?1", [id])?;
        Ok(changed)
    }

    /// Revokes all persisted HTTP sessions.
    pub fn revoke_all_auth_sessions(&self) -> Result<usize, StoreError> {
        let changed = self.conn.execute("DELETE FROM auth_sessions", [])?;
        Ok(changed)
    }

    /// Counts non-expired persisted HTTP sessions after pruning expired entries.
    pub fn count_auth_sessions(&self, now: i64) -> Result<usize, StoreError> {
        self.prune_expired_auth_sessions(now)?;
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM auth_sessions", [], |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::*;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_db_path(label: &str) -> PathBuf {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "tacet_store_{label}_{}_{ts}_{seq}.sqlite",
            std::process::id()
        ))
    }

    fn session_ids(store: &Store) -> Vec<String> {
        let mut stmt = store
            .conn
            .prepare("SELECT id FROM sessions ORDER BY id ASC")
            .unwrap();
        let rows = stmt.query_map([], |row| row.get::<_, String>(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    #[test]
    fn open_initializes_schema_v2_pragmas_and_default_path() {
        let store = Store::open_in_memory().expect("in-memory store opens");
        let foreign_keys: i64 = store
            .conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(foreign_keys, 1);
        assert_eq!(user_version, SCHEMA_VERSION);

        let mut tables: Vec<String> = store
            .conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' \
                 AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        tables.sort();
        assert_eq!(
            tables,
            vec![
                "archived_turns",
                "audit_events",
                "auth_sessions",
                "connector_bindings",
                "daily_agent_usage",
                "daily_session_usage",
                "daily_task_usage",
                "handoffs",
                "long_term_memory",
                "messages",
                "mission_checkpoints",
                "routine_runs",
                "routine_schedules",
                "routines",
                "scheduler_jobs",
                "scheduler_runs",
                "sessions",
                "settings",
                "task_runs",
                "turn_metrics",
            ]
        );

        assert_eq!(default_path(), PathBuf::from(".tacet/tacet.sqlite"));
        assert!(!default_path().is_absolute());
    }

    #[test]
    fn rejects_unsupported_schema_versions() {
        let path = temp_db_path("version");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = 99;").unwrap();
        }
        let result = Store::open(&path);
        match result {
            Err(StoreError::UnsupportedSchemaVersion(99)) => {}
            other => panic!("expected UnsupportedSchemaVersion(99), got {other:?}"),
        }
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn rejects_negative_schema_versions_without_creating_tables() {
        let path = temp_db_path("negative-version");
        let _ = fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA user_version = -1;").unwrap();
        }

        match Store::open(&path) {
            Err(StoreError::InvalidSchemaVersion(-1)) => {}
            other => panic!("expected InvalidSchemaVersion(-1), got {other:?}"),
        }

        let conn = Connection::open(&path).unwrap();
        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, -1);
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
        drop(conn);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn data_survives_closing_and_reopening_the_database() {
        let path = temp_db_path("reopen");
        let _ = fs::remove_file(&path);

        let archived_payload = json!({
            "tool": "read_file",
            "arguments": {"path": "README.md"},
            "output": "raw tool output stays out of messages"
        });

        let (schema_version_before, schema_objects_before) = {
            let mut store = Store::open(&path).expect("store opens in temp dir");
            store.create_session("sess-reopen").unwrap();
            store
                .append_message("sess-reopen", MessageRole::System, "system prompt")
                .unwrap();
            store
                .append_message("sess-reopen", MessageRole::User, "hello")
                .unwrap();
            store
                .append_message("sess-reopen", MessageRole::Assistant, "hi")
                .unwrap();
            store
                .append_archived_turn("sess-reopen", 0, &archived_payload)
                .unwrap();
            store.set_setting("model", "test-model").unwrap();
            let schema_version: i64 = store
                .conn
                .query_row("PRAGMA schema_version", [], |row| row.get(0))
                .unwrap();
            let objects: Vec<(String, String)> = store
                .conn
                .prepare(
                    "SELECT name, sql FROM sqlite_master \
                     WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            (schema_version, objects)
        };

        let mut store = Store::open(&path).expect("store reopens");
        let user_version: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(user_version, SCHEMA_VERSION);
        let schema_version_after: i64 = store
            .conn
            .query_row("PRAGMA schema_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            schema_version_after, schema_version_before,
            "reopening a v1 database must not apply DDL or recreate tables"
        );
        let schema_objects_after: Vec<(String, String)> = store
            .conn
            .prepare(
                "SELECT name, sql FROM sqlite_master \
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(schema_objects_after, schema_objects_before);

        let messages = store.load_messages("sess-reopen").unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].role, MessageRole::System);
        assert_eq!(messages[0].content, "system prompt");
        assert_eq!(messages[1].role, MessageRole::User);
        assert_eq!(messages[2].role, MessageRole::Assistant);
        assert_eq!(messages[2].content, "hi");

        let turns = store.load_archived_turns("sess-reopen").unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].turn_index, 0);
        assert_eq!(turns[0].payload, archived_payload);
        assert_eq!(
            store.get_setting("model").unwrap().as_deref(),
            Some("test-model")
        );
        assert!(store.delete_session("sess-reopen").unwrap());

        drop(store);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn messages_round_trip_in_order_with_expected_roles() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("sess-order").unwrap();
        store
            .append_message("sess-order", MessageRole::System, "rules")
            .unwrap();
        store
            .append_message("sess-order", MessageRole::User, "first question")
            .unwrap();
        store
            .append_message("sess-order", MessageRole::Assistant, "first answer")
            .unwrap();
        store
            .append_message("sess-order", MessageRole::User, "second question")
            .unwrap();
        store
            .append_message("sess-order", MessageRole::Assistant, "second answer")
            .unwrap();

        let messages = store.load_messages("sess-order").unwrap();
        let roles: Vec<MessageRole> = messages.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![
                MessageRole::System,
                MessageRole::User,
                MessageRole::Assistant,
                MessageRole::User,
                MessageRole::Assistant,
            ]
        );
        let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(
            contents,
            vec![
                "rules",
                "first question",
                "first answer",
                "second question",
                "second answer",
            ]
        );
        let positions: Vec<u32> = messages.iter().map(|m| m.position).collect();
        assert_eq!(positions, vec![0, 1, 2, 3, 4]);
        assert!(messages.iter().all(|m| m.id > 0 && m.created_at > 0));
    }

    #[test]
    fn archived_turns_stay_separate_from_loaded_messages() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("sess-archive").unwrap();
        store
            .append_message("sess-archive", MessageRole::User, "question")
            .unwrap();
        store
            .append_message("sess-archive", MessageRole::Assistant, "answer")
            .unwrap();

        let later = json!({"tool": "run_shell", "output": "archive payload alpha"});
        let earlier = json!({"tool": "read_file", "output": "archive payload beta"});
        store
            .append_archived_turn("sess-archive", 1, &later)
            .unwrap();
        store
            .append_archived_turn("sess-archive", 0, &earlier)
            .unwrap();

        let messages = store.load_messages("sess-archive").unwrap();
        assert_eq!(messages.len(), 2);
        assert!(messages.iter().all(|m| matches!(
            m.role,
            MessageRole::System | MessageRole::User | MessageRole::Assistant
        )));
        assert!(messages
            .iter()
            .all(|m| !m.content.contains("archive payload")));

        let turns = store.load_archived_turns("sess-archive").unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].turn_index, 0);
        assert_eq!(turns[0].payload, earlier);
        assert_eq!(turns[1].turn_index, 1);
        assert_eq!(turns[1].payload, later);
    }

    #[test]
    fn delete_session_cascades_messages_and_archived_turns() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("sess-delete").unwrap();
        store.create_session("sess-keep").unwrap();
        for id in ["sess-delete", "sess-keep"] {
            store
                .append_message(id, MessageRole::User, "question")
                .unwrap();
            store
                .append_message(id, MessageRole::Assistant, "answer")
                .unwrap();
            store
                .append_archived_turn(id, 0, &json!({"turn": 0}))
                .unwrap();
        }

        assert!(store.delete_session("sess-delete").unwrap());
        assert!(!store.delete_session("sess-delete").unwrap());
        assert!(store.load_messages("sess-delete").unwrap().is_empty());
        assert!(store.load_archived_turns("sess-delete").unwrap().is_empty());
        assert_eq!(store.load_messages("sess-keep").unwrap().len(), 2);
        assert_eq!(store.load_archived_turns("sess-keep").unwrap().len(), 1);
    }

    #[test]
    fn raw_insert_of_tool_role_is_rejected_by_check_constraint() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("sess-check").unwrap();
        let result = store.conn.execute(
            "INSERT INTO messages (session_id, position, role, content, created_at) \
             VALUES (?1, 0, 'tool', 'raw tool output', 1)",
            params!["sess-check"],
        );
        assert!(
            result.is_err(),
            "CHECK constraint must reject the tool role even in raw SQL"
        );
        assert!(store.load_messages("sess-check").unwrap().is_empty());
    }

    #[test]
    fn unknown_stored_role_fails_to_load_instead_of_being_coerced() {
        let path = temp_db_path("bad-role");
        let _ = fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (
                    id TEXT PRIMARY KEY,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_id TEXT NOT NULL,
                    position INTEGER NOT NULL,
                    role TEXT NOT NULL,
                    content TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    UNIQUE(session_id, position)
                );
                INSERT INTO sessions (id, created_at, updated_at) VALUES ('legacy', 1, 1);
                INSERT INTO messages (session_id, position, role, content, created_at)
                VALUES ('legacy', 0, 'tool', 'stored tool trace', 1);
                PRAGMA user_version = 1;",
            )
            .unwrap();
        }

        let store = Store::open(&path).expect("schema v1 opens without migration");
        match store.load_messages("legacy") {
            Err(StoreError::InvalidRole(role)) => assert_eq!(role, "tool"),
            other => panic!("expected InvalidRole(tool), got {other:?}"),
        }
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn settings_round_trip_and_secret_like_keys_are_rejected() {
        let mut store = Store::open_in_memory().unwrap();
        store.set_setting("model", "test-model").unwrap();
        store.set_setting("history_max_chars", "40000").unwrap();
        store.set_setting("keyboard_layout", "qwerty").unwrap();
        store.set_setting("monkey", "allowed").unwrap();
        assert_eq!(
            store.get_setting("model").unwrap().as_deref(),
            Some("test-model")
        );
        assert_eq!(store.get_setting("missing").unwrap(), None);

        store.set_setting("model", "updated-model").unwrap();
        assert_eq!(
            store.get_setting("model").unwrap().as_deref(),
            Some("updated-model")
        );

        for key in [
            "TACET_API_KEY",
            "tacet_api_key",
            "OPENAI_API_KEY",
            "TELEGRAM_BOT_TOKEN",
            "SIGNING_KEY",
            "CLIENT_SECRET",
            "DB_PASSWORD",
            "API_KEY",
            "TOKEN",
            "PASSWORD",
            "x-api-key",
            "xApiKey",
            "apiKey",
            "APIKey",
            "accessToken",
            "clientSecret",
            "db-password",
            "my.api.token",
        ] {
            match store.set_setting(key, "synthetic-placeholder") {
                Err(StoreError::SecretSettingKey(rejected)) => assert_eq!(rejected, key),
                other => panic!("expected rejection for {key}, got {other:?}"),
            }
            assert_eq!(
                store.get_setting(key).unwrap(),
                None,
                "rejected key {key} must not be persisted"
            );
        }
    }

    #[test]
    fn appending_to_a_missing_session_fails_without_partial_writes() {
        let mut store = Store::open_in_memory().unwrap();
        let message = store.append_message("missing", MessageRole::User, "hello");
        assert!(message.is_err());
        let archived = store.append_archived_turn("missing", 0, &json!({"turn": 0}));
        assert!(archived.is_err());
        assert!(store.load_messages("missing").unwrap().is_empty());
        assert!(store.load_archived_turns("missing").unwrap().is_empty());
    }

    #[test]
    fn retention_policy_defaults_and_zero_limits_are_rejected() {
        assert_eq!(DEFAULT_MAX_SESSIONS, 32);
        assert_eq!(DEFAULT_MAX_ARCHIVED_TURNS_PER_SESSION, 32);
        assert_eq!(DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION, 8 * 1024 * 1024);
        assert_eq!(DEFAULT_MAX_TURN_METRICS_PER_SESSION, 200);
        assert_eq!(DEFAULT_MAX_TURN_METRICS_BYTES_PER_SESSION, 1024 * 1024);
        let default = RetentionPolicy::default();
        assert_eq!(default.max_sessions, 32);
        assert_eq!(default.max_archived_turns_per_session, 32);
        assert_eq!(
            default.max_archived_bytes_per_session,
            DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION
        );
        assert_eq!(
            default.max_turn_metrics_per_session,
            DEFAULT_MAX_TURN_METRICS_PER_SESSION
        );
        assert_eq!(
            default.max_turn_metrics_bytes_per_session,
            DEFAULT_MAX_TURN_METRICS_BYTES_PER_SESSION
        );

        let custom = RetentionPolicy::new(2, 3, 1024).unwrap();
        assert_eq!(custom.max_sessions, 2);
        assert_eq!(custom.max_archived_turns_per_session, 3);
        assert_eq!(custom.max_archived_bytes_per_session, 1024);
        assert_eq!(custom.max_turn_metrics_per_session, 200);
        assert_eq!(
            custom.max_turn_metrics_bytes_per_session,
            DEFAULT_MAX_TURN_METRICS_BYTES_PER_SESSION
        );

        let custom_metrics = RetentionPolicy::new_with_turn_metrics(2, 3, 1024, 4, 512).unwrap();
        assert_eq!(custom_metrics.max_turn_metrics_per_session, 4);
        assert_eq!(custom_metrics.max_turn_metrics_bytes_per_session, 512);
        assert!(RetentionPolicy::new_with_turn_metrics(2, 3, 1024, 0, 512).is_err());
        assert!(RetentionPolicy::new_with_turn_metrics(2, 3, 1024, 4, 0).is_err());

        match RetentionPolicy::new(0, 32, 1024) {
            Err(StoreError::InvalidRetention(reason)) => {
                assert!(reason.contains("max_sessions"))
            }
            other => panic!("expected InvalidRetention, got {other:?}"),
        }
        match RetentionPolicy::new(32, 0, 1024) {
            Err(StoreError::InvalidRetention(reason)) => {
                assert!(reason.contains("max_archived_turns_per_session"))
            }
            other => panic!("expected InvalidRetention, got {other:?}"),
        }
        match RetentionPolicy::new(32, 32, 0) {
            Err(StoreError::InvalidRetention(reason)) => {
                assert!(reason.contains("max_archived_bytes_per_session"))
            }
            other => panic!("expected InvalidRetention, got {other:?}"),
        }

        let zero_sessions = RetentionPolicy {
            max_sessions: 0,
            ..RetentionPolicy::default()
        };
        match Store::open_in_memory_with_retention(zero_sessions) {
            Err(StoreError::InvalidRetention(_)) => {}
            other => panic!("expected InvalidRetention from in-memory constructor, got {other:?}"),
        }

        let zero_archived = RetentionPolicy {
            max_sessions: 2,
            max_archived_turns_per_session: 0,
            max_archived_bytes_per_session: 1024,
            ..RetentionPolicy::default()
        };
        let path = temp_db_path("zero-retention");
        let result = Store::open_with_retention(&path, zero_archived);
        match result {
            Err(StoreError::InvalidRetention(_)) => {}
            other => panic!("expected InvalidRetention from file constructor, got {other:?}"),
        }
        assert!(
            !path.exists(),
            "an invalid retention policy must not create a database file"
        );

        let zero_bytes = RetentionPolicy {
            max_sessions: 2,
            max_archived_turns_per_session: 2,
            max_archived_bytes_per_session: 0,
            ..RetentionPolicy::default()
        };
        match Store::open_with_retention(&path, zero_bytes) {
            Err(StoreError::InvalidRetention(_)) => {}
            other => panic!("expected InvalidRetention for zero bytes, got {other:?}"),
        }
        assert!(!path.exists());
    }

    #[test]
    fn session_eviction_is_fifo_cascades_and_keeps_newer_sessions_and_settings() {
        let policy = RetentionPolicy::new(3, 32, DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        store.set_setting("model", "keep-me").unwrap();
        for id in ["s1", "s2", "s3"] {
            store.create_session(id).unwrap();
            store
                .append_message(id, MessageRole::User, "question")
                .unwrap();
            store
                .append_archived_turn(id, 0, &json!({"session": id}))
                .unwrap();
        }
        store
            .conn
            .execute("UPDATE sessions SET updated_at = 10 WHERE id = 's1'", [])
            .unwrap();
        store
            .conn
            .execute("UPDATE sessions SET updated_at = 20 WHERE id = 's2'", [])
            .unwrap();
        store
            .conn
            .execute("UPDATE sessions SET updated_at = 30 WHERE id = 's3'", [])
            .unwrap();

        store.create_session("s4").unwrap();
        store
            .append_message("s4", MessageRole::User, "new question")
            .unwrap();
        assert_eq!(session_ids(&store), vec!["s2", "s3", "s4"]);
        assert!(store.load_messages("s1").unwrap().is_empty());
        assert!(store.load_archived_turns("s1").unwrap().is_empty());
        assert_eq!(store.load_messages("s2").unwrap().len(), 1);
        assert_eq!(store.load_archived_turns("s2").unwrap().len(), 1);
        assert_eq!(store.load_messages("s3").unwrap().len(), 1);
        assert_eq!(store.load_messages("s4").unwrap().len(), 1);
        assert_eq!(
            store.get_setting("model").unwrap().as_deref(),
            Some("keep-me")
        );

        store.create_session("s5").unwrap();
        assert_eq!(session_ids(&store), vec!["s3", "s4", "s5"]);
        assert!(store.load_messages("s2").unwrap().is_empty());
        assert!(store.load_archived_turns("s2").unwrap().is_empty());
        assert_eq!(store.load_messages("s3").unwrap().len(), 1);
        assert_eq!(
            store.get_setting("model").unwrap().as_deref(),
            Some("keep-me")
        );
    }

    #[test]
    fn session_titles_are_removed_on_eviction_and_deletion() {
        let policy = RetentionPolicy::new(2, 32, DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        store.set_setting("model", "keep-me").unwrap();
        for id in ["s1", "s2"] {
            store.create_session(id).unwrap();
            store
                .set_setting(&format!("session.title.{id}"), &format!("title {id}"))
                .unwrap();
        }
        store
            .conn
            .execute("UPDATE sessions SET updated_at = 10 WHERE id = 's1'", [])
            .unwrap();
        store
            .conn
            .execute("UPDATE sessions SET updated_at = 20 WHERE id = 's2'", [])
            .unwrap();

        store.create_session("s3").unwrap();
        store.set_setting("session.title.s3", "title s3").unwrap();
        assert_eq!(store.get_setting("session.title.s1").unwrap(), None);
        assert_eq!(
            store.get_setting("session.title.s2").unwrap().as_deref(),
            Some("title s2")
        );
        assert_eq!(
            store.get_setting("session.title.s3").unwrap().as_deref(),
            Some("title s3")
        );

        assert!(store.delete_session("s2").unwrap());
        assert_eq!(store.get_setting("session.title.s2").unwrap(), None);
        assert_eq!(
            store.get_setting("session.title.s3").unwrap().as_deref(),
            Some("title s3")
        );
        assert_eq!(
            store.get_setting("model").unwrap().as_deref(),
            Some("keep-me")
        );
    }

    #[test]
    fn session_eviction_protects_fresh_session_and_breaks_timestamp_ties_by_id() {
        let policy = RetentionPolicy::new(1, 32, DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        store.create_session("zz-old").unwrap();
        store
            .append_message("zz-old", MessageRole::User, "old message")
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE sessions SET updated_at = 9999999999999 WHERE id = 'zz-old'",
                [],
            )
            .unwrap();
        store.create_session("aa-fresh").unwrap();
        assert_eq!(
            session_ids(&store),
            vec!["aa-fresh"],
            "the freshly created session must never be evicted"
        );
        assert!(store.load_messages("zz-old").unwrap().is_empty());

        let policy = RetentionPolicy::new(3, 32, DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        for id in ["b-session", "c-session", "d-session"] {
            store.create_session(id).unwrap();
        }
        store
            .conn
            .execute("UPDATE sessions SET updated_at = 500", [])
            .unwrap();
        store.create_session("e-session").unwrap();
        assert_eq!(
            session_ids(&store),
            vec!["c-session", "d-session", "e-session"],
            "ties on updated_at must deterministically evict the lowest id"
        );
    }

    #[test]
    fn archived_turn_eviction_is_per_session_fifo_and_preserves_messages_and_other_sessions() {
        let policy = RetentionPolicy::new(32, 3, DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        store.create_session("s1").unwrap();
        store.create_session("s2").unwrap();
        store
            .append_message("s1", MessageRole::User, "s1 question")
            .unwrap();
        store
            .append_message("s1", MessageRole::Assistant, "s1 answer")
            .unwrap();
        store
            .append_message("s2", MessageRole::User, "s2 question")
            .unwrap();
        for turn in 0..2 {
            store
                .append_archived_turn("s2", turn, &json!({"session": "s2", "turn": turn}))
                .unwrap();
        }
        for turn in 0..5 {
            store
                .append_archived_turn("s1", turn, &json!({"session": "s1", "turn": turn}))
                .unwrap();
        }

        let turns = store.load_archived_turns("s1").unwrap();
        assert_eq!(
            turns.iter().map(|turn| turn.turn_index).collect::<Vec<_>>(),
            vec![2, 3, 4]
        );
        assert_eq!(turns[2].payload, json!({"session": "s1", "turn": 4}));
        assert_eq!(store.load_messages("s1").unwrap().len(), 2);
        assert_eq!(store.load_messages("s2").unwrap().len(), 1);
        assert_eq!(store.load_archived_turns("s2").unwrap().len(), 2);

        // The fresh turn is kept even when its turn_index is older than the others.
        let fresh = store
            .append_archived_turn("s1", 1, &json!({"session": "s1", "turn": 1, "fresh": true}))
            .unwrap();
        assert_eq!(fresh.turn_index, 1);
        let turns = store.load_archived_turns("s1").unwrap();
        assert_eq!(
            turns.iter().map(|turn| turn.turn_index).collect::<Vec<_>>(),
            vec![1, 3, 4]
        );
        assert_eq!(turns[0].payload["fresh"], true);
        assert_eq!(store.load_messages("s1").unwrap().len(), 2);
        assert_eq!(store.load_messages("s2").unwrap().len(), 1);
        assert_eq!(store.load_archived_turns("s2").unwrap().len(), 2);
    }

    #[test]
    fn archived_turn_retention_enforces_byte_cap_and_rejects_oversized_fresh_payload() {
        let data = "0123456789012345678901234567890123456789";
        let sample = json!({"data": data, "turn": 0});
        let unit = serde_json::to_string(&sample).unwrap().len();
        let byte_cap = unit * 2 + unit / 2;
        let policy = RetentionPolicy::new(32, 10, byte_cap).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        store.create_session("s1").unwrap();
        store.create_session("s2").unwrap();
        store
            .append_message("s1", MessageRole::User, "keep s1 message")
            .unwrap();
        store
            .append_message("s2", MessageRole::User, "keep s2 message")
            .unwrap();
        for turn in 0..2 {
            store
                .append_archived_turn("s2", turn, &json!({"data": data, "turn": turn}))
                .unwrap();
        }

        for turn in 0..3 {
            let payload = json!({"data": data, "turn": turn});
            assert_eq!(serde_json::to_string(&payload).unwrap().len(), unit);
            store.append_archived_turn("s1", turn, &payload).unwrap();
        }

        let turns = store.load_archived_turns("s1").unwrap();
        assert_eq!(
            turns.iter().map(|turn| turn.turn_index).collect::<Vec<_>>(),
            vec![1, 2],
            "the oldest turn is evicted once the per-session byte cap is exceeded"
        );
        assert_eq!(store.load_messages("s1").unwrap().len(), 1);
        assert_eq!(store.load_archived_turns("s2").unwrap().len(), 2);
        assert_eq!(store.load_messages("s2").unwrap().len(), 1);

        let oversized = json!({"data": "x".repeat(byte_cap), "turn": 9});
        let oversized_bytes = serde_json::to_string(&oversized).unwrap().len();
        assert!(oversized_bytes > byte_cap);
        match store.append_archived_turn("s1", 9, &oversized) {
            Err(StoreError::ArchivedPayloadTooLarge { bytes, max_bytes }) => {
                assert_eq!(bytes, oversized_bytes);
                assert_eq!(max_bytes, byte_cap);
            }
            other => panic!("expected ArchivedPayloadTooLarge, got {other:?}"),
        }
        let turns = store.load_archived_turns("s1").unwrap();
        assert_eq!(
            turns.iter().map(|turn| turn.turn_index).collect::<Vec<_>>(),
            vec![1, 2],
            "a rejected payload must not alter stored turns"
        );
        assert_eq!(store.load_messages("s1").unwrap().len(), 1);

        let overhead = serde_json::to_string(&json!({"data": "", "turn": 3}))
            .unwrap()
            .len();
        let exact_payload = json!({"data": "a".repeat(byte_cap - overhead), "turn": 3});
        assert_eq!(
            serde_json::to_string(&exact_payload).unwrap().len(),
            byte_cap
        );
        store.append_archived_turn("s1", 3, &exact_payload).unwrap();
        let turns = store.load_archived_turns("s1").unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].turn_index, 3);
        assert_eq!(turns[0].payload, exact_payload);
        assert_eq!(store.load_messages("s1").unwrap().len(), 1);
        assert_eq!(store.load_archived_turns("s2").unwrap().len(), 2);
    }

    #[test]
    fn reopening_file_database_keeps_retention_bounds_and_behavior() {
        let path = temp_db_path("retention-reopen");
        let _ = fs::remove_file(&path);
        let policy = RetentionPolicy::new(2, 2, DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION).unwrap();

        {
            let mut store = Store::open_with_retention(&path, policy).unwrap();
            store.create_session("s1").unwrap();
            store.create_session("s2").unwrap();
            store
                .append_message("s1", MessageRole::User, "s1 msg")
                .unwrap();
            store
                .append_message("s2", MessageRole::User, "s2 msg")
                .unwrap();
            store
                .append_archived_turn("s1", 0, &json!({"turn": 0}))
                .unwrap();
            store
                .append_archived_turn("s1", 1, &json!({"turn": 1}))
                .unwrap();
            store
                .conn
                .execute("UPDATE sessions SET updated_at = 10 WHERE id = 's1'", [])
                .unwrap();
            store
                .conn
                .execute("UPDATE sessions SET updated_at = 20 WHERE id = 's2'", [])
                .unwrap();
        }

        {
            let mut store = Store::open_with_retention(&path, policy).unwrap();
            store.create_session("s3").unwrap();
            assert_eq!(session_ids(&store), vec!["s2", "s3"]);
            assert!(store.load_messages("s1").unwrap().is_empty());
            assert!(store.load_archived_turns("s1").unwrap().is_empty());
            assert_eq!(store.load_messages("s2").unwrap().len(), 1);

            store
                .append_archived_turn("s2", 0, &json!({"turn": 0}))
                .unwrap();
            store
                .append_archived_turn("s2", 1, &json!({"turn": 1}))
                .unwrap();
            store
                .append_archived_turn("s2", 2, &json!({"turn": 2}))
                .unwrap();
            let turns = store.load_archived_turns("s2").unwrap();
            assert_eq!(
                turns.iter().map(|turn| turn.turn_index).collect::<Vec<_>>(),
                vec![1, 2]
            );
            assert_eq!(store.load_messages("s2").unwrap().len(), 1);
        }

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn append_turn_writes_user_assistant_and_archive_atomically() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("s1").unwrap();
        store
            .append_message("s1", MessageRole::System, "SYS")
            .unwrap();
        let payload = json!({"entries": [{"tool": "mock_tool"}]});

        let (user, assistant) = store
            .append_turn("s1", "question", "answer", Some((0, &payload)))
            .unwrap();

        assert_eq!(user.role, MessageRole::User);
        assert_eq!(user.position, 1);
        assert_eq!(assistant.role, MessageRole::Assistant);
        assert_eq!(assistant.position, 2);
        let messages = store.load_messages("s1").unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|message| (message.position, message.role, message.content.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (0, MessageRole::System, "SYS"),
                (1, MessageRole::User, "question"),
                (2, MessageRole::Assistant, "answer"),
            ]
        );
        let turns = store.load_archived_turns("s1").unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].turn_index, 0);
        assert_eq!(turns[0].payload, payload);
    }

    #[test]
    fn append_turn_rolls_back_when_assistant_write_fails() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("s1").unwrap();
        store
            .append_message("s1", MessageRole::System, "SYS")
            .unwrap();
        store
            .conn
            .execute("UPDATE sessions SET updated_at = 1 WHERE id = 's1'", [])
            .unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER fail_assistant BEFORE INSERT ON messages
                 WHEN NEW.role = 'assistant'
                 BEGIN SELECT RAISE(ABORT, 'simulated assistant failure'); END;",
            )
            .unwrap();
        let payload = json!({"turn": 0});

        let result = store.append_turn("s1", "question", "answer", Some((0, &payload)));

        assert!(matches!(result, Err(StoreError::Sqlite(_))));
        let messages = store.load_messages("s1").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, MessageRole::System);
        assert_eq!(messages[0].content, "SYS");
        assert!(store.load_archived_turns("s1").unwrap().is_empty());
        let updated_at: i64 = store
            .conn
            .query_row(
                "SELECT updated_at FROM sessions WHERE id = 's1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(updated_at, 1);
    }

    #[test]
    fn append_turn_rolls_back_messages_when_archive_write_fails() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("s1").unwrap();
        store
            .append_message("s1", MessageRole::System, "SYS")
            .unwrap();
        let existing = json!({"existing": true});
        store.append_archived_turn("s1", 0, &existing).unwrap();
        store
            .conn
            .execute("UPDATE sessions SET updated_at = 1 WHERE id = 's1'", [])
            .unwrap();
        let fresh = json!({"fresh": true});

        let result = store.append_turn("s1", "question", "answer", Some((0, &fresh)));

        assert!(matches!(result, Err(StoreError::Sqlite(_))));
        let messages = store.load_messages("s1").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "SYS");
        let turns = store.load_archived_turns("s1").unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].payload, existing);
        let updated_at: i64 = store
            .conn
            .query_row(
                "SELECT updated_at FROM sessions WHERE id = 's1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(updated_at, 1);
    }

    #[test]
    fn append_turn_rejects_oversized_archive_before_any_write() {
        let policy = RetentionPolicy::new(32, 32, 64).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        store.create_session("s1").unwrap();
        store
            .append_message("s1", MessageRole::System, "SYS")
            .unwrap();
        store
            .conn
            .execute("UPDATE sessions SET updated_at = 1 WHERE id = 's1'", [])
            .unwrap();
        let payload = json!({"data": "x".repeat(128)});
        let payload_bytes = serde_json::to_string(&payload).unwrap().len();
        assert!(payload_bytes > 64);

        match store.append_turn("s1", "question", "answer", Some((0, &payload))) {
            Err(StoreError::ArchivedPayloadTooLarge { bytes, max_bytes }) => {
                assert_eq!(bytes, payload_bytes);
                assert_eq!(max_bytes, 64);
            }
            other => panic!("expected ArchivedPayloadTooLarge, got {other:?}"),
        }
        let messages = store.load_messages("s1").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "SYS");
        assert!(store.load_archived_turns("s1").unwrap().is_empty());
        let updated_at: i64 = store
            .conn
            .query_row(
                "SELECT updated_at FROM sessions WHERE id = 's1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(updated_at, 1);
    }

    #[test]
    fn create_session_with_turn_writes_system_user_assistant_and_archive_atomically() {
        let policy = RetentionPolicy::new(1, 32, DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        store.create_session("old-session").unwrap();
        store
            .append_message("old-session", MessageRole::System, "OLD")
            .unwrap();
        let payload = json!({"entries": [{"tool": "mock_tool"}]});

        let (system, user, assistant) = store
            .create_session_with_turn("s-new", "SYS", "question", "answer", Some((0, &payload)))
            .unwrap();

        assert_eq!(
            (system.position, system.role, system.content.as_str()),
            (0, MessageRole::System, "SYS")
        );
        assert_eq!(
            (user.position, user.role, user.content.as_str()),
            (1, MessageRole::User, "question")
        );
        assert_eq!(
            (
                assistant.position,
                assistant.role,
                assistant.content.as_str()
            ),
            (2, MessageRole::Assistant, "answer")
        );
        assert_eq!(session_ids(&store), vec!["s-new"]);
        assert!(store.load_messages("old-session").unwrap().is_empty());
        let messages = store.load_messages("s-new").unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|message| (message.position, message.role, message.content.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (0, MessageRole::System, "SYS"),
                (1, MessageRole::User, "question"),
                (2, MessageRole::Assistant, "answer"),
            ]
        );
        let turns = store.load_archived_turns("s-new").unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].turn_index, 0);
        assert_eq!(turns[0].payload, payload);
    }

    #[test]
    fn create_session_with_turn_preserves_existing_session_when_archive_is_too_large() {
        let policy = RetentionPolicy::new(1, 32, 64).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        store.create_session("existing").unwrap();
        store
            .append_message("existing", MessageRole::System, "SYS")
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE sessions SET updated_at = 1 WHERE id = 'existing'",
                [],
            )
            .unwrap();
        let payload = json!({"data": "x".repeat(128)});
        let payload_bytes = serde_json::to_string(&payload).unwrap().len();
        assert!(payload_bytes > 64);

        match store.create_session_with_turn(
            "new-big",
            "SYS",
            "question",
            "answer",
            Some((0, &payload)),
        ) {
            Err(StoreError::ArchivedPayloadTooLarge { bytes, max_bytes }) => {
                assert_eq!(bytes, payload_bytes);
                assert_eq!(max_bytes, 64);
            }
            other => panic!("expected ArchivedPayloadTooLarge, got {other:?}"),
        }

        assert_eq!(
            session_ids(&store),
            vec!["existing"],
            "a rejected new session must not evict an existing one"
        );
        let messages = store.load_messages("existing").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "SYS");
        assert!(store.load_messages("new-big").unwrap().is_empty());
        assert!(store.load_archived_turns("new-big").unwrap().is_empty());
        let updated_at: i64 = store
            .conn
            .query_row(
                "SELECT updated_at FROM sessions WHERE id = 'existing'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(updated_at, 1);
    }

    #[test]
    fn create_session_with_turn_rolls_back_session_and_eviction_on_sql_failure() {
        let policy = RetentionPolicy::new(1, 32, DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        store.create_session("existing").unwrap();
        store
            .append_message("existing", MessageRole::System, "SYS")
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE sessions SET updated_at = 1 WHERE id = 'existing'",
                [],
            )
            .unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER fail_archive BEFORE INSERT ON archived_turns
                 BEGIN SELECT RAISE(ABORT, 'simulated archive failure'); END;",
            )
            .unwrap();
        let payload = json!({"turn": 0});

        let result = store.create_session_with_turn(
            "fresh",
            "SYS",
            "question",
            "answer",
            Some((0, &payload)),
        );

        assert!(matches!(result, Err(StoreError::Sqlite(_))));
        assert_eq!(session_ids(&store), vec!["existing"]);
        let messages = store.load_messages("existing").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "SYS");
        assert!(store.load_messages("fresh").unwrap().is_empty());
        assert!(store.load_archived_turns("fresh").unwrap().is_empty());
        let updated_at: i64 = store
            .conn
            .query_row(
                "SELECT updated_at FROM sessions WHERE id = 'existing'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(updated_at, 1);
    }

    #[test]
    fn daily_usage_accumulates_per_session_day_and_rolls_over() {
        let mut store = Store::open_in_memory().unwrap();
        let day1 = TurnAccounting {
            day: "2026-01-01",
            tokens: 16,
            scheduler: None,
        };
        store
            .create_session_with_turn_accounted("s1", "SYS", "q1", "a1", None, &day1)
            .unwrap();
        let usage = store.load_daily_usage("s1", "2026-01-01").unwrap().unwrap();
        assert_eq!((usage.turns, usage.tokens), (1, 16));

        let day1_second = TurnAccounting {
            day: "2026-01-01",
            tokens: 4,
            scheduler: None,
        };
        store
            .append_turn_accounted("s1", "q2", "a2", None, &day1_second)
            .unwrap();
        let usage = store.load_daily_usage("s1", "2026-01-01").unwrap().unwrap();
        assert_eq!((usage.turns, usage.tokens), (2, 20));
        assert!(store
            .load_daily_usage("s1", "2026-01-02")
            .unwrap()
            .is_none());

        // Another session has independent counters.
        let other = TurnAccounting {
            day: "2026-01-01",
            tokens: 7,
            scheduler: None,
        };
        store
            .create_session_with_turn_accounted("s2", "SYS", "q", "a", None, &other)
            .unwrap();
        assert_eq!(
            store
                .load_daily_usage("s1", "2026-01-01")
                .unwrap()
                .unwrap()
                .turns,
            2
        );

        let day2 = TurnAccounting {
            day: "2026-01-02",
            tokens: 9,
            scheduler: None,
        };
        store
            .append_turn_accounted("s1", "q3", "a3", None, &day2)
            .unwrap();
        assert!(store
            .load_daily_usage("s1", "2026-01-01")
            .unwrap()
            .is_none());
        let usage = store.load_daily_usage("s1", "2026-01-02").unwrap().unwrap();
        assert_eq!((usage.turns, usage.tokens), (1, 9));

        store.delete_session("s1").unwrap();
        assert!(store
            .load_daily_usage("s1", "2026-01-02")
            .unwrap()
            .is_none());
        assert!(store
            .load_daily_usage("s2", "2026-01-01")
            .unwrap()
            .is_some());
    }

    #[test]
    fn accounted_turn_rolls_back_messages_usage_and_scheduler_state_together() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("s1").unwrap();
        store
            .append_message("s1", MessageRole::System, "SYS")
            .unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER fail_archive BEFORE INSERT ON archived_turns
                 BEGIN SELECT RAISE(ABORT, 'simulated archive failure'); END;",
            )
            .unwrap();
        let payload = json!({"turn": 0});
        let scheduler = SchedulerRunUpdate {
            job_id: "job-1",
            session_id: "s1",
            due_at: 1000,
            next_run_at: 1060,
            outcome: "success",
            tokens: 12,
            error_code: None,
        };
        let accounting = TurnAccounting {
            day: "2026-01-01",
            tokens: 12,
            scheduler: Some(scheduler),
        };

        let result = store.append_turn_accounted(
            "s1",
            "question",
            "answer",
            Some((0, &payload)),
            &accounting,
        );

        assert!(matches!(result, Err(StoreError::Sqlite(_))));
        let messages = store.load_messages("s1").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "SYS");
        assert!(store.load_archived_turns("s1").unwrap().is_empty());
        assert!(store
            .load_daily_usage("s1", "2026-01-01")
            .unwrap()
            .is_none());
        assert!(store.load_scheduler_job("job-1").unwrap().is_none());
        assert!(store.load_scheduler_runs().unwrap().is_empty());
    }

    #[test]
    fn scheduler_state_and_run_history_are_persisted_and_bounded() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("sess-1").unwrap();
        store
            .initialize_scheduler_job("job-1", "sess-1", 1000, 900)
            .unwrap();
        // Re-initializing preserves the stored next run time.
        store
            .initialize_scheduler_job("job-1", "sess-1", 9999, 950)
            .unwrap();
        let state = store.load_scheduler_job("job-1").unwrap().unwrap();
        assert_eq!(state.next_run_at, 1000);
        assert_eq!(state.last_run_at, None);

        for index in 0..300i64 {
            let update = SchedulerRunUpdate {
                job_id: "job-1",
                session_id: "sess-1",
                due_at: 1000 + index * 60,
                next_run_at: 1060 + index * 60,
                outcome: if index % 2 == 0 { "success" } else { "failed" },
                tokens: index as u64,
                error_code: if index % 2 == 0 {
                    None
                } else {
                    Some("provider_error")
                },
            };
            store.record_scheduler_run(&update).unwrap();
        }
        let state = store.load_scheduler_job("job-1").unwrap().unwrap();
        assert_eq!(state.next_run_at, 1060 + 299 * 60);
        assert_eq!(state.last_outcome.as_deref(), Some("provider_error"));
        assert_eq!(state.last_tokens, 299);
        let runs = store.load_scheduler_runs().unwrap();
        assert_eq!(runs.len(), DEFAULT_MAX_SCHEDULER_RUNS);
        assert_eq!(runs.last().unwrap().tokens, 299);
        assert_eq!(runs.first().unwrap().tokens, 44);

        // Entry cap and byte cap both apply; the fresh run is always kept.
        let mut byte_store = Store::open_in_memory().unwrap();
        let large_prefix = "x".repeat(4000);
        for index in 0..20i64 {
            let job_id = format!("{large_prefix}{index:02}");
            let update = SchedulerRunUpdate {
                job_id: &job_id,
                session_id: &large_prefix,
                due_at: index,
                next_run_at: index + 1,
                outcome: "failed",
                tokens: 0,
                error_code: Some("provider_error"),
            };
            byte_store.record_scheduler_run(&update).unwrap();
        }
        let runs = byte_store.load_scheduler_runs().unwrap();
        let total_bytes: usize = runs
            .iter()
            .map(|run| {
                run.job_id.len()
                    + run.session_id.len()
                    + run.outcome.len()
                    + run.error_code.as_deref().unwrap_or("").len()
            })
            .sum();
        assert!(runs.len() < 20);
        assert!(
            total_bytes <= DEFAULT_MAX_SCHEDULER_RUN_BYTES,
            "history bytes {total_bytes} exceed cap"
        );
        assert!(runs.last().unwrap().job_id.ends_with("19"));
        assert!(!runs.iter().any(|run| run.job_id.ends_with("00")));

        store
            .initialize_scheduler_job("job-2", "sess-2", 5000, 4900)
            .unwrap();
        store.prune_scheduler_jobs(&["job-1".to_string()]).unwrap();
        assert!(store.load_scheduler_job("job-1").unwrap().is_some());
        assert!(store.load_scheduler_job("job-2").unwrap().is_none());
    }

    #[test]
    fn completed_turns_persist_metrics_with_turn_atomically_and_roll_back_on_failure() {
        let mut store = Store::open_in_memory().unwrap();
        let archive = json!({"steps": [{"tool": "list_files"}]});
        let summary0 = json!({"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12});
        let scheduler = SchedulerRunUpdate {
            job_id: "job-1",
            session_id: "s1",
            due_at: 1000,
            next_run_at: 1060,
            outcome: "success",
            tokens: 12,
            error_code: None,
        };
        let accounting0 = TurnAccounting {
            day: "2026-01-01",
            tokens: 12,
            scheduler: Some(scheduler),
        };
        store
            .create_session_with_completed_turn(
                "s1",
                "SYS",
                "question",
                "answer",
                CompletedTurn {
                    archived_turn: Some((0, &archive)),
                    accounting: &accounting0,
                    metrics: TurnMetricsRecord {
                        turn_index: 0,
                        summary: &summary0,
                    },
                },
            )
            .unwrap();

        assert_eq!(store.load_messages("s1").unwrap().len(), 3);
        assert_eq!(store.load_archived_turns("s1").unwrap().len(), 1);
        assert_eq!(
            store
                .load_daily_usage("s1", "2026-01-01")
                .unwrap()
                .unwrap()
                .tokens,
            12
        );
        assert_eq!(
            store
                .load_scheduler_job("job-1")
                .unwrap()
                .unwrap()
                .last_outcome,
            Some("success".to_string())
        );
        let metrics = store.load_turn_metrics("s1", 10).unwrap();
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].turn_index, 0);
        assert_eq!(metrics[0].summary, summary0);

        let summary1 = json!({"prompt_tokens": 20, "completion_tokens": 3, "total_tokens": 23});
        let accounting1 = TurnAccounting {
            day: "2026-01-01",
            tokens: 23,
            scheduler: None,
        };
        store
            .append_completed_turn(
                "s1",
                "second",
                "answer2",
                CompletedTurn {
                    archived_turn: None,
                    accounting: &accounting1,
                    metrics: TurnMetricsRecord {
                        turn_index: 1,
                        summary: &summary1,
                    },
                },
            )
            .unwrap();
        let metrics = store.load_turn_metrics("s1", 10).unwrap();
        assert_eq!(
            metrics
                .iter()
                .map(|metric| metric.turn_index)
                .collect::<Vec<_>>(),
            vec![1, 0],
            "newest turn metrics must come first"
        );

        // A duplicate turn index fails the SQL insert after messages/archive
        // were staged, and must roll back the whole turn.
        let messages_before = store.load_messages("s1").unwrap().len();
        let usage_before = store.load_daily_usage("s1", "2026-01-01").unwrap().unwrap();
        let duplicate = json!({"prompt_tokens": 99});
        let accounting_dup = TurnAccounting {
            day: "2026-01-01",
            tokens: 99,
            scheduler: None,
        };
        let result = store.append_completed_turn(
            "s1",
            "rollback",
            "rollback answer",
            CompletedTurn {
                archived_turn: Some((1, &archive)),
                accounting: &accounting_dup,
                metrics: TurnMetricsRecord {
                    turn_index: 0,
                    summary: &duplicate,
                },
            },
        );
        assert!(matches!(result, Err(StoreError::Sqlite(_))));
        assert_eq!(store.load_messages("s1").unwrap().len(), messages_before);
        assert_eq!(store.load_archived_turns("s1").unwrap().len(), 1);
        let usage_after = store.load_daily_usage("s1", "2026-01-01").unwrap().unwrap();
        assert_eq!(usage_after.turns, usage_before.turns);
        assert_eq!(usage_after.tokens, usage_before.tokens);
        assert_eq!(store.load_turn_metrics("s1", 10).unwrap().len(), 2);

        // A metrics payload over the byte cap is rejected before any write.
        let mut tiny = Store::open_in_memory_with_retention(
            RetentionPolicy::new_with_turn_metrics(32, 32, 1024, 10, 16).unwrap(),
        )
        .unwrap();
        tiny.create_session("tiny").unwrap();
        let too_big = json!({"prompt_tokens": 10, "completion_tokens": 2});
        let accounting_tiny = TurnAccounting {
            day: "2026-01-01",
            tokens: 12,
            scheduler: None,
        };
        let result = tiny.append_completed_turn(
            "tiny",
            "question",
            "answer",
            CompletedTurn {
                archived_turn: None,
                accounting: &accounting_tiny,
                metrics: TurnMetricsRecord {
                    turn_index: 0,
                    summary: &too_big,
                },
            },
        );
        assert!(matches!(
            result,
            Err(StoreError::MetricsPayloadTooLarge { .. })
        ));
        assert_eq!(tiny.load_messages("tiny").unwrap().len(), 0);
        assert!(tiny.load_turn_metrics("tiny", 10).unwrap().is_empty());
        assert!(tiny
            .load_daily_usage("tiny", "2026-01-01")
            .unwrap()
            .is_none());
    }

    #[test]
    fn turn_metrics_retention_is_fifo_by_entries_and_bytes_and_cascades() {
        let policy = RetentionPolicy::new_with_turn_metrics(
            2,
            32,
            DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION,
            3,
            1024 * 1024,
        )
        .unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        let accounting = TurnAccounting {
            day: "2026-01-01",
            tokens: 1,
            scheduler: None,
        };
        for turn in 0..5u32 {
            let summary = json!({"prompt_tokens": turn + 1, "completion_tokens": 1});
            if turn == 0 {
                store
                    .create_session_with_completed_turn(
                        "s1",
                        "SYS",
                        &format!("q{turn}"),
                        &format!("a{turn}"),
                        CompletedTurn {
                            archived_turn: None,
                            accounting: &accounting,
                            metrics: TurnMetricsRecord {
                                turn_index: turn,
                                summary: &summary,
                            },
                        },
                    )
                    .unwrap();
            } else {
                store
                    .append_completed_turn(
                        "s1",
                        &format!("q{turn}"),
                        &format!("a{turn}"),
                        CompletedTurn {
                            archived_turn: None,
                            accounting: &accounting,
                            metrics: TurnMetricsRecord {
                                turn_index: turn,
                                summary: &summary,
                            },
                        },
                    )
                    .unwrap();
            }
        }
        let metrics = store.load_turn_metrics("s1", 10).unwrap();
        assert_eq!(
            metrics
                .iter()
                .map(|metric| metric.turn_index)
                .collect::<Vec<_>>(),
            vec![4, 3, 2],
            "entry cap must evict oldest metrics FIFO"
        );
        assert_eq!(
            store.load_messages("s1").unwrap().len(),
            1 + 5 * 2,
            "metrics retention never removes messages"
        );

        let mut byte_store = Store::open_in_memory_with_retention(
            RetentionPolicy::new_with_turn_metrics(4, 32, 1024, 100, 80).unwrap(),
        )
        .unwrap();
        byte_store.create_session("b1").unwrap();
        for turn in 0..8u32 {
            let summary = json!({"prompt_tokens": turn, "completion_tokens": 12345});
            byte_store
                .append_completed_turn(
                    "b1",
                    &format!("q{turn}"),
                    &format!("a{turn}"),
                    CompletedTurn {
                        archived_turn: None,
                        accounting: &accounting,
                        metrics: TurnMetricsRecord {
                            turn_index: turn,
                            summary: &summary,
                        },
                    },
                )
                .unwrap();
        }
        let rows = byte_store.load_turn_metrics("b1", 100).unwrap();
        let total_bytes: usize = rows
            .iter()
            .map(|row| serde_json::to_string(&row.summary).unwrap().len())
            .sum();
        assert!(rows.len() < 8);
        assert!(total_bytes <= 80, "metrics bytes {total_bytes} exceed cap");
        assert_eq!(rows.first().unwrap().turn_index, 7, "fresh row is kept");
        assert!(!rows.iter().any(|row| row.turn_index == 0));

        // Session FIFO eviction cascades to turn_metrics.
        let cascade_policy = RetentionPolicy::new_with_turn_metrics(
            1,
            32,
            DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION,
            10,
            1024 * 1024,
        )
        .unwrap();
        let mut cascade = Store::open_in_memory_with_retention(cascade_policy).unwrap();
        let summary = json!({"prompt_tokens": 1});
        cascade
            .create_session_with_completed_turn(
                "old",
                "SYS",
                "q",
                "a",
                CompletedTurn {
                    archived_turn: None,
                    accounting: &accounting,
                    metrics: TurnMetricsRecord {
                        turn_index: 0,
                        summary: &summary,
                    },
                },
            )
            .unwrap();
        cascade
            .create_session_with_completed_turn(
                "new",
                "SYS",
                "q",
                "a",
                CompletedTurn {
                    archived_turn: None,
                    accounting: &accounting,
                    metrics: TurnMetricsRecord {
                        turn_index: 0,
                        summary: &summary,
                    },
                },
            )
            .unwrap();
        let conn_metrics: i64 = cascade
            .conn
            .query_row(
                "SELECT COUNT(*) FROM turn_metrics WHERE session_id = 'old'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(conn_metrics, 0, "evicted session must cascade turn_metrics");
        assert_eq!(cascade.load_turn_metrics("new", 10).unwrap().len(), 1);
        assert!(cascade.load_session("old").unwrap().is_none());
    }

    #[test]
    fn read_only_store_exposes_paged_queries_without_writing() {
        let path = temp_db_path("read-only-api");
        let _ = fs::remove_file(&path);
        let accounting = TurnAccounting {
            day: "2026-01-01",
            tokens: 3,
            scheduler: None,
        };
        {
            let mut store = Store::open(&path).unwrap();
            for (id, messages, archives) in [("s1", 1, 1), ("s2", 2, 0), ("s3", 1, 2)] {
                let summary = json!({"prompt_tokens": 1});
                store
                    .create_session_with_completed_turn(
                        id,
                        "SYS",
                        "q",
                        "a",
                        CompletedTurn {
                            archived_turn: None,
                            accounting: &accounting,
                            metrics: TurnMetricsRecord {
                                turn_index: 0,
                                summary: &summary,
                            },
                        },
                    )
                    .unwrap();
                for index in 1..messages {
                    store
                        .append_completed_turn(
                            id,
                            &format!("q{index}"),
                            &format!("a{index}"),
                            CompletedTurn {
                                archived_turn: None,
                                accounting: &accounting,
                                metrics: TurnMetricsRecord {
                                    turn_index: index as u32,
                                    summary: &summary,
                                },
                            },
                        )
                        .unwrap();
                }
                for index in 0..archives {
                    store
                        .append_archived_turn(id, index as u32, &json!({"turn": index}))
                        .unwrap();
                }
            }
            store
                .conn
                .execute_batch(
                    "UPDATE sessions SET updated_at = 100 WHERE id = 's1';
                     UPDATE sessions SET updated_at = 200 WHERE id = 's2';
                     UPDATE sessions SET updated_at = 200 WHERE id = 's3';",
                )
                .unwrap();
        }

        let mut ro = Store::open_read_only(&path).unwrap();
        let first = ro.list_sessions(1, None, None).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].id, "s2");
        assert_eq!(first[0].message_count, 5);
        assert_eq!(first[0].archived_count, 0);
        let second = ro.list_sessions(1, Some(200), Some("s2")).unwrap();
        assert_eq!(second[0].id, "s3");
        assert_eq!(second[0].archived_count, 2);
        assert_eq!(second[0].message_count, 3);
        let timestamp_only = ro.list_sessions(10, Some(200), None).unwrap();
        assert_eq!(timestamp_only.len(), 1);
        assert_eq!(timestamp_only[0].id, "s1");
        assert!(ro.list_sessions(10, Some(100), None).unwrap().is_empty());
        assert_eq!(ro.list_sessions(10, None, None).unwrap().len(), 3);
        assert_eq!(
            ro.message_stats("s2").unwrap(),
            MessageStats { count: 5, bytes: 9 }
        );
        assert_eq!(ro.load_session("s1").unwrap().unwrap().updated_at, 100);
        assert!(ro.load_session("missing").unwrap().is_none());
        let archive_page = ro.load_archived_turns_page("s3", 1, None).unwrap();
        assert_eq!(archive_page.len(), 1);
        assert_eq!(archive_page[0].turn_index, 1);
        let archive_page = ro.load_archived_turns_page("s3", 10, Some(1)).unwrap();
        assert_eq!(
            archive_page
                .iter()
                .map(|turn| turn.turn_index)
                .collect::<Vec<_>>(),
            vec![0]
        );
        let metrics = ro.load_turn_metrics("s2", 1).unwrap();
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].turn_index, 1);
        assert!(
            ro.set_setting("model", "write-attempt").is_err(),
            "the read-only connection must reject writes"
        );
        drop(ro);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn task_run_state_roundtrips_and_updates_in_place() {
        let mut store = Store::open_in_memory().unwrap();
        let initial = json!({"status": "running", "steps": [], "checks": []});
        store
            .save_task_run("task-1", "session-1", "running", &initial)
            .unwrap();
        let stored = store.load_task_run("task-1").unwrap().unwrap();
        assert_eq!(stored.session_id, "session-1");
        assert_eq!(stored.status, "running");
        assert_eq!(stored.payload, initial);

        let created_at = stored.created_at;
        let finished = json!({"status": "success", "steps": [{"name": "agent"}], "checks": []});
        store
            .save_task_run("task-1", "session-1", "success", &finished)
            .unwrap();
        let stored = store.load_task_run("task-1").unwrap().unwrap();
        assert_eq!(stored.status, "success");
        assert_eq!(stored.payload, finished);
        assert_eq!(stored.created_at, created_at);
        assert!(stored.updated_at >= stored.created_at);
        assert!(store.load_task_run("missing").unwrap().is_none());

        assert!(store
            .save_task_run("", "session-1", "running", &initial)
            .is_err());
        assert!(store
            .save_task_run("task-1", "session-1", "", &initial)
            .is_err());
    }

    #[test]
    fn audit_events_redact_truncate_paginate_and_evict_fifo() {
        let policy = RetentionPolicy {
            max_audit_events: 3,
            ..RetentionPolicy::default()
        };
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        let secret_summary =
            "token=verysecretvalue api_key=sk-synthetic-1234567890abcdef Bearer abcdef0123456789";
        let first = store
            .append_audit_event(&AuditEventInput {
                timestamp: 10,
                actor: "api",
                action: "emergency_stop",
                session_id: Some("session-1"),
                task_id: None,
                outcome: "success",
                summary: secret_summary,
            })
            .unwrap();
        assert!(!first.summary.contains("verysecretvalue"));
        assert!(!first.summary.contains("sk-synthetic"));
        assert!(!first.summary.contains("abcdef0123456789"));
        assert!(first.summary.contains("[redacted]"));
        assert_eq!(first.session_id.as_deref(), Some("session-1"));
        assert_eq!(first.task_id, None);

        let long_summary = format!("word {} end", "x".repeat(400));
        let second = store
            .append_audit_event(&AuditEventInput {
                timestamp: 20,
                actor: "cli",
                action: "config_update",
                session_id: None,
                task_id: Some("task-1"),
                outcome: "success",
                summary: &long_summary,
            })
            .unwrap();
        assert!(second.summary.chars().count() <= MAX_AUDIT_SUMMARY_CHARS);
        assert!(!second.summary.contains('\n'));

        store
            .append_audit_event(&AuditEventInput {
                timestamp: 30,
                actor: "scheduler",
                action: "turn_finish",
                session_id: Some("session-2"),
                task_id: None,
                outcome: "success",
                summary: "tokens=12",
            })
            .unwrap();
        store
            .append_audit_event(&AuditEventInput {
                timestamp: 40,
                actor: "ui",
                action: "emergency_stop_reset",
                session_id: None,
                task_id: None,
                outcome: "success",
                summary: "reset",
            })
            .unwrap();

        let all = store.list_audit_events(10, None).unwrap();
        assert_eq!(all.len(), 3, "oldest audit event must be evicted");
        assert_eq!(all[0].timestamp, 40);
        assert_eq!(all[2].timestamp, 20);
        let page = store.list_audit_events(2, None).unwrap();
        assert_eq!(page.len(), 2);
        let older = store.list_audit_events(10, Some(page[1].id)).unwrap();
        assert_eq!(older.len(), 1);
        assert_eq!(older[0].timestamp, 20);

        // Append-only table plus byte cap: newest event always survives.
        let tight = RetentionPolicy {
            max_audit_events: 100,
            max_audit_bytes: 120,
            ..RetentionPolicy::default()
        };
        let mut tight_store = Store::open_in_memory_with_retention(tight).unwrap();
        let payload = "y".repeat(MAX_AUDIT_SUMMARY_CHARS);
        for index in 0..4 {
            tight_store
                .append_audit_event(&AuditEventInput {
                    timestamp: index as i64,
                    actor: "api",
                    action: "turn_submit",
                    session_id: None,
                    task_id: None,
                    outcome: "success",
                    summary: &payload,
                })
                .unwrap();
        }
        let kept = tight_store.list_audit_events(100, None).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].timestamp, 3);
    }

    #[test]
    fn audit_ids_are_cleaned_and_truncated_without_redaction() {
        let mut store = Store::open_in_memory().unwrap();
        let session_id = "550e8400-e29b-41d4-a716-446655440000";
        let task_id = "task-1765842012345-12345-0-7f3a9c2e4b6d8a1f";
        let event = store
            .append_audit_event(&AuditEventInput {
                timestamp: 10,
                actor: "api",
                action: "turn_submit",
                session_id: Some(session_id),
                task_id: Some(task_id),
                outcome: "success",
                summary: "ok",
            })
            .unwrap();
        assert_eq!(event.session_id.as_deref(), Some(session_id));
        assert_eq!(event.task_id.as_deref(), Some(task_id));

        let noisy = format!("\n  {}\t{}  ", "a".repeat(200), "b".repeat(20));
        let truncated = store
            .append_audit_event(&AuditEventInput {
                timestamp: 20,
                actor: "cli",
                action: "task_launch",
                session_id: Some(&noisy),
                task_id: Some("   "),
                outcome: "success",
                summary: "ok",
            })
            .unwrap();
        let stored_session = truncated.session_id.as_deref().unwrap();
        assert_eq!(stored_session.chars().count(), 128);
        assert!(!stored_session.contains('\n'));
        assert!(!stored_session.contains('\t'));
        assert!(!stored_session.contains("[redacted]"));
        assert_eq!(truncated.task_id, None);

        let secret_like = "sk-synthetic-1234567890abcdef1234567890abcdef";
        let event = store
            .append_audit_event(&AuditEventInput {
                timestamp: 30,
                actor: "api",
                action: "turn_submit",
                session_id: Some(secret_like),
                task_id: None,
                outcome: "success",
                summary: "ok",
            })
            .unwrap();
        assert_eq!(event.session_id.as_deref(), Some(secret_like));
    }

    #[test]
    fn audit_events_survive_restart() {
        let path = temp_db_path("audit-restart");
        {
            let mut store = Store::open(&path).unwrap();
            store
                .append_audit_event(&AuditEventInput {
                    timestamp: 123,
                    actor: "api",
                    action: "session_create",
                    session_id: Some("s1"),
                    task_id: None,
                    outcome: "success",
                    summary: "created",
                })
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let rows = store.list_audit_events(10, None).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "session_create");
        assert_eq!(rows[0].session_id.as_deref(), Some("s1"));
        drop(store);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn task_daily_budget_reserves_and_accumulates_across_restarts() {
        let path = temp_db_path("task-budget");
        {
            let mut store = Store::open(&path).unwrap();
            assert_eq!(store.load_task_daily_usage("2026-01-01").unwrap(), None);
            assert_eq!(store.reserve_task_run("2026-01-01", 2, 100).unwrap(), None);
            assert_eq!(store.reserve_task_run("2026-01-01", 2, 100).unwrap(), None);
            assert_eq!(
                store.reserve_task_run("2026-01-01", 2, 100).unwrap(),
                Some(TaskBudgetKind::Runs)
            );
            assert_eq!(store.add_task_tokens("2026-01-01", 60, 100).unwrap(), None);
            assert_eq!(
                store.add_task_tokens("2026-01-01", 50, 100).unwrap(),
                Some(TaskBudgetKind::Tokens)
            );
            // Zero disables both caps.
            assert_eq!(store.reserve_task_run("2026-01-01", 0, 0).unwrap(), None);
            // A new UTC day starts from zero.
            assert_eq!(store.reserve_task_run("2026-01-02", 2, 100).unwrap(), None);
        }
        let mut store = Store::open(&path).unwrap();
        let usage = store.load_task_daily_usage("2026-01-01").unwrap().unwrap();
        assert_eq!(usage.runs, 3);
        assert_eq!(usage.tokens, 110);
        assert_eq!(
            store.reserve_task_run("2026-01-01", 3, 1000).unwrap(),
            Some(TaskBudgetKind::Runs)
        );
        assert_eq!(store.reserve_task_run("2026-01-01", 4, 1000).unwrap(), None);
        let usage = store.load_task_daily_usage("2026-01-01").unwrap().unwrap();
        assert_eq!(usage.runs, 4);
        drop(store);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn emergency_stop_state_persists_across_restarts() {
        let path = temp_db_path("emergency-stop");
        {
            let mut store = Store::open(&path).unwrap();
            assert_eq!(store.emergency_stopped_at().unwrap(), None);
            store.set_emergency_stop(true, 777).unwrap();
            assert_eq!(store.emergency_stopped_at().unwrap(), Some(777));
        }
        {
            let mut store = Store::open(&path).unwrap();
            assert_eq!(store.emergency_stopped_at().unwrap(), Some(777));
            store.set_emergency_stop(false, 888).unwrap();
            assert_eq!(store.emergency_stopped_at().unwrap(), None);
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.emergency_stopped_at().unwrap(), None);
        drop(store);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn memory_entries_support_crud_search_purge_and_persist_across_reopen() {
        let path = temp_db_path("long-term-memory");
        {
            let mut store = Store::open(&path).unwrap();
            let fact = store
                .insert_memory(MemoryCategory::Fact, "Build uses cargo", "s1")
                .unwrap();
            let lesson = store
                .insert_memory(MemoryCategory::Lesson, "Run fmt before clippy", "s2")
                .unwrap();
            let rule = store
                .insert_memory(MemoryCategory::Rule, "Never push main", "AGENTS.md")
                .unwrap();
            let found = store.search_memory("CLIPPY", None, 10).unwrap();
            assert_eq!((found.len(), found[0].id), (1, lesson.id));
            let rules = store
                .search_memory("", Some(MemoryCategory::Rule), 10)
                .unwrap();
            assert_eq!(rules, vec![rule]);
            let edited = "Always run cargo fmt";
            assert!(store
                .update_memory(lesson.id, MemoryCategory::Lesson, edited, "s2")
                .unwrap());
            let oversized = "x".repeat(MAX_MEMORY_CONTENT_BYTES + 1);
            assert!(store
                .insert_memory(MemoryCategory::Fact, &oversized, "s")
                .is_err());
            assert!(store.delete_memory(fact.id).unwrap());
            assert_eq!(store.purge_memory(Some(MemoryCategory::Rule)).unwrap(), 1);
        }
        {
            let mut store = Store::open(&path).unwrap();
            let lesson = store.load_memory(2).unwrap().unwrap();
            assert_eq!(lesson.content, "Always run cargo fmt");
            assert_eq!(store.purge_memory(None).unwrap(), 1);
        }
        let store = Store::open(&path).unwrap();
        assert!(store.search_memory("", None, 10).unwrap().is_empty());
        drop(store);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn mission_checkpoints_save_update_clear_and_persist_across_reopen() {
        let path = temp_db_path("mission-checkpoints");
        {
            let mut store = Store::open(&path).unwrap();
            store
                .save_mission_checkpoint("task-1", "implement", "2 files changed", 3)
                .unwrap();
            store
                .save_mission_checkpoint("task-1", "verify", "3 files changed", 5)
                .unwrap();
        }
        {
            let mut store = Store::open(&path).unwrap();
            let loaded = store.load_mission_checkpoint("task-1").unwrap().unwrap();
            assert_eq!(
                (loaded.stage.as_str(), loaded.interrupted_turn),
                ("verify", 5)
            );
            assert_eq!(loaded.diff_summary, "3 files changed");
            assert!(store.clear_mission_checkpoint("task-1").unwrap());
        }
        let store = Store::open(&path).unwrap();
        assert!(store.load_mission_checkpoint("task-1").unwrap().is_none());
        drop(store);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn agent_daily_usage_aggregates_rolls_over_and_rejects_invalid_keys() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("s1").unwrap();
        let day1 = TurnAccounting {
            day: "2026-01-01",
            tokens: 16,
            scheduler: None,
        };
        let summary = json!({"tokens": 16});
        store
            .append_completed_turn_attributed(
                "s1",
                "q1",
                "a1",
                CompletedTurn {
                    archived_turn: None,
                    accounting: &day1,
                    metrics: TurnMetricsRecord {
                        turn_index: 0,
                        summary: &summary,
                    },
                },
                Some("dev-agent"),
            )
            .unwrap();
        let usage = store
            .load_agent_daily_usage("dev-agent", "2026-01-01")
            .unwrap()
            .unwrap();
        assert_eq!((usage.turns, usage.tasks, usage.tokens), (1, 0, 16));
        assert!(store
            .load_agent_daily_usage("reviewer-agent", "2026-01-01")
            .unwrap()
            .is_none());

        store
            .add_agent_task_usage("dev-agent", "2026-01-01", 4)
            .unwrap();
        store
            .add_agent_task_tokens("dev-agent", "2026-01-01", 5)
            .unwrap();
        let usage = store
            .load_agent_daily_usage("dev-agent", "2026-01-01")
            .unwrap()
            .unwrap();
        assert_eq!((usage.turns, usage.tasks, usage.tokens), (1, 1, 25));

        store
            .add_agent_turn_usage("dev-agent", "2026-01-02", 3)
            .unwrap();
        assert!(store
            .load_agent_daily_usage("dev-agent", "2026-01-01")
            .unwrap()
            .is_some());
        let next = store
            .load_agent_daily_usage("dev-agent", "2026-01-02")
            .unwrap()
            .unwrap();
        assert_eq!((next.turns, next.tasks, next.tokens), (1, 0, 3));

        assert!(store
            .load_agent_daily_usage("../escape", "2026-01-01")
            .is_err());
        assert!(store
            .load_agent_daily_usage("dev\nagent", "2026-01-01")
            .is_err());
        assert!(store.add_agent_turn_usage("dev-agent", "", 3).is_err());
        assert!(store
            .load_agent_daily_usage(&"a".repeat(129), "2026-01-01")
            .is_err());
    }

    #[test]
    fn agent_daily_usage_retention_keeps_bounded_days() {
        let mut store = Store::open_in_memory().unwrap();
        for day in 1..=(MAX_DAILY_AGENT_USAGE_DAYS + 5) {
            store
                .add_agent_turn_usage("dev-agent", &format!("2026-01-{day:02}"), 1)
                .unwrap();
        }
        for removed in 1..=5 {
            assert!(store
                .load_agent_daily_usage("dev-agent", &format!("2026-01-{removed:02}"))
                .unwrap()
                .is_none());
        }
        for kept in 6..=(MAX_DAILY_AGENT_USAGE_DAYS + 5) {
            assert!(store
                .load_agent_daily_usage("dev-agent", &format!("2026-01-{kept:02}"))
                .unwrap()
                .is_some());
        }
    }

    #[test]
    fn attributed_task_run_saves_tasks_and_tokens_atomically() {
        let mut store = Store::open_in_memory().unwrap();
        let payload = json!({"status": "running", "agent": "dev-agent"});
        store
            .save_task_run_attributed(
                "task-1",
                "pending",
                "running",
                &payload,
                Some("dev-agent"),
                "2026-02-01",
            )
            .unwrap();
        let usage = store
            .load_agent_daily_usage("dev-agent", "2026-02-01")
            .unwrap()
            .unwrap();
        assert_eq!((usage.turns, usage.tasks, usage.tokens), (0, 1, 0));
        let report = json!({"status": "success", "agent": "dev-agent", "tokens": {"total": 42}});
        store
            .save_task_run_attributed_tokens(
                "task-1",
                "session-1",
                "success",
                &report,
                Some("dev-agent"),
                "2026-02-01",
                42,
            )
            .unwrap();
        let usage = store
            .load_agent_daily_usage("dev-agent", "2026-02-01")
            .unwrap()
            .unwrap();
        assert_eq!((usage.turns, usage.tasks, usage.tokens), (0, 1, 42));
        assert_eq!(
            store.load_task_run("task-1").unwrap().unwrap().status,
            "success"
        );
    }

    #[test]
    fn routines_crud_persist_and_cascade_run_history() {
        let path = temp_db_path("routines_crud");
        let steps = vec![
            RoutineStep {
                title: "Collect".to_string(),
                instruction: "Collect the morning updates".to_string(),
                requires_approval: false,
            },
            RoutineStep {
                title: "Send".to_string(),
                instruction: "Send the digest by email".to_string(),
                requires_approval: true,
            },
        ];
        {
            let mut store = Store::open(&path).unwrap();
            let routine = store
                .insert_routine(
                    "routine-1",
                    "Morning digest",
                    "Summarize and send",
                    &steps,
                    RoutineTriggerMode::Schedule,
                    "0 9 * * 1-5",
                    Some("writer"),
                )
                .unwrap();
            assert_eq!(routine.steps, steps);
            assert_eq!(routine.trigger_mode, RoutineTriggerMode::Schedule);
            assert_eq!(routine.trigger_config, "0 9 * * 1-5");
            assert_eq!(routine.agent.as_deref(), Some("writer"));

            let payload = json!({"session_id": "routine-run-1", "steps": []});
            store
                .insert_routine_run(
                    "run-1",
                    "routine-1",
                    "awaiting_approval",
                    "manual",
                    1,
                    &payload,
                )
                .unwrap();
            let updated = store
                .update_routine(
                    "routine-1",
                    "Evening digest",
                    "",
                    &steps[..1],
                    RoutineTriggerMode::Event,
                    "issue.ready",
                    None,
                )
                .unwrap()
                .unwrap();
            assert_eq!(updated.name, "Evening digest");
            assert_eq!(updated.steps.len(), 1);
            assert_eq!(updated.trigger_mode, RoutineTriggerMode::Event);
            assert_eq!(updated.agent, None);
            assert!(store
                .update_routine(
                    "missing",
                    "x",
                    "",
                    &steps,
                    RoutineTriggerMode::Manual,
                    "",
                    None
                )
                .unwrap()
                .is_none());
            assert!(store
                .insert_routine("bad", " ", "", &steps, RoutineTriggerMode::Manual, "", None)
                .is_err());
            assert!(store
                .insert_routine("bad", "Name", "", &[], RoutineTriggerMode::Manual, "", None)
                .is_err());
            drop(store);
        }
        let reopened = Store::open(&path).unwrap();
        assert_eq!(reopened.list_routines(10).unwrap().len(), 1);
        assert_eq!(
            reopened.list_routines(10).unwrap()[0].name,
            "Evening digest"
        );
        assert_eq!(
            reopened.list_routine_runs("routine-1", 10).unwrap().len(),
            1
        );
        assert_eq!(
            reopened.load_routine_run("run-1").unwrap().unwrap().status,
            "awaiting_approval"
        );
        assert_eq!(
            reopened.load_routine_run("run-1").unwrap().unwrap().payload["session_id"],
            "routine-run-1"
        );
        drop(reopened);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn routine_run_history_is_bounded_and_orphaned_runs_fail_cleanly() {
        let mut store = Store::open_in_memory().unwrap();
        let steps = vec![RoutineStep {
            title: "Step".to_string(),
            instruction: "Do it".to_string(),
            requires_approval: true,
        }];
        store
            .insert_routine(
                "r1",
                "Routine",
                "",
                &steps,
                RoutineTriggerMode::Manual,
                "",
                None,
            )
            .unwrap();
        for index in 0..(MAX_ROUTINE_RUNS_PER_ROUTINE + 5) {
            let payload = json!({"steps": [{"index": 1, "status": "running"}]});
            store
                .insert_routine_run(
                    &format!("run-{index:03}"),
                    "r1",
                    "running",
                    "manual",
                    1,
                    &payload,
                )
                .unwrap();
        }
        let runs = store.list_routine_runs("r1", 500).unwrap();
        assert_eq!(runs.len(), MAX_ROUTINE_RUNS_PER_ROUTINE);
        assert_eq!(
            runs[0].id,
            format!("run-{:03}", MAX_ROUTINE_RUNS_PER_ROUTINE + 4)
        );
        let orphaned = store.mark_orphaned_routine_runs_failed(9_999).unwrap();
        assert_eq!(orphaned, MAX_ROUTINE_RUNS_PER_ROUTINE);
        let loaded = store.load_routine_run(&runs[0].id).unwrap().unwrap();
        assert_eq!(loaded.status, "failed");
        assert_eq!(loaded.payload["error_code"], "startup");
        assert_eq!(loaded.payload["steps"][0]["status"], "failed");
        assert!(store.delete_routine("r1").unwrap());
        assert!(store.list_routine_runs("r1", 10).unwrap().is_empty());
        assert!(!store.delete_routine("r1").unwrap());
    }

    #[test]
    fn connector_bindings_upsert_list_rotate_and_delete_without_secret_values() {
        let mut store = Store::open_in_memory().unwrap();
        let binding = store
            .upsert_connector_binding(&ConnectorBindingDraft {
                id: "conn-1",
                template: "email",
                name: "email",
                agent: "inbox-agent",
                network: "host",
                config_json: r#"{"imap_host":"imap.example.com"}"#,
                credential_fields: &["token".to_string()],
            })
            .unwrap();
        assert_eq!(binding.id, "conn-1");
        assert_eq!(binding.credential_fields, vec!["token"]);
        assert_eq!(
            store
                .load_connector_binding("conn-1")
                .unwrap()
                .unwrap()
                .agent,
            "inbox-agent"
        );

        // Upserting the same (agent, name) rotates metadata and keeps the id.
        let updated = store
            .upsert_connector_binding(&ConnectorBindingDraft {
                id: "conn-ignored",
                template: "calendar",
                name: "email",
                agent: "inbox-agent",
                network: "host",
                config_json: r#"{"timezone":"UTC"}"#,
                credential_fields: &["token".to_string(), "refresh_token".to_string()],
            })
            .unwrap();
        assert_eq!(updated.id, "conn-1");
        assert_eq!(updated.template, "calendar");
        assert_eq!(updated.credential_fields, vec!["token", "refresh_token"]);
        assert_eq!(store.list_connector_bindings().unwrap().len(), 1);

        // Invalid identifiers and credential field lists fail closed.
        assert!(store
            .upsert_connector_binding(&ConnectorBindingDraft {
                id: "",
                template: "email",
                name: "email",
                agent: "a",
                network: "host",
                config_json: "{}",
                credential_fields: &[],
            })
            .is_err());
        assert!(store
            .upsert_connector_binding(&ConnectorBindingDraft {
                id: "id2",
                template: "email",
                name: "email",
                agent: "a",
                network: "host",
                config_json: "{}",
                credential_fields: &["".to_string()],
            })
            .is_err());

        assert!(store.delete_connector_binding("conn-1").unwrap());
        assert!(!store.delete_connector_binding("conn-1").unwrap());
        assert!(store.load_connector_binding("conn-1").unwrap().is_none());
    }

    #[test]
    fn scoped_memory_entries_are_isolated_and_purgeable_by_scope() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .insert_memory_scoped(
                MemoryCategory::Fact,
                "prefers concise briefs",
                "user",
                "research",
            )
            .unwrap();
        store
            .insert_memory(
                MemoryCategory::Rule,
                "always ask before sending email",
                "user",
            )
            .unwrap();

        let research = store
            .search_memory_scoped("", None, Some("research"), 20)
            .unwrap();
        assert_eq!(research.len(), 1);
        assert_eq!(research[0].scope, "research");
        let general = store
            .search_memory_scoped("", None, Some("general"), 20)
            .unwrap();
        assert_eq!(general.len(), 1);
        assert_eq!(general[0].scope, "general");
        assert_eq!(store.search_memory("", None, 20).unwrap().len(), 2);
        assert!(store
            .search_memory_scoped("", None, Some("../bad"), 20)
            .is_err());

        assert_eq!(
            store.purge_memory_scoped(None, Some("research")).unwrap(),
            1
        );
        assert_eq!(store.search_memory("", None, 20).unwrap().len(), 1);
    }

    #[test]
    fn handoffs_persist_newest_first_and_cascade_with_session() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_session("s1").unwrap();
        for index in 0..3 {
            store
                .append_handoff(
                    "s1",
                    &json!({
                        "from_agent": "user",
                        "to_agent": format!("agent-{index}"),
                        "summary": format!("handoff {index}"),
                        "artifacts": []
                    }),
                )
                .unwrap();
        }
        let handoffs = store.load_handoffs("s1", 2).unwrap();
        assert_eq!(handoffs.len(), 2);
        assert_eq!(handoffs[0].payload["to_agent"], "agent-2");
        assert_eq!(handoffs[1].payload["to_agent"], "agent-1");

        store.delete_session("s1").unwrap();
        assert!(store.load_handoffs("s1", 10).unwrap().is_empty());
    }

    #[test]
    fn attributed_assistant_messages_keep_agent_metadata() {
        let mut store = Store::open_in_memory().unwrap();
        let accounting = TurnAccounting {
            day: "2026-01-01",
            tokens: 3,
            scheduler: None,
        };
        let summary = json!({"total_tokens": 3});
        store
            .create_session_with_completed_turn_attributed(
                "s1",
                "system",
                "hello @research",
                "answer",
                CompletedTurn {
                    archived_turn: None,
                    accounting: &accounting,
                    metrics: TurnMetricsRecord {
                        turn_index: 0,
                        summary: &summary,
                    },
                },
                Some("research"),
            )
            .unwrap();
        let messages = store.load_messages("s1").unwrap();
        assert_eq!(messages[0].agent, None);
        assert_eq!(messages[1].agent, None);
        assert_eq!(messages[2].agent.as_deref(), Some("research"));
    }

    #[test]
    fn auth_sessions_persist_hashed_with_sliding_ttl_and_revocation() {
        let path = temp_db_path("auth-sessions");
        let raw_token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let token_hash = hash_auth_session_token(raw_token);
        assert_ne!(token_hash, raw_token);
        assert_eq!(token_hash.len(), 64);

        let mut store = Store::open(&path).unwrap();
        let ttl = 30 * 24 * 60 * 60;
        store
            .create_auth_session("sess-1", &token_hash, 1_000, 1_000 + ttl, 2)
            .unwrap();

        // Plaintext token must never appear in SQLite.
        let stored_hash: String = store
            .conn
            .query_row(
                "SELECT token_hash FROM auth_sessions WHERE id = 'sess-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_hash, token_hash);
        assert_ne!(stored_hash, raw_token);
        drop(store);

        // Reopening the database keeps the session valid and slides expiry forward.
        let mut reopened = Store::open(&path).unwrap();
        let validated = reopened
            .validate_auth_session_hash(&token_hash, 1_500, ttl)
            .unwrap();
        assert_eq!(validated.as_deref(), Some("sess-1"));
        let listed = reopened.list_auth_sessions(1_500, 10).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].last_seen_at, 1_500);
        assert_eq!(listed[0].expires_at, 1_500 + ttl);

        // Cap enforcement evicts the oldest session.
        let h2 = hash_auth_session_token("token-2");
        let h3 = hash_auth_session_token("token-3");
        reopened
            .create_auth_session("sess-2", &h2, 1_600, 1_600 + ttl, 2)
            .unwrap();
        reopened
            .create_auth_session("sess-3", &h3, 1_700, 1_700 + ttl, 2)
            .unwrap();
        assert_eq!(reopened.count_auth_sessions(1_700).unwrap(), 2);
        assert!(reopened
            .auth_session_id_by_hash(&token_hash, 1_700)
            .unwrap()
            .is_none());

        // Single and all revocation work.
        assert_eq!(reopened.revoke_auth_session_by_id("sess-2").unwrap(), 1);
        assert_eq!(reopened.count_auth_sessions(1_700).unwrap(), 1);
        assert_eq!(reopened.revoke_all_auth_sessions().unwrap(), 1);
        assert_eq!(reopened.count_auth_sessions(1_700).unwrap(), 0);

        // Expired sessions are pruned automatically.
        reopened
            .create_auth_session("sess-exp", &token_hash, 100, 200, 2)
            .unwrap();
        assert!(reopened
            .validate_auth_session_hash(&token_hash, 200, ttl)
            .unwrap()
            .is_none());

        let _ = fs::remove_file(&path);
    }
}
