//! OpenAI-compatible HTTP client (OpenCode Go, OpenRouter, Ollama, Grok...).

use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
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

        // Groups consecutive visible ToolRequests into a single assistant
        // `tool_calls` message. Pairs omitted to respect the token budget are
        // skipped on both sides so every tool result still answers a call.
        let entries = scratchpad.entries();
        let mut i = 0;
        while i < entries.len() {
            match &entries[i] {
                ScratchpadEntry::ToolRequest {
                    model_hidden: false,
                    ..
                } => {
                    let mut tool_calls = Vec::new();
                    while i < entries.len() {
                        match &entries[i] {
                            ScratchpadEntry::ToolRequest {
                                call_id,
                                tool_name,
                                arguments_json,
                                model_arguments_json,
                                model_hidden: false,
                            } => {
                                // Executed write-like calls replay a compact
                                // valid JSON summary to the model; the full
                                // arguments stay archived.
                                let arguments =
                                    model_arguments_json.as_deref().unwrap_or(arguments_json);
                                tool_calls.push(json!({
                                    "id": call_id,
                                    "type": "function",
                                    "function": {
                                        "name": tool_name,
                                        "arguments": arguments,
                                    }
                                }));
                                i += 1;
                            }
                            ScratchpadEntry::ToolRequest {
                                model_hidden: true, ..
                            } => i += 1,
                            _ => break,
                        }
                    }
                    if !tool_calls.is_empty() {
                        messages.push(json!({
                            "role": "assistant",
                            "content": Value::Null,
                            "tool_calls": tool_calls,
                        }));
                    }
                }
                ScratchpadEntry::ToolRequest { .. } => i += 1,
                ScratchpadEntry::BoundedToolResult {
                    call_id,
                    preview_for_llm,
                    model_reference,
                    model_hidden,
                    ..
                } => {
                    if !*model_hidden {
                        // Collapsed results keep the same tool_call_id pairing
                        // and only send the compact reference; the full preview
                        // stays archived and retrievable through read_vault.
                        let content = model_reference.as_deref().unwrap_or(preview_for_llm);
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": content,
                        }));
                    }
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
            .map(ApiUsage::into_token_usage)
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

    /// Streams an OpenAI SSE chat completion, forwarding text deltas to `on_delta`.
    async fn complete_raw_messages_streaming(
        &self,
        messages: &[Value],
        tools: &[ToolSpec],
        mut on_delta: Option<&mut (dyn FnMut(&str) + Send)>,
    ) -> Result<LlmResponse, String> {
        let url = format!("{}/chat/completions", self.base_url);
        let mut payload = json!({
            "model": self.model, "messages": messages,
            "stream": true, "stream_options": { "include_usage": true },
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
        if !status.is_success() {
            let body = resp
                .text()
                .await
                .map_err(|e| format!("Erreur lecture réponse LLM: {e}"))?;
            return Err(format!("API LLM {status}: {body}"));
        }
        let (mut stream, mut buf, mut acc) = (
            resp.bytes_stream(),
            Vec::new(),
            SseStreamAccumulator::default(),
        );
        while let Some(chunk) = stream.next().await {
            buf.extend_from_slice(&chunk.map_err(|e| format!("Erreur lecture flux SSE LLM: {e}"))?);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                if acc.feed_line(&String::from_utf8_lossy(&line), &mut on_delta)? {
                    return acc.into_response();
                }
            }
        }
        if !buf.is_empty() {
            acc.feed_line(&String::from_utf8_lossy(&buf), &mut on_delta)?;
        }
        acc.into_response()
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

    fn complete_streaming<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
        on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        Box::pin(async move {
            let messages = Self::build_messages(history, current_user_input, scratchpad, nudge);
            self.complete_raw_messages_streaming(&messages, tools, on_delta)
                .await
        })
    }
}

/// Incremental parser and accumulator for OpenAI-compatible SSE `data:` lines.
#[derive(Default)]
struct SseStreamAccumulator {
    content: String,
    tool_calls: Vec<ToolCall>,
    usage: TokenUsage,
    saw_choice: bool,
}

