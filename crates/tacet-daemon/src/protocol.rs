//! Newline-delimited JSON protocol types for the local daemon socket.

use serde::{Deserialize, Serialize};
use tacet_core::events::EngineEvent;
use tacet_core::memory::VaultId;
use tacet_core::metrics::TurnMetrics;

use crate::health::HealthSnapshot;

/// Serializable summary of a `TurnMetrics` ticket.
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

impl From<&TurnMetrics> for MetricsSummary {
    fn from(metrics: &TurnMetrics) -> Self {
        Self {
            prompt_tokens: metrics.prompt_tokens,
            completion_tokens: metrics.completion_tokens,
            cached_tokens: metrics.cached_tokens,
            total_tokens: metrics.total_tokens(),
            tool_calls_count: metrics.tool_calls_count,
            raw_tool_chars: metrics.raw_tool_chars,
            sent_tool_chars: metrics.sent_tool_chars,
            tool_rust_ms: metrics.tool_rust_ms,
            llm_ms: metrics.llm_ms,
            history_compactions: metrics.history_compactions,
            history_compacted_chars: metrics.history_compacted_chars,
        }
    }
}

/// Structured event matching the `EngineEvent` kinds.
///
/// `turn_started` deliberately omits the raw user prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventRecord {
    TurnStarted,
    ToolStarted {
        tool_name: String,
        arguments_json: String,
    },
    ToolCompleted {
        tool_name: String,
        duration_ms: u64,
        raw_chars: usize,
        sent_chars: usize,
        vault_id: Option<VaultId>,
    },
    ScratchpadPurged {
        entries_cleared: usize,
    },
    HistoryCompacted {
        removed: usize,
        kept: usize,
    },
    ToolBudgetExhausted {
        calls_used: usize,
    },
    TurnCompleted {
        final_answer: String,
        metrics: MetricsSummary,
    },
}

impl From<EngineEvent> for EventRecord {
    fn from(event: EngineEvent) -> Self {
        match event {
            EngineEvent::TurnStarted { .. } => Self::TurnStarted,
            EngineEvent::ToolStarted {
                tool_name,
                arguments_json,
            } => Self::ToolStarted {
                tool_name,
                arguments_json,
            },
            EngineEvent::ToolCompleted {
                tool_name,
                duration_ms,
                raw_chars,
                sent_chars,
                vault_id,
            } => Self::ToolCompleted {
                tool_name,
                duration_ms,
                raw_chars,
                sent_chars,
                vault_id,
            },
            EngineEvent::ScratchpadPurged { entries_cleared } => {
                Self::ScratchpadPurged { entries_cleared }
            }
            EngineEvent::HistoryCompacted { removed, kept } => {
                Self::HistoryCompacted { removed, kept }
            }
            EngineEvent::ToolBudgetExhausted { calls_used } => {
                Self::ToolBudgetExhausted { calls_used }
            }
            EngineEvent::TurnCompleted {
                final_answer,
                metrics,
            } => Self::TurnCompleted {
                final_answer,
                metrics: MetricsSummary::from(&metrics),
            },
        }
    }
}

/// Structured error returned for a failed request or turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorInfo {
    pub code: String,
    pub message: String,
}

impl ErrorInfo {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

/// Request payload for `{"op":"turn", ...}`.
#[derive(Debug, Clone, Deserialize)]
pub struct TurnRequest {
    pub session_id: String,
    pub prompt: String,
}

impl TurnRequest {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.session_id.trim().is_empty() || self.prompt.trim().is_empty() {
            return Err("turn request requires non-empty 'session_id' and 'prompt'");
        }
        Ok(())
    }
}

/// JSON response sent for each newline-delimited request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metrics: Option<MetricsSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<EventRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<HealthSnapshot>,
}

impl DaemonResponse {
    pub(crate) fn error(op: Option<&str>, code: &str, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            op: op.map(str::to_string),
            session_id: None,
            answer: None,
            metrics: None,
            events: Vec::new(),
            error: Some(ErrorInfo::new(code, message)),
            health: None,
        }
    }

    pub(crate) fn health(snapshot: HealthSnapshot) -> Self {
        Self {
            ok: true,
            op: Some("health".to_string()),
            session_id: None,
            answer: None,
            metrics: None,
            events: Vec::new(),
            error: None,
            health: Some(snapshot),
        }
    }

    pub(crate) fn turn_success(
        session_id: &str,
        answer: String,
        metrics: MetricsSummary,
        events: Vec<EventRecord>,
    ) -> Self {
        Self {
            ok: true,
            op: Some("turn".to_string()),
            session_id: Some(session_id.to_string()),
            answer: Some(answer),
            metrics: Some(metrics),
            events,
            error: None,
            health: None,
        }
    }

    pub(crate) fn turn_error(
        session_id: &str,
        code: &str,
        message: impl Into<String>,
        events: Vec<EventRecord>,
    ) -> Self {
        Self {
            ok: false,
            op: Some("turn".to_string()),
            session_id: Some(session_id.to_string()),
            answer: None,
            metrics: None,
            events,
            error: Some(ErrorInfo::new(code, message)),
            health: None,
        }
    }
}
