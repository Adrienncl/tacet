//! Exact telemetry for every task (Golden Rule #3).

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
    /// History compaction passes performed between turns.
    pub history_compactions: u32,
    /// Prompt characters removed from `SessionHistory` by those passes.
    pub history_compacted_chars: usize,
    /// Total context token budget configured for this turn (local estimate).
    pub context_token_budget: usize,
    /// Peak estimated tokens used by the current-turn working context on any
    /// prompt of this turn (user input, tool requests and model-facing results
    /// or references). `0` for the raw eval baseline.
    pub peak_working_context_tokens: usize,
    /// Tool observations replaced by a short reference to an earlier
    /// observation of the same content in this turn.
    pub observation_hits: u32,
    /// Successful tool observations recorded (content served) this turn.
    pub observation_misses: u32,
}

impl TurnMetrics {
    pub fn total_tokens(&self) -> u32 {
        self.prompt_tokens + self.completion_tokens
    }

    /// Prompt tokens not served from the KV-cache.
    pub fn uncached_prompt_tokens(&self) -> u32 {
        self.prompt_tokens.saturating_sub(self.cached_tokens)
    }

    /// Prompt cache hit rate in `[0.0, 1.0]`.
    pub fn cache_hit_rate(&self) -> f64 {
        if self.prompt_tokens == 0 {
            0.0
        } else {
            (self.cached_tokens.min(self.prompt_tokens) as f64) / (self.prompt_tokens as f64)
        }
    }

    /// Equivalent billed prompt tokens, accounting for the cache discount
    /// (e.g. `cache_discount = 0.1` for a 10x discount on cached tokens).
    pub fn effective_prompt_tokens(&self, cache_discount: f64) -> f64 {
        let discount = cache_discount.clamp(0.0, 1.0);
        let cached = self.cached_tokens.min(self.prompt_tokens) as f64;
        let uncached = self.uncached_prompt_tokens() as f64;
        uncached + cached * discount
    }

    /// Number of raw characters blocked by Rust before reaching the LLM prompt.
    pub fn saved_tool_chars(&self) -> usize {
        self.raw_tool_chars.saturating_sub(self.sent_tool_chars)
    }

    /// Conservative estimate of saved tokens (~4 characters per token).
    pub fn estimated_tokens_saved(&self) -> usize {
        self.saved_tool_chars() / 4
    }

    /// Conservative estimate of prompt tokens saved by history compaction
    /// (~4 characters per token).
    pub fn estimated_history_tokens_saved(&self) -> usize {
        self.history_compacted_chars / 4
    }
}
