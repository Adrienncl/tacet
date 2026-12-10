//! OpenAI-compatible HTTP client (OpenCode Go, OpenRouter, Ollama, Grok...).

use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall};
use crate::memory::{ConversationRole, ScratchpadEntry, SessionHistory, TurnScratchpad};
use crate::tool::ToolSpec;

#[derive(Debug, Clone)]
pub struct OpenAiCompatibleClient {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    session_id: String,
    temperature: Option<f32>,
}

impl OpenAiCompatibleClient {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let session_id = format!("tacet-{}-{nanos}", std::process::id());
        Self {
            http: reqwest::Client::new(),
            base_url,
            api_key: api_key.into(),
            model: model.into(),
            session_id,
            temperature: None,
        }
    }

    pub fn with_temperature(mut self, temperature: Option<f32>) -> Self {
        self.temperature = temperature;
        self
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// Queries `GET /models` to list the models actually available for the API key.
    pub async fn list_models(&self) -> Result<Vec<String>, String> {
        let url = format!("{}/models", self.base_url);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(&self.api_key)
            .send()
            .await
            .map_err(|e| format!("Erreur réseau GET {url}: {e}"))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Erreur lecture réponse /models: {e}"))?;

        if !status.is_success() {
            return Err(format!("API {status}: {body}"));
        }

        let parsed: ModelsResponse =
            serde_json::from_str(&body).map_err(|e| format!("JSON /models invalide: {e}"))?;
        let mut ids: Vec<String> = parsed.data.into_iter().map(|m| m.id).collect();
        ids.sort();
        Ok(ids)
    }

    /// Builds the `messages` array from:
    /// 1) `SessionHistory` (clean, no tools)
    /// 2) `current_user_input`
    /// 3) `TurnScratchpad` (only the tools of the active turn)
    fn build_messages(
        history: &SessionHistory,
        current_user_input: &str,
        scratchpad: &TurnScratchpad,
        nudge: Option<&str>,
    ) -> Vec<Value> {
        let mut messages = Vec::new();

        for msg in history.messages() {
            let role = match msg.role {
                ConversationRole::System => "system",
                ConversationRole::User => "user",
                ConversationRole::Assistant => "assistant",
            };
            messages.push(json!({
                "role": role,
                "content": msg.content,
            }));
        }

        messages.push(json!({
            "role": "user",
            "content": current_user_input,
        }));

        // Groups consecutive ToolRequests into a single assistant `tool_calls` message
        let entries = scratchpad.entries();
        let mut i = 0;
        while i < entries.len() {
            match &entries[i] {
                ScratchpadEntry::ToolRequest { .. } => {
                    let mut tool_calls = Vec::new();
                    while i < entries.len() {
                        if let ScratchpadEntry::ToolRequest {
                            call_id,
                            tool_name,
                            arguments_json,
                        } = &entries[i]
                        {
                            tool_calls.push(json!({
                                "id": call_id,
                                "type": "function",
                                "function": {
                                    "name": tool_name,
                                    "arguments": arguments_json,
                                }
                            }));
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    messages.push(json!({
                        "role": "assistant",
                        "content": Value::Null,
                        "tool_calls": tool_calls,
                    }));
                }
                ScratchpadEntry::BoundedToolResult {
                    call_id,
                    preview_for_llm,
                    ..
                } => {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "content": preview_for_llm,
                    }));
                    i += 1;
                }
            }
        }

        // The forced-synthesis retry instruction is appended last, after the tool
        // results, and only for that single request. It is never persisted.
        if let Some(nudge) = nudge {
            messages.push(json!({
                "role": "user",
                "content": nudge,
            }));
        }

        messages
    }

    fn build_tools(tools: &[ToolSpec]) -> Vec<Value> {
        tools
            .iter()
            .map(|spec| {
                let params: Value = serde_json::from_str(spec.parameters_json_schema)
                    .unwrap_or_else(|_| {
                        json!({
                            "type": "object",
                            "properties": {}
                        })
                    });
                json!({
                    "type": "function",
                    "function": {
                        "name": spec.name,
                        "description": spec.short_description,
                        "parameters": params,
                    }
                })
            })
            .collect()
    }
    /// Sends a raw OpenAI messages array directly (used internally by `complete`
    /// and by the `raw` baseline harness of `tacet eval` for A/B comparison).
    pub async fn complete_raw_messages(
        &self,
        messages: &[Value],
        tools: &[ToolSpec],
    ) -> Result<LlmResponse, String> {
        let url = format!("{}/chat/completions", self.base_url);

        let mut payload = json!({
            "model": self.model,
            "messages": messages,
        });
        if let Some(temp) = self.temperature {
            payload["temperature"] = json!(temp);
        }

        if !tools.is_empty() {
            payload["tools"] = Value::Array(Self::build_tools(tools));
            payload["tool_choice"] = json!("auto");
        }

        let mut req = self
            .http
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&payload);
        if self.base_url.contains("opencode.ai") {
            req = req.header("x-opencode-session", &self.session_id);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| format!("Erreur réseau POST {url}: {e}"))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("Erreur lecture réponse LLM: {e}"))?;

        if !status.is_success() {
            return Err(format!("API LLM {status}: {body}"));
        }

        let parsed: ChatCompletionResponse = serde_json::from_str(&body)
            .map_err(|e| format!("Réponse JSON LLM invalide: {e}\nBrut: {body}"))?;

        let usage = parsed
            .usage
            .map(|u| {
                let cached_tokens = u
                    .prompt_tokens_details
                    .and_then(|d| d.cached_tokens)
                    .or(u.prompt_cache_hit_tokens)
                    .unwrap_or(0);
                TokenUsage {
                    prompt_tokens: u.prompt_tokens.unwrap_or(0),
                    completion_tokens: u.completion_tokens.unwrap_or(0),
                    cached_tokens,
                }
            })
            .unwrap_or_default();

        let message = parsed
            .choices
            .into_iter()
            .next()
            .map(|c| c.message)
            .ok_or_else(|| "Réponse LLM vide (0 choice)".to_string())?;

        if let Some(calls) = message.tool_calls {
            if !calls.is_empty() {
                let mapped = calls
                    .into_iter()
                    .map(|c| ToolCall {
                        id: c.id,
                        name: c.function.name,
                        arguments_json: c.function.arguments,
                    })
                    .collect();
                return Ok(LlmResponse {
                    output: LlmTurnOutput::ToolCalls(mapped),
                    usage,
                });
            }
        }

        let answer = message.content.unwrap_or_default();
        Ok(LlmResponse {
            output: LlmTurnOutput::FinalAnswer(answer),
            usage,
        })
    }
}

