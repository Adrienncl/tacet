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

/// Async contract for any LLM provider (OpenCode Go, Ollama, test mock...).
pub trait LlmProvider: Send + Sync {
    fn complete<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>>;
}
