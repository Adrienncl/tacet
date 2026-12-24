//! Typed storage models owned by `tacet-store`.
//!
//! They are intentionally independent from `tacet-core`: the store defines its
//! own conversation role with only the three permanent history variants.

use std::fmt;

use crate::error::StoreError;

/// Role stored in the permanent `messages` table.
///
/// There is deliberately no `Tool` variant: tool calls and outputs belong to the
/// separate `archived_turns` table and are never returned as conversation messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    System,
    User,
    Assistant,
}

impl MessageRole {
    /// Canonical text stored in SQLite and accepted by the table `CHECK`.
    pub const fn as_str(self) -> &'static str {
        match self {
            MessageRole::System => "system",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
        }
    }

    /// Parses a stored role strictly; unknown values are rejected, never coerced.
    pub fn from_db(value: &str) -> Result<Self, StoreError> {
        match value {
            "system" => Ok(Self::System),
            "user" => Ok(Self::User),
            "assistant" => Ok(Self::Assistant),
            other => Err(StoreError::InvalidRole(other.to_string())),
        }
    }
}

impl fmt::Display for MessageRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A persisted conversation session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// One permanent history message, in session insertion order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub id: i64,
    pub session_id: String,
    pub position: u32,
    pub role: MessageRole,
    pub content: String,
    /// Optional teammate attribution for assistant answers produced by a
    /// named agent profile (never a tool payload or secret).
    pub agent: Option<String>,
    pub created_at: i64,
}

/// One persisted structured handoff envelope exchanged between teammates in
/// a shared session. Payloads are bounded JSON documents built by the daemon.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredHandoff {
    pub id: i64,
    pub session_id: String,
    pub payload: serde_json::Value,
    pub created_at: i64,
}

/// One out-of-context archived turn, kept as JSON and separate from messages.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchivedTurn {
    pub id: i64,
    pub session_id: String,
    pub turn_index: u32,
    pub payload: serde_json::Value,
    pub created_at: i64,
}

/// One persisted-safe metrics summary attached to a completed turn.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredTurnMetrics {
    pub id: i64,
    pub session_id: String,
    pub turn_index: u32,
    pub summary: serde_json::Value,
    pub created_at: i64,
}

/// Input for atomically recording a completed turn's metrics summary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnMetricsRecord<'a> {
    pub turn_index: u32,
    pub summary: &'a serde_json::Value,
}

/// All optional side records of one completed turn written atomically with
/// its messages: archived tool payload, daily/scheduler accounting and safe
/// turn metrics.
#[derive(Debug, Clone, Copy)]
pub struct CompletedTurn<'a, 'b> {
    pub archived_turn: Option<(u32, &'a serde_json::Value)>,
    pub accounting: &'b TurnAccounting<'b>,
    pub metrics: TurnMetricsRecord<'a>,
}

/// Session metadata with cheap message and archived-turn counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub message_count: u64,
    pub archived_count: u64,
}

/// Default archive search result limit before clamping.
pub const DEFAULT_ARCHIVE_SEARCH_LIMIT: usize = 20;
/// Hard cap on archive search results returned by one call.
pub const MAX_ARCHIVE_SEARCH_RESULTS: usize = 100;
/// Default maximum Unicode scalar values in one archive search snippet.
pub const DEFAULT_ARCHIVE_SEARCH_SNIPPET_CHARS: usize = 200;
/// Hard cap on Unicode scalar values in one archive search snippet.
pub const MAX_ARCHIVE_SEARCH_SNIPPET_CHARS: usize = 512;
/// Default character budget for a deterministic session summary prompt seed.
pub const DEFAULT_SESSION_SUMMARY_CHARS: usize = 1_000;
/// Hard cap on the character budget of a deterministic session summary.
pub const MAX_SESSION_SUMMARY_CHARS: usize = 4_000;

/// Bounded filters for searching archived turns.
///
/// `text` is trimmed and matched case-insensitively as a literal substring of
/// the archived payload; SQL wildcard characters (`%`, `_`, `\`) have no
/// special meaning. An empty or whitespace-only `text` performs no text
/// filtering and lists the newest archived turns matching the other filters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveSearchQuery<'a> {
    pub session_id: Option<&'a str>,
    /// Inclusive lower bound on `created_at`.
    pub created_at_from: Option<i64>,
    /// Inclusive upper bound on `created_at`.
    pub created_at_to: Option<i64>,
    pub text: &'a str,
    pub limit: usize,
    pub snippet_chars: usize,
}

impl<'a> ArchiveSearchQuery<'a> {
    /// Builds a query for `text` with the default limit and snippet cap.
    pub fn new(text: &'a str) -> Self {
        Self {
            session_id: None,
            created_at_from: None,
            created_at_to: None,
            text,
            limit: DEFAULT_ARCHIVE_SEARCH_LIMIT,
            snippet_chars: DEFAULT_ARCHIVE_SEARCH_SNIPPET_CHARS,
        }
    }
}