impl LlmProvider for OpenAiCompatibleClient {
    fn complete<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        Box::pin(async move {
            let messages = Self::build_messages(history, current_user_input, scratchpad, nudge);
            self.complete_raw_messages(&messages, tools).await
        })
    }
}

#[derive(Deserialize)]
struct ModelsResponse {
    data: Vec<ModelItem>,
}

#[derive(Deserialize)]
struct ModelItem {
    id: String,
}

#[derive(Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<Choice>,
    usage: Option<ApiUsage>,
}

#[derive(Deserialize)]
struct Choice {
    message: ApiMessage,
}

#[derive(Deserialize)]
struct ApiMessage {
    content: Option<String>,
    tool_calls: Option<Vec<ApiToolCall>>,
}

#[derive(Deserialize)]
struct ApiToolCall {
    id: String,
    function: ApiFunctionCall,
}

#[derive(Deserialize)]
struct ApiFunctionCall {
    name: String,
    arguments: String,
}

#[derive(Deserialize)]
struct ApiUsage {
    prompt_tokens: Option<u32>,
    completion_tokens: Option<u32>,
    prompt_tokens_details: Option<ApiPromptTokensDetails>,
    prompt_cache_hit_tokens: Option<u32>,
}

#[derive(Deserialize)]
struct ApiPromptTokensDetails {
    cached_tokens: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::ApiUsage;
    use super::OpenAiCompatibleClient;
    use crate::memory::{SessionHistory, TurnScratchpad};

    /// The provider caches on an exact prefix match: any rewrite of an already-sent message
    /// repays the whole suffix at full price. This test pins the append-only property of the
    /// prompt between two steps of the same turn (it is what the old per-step folding broke).
    #[test]
    fn messages_stay_append_only_between_steps() {
        let history = SessionHistory::with_system_prompt("You are Tacet.");
        let user_input = "Find MAX_BACKOFF_MS.";

        let mut scratchpad = TurnScratchpad::new();
        scratchpad.record_request("c1", "search_text", r#"{"pattern":"MAX_BACKOFF_MS"}"#);
        scratchpad.record_result("c1", "search_text", "config.rs:12: MAX_BACKOFF_MS", None);
        let step_one =
            OpenAiCompatibleClient::build_messages(&history, user_input, &scratchpad, None);

        scratchpad.record_request("c2", "read_file", r#"{"path":"config.rs","start_line":8}"#);
        scratchpad.record_result("c2", "read_file", "const MAX_BACKOFF_MS: u64 = 300;", None);
        let step_two =
            OpenAiCompatibleClient::build_messages(&history, user_input, &scratchpad, None);

        assert!(
            step_two.len() > step_one.len(),
            "a step appends the new tool exchange after the previous one"
        );
        assert_eq!(
            &step_two[..step_one.len()],
            &step_one[..],
            "the prompt prefix must not change between steps: rewriting an earlier message \
             invalidates the provider cache and repays everything after it"
        );
    }

    #[test]
    fn parses_cached_tokens_from_openai_and_deepseek_shapes() {
        let openai_json = r#"{"prompt_tokens":200,"completion_tokens":30,"prompt_tokens_details":{"cached_tokens":128}}"#;
        let u1: ApiUsage = serde_json::from_str(openai_json).unwrap();
        let cached1 = u1
            .prompt_tokens_details
            .and_then(|d| d.cached_tokens)
            .or(u1.prompt_cache_hit_tokens)
            .unwrap_or(0);
        assert_eq!(cached1, 128);

        let deepseek_json =
            r#"{"prompt_tokens":200,"completion_tokens":30,"prompt_cache_hit_tokens":64}"#;
        let u2: ApiUsage = serde_json::from_str(deepseek_json).unwrap();
        let cached2 = u2
            .prompt_tokens_details
            .and_then(|d| d.cached_tokens)
            .or(u2.prompt_cache_hit_tokens)
            .unwrap_or(0);
        assert_eq!(cached2, 64);
    }
}
