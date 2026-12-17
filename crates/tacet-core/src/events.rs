//! Events emitted by the engine (Golden Rule #4).
//! Consumed today by the CLI, tomorrow by the 24/7 daemon and Tauri.

use crate::memory::VaultId;
use crate::metrics::TurnMetrics;

#[derive(Debug, Clone)]
pub enum EngineEvent {
    TurnStarted {
        user_input: String,
    },
    ToolStarted {
        tool_name: String,
        arguments_json: String,
    },
    ToolPermissionDenied {
        tool_name: String,
        reason: String,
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
    /// Between two turns, `SessionHistory` exceeded its budget: the oldest
    /// original messages were replaced by one deterministic assistant summary.
    HistoryCompacted {
        /// Original messages folded into the summary by this pass.
        removed: usize,
        kept: usize,
    },
    /// Tool-call budget exhausted: the turn closes with a tool-less synthesis.
    ToolBudgetExhausted {
        calls_used: usize,
    },
    /// Incremental text chunk streamed from the LLM for the current answer.
    AnswerDelta {
        delta: String,
    },
    TurnCompleted {
        final_answer: String,
        metrics: TurnMetrics,
    },
    /// The turn was stopped cooperatively before producing a final answer;
    /// no user/assistant pair was written to `SessionHistory`.
    TurnCancelled,
}
