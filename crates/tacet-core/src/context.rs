//! Deterministic token-budgeted working context.
//!
//! Token counts here are a local approximation: four characters per token, with
//! partial tokens rounded up. No network call, tokenizer download or LLM request
//! is involved, so the estimate is stable across platforms and tests. A total
//! prompt budget is split into shares reserved for the system prompt, the
//! compacted `SessionHistory`, the current-turn working context and headroom for
//! the final answer.

/// Characters per token used by the local deterministic estimator (~4 chars/token).
pub const CHARS_PER_TOKEN: usize = 4;
/// Default total context budget (tokens, deterministic local estimate).
pub const DEFAULT_CONTEXT_TOKEN_BUDGET: usize = 8_192;
/// Share of the total budget reserved for the system prompt.
pub const SYSTEM_SHARE_PERCENT: usize = 10;
/// Share of the total budget reserved for the compacted `SessionHistory`.
pub const HISTORY_SHARE_PERCENT: usize = 45;
/// Share of the total budget reserved for the current-turn working context.
pub const WORKING_SHARE_PERCENT: usize = 35;
/// Share of the total budget reserved as headroom for the answer.
pub const ANSWER_HEADROOM_PERCENT: usize = 10;

/// Approximates tokens from a character count (`chars / 4`, rounded up).
pub fn estimate_chars_tokens(chars: usize) -> usize {
    chars.div_ceil(CHARS_PER_TOKEN)
}

/// Approximates tokens for a string using the local deterministic estimator.
pub fn estimate_tokens(text: &str) -> usize {
    estimate_chars_tokens(text.chars().count())
}

/// Converts a token allowance into a character allowance for result previews.
pub fn tokens_to_chars(tokens: usize) -> usize {
    tokens.saturating_mul(CHARS_PER_TOKEN)
}

/// Shares of one total context budget for a given system-prompt size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBudget {
    /// Configured total budget for input shares plus answer headroom.
    pub total_tokens: usize,
    /// Tokens reserved for the system prompt (or its actual size when larger).
    pub system_tokens: usize,
    /// Tokens reserved for the compacted permanent history.
    pub history_tokens: usize,
    /// Tokens reserved for the current-turn working context (user input included).
    pub working_tokens: usize,
    /// Tokens kept free for the model answer.
    pub answer_headroom_tokens: usize,
}

impl ContextBudget {
    /// Splits `total_tokens` around the configured percentages. When the system
    /// prompt is larger than its reserved share, its real size is honoured first
    /// and the history/working shares are split proportionally from what remains
    /// before answer headroom, so the rendered estimate still fits the total.
    pub fn new(total_tokens: usize, system_prompt_tokens: usize) -> Self {
        let total_tokens = total_tokens.max(1);
        let answer_headroom_tokens = total_tokens * ANSWER_HEADROOM_PERCENT / 100;
        let input_cap = total_tokens.saturating_sub(answer_headroom_tokens);
        let reserved_system = total_tokens * SYSTEM_SHARE_PERCENT / 100;
        let (system_tokens, history_tokens, working_tokens) =
            if system_prompt_tokens <= reserved_system {
                (
                    reserved_system,
                    total_tokens * HISTORY_SHARE_PERCENT / 100,
                    total_tokens * WORKING_SHARE_PERCENT / 100,
                )
            } else {
                let actual_system = system_prompt_tokens.min(input_cap);
                let remaining = input_cap.saturating_sub(actual_system);
                let share_denominator = HISTORY_SHARE_PERCENT + WORKING_SHARE_PERCENT;
                (
                    actual_system,
                    remaining * HISTORY_SHARE_PERCENT / share_denominator,
                    remaining * WORKING_SHARE_PERCENT / share_denominator,
                )
            };
        Self {
            total_tokens,
            system_tokens,
            history_tokens,
            working_tokens,
            answer_headroom_tokens,
        }
    }

    /// Character cap for the compacted permanent history at this budget.
    pub fn history_max_chars(&self) -> usize {
        tokens_to_chars(self.history_tokens)
    }

    /// Character allowance for the current-turn working context at this budget.
    pub fn working_max_chars(&self) -> usize {
        tokens_to_chars(self.working_tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_budget_splits_into_four_shares() {
        let budget = ContextBudget::new(DEFAULT_CONTEXT_TOKEN_BUDGET, 5);
        assert_eq!(budget.total_tokens, 8_192);
        assert_eq!(budget.system_tokens, 819);
        assert_eq!(budget.history_tokens, 3_686);
        assert_eq!(budget.working_tokens, 2_867);
        assert_eq!(budget.answer_headroom_tokens, 819);
        assert!(
            budget.system_tokens
                + budget.history_tokens
                + budget.working_tokens
                + budget.answer_headroom_tokens
                <= budget.total_tokens
        );
    }

    #[test]
    fn oversized_system_prompt_is_honoured_before_history_and_working_shares() {
        let budget = ContextBudget::new(1_000, 400);
        assert_eq!(budget.answer_headroom_tokens, 100);
        assert_eq!(budget.system_tokens, 400);
        assert!(
            budget.system_tokens
                + budget.history_tokens
                + budget.working_tokens
                + budget.answer_headroom_tokens
                <= budget.total_tokens
        );
        assert!(budget.working_tokens > 0);
        assert!(budget.history_tokens > budget.working_tokens);
    }

    #[test]
    fn estimator_rounds_partial_tokens_up() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("a"), 1);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
    }
}
