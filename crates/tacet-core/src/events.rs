//! Événements émis par le moteur (Règle d'Or #4).
//! Consommés aujourd'hui par le CLI, demain par le daemon 24/7 et Tauri.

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
    /// Budget d'appels d'outils épuisé : le tour se clôt par une synthèse sans outil.
    ToolBudgetExhausted {
        calls_used: usize,
    },
    TurnCompleted {
        final_answer: String,
        metrics: TurnMetrics,
    },
}
