//! Structures et trait d'échange avec un fournisseur LLM (compatible OpenAI / OpenCode Go).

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
    /// Le LLM a terminé sa réflexion et répond à l'utilisateur.
    FinalAnswer(String),
    /// Le LLM demande au harnais Rust d'exécuter un ou plusieurs outils.
    ToolCalls(Vec<ToolCall>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmResponse {
    pub output: LlmTurnOutput,
    pub usage: TokenUsage,
}

/// Contrat asynchrone pour tout fournisseur LLM (OpenCode Go, Ollama, Mock de test...).
pub trait LlmProvider: Send + Sync {
    fn complete<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>>;
}
