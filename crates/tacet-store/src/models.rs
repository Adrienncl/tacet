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

/// Daily usage accounting written atomically with a completed turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnAccounting<'a> {
    pub day: &'a str,
    pub tokens: u64,
    pub scheduler: Option<SchedulerRunUpdate<'a>>,
}