impl SseStreamAccumulator {
    fn feed_line(
        &mut self,
        raw_line: &str,
        on_delta: &mut Option<&mut (dyn FnMut(&str) + Send)>,
    ) -> Result<bool, String> {
        let Some(data) = raw_line.trim().strip_prefix("data:").map(str::trim) else {
            return Ok(false);
        };
        if data.is_empty() || data == "[DONE]" {
            return Ok(data == "[DONE]");
        }
        let chunk: Value = serde_json::from_str(data)
            .map_err(|e| format!("Chunk SSE LLM invalide: {e}\nBrut: {data}"))?;
        if let Some(u) = chunk
            .get("usage")
            .and_then(|v| serde_json::from_value::<ApiUsage>(v.clone()).ok())
        {
            self.usage = u.into_token_usage();
        }

        if let Some(delta) = chunk.pointer("/choices/0/delta") {
            self.saw_choice = true;
            if let Some(tc_deltas) = delta.get("tool_calls").and_then(Value::as_array) {
                for tc in tc_deltas {
                    let idx = tc
                        .get("index")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(self.tool_calls.len());
                    if idx >= self.tool_calls.len() {
                        self.tool_calls.resize_with(idx + 1, || ToolCall {
                            id: String::new(),
                            name: String::new(),
                            arguments_json: String::new(),
                        });
                    }
                    let slot = &mut self.tool_calls[idx];
                    if let Some(s) = tc.get("id").and_then(Value::as_str) {
                        slot.id.push_str(s);
                    }
                    if let Some(s) = tc.pointer("/function/name").and_then(Value::as_str) {
                        slot.name.push_str(s);
                    }
                    if let Some(s) = tc.pointer("/function/arguments").and_then(Value::as_str) {
                        slot.arguments_json.push_str(s);
                    }
                }
            }
            if let Some(text) = delta
                .get("content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.content.push_str(text);
                if self.tool_calls.is_empty() {
                    if let Some(cb) = on_delta.as_deref_mut() {
                        cb(text);
                    }
                }
            }
        }
        Ok(false)
    }