/// One bounded metadata-only archive search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveSearchMatch {
    pub session_id: String,
    pub turn_index: u32,
    pub created_at: i64,
    pub snippet: String,
}

/// Deterministic, bounded summary of a session's permanent messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDigest {
    pub session_id: String,
    pub message_count: u64,
    pub system_messages: u64,
    pub user_messages: u64,
    pub assistant_messages: u64,
    pub included_messages: u64,
    pub omitted_messages: u64,
    pub truncated: bool,
    /// Prompt-seed text with counts, bounded excerpts and omission markers.
    pub text: String,
}

/// Message count and serialized content byte size for one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageStats {
    pub count: u64,
    pub bytes: u64,
}

/// Persisted UTC-day usage counters for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailySessionUsage {
    pub session_id: String,
    pub day: String,
    pub turns: u64,
    pub tokens: u64,
    pub updated_at: i64,
}

/// Persisted scheduler job state used for restart recovery and health.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerJobState {
    pub job_id: String,
    pub session_id: String,
    pub next_run_at: i64,
    pub last_due_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub last_outcome: Option<String>,
    pub last_tokens: u64,
    pub updated_at: i64,
}

/// One bounded scheduler run history entry; never contains prompts or secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerRun {
    pub id: i64,
    pub job_id: String,
    pub session_id: String,
    pub due_at: i64,
    pub ran_at: i64,
    pub outcome: String,
    pub tokens: u64,
    pub error_code: Option<String>,
}

/// Update written when a scheduled job finishes or fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerRunUpdate<'a> {
    pub job_id: &'a str,
    pub session_id: &'a str,
    pub due_at: i64,
    pub next_run_at: i64,
    pub outcome: &'a str,
    pub tokens: u64,
    pub error_code: Option<&'a str>,
}

/// Persisted state of a non-interactive `tacet task` run.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRunState {
    pub task_id: String,
    pub session_id: String,
    pub status: String,
    pub payload: serde_json::Value,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Daily usage accounting written atomically with a completed turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnAccounting<'a> {
    pub day: &'a str,
    pub tokens: u64,
    pub scheduler: Option<SchedulerRunUpdate<'a>>,
}

/// Bounded audit summary size in Unicode scalar values.
pub const MAX_AUDIT_SUMMARY_CHARS: usize = 200;
/// Maximum length of an audit actor (`cli`, `api`, `ui`, `scheduler`).
pub const MAX_AUDIT_ACTOR_CHARS: usize = 32;
/// Maximum length of an audit action name.
pub const MAX_AUDIT_ACTION_CHARS: usize = 64;
/// Maximum length of an audit outcome label.
pub const MAX_AUDIT_OUTCOME_CHARS: usize = 32;

/// One append-only, redacted audit-trail row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEvent {
    pub id: i64,
    pub timestamp: i64,
    pub actor: String,
    pub action: String,
    pub session_id: Option<String>,
    pub task_id: Option<String>,
    pub outcome: String,
    pub summary: String,
    pub prev_hash: String,
    pub entry_hash: String,
}

/// Input used to append one audit event; summaries are redacted and truncated
/// by the store before persistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditEventInput<'a> {
    pub timestamp: i64,
    pub actor: &'a str,
    pub action: &'a str,
    pub session_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub outcome: &'a str,
    pub summary: &'a str,
}

/// Structured result of verifying the retained audit hash chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditChainVerification {
    pub valid: bool,
    pub checked: usize,
    pub first_bad_id: Option<i64>,
    pub reason: Option<String>,
}

/// Filters and caps for a bounded, deterministic audit JSON export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditExportQuery {
    /// Maximum events to include before hard caps are applied.
    pub limit: usize,
    /// Exclusive upper bound on event id (pagination).
    pub before_id: Option<i64>,
    /// Inclusive lower bound on event timestamp.
    pub timestamp_from: Option<i64>,
    /// Inclusive upper bound on event timestamp.
    pub timestamp_to: Option<i64>,
}

/// Default number of audit events returned by one export call.
pub const DEFAULT_AUDIT_EXPORT_LIMIT: usize = 100;
/// Hard upper bound on audit events considered for one export call.
pub const MAX_AUDIT_EXPORT_LIMIT: usize = 500;
/// Hard cap on the serialized UTF-8 byte length of one audit export.
pub const MAX_AUDIT_EXPORT_BYTES: usize = 256 * 1024;
/// Version of the deterministic audit export JSON contract.
pub const AUDIT_EXPORT_SCHEMA_VERSION: u32 = 1;

