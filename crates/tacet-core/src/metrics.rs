//! Télémétrie précise de chaque tâche (Règle d'Or #3).

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TurnMetrics {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub cached_tokens: u32,
    pub tool_calls_count: u32,
    pub raw_tool_chars: usize,
    pub sent_tool_chars: usize,
    pub tool_rust_ms: u64,
    pub llm_ms: u64,
}

impl TurnMetrics {
    pub fn total_tokens(&self) -> u32 {
        self.prompt_tokens + self.completion_tokens
    }

    /// Nombre de caractères bruts bloqués par Rust avant d'atteindre le prompt LLM.
    pub fn saved_tool_chars(&self) -> usize {
        self.raw_tool_chars.saturating_sub(self.sent_tool_chars)
    }

    /// Estimation conservatrice des tokens économisés (~4 caractères par token).
    pub fn estimated_tokens_saved(&self) -> usize {
        self.saved_tool_chars() / 4
    }
}
