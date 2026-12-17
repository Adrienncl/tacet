//! Types and trait for exchanging with an LLM provider (OpenAI / OpenCode Go compatible).

use std::future::Future;
use std::pin::Pin;

use crate::memory::{SessionHistory, TurnScratchpad};
use crate::tool::ToolSpec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TokenUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub cached_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmTurnOutput {
    /// The LLM finished reasoning and answers the user.
    FinalAnswer(String),
    /// The LLM asks the Rust harness to run one or more tools.
    ToolCalls(Vec<ToolCall>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmResponse {
    pub output: LlmTurnOutput,
    pub usage: TokenUsage,
}

/// Markers left in the message `content` when a provider serialises its tool-call
/// template as plain text instead of filling the structured `tool_calls` field.
///
/// Kept deliberately narrow: a legitimate answer may discuss the `tool_calls`
/// field, an `invoke` helper or show code, so only the exact special-token
/// delimiters and call-site tag forms are matched.
const TOOL_CALL_MARKUP_MARKERS: &[&str] = &[
    "\u{FF5C}DSML\u{FF5C}", // DeepSeek special-token delimiter (fullwidth bars)
    "|DSML|",               // ASCII spelling of the same delimiter
    "invoke name=\"",
    "invoke name='",
    "<function_call",
    "<|tool_call",
];

/// Returns true when a `FinalAnswer` is in fact raw tool-call markup.
///
/// Some providers emit their tool-call template into the message content,
/// typically when the tools were withdrawn for a forced synthesis. Accepting it
/// would close the turn with a non-answer and write that string into
/// `SessionHistory`, so the engine rejects it at the synthesis boundary.
pub fn contains_tool_call_markup(text: &str) -> bool {
    TOOL_CALL_MARKUP_MARKERS
        .iter()
        .any(|marker| text.contains(marker))
}

/// Async contract for any LLM provider (OpenCode Go, Ollama, test mock...).
pub trait LlmProvider: Send + Sync {
    fn complete<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        // One-off plain-text instruction appended after the scratchpad for a
        // forced-synthesis retry. Never written to `SessionHistory`.
        nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>>;

    /// Streaming variant of `complete`; defaults to `complete` without streaming.
    fn complete_streaming<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
        _on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        self.complete(history, current_user_input, scratchpad, tools, nudge)
    }
}

impl<P: LlmProvider + ?Sized> LlmProvider for std::sync::Arc<P> {
    fn complete<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        (**self).complete(history, current_user_input, scratchpad, tools, nudge)
    }

    fn complete_streaming<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
        on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        (**self).complete_streaming(
            history,
            current_user_input,
            scratchpad,
            tools,
            nudge,
            on_delta,
        )
    }
}
