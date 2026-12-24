//! Deserialized DTOs matching the read-only daemon HTTP/SSE API v1.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Permanent conversation role; only the three history roles are accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    System,
    User,
    Assistant,
}

impl MessageRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    pub fn label_fr(self) -> &'static str {
        match self {
            Self::System => "Système",
            Self::User => "Utilisateur",
            Self::Assistant => "Assistant",
        }
    }
}

/// Safe persisted metrics summary, identical to socket turn metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricsSummary {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub cached_tokens: u32,
    pub total_tokens: u32,
    pub tool_calls_count: u32,
    pub raw_tool_chars: usize,
    pub sent_tool_chars: usize,
    pub tool_rust_ms: u64,
    pub llm_ms: u64,
    pub history_compactions: u32,
    pub history_compacted_chars: usize,
}

/// `GET /v1/sessions` row; contains no prompts or payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub message_count: u64,
    pub archived_count: u64,
    #[serde(default)]
    pub title: Option<String>,
}

/// `GET /v1/sessions` page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionsPage {
    pub limit: usize,
    pub next_before: Option<String>,
    pub sessions: Vec<SessionSummary>,
}

/// Session metadata in `GET /v1/sessions/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub title: Option<String>,
}

/// One permanent history message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageDto {
    pub position: u32,
    pub role: MessageRole,
    pub content: String,
    #[serde(default)]
    pub agent: Option<String>,
    pub created_at: i64,
}

/// `GET /v1/sessions/{id}` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDetail {
    pub session: SessionMeta,
    pub messages: Vec<MessageDto>,
}

/// One archived turn with an arbitrary JSON payload kept out of context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchivedTurnDto {
    pub turn_index: u32,
    pub payload: Value,
    pub created_at: i64,
}

/// `GET /v1/sessions/{id}/archive` page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchivePage {
    pub session_id: String,
    pub limit: usize,
    pub next_before: Option<u32>,
    pub archived_turns: Vec<ArchivedTurnDto>,
}

/// One persisted metrics row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricRowDto {
    pub turn_index: u32,
    pub created_at: i64,
    pub summary: MetricsSummary,
}

/// `GET /v1/sessions/{id}/metrics` page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricsPage {
    pub session_id: String,
    pub limit: usize,
    pub metrics: Vec<MetricRowDto>,
}

/// Secret-free scheduler summary in the health snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerHealth {
    pub enabled_jobs: usize,
    pub next_due_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub last_run_job_id: Option<String>,
    pub last_run_outcome: Option<String>,
    pub last_run_tokens: u64,
    pub max_turns_per_day: u64,
    pub max_tokens_per_day: u64,
}

/// Secret-free daemon health snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthSnapshot {
    pub pid: u32,
    pub started_at: i64,
    pub state: String,
    pub turns_completed: u64,
    pub turns_failed: u64,
    pub last_turn_at: Option<i64>,
    pub scheduler: SchedulerHealth,
}

/// SSE envelope common fields plus the event-specific payload.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamEnvelope {
    pub schema_version: u32,
    pub cursor: u64,
    pub timestamp: i64,
    pub session_id: String,
    pub event_type: String,
    pub payload: Value,
    pub metrics: Option<MetricsSummary>,
}