    fn into_response(self) -> Result<LlmResponse, String> {
        if !self.saw_choice && self.content.is_empty() {
            return Err("Réponse LLM vide (0 choice)".into());
        }
        let output = if !self.tool_calls.is_empty() {
            LlmTurnOutput::ToolCalls(self.tool_calls)
        } else {
            LlmTurnOutput::FinalAnswer(self.content)
        };
        Ok(LlmResponse {
            output,
            usage: self.usage,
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

impl ApiUsage {
    fn into_token_usage(self) -> TokenUsage {
        let cached_tokens = self
            .prompt_tokens_details
            .and_then(|d| d.cached_tokens)
            .or(self.prompt_cache_hit_tokens)
            .unwrap_or(0);
        TokenUsage {
            prompt_tokens: self.prompt_tokens.unwrap_or(0),
            completion_tokens: self.completion_tokens.unwrap_or(0),
            cached_tokens,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ApiUsage;
    use super::OpenAiCompatibleClient;
    use crate::memory::{SessionHistory, TurnScratchpad};

    /// The working context now intentionally rewrites a consumed result into a
    /// compact reference on a later step. The assistant `tool_calls` / tool
    /// pairing and the matching `tool_call_id` must stay valid, and only the
    /// reference is sent for collapsed results while the latest result stays full.
    #[test]
    fn collapsed_results_render_as_short_tool_messages_with_matching_call_ids() {
        let history = SessionHistory::with_system_prompt("You are Tacet.");
        let user_input = "Find MAX_BACKOFF_MS.";

        let mut scratchpad = TurnScratchpad::new();
        scratchpad.record_request("c1", "read_file", r#"{"path":"a.rs"}"#);
        scratchpad.record_result(
            "c1",
            "read_file",
            "FULL_FIRST_RESULT_CONTENT",
            Some(crate::memory::VaultId(1)),
        );
        scratchpad.record_request("c2", "search_text", r#"{"pattern":"MAX_BACKOFF_MS"}"#);
        scratchpad.record_result("c2", "search_text", "config.rs:12: MAX_BACKOFF_MS", None);

        // Step 1: both results are still full for their consuming step.
        let step_one =
            OpenAiCompatibleClient::build_messages(&history, user_input, &scratchpad, None);
        let step_one_tools: Vec<_> = step_one
            .iter()
            .filter(|message| message["role"] == "tool")
            .collect();
        assert_eq!(step_one_tools.len(), 2);
        assert_eq!(step_one_tools[0]["tool_call_id"], "c1");
        assert_eq!(step_one_tools[0]["content"], "FULL_FIRST_RESULT_CONTENT");

        // Step 2: the consumed first result collapses to a compact reference while
        // keeping its tool_call_id; the latest result remains full.
        let mut vault = crate::memory::OutputVault::new();
        scratchpad.collapse_older_results(1, &mut vault);
        let step_two =
            OpenAiCompatibleClient::build_messages(&history, user_input, &scratchpad, None);
        let step_two_tools: Vec<_> = step_two
            .iter()
            .filter(|message| message["role"] == "tool")
            .collect();
        assert_eq!(step_two_tools.len(), 2);
        assert_eq!(step_two_tools[0]["tool_call_id"], "c1");
        let first_content = step_two_tools[0]["content"].as_str().unwrap();
        assert!(first_content.starts_with("[result ref: read_file c1,"));
        assert!(first_content.chars().count() < 150);
        assert!(!first_content.contains("FULL_FIRST_RESULT_CONTENT"));
        assert_eq!(step_two_tools[1]["tool_call_id"], "c2");
        assert_eq!(step_two_tools[1]["content"], "config.rs:12: MAX_BACKOFF_MS");

        // Assistant tool_calls keep both original call ids and function names.
        let assistant_tool_calls: Vec<_> = step_two
            .iter()
            .filter(|message| message["role"] == "assistant" && message["tool_calls"].is_array())
            .flat_map(|message| message["tool_calls"].as_array().unwrap().clone())
            .collect();
        assert_eq!(assistant_tool_calls.len(), 2);
        assert_eq!(assistant_tool_calls[0]["id"], "c1");
        assert_eq!(assistant_tool_calls[0]["function"]["name"], "read_file");
        assert_eq!(assistant_tool_calls[1]["id"], "c2");
        assert_eq!(assistant_tool_calls[1]["function"]["name"], "search_text");
        // The collapsed message is shorter, so the prompt prefix changed only there.
        assert_ne!(&step_two[..step_one.len()], &step_one[..]);
    }

    #[test]
    fn build_messages_replays_compact_write_summary_with_same_call_id_and_name() {
        let history = SessionHistory::with_system_prompt("You are Tacet.");
        let user_input = "Write the file.";
        let huge_content = format!("WRITE_SECRET_BODY_{}", "z".repeat(20_000));
        let content_len = huge_content.len();
        let full_args =
            serde_json::json!({"path": "src/big.rs", "content": huge_content}).to_string();
        let summary = serde_json::json!({
            "path": "src/big.rs",
            "summary": format!("wrote {content_len} bytes to src/big.rs"),
        })
        .to_string();

        let mut scratchpad = TurnScratchpad::new();
        scratchpad.record_request("call_write", "write_file", full_args.clone());
        assert!(scratchpad.set_model_arguments("call_write", summary.clone()));
        scratchpad.record_result(
            "call_write",
            "write_file",
            "Écrit: src/big.rs (20016 octets, 1 lignes)",
            None,
        );

        let messages =
            OpenAiCompatibleClient::build_messages(&history, user_input, &scratchpad, None);
        let assistant = messages
            .iter()
            .find(|message| message["role"] == "assistant" && message["tool_calls"].is_array())
            .expect("assistant tool_calls message");
        let call = &assistant["tool_calls"][0];
        assert_eq!(call["id"], "call_write");
        assert_eq!(call["function"]["name"], "write_file");
        let rendered_args = call["function"]["arguments"].as_str().unwrap();
        assert!(rendered_args.chars().count() < 256);
        assert!(!rendered_args.contains("WRITE_SECRET_BODY"));
        assert_eq!(rendered_args, summary);
        let parsed: serde_json::Value =
            serde_json::from_str(rendered_args).expect("valid JSON arguments");
        assert_eq!(parsed["path"], "src/big.rs");
        assert!(parsed["summary"]
            .as_str()
            .unwrap()
            .starts_with(&format!("wrote {content_len} bytes")));

        // The archive still carries the complete original arguments.
        let archived = scratchpad.purge_into_archive();
        let archived_json = serde_json::to_string(&archived).unwrap();
        assert!(archived_json.contains("WRITE_SECRET_BODY"));
        assert!(!archived_json.contains("model_arguments_json"));
        // The full original arguments are still in the archive entry itself.
        match &archived.entries[0] {
            crate::memory::ScratchpadEntry::ToolRequest { arguments_json, .. } => {
                assert_eq!(arguments_json, &full_args)
            }
            _ => panic!("expected ToolRequest"),
        }
    }

    #[test]
    fn parses_cached_tokens_from_openai_and_deepseek_shapes() {
        let openai_json = r#"{"prompt_tokens":200,"completion_tokens":30,"prompt_tokens_details":{"cached_tokens":128}}"#;
        let u1 = serde_json::from_str::<ApiUsage>(openai_json)
            .unwrap()
            .into_token_usage();
        assert_eq!(
            (u1.prompt_tokens, u1.completion_tokens, u1.cached_tokens),
            (200, 30, 128)
        );

        let deepseek_json =
            r#"{"prompt_tokens":200,"completion_tokens":30,"prompt_cache_hit_tokens":64}"#;
        let u2 = serde_json::from_str::<ApiUsage>(deepseek_json)
            .unwrap()
            .into_token_usage();
        assert_eq!(
            (u2.prompt_tokens, u2.completion_tokens, u2.cached_tokens),
            (200, 30, 64)
        );

        // OpenAI nested field takes precedence when both shapes are present.
        let both_json = r#"{"prompt_tokens":200,"completion_tokens":30,"prompt_tokens_details":{"cached_tokens":128},"prompt_cache_hit_tokens":64}"#;
        let u3 = serde_json::from_str::<ApiUsage>(both_json)
            .unwrap()
            .into_token_usage();
        assert_eq!(u3.cached_tokens, 128);

        // Providers omitting or nulling `prompt_tokens_details` default to 0.
        for absent_json in [
            r#"{"prompt_tokens":200,"completion_tokens":30}"#,
            r#"{"prompt_tokens":200,"completion_tokens":30,"prompt_tokens_details":null}"#,
            r#"{"prompt_tokens":200,"completion_tokens":30,"prompt_tokens_details":{}}"#,
            r#"{"prompt_tokens":200,"completion_tokens":30,"prompt_tokens_details":{"cached_tokens":null}}"#,
        ] {
            let u = serde_json::from_str::<ApiUsage>(absent_json)
                .unwrap()
                .into_token_usage();
            assert_eq!(
                (u.prompt_tokens, u.completion_tokens, u.cached_tokens),
                (200, 30, 0),
                "unexpected usage for {absent_json}"
            );
        }

        let fallback_with_null_details = r#"{"prompt_tokens":200,"completion_tokens":30,"prompt_tokens_details":null,"prompt_cache_hit_tokens":48}"#;
        let u4 = serde_json::from_str::<ApiUsage>(fallback_with_null_details)
            .unwrap()
            .into_token_usage();
        assert_eq!(u4.cached_tokens, 48);
    }

    fn run_sse(lines: &[&str]) -> (crate::llm::LlmResponse, Vec<String>, bool) {
        let (mut acc, mut streamed, mut done) =
            (super::SseStreamAccumulator::default(), Vec::new(), false);
        for line in lines {
            let mut cb = |d: &str| streamed.push(d.to_string());
            if acc
                .feed_line(line, &mut Some(&mut cb as &mut (dyn FnMut(&str) + Send)))
                .unwrap()
            {
                done = true;
                break;
            }
        }
        (acc.into_response().unwrap(), streamed, done)
    }

    #[test]
    fn sse_accumulator_handles_text_deltas_usage_done_and_tool_calls() {
        let (resp, streamed, done) = run_sse(&[
            r#"data: {"choices":[{"delta":{"role":"assistant","content":"Hello "}}]}"#,
            "",
            r#"data: {"choices":[{"delta":{"content":"world!"}}]}"#,
            r#"data: {"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":6}}}"#,
            "data: [DONE]",
        ]);
        assert!(done);
        assert_eq!(streamed, vec!["Hello ", "world!"]);
        assert_eq!(
            resp.output,
            crate::llm::LlmTurnOutput::FinalAnswer("Hello world!".into())
        );
        assert_eq!(
            (
                resp.usage.prompt_tokens,
                resp.usage.completion_tokens,
                resp.usage.cached_tokens
            ),
            (12, 4, 6)
        );

        let (resp, _, done) = run_sse(&[
            r#"data: {"choices":[{"delta":{"content":"No cache"}}]}"#,
            r#"data: {"choices":[],"usage":{"prompt_tokens":15,"completion_tokens":2}}"#,
            "data: [DONE]",
        ]);
        assert!(done);
        assert_eq!(
            (
                resp.usage.prompt_tokens,
                resp.usage.completion_tokens,
                resp.usage.cached_tokens
            ),
            (15, 2, 0)
        );

        let (resp, streamed, done) = run_sse(&[
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.rs\"}"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"ignored while tool call active"}}]}"#,
            "data: [DONE]",
        ]);
        assert!(done && streamed.is_empty());
        assert_eq!(
            resp.output,
            crate::llm::LlmTurnOutput::ToolCalls(vec![crate::llm::ToolCall {
                id: "call_1".into(),
                name: "read_file".into(),
                arguments_json: r#"{"path":"a.rs"}"#.into(),
            }])
        );
    }
}
