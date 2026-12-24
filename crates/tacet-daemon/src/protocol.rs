//! Newline-delimited JSON protocol types for the local daemon socket.

use serde::{Deserialize, Serialize};
use tacet_core::events::EngineEvent;
use tacet_core::memory::VaultId;
use tacet_core::metrics::TurnMetrics;

use crate::health::HealthSnapshot;

/// Maximum UTF-8 byte length of free-text string fields in event records
/// (tool arguments, final answers, scheduler job identifiers/error codes).
/// Both socket event records and SSE frames share this bound.
pub const MAX_EVENT_TEXT_BYTES: usize = 16 * 1024;
const TRUNCATION_MARKER: &str = "...[truncated]";

/// Truncates a UTF-8 string to at most `MAX_EVENT_TEXT_BYTES` bytes without
/// splitting a character, appending an explicit marker when shortened.
pub(crate) fn bound_event_text(value: &str) -> String {
    if value.len() <= MAX_EVENT_TEXT_BYTES {
        return value.to_string();
    }
    let budget = MAX_EVENT_TEXT_BYTES.saturating_sub(TRUNCATION_MARKER.len());
    let mut end = budget;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &value[..end], TRUNCATION_MARKER)
}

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
    AnswerDelta {
        delta: String,
    },
    ToolPermissionDenied {
        tool_name: String,
        reason: String,
    },
    TurnCompleted {
        final_answer: String,
        metrics: MetricsSummary,
    },
    SchedulerRunFinished {
        job_id: String,
        outcome: String,
        tokens: u64,
        error_code: Option<String>,
        next_run_at: i64,
    },
    RoutineRunFinished {
        routine_id: String,
        routine_name: String,
        run_id: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
    },
    SessionCreated {
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    TurnInterrupted,
    TaskStatusChanged {
        task_id: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
    },
    EmergencyStopChanged {
        stopped: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        stopped_at: Option<i64>,
        actor: String,
    },
    ToolApprovalRequested {
        approval_id: String,
        tool_name: String,
        arguments_json: String,
        created_at: i64,
        expires_at: i64,
    },
    ToolApprovalResolved {
        approval_id: String,
        tool_name: String,
        decision: String,
        reason: String,
        actor: String,
        resolved_at: i64,
    },
    BrowserStateChanged {
        agent: String,
        control: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        active_tab_id: Option<String>,
        tabs_count: usize,
        actor: String,
        reason: String,
    },
    BrowserFrame {
        agent: String,
        tab_id: String,
        frame_data: String,
        captured_at: i64,
    },
}

/// Redacts credential patterns from event text, then applies the shared bound.
pub(crate) fn redact_event_text(value: &str) -> String {
    bound_event_text(&tacet_core::redact::redact_secrets(value))
}

impl EventRecord {
    /// Redacts credentials and applies the shared event text bounds to all
    /// free-text fields. Used before socket/SSE publication and persistence.
    pub(crate) fn bound(&mut self) {
        match self {
            Self::ToolStarted {
                tool_name,
                arguments_json,
            } => {
                *tool_name = redact_event_text(tool_name);
                *arguments_json = redact_event_text(arguments_json);
            }
            Self::ToolCompleted { tool_name, .. } => {
                *tool_name = redact_event_text(tool_name);
            }
            Self::ToolPermissionDenied { tool_name, reason } => {
                *tool_name = redact_event_text(tool_name);
                *reason = redact_event_text(reason);
            }
            Self::TurnCompleted { final_answer, .. } => {
                *final_answer = redact_event_text(final_answer);
            }
            Self::AnswerDelta { delta } => {
                *delta = redact_event_text(delta);
            }
            Self::SchedulerRunFinished {
                job_id,
                outcome,
                error_code,
                ..
            } => {
                *job_id = redact_event_text(job_id);
                *outcome = redact_event_text(outcome);
                if let Some(code) = error_code {
                    *code = redact_event_text(code);
                }
            }
            Self::RoutineRunFinished {
                routine_id,
                routine_name,
                run_id,
                status,
                error_code,
            } => {
                *routine_id = redact_event_text(routine_id);
                *routine_name = redact_event_text(routine_name);
                *run_id = redact_event_text(run_id);
                *status = redact_event_text(status);
                if let Some(code) = error_code {
                    *code = redact_event_text(code);
                }
            }
            Self::SessionCreated { title } => {
                if let Some(title) = title {
                    *title = redact_event_text(title);
                }
            }
            Self::TaskStatusChanged {
                task_id,
                status,
                error_code,
            } => {
                *task_id = redact_event_text(task_id);
                *status = redact_event_text(status);
                if let Some(code) = error_code {
                    *code = redact_event_text(code);
                }
            }
            Self::EmergencyStopChanged { actor, .. } => {
                *actor = redact_event_text(actor);
            }
            Self::ToolApprovalRequested {
                approval_id,
                tool_name,
                arguments_json,
                ..
            } => {
                *approval_id = redact_event_text(approval_id);
                *tool_name = redact_event_text(tool_name);
                *arguments_json = redact_event_text(arguments_json);
            }
            Self::ToolApprovalResolved {
                approval_id,
                tool_name,
                decision,
                reason,
                actor,
                ..
            } => {
                *approval_id = redact_event_text(approval_id);
                *tool_name = redact_event_text(tool_name);
                *decision = redact_event_text(decision);
                *reason = redact_event_text(reason);
                *actor = redact_event_text(actor);
            }
            Self::BrowserStateChanged {
                agent,
                control,
                active_tab_id,
                actor,
                reason,
                ..
            } => {
                *agent = redact_event_text(agent);
                *control = redact_event_text(control);
                if let Some(tab_id) = active_tab_id {
                    *tab_id = redact_event_text(tab_id);
                }
                *actor = redact_event_text(actor);
                *reason = redact_event_text(reason);
            }
            Self::BrowserFrame {
                agent,
                tab_id,
                frame_data,
                ..
            } => {
                *agent = redact_event_text(agent);
                *tab_id = redact_event_text(tab_id);
                *frame_data = redact_event_text(frame_data);
            }
            Self::TurnStarted
            | Self::ScratchpadPurged { .. }
            | Self::HistoryCompacted { .. }
            | Self::ToolBudgetExhausted { .. }
            | Self::TurnInterrupted => {}
        }
    }
}

impl From<EngineEvent> for EventRecord {
    fn from(event: EngineEvent) -> Self {
        let mut record = match event {
            EngineEvent::TurnStarted { .. } => Self::TurnStarted,
            EngineEvent::ToolStarted {
                tool_name,
                arguments_json,
            } => Self::ToolStarted {
                tool_name,
                arguments_json,
            },
            EngineEvent::ToolPermissionDenied { tool_name, reason } => {
                Self::ToolPermissionDenied { tool_name, reason }
            }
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
            EngineEvent::AnswerDelta { delta } => Self::AnswerDelta { delta },
            EngineEvent::TurnCancelled => Self::TurnInterrupted,
            EngineEvent::TurnCompleted {
                final_answer,
                metrics,
            } => Self::TurnCompleted {
                final_answer,
                metrics: MetricsSummary::from(&metrics),
            },
        };
        record.bound();
        record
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
    /// Optional agent attribution used by per-agent team stop controls.
    #[serde(default)]
    pub agent: Option<String>,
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
