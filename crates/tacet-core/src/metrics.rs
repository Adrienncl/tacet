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

    /// Tokens de prompt non servis depuis le KV-cache.
    pub fn uncached_prompt_tokens(&self) -> u32 {
        self.prompt_tokens.saturating_sub(self.cached_tokens)
    }

    /// Taux de cache hit du prompt dans `[0.0, 1.0]`.
    pub fn cache_hit_rate(&self) -> f64 {
        if self.prompt_tokens == 0 {
            0.0
        } else {
            (self.cached_tokens.min(self.prompt_tokens) as f64) / (self.prompt_tokens as f64)
        }
    }

    /// Tokens de prompt équivalents facturés en tenant compte de la remise cache
    /// (ex. `cache_discount = 0.1` pour une remise 10x sur les tokens cachés).
    pub fn effective_prompt_tokens(&self, cache_discount: f64) -> f64 {
        let discount = cache_discount.clamp(0.0, 1.0);
        let cached = self.cached_tokens.min(self.prompt_tokens) as f64;
        let uncached = self.uncached_prompt_tokens() as f64;
        uncached + cached * discount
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