impl Default for AuditExportQuery {
    fn default() -> Self {
        Self {
            limit: DEFAULT_AUDIT_EXPORT_LIMIT,
            before_id: None,
            timestamp_from: None,
            timestamp_to: None,
        }
    }
}

/// Persisted UTC-day usage counters for non-interactive task runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyTaskUsage {
    pub day: String,
    pub runs: u64,
    pub tokens: u64,
    pub updated_at: i64,
}

/// Persisted bounded UTC-day usage counters attributed to one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyAgentUsage {
    pub agent: String,
    pub day: String,
    pub turns: u64,
    pub tasks: u64,
    pub tokens: u64,
    pub updated_at: i64,
}

/// Classification of a long-term repository memory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryCategory {
    Fact,
    Lesson,
    Rule,
}

impl MemoryCategory {
    /// Canonical text stored in SQLite and accepted by the table `CHECK`.
    pub const fn as_str(self) -> &'static str {
        match self {
            MemoryCategory::Fact => "fact",
            MemoryCategory::Lesson => "lesson",
            MemoryCategory::Rule => "rule",
        }
    }

    /// Parses a stored category strictly; unknown values are rejected.
    pub fn from_db(value: &str) -> Result<Self, StoreError> {
        match value {
            "fact" => Ok(Self::Fact),
            "lesson" => Ok(Self::Lesson),
            "rule" => Ok(Self::Rule),
            other => Err(StoreError::InvalidStoredValue(format!(
                "invalid memory category: {other}"
            ))),
        }
    }
}

/// Trigger mode configured for a guided routine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineTriggerMode {
    Manual,
    Schedule,
    Event,
}

impl RoutineTriggerMode {
    /// Canonical text stored in SQLite and accepted by the table `CHECK`.
    pub const fn as_str(self) -> &'static str {
        match self {
            RoutineTriggerMode::Manual => "manual",
            RoutineTriggerMode::Schedule => "schedule",
            RoutineTriggerMode::Event => "event",
        }
    }

    /// Parses a stored trigger mode strictly; unknown values are rejected.
    pub fn from_db(value: &str) -> Result<Self, StoreError> {
        match value {
            "manual" => Ok(Self::Manual),
            "schedule" => Ok(Self::Schedule),
            "event" => Ok(Self::Event),
            other => Err(StoreError::InvalidStoredValue(format!(
                "invalid routine trigger mode: {other}"
            ))),
        }
    }
}

/// One ordered workflow step in a reusable routine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineStep {
    pub title: String,
    pub instruction: String,
    pub requires_approval: bool,
}

/// A reusable, persisted workflow with trigger metadata and approval gates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routine {
    pub id: String,
    pub name: String,
    pub description: String,
    pub steps: Vec<RoutineStep>,
    pub trigger_mode: RoutineTriggerMode,
    pub trigger_config: String,
    pub agent: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Persisted scheduling cursor for one schedule-triggered routine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineScheduleState {
    pub routine_id: String,
    pub expression: String,
    pub next_run_at: i64,
    pub last_due_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub updated_at: i64,
}

/// One persisted execution of a routine, with safe status and step summary.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutineRun {
    pub id: String,
    pub routine_id: String,
    pub status: String,
    pub trigger: String,
    pub current_step: u32,
    pub payload: serde_json::Value,
    pub created_at: i64,
    pub updated_at: i64,
}

/// One classified long-term memory entry persisted across sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEntry {
    pub id: i64,
    pub category: MemoryCategory,
    pub content: String,
    pub source: String,
    /// Dedicated scope (defaults to `general`, or a teammate's memory scope).
    pub scope: String,
    pub created_at: i64,
}

/// Input used to insert or update a connector binding metadata row.
#[derive(Debug, Clone, Copy)]
pub struct ConnectorBindingDraft<'a> {
    pub id: &'a str,
    pub template: &'a str,
    pub name: &'a str,
    pub agent: &'a str,
    pub network: &'a str,
    pub config_json: &'a str,
    pub credential_fields: &'a [String],
}

/// Metadata of one connector binding attached to a specific agent. Secret
/// credential values live only in the owner-only per-agent connector file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorBinding {
    pub id: String,
    pub template: String,
    pub name: String,
    pub agent: String,
    pub network: String,
    pub config_json: String,
    pub credential_fields: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Persisted checkpoint of an interrupted mission so it can resume later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissionCheckpoint {
    pub task_id: String,
    pub stage: String,
    pub diff_summary: String,
    pub interrupted_turn: u32,
    pub updated_at: i64,
}

/// Safe metadata for a persisted paired HTTP session (never contains raw tokens or hashes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthSessionRecord {
    pub id: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
}

/// Which daily task cap was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskBudgetKind {
    Runs,
    Tokens,
}
