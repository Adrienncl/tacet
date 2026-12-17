//! Bounded `run_subagent` tool for silent-context delegation.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

use crate::engine::{EngineConfig, TacetEngine};
use crate::llm::LlmProvider;
use crate::tool::{Tool, ToolSpec};

/// Canonical tool name for bounded subagent delegation.
pub const SUBAGENT_TOOL_NAME: &str = "run_subagent";

/// Factory producing a fresh tool set for each child `TacetEngine`.
pub type ChildToolFactory = Arc<dyn Fn() -> Vec<Box<dyn Tool>> + Send + Sync>;

/// Tool that delegates a focused sub-task to an isolated child `TacetEngine`.
pub struct SubagentTool {
    provider: Arc<dyn LlmProvider>,
    tool_factory: ChildToolFactory,
    base_config: EngineConfig,
}

impl SubagentTool {
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        tool_factory: ChildToolFactory,
        base_config: EngineConfig,
    ) -> Self {
        Self {
            provider,
            tool_factory,
            base_config,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SubagentArgs {
    task: String,
    role: String,
    max_steps: usize,
    max_tool_calls: usize,
}

fn clamped_int(val: Option<&Value>, name: &str, default: usize, max: i64) -> Result<usize, String> {
    let Some(raw) = val.filter(|v| !v.is_null()) else {
        return Ok(default);
    };
    let n = raw
        .as_i64()
        .ok_or_else(|| format!("'{name}' must be an integer"))?;
    Ok(n.clamp(1, max) as usize)
}

fn parse_args(arguments_json: &str) -> Result<SubagentArgs, String> {
    let value: Value = serde_json::from_str(arguments_json)
        .map_err(|err| format!("invalid run_subagent arguments JSON: {err}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "run_subagent arguments must be a JSON object".to_string())?;
    let str_field = |k| {
        obj.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let task = str_field("task")
        .ok_or_else(|| "'task' must be a non-empty string".to_string())?
        .to_string();
    let role = str_field("role").unwrap_or("focused helper").to_string();
    let max_steps = clamped_int(obj.get("max_steps"), "max_steps", 6, 12)?;
    let max_tool_calls = clamped_int(obj.get("max_tool_calls"), "max_tool_calls", 10, 20)?;
    Ok(SubagentArgs {
        task,
        role,
        max_steps,
        max_tool_calls,
    })
}

impl Tool for SubagentTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: SUBAGENT_TOOL_NAME,
            short_description: "Delegate a focused sub-task to an isolated child agent with a fresh silent scratchpad and return only its final summary.",
            parameters_json_schema: r#"{"type":"object","properties":{"task":{"type":"string","description":"Concrete sub-task to delegate."},"role":{"type":"string","description":"Optional short role label (default: focused helper)."},"max_steps":{"type":"integer","minimum":1,"maximum":12,"description":"Optional max LLM steps (clamped 1..=12, default 6)."},"max_tool_calls":{"type":"integer","minimum":1,"maximum":20,"description":"Optional max tool calls (clamped 1..=20, default 10)."}},"required":["task"]}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        let parsed = parse_args(arguments_json);
        let provider = Arc::clone(&self.provider);
        let tool_factory = Arc::clone(&self.tool_factory);
        let mut child_config = self.base_config.clone();

        Box::pin(async move {
            let args = parsed?;
            // Defensively exclude `run_subagent` so recursion is impossible by construction.
            let child_tools: Vec<Box<dyn Tool>> = (tool_factory)()
                .into_iter()
                .filter(|tool| tool.spec().name != SUBAGENT_TOOL_NAME)
                .collect();
            child_config.max_steps = args.max_steps;
            child_config.max_tool_calls = Some(args.max_tool_calls);
            let prompt = format!(
                "You are a bounded Tacet subagent acting as: {}. \
                 Solve the delegated task using available tools as needed, \
                 then return a concise, factual summary.",
                args.role
            );
            let mut child = TacetEngine::new(provider, prompt, child_tools, child_config);
            let (answer, metrics) = child.run_turn(&args.task, |_| {}).await?;
            Ok(format!(
                "{answer}\n[subagent role={} tool_calls={} tokens={}]",
                args.role,
                metrics.tool_calls_count,
                metrics.total_tokens()
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    use super::{parse_args, SubagentArgs, SubagentTool, SUBAGENT_TOOL_NAME};
    use crate::engine::{EngineConfig, TacetEngine};
    use crate::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall};
    use crate::memory::{ScratchpadEntry, SessionHistory, TurnScratchpad};
    use crate::tool::{Tool, ToolSpec};

    struct StaticTool(&'static str, &'static str);

    impl Tool for StaticTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.0,
                short_description: "Test tool.",
                parameters_json_schema: r#"{"type":"object","properties":{}}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            _arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            let out = self.1.to_string();
            Box::pin(async move { Ok(out) })
        }
    }

    struct MockProvider {
        parent_step: Mutex<usize>,
        child_step: Mutex<usize>,
        child_tools: Arc<Mutex<Vec<Vec<String>>>>,
    }

    impl MockProvider {
        fn shared(child_tools: Arc<Mutex<Vec<Vec<String>>>>) -> Arc<dyn LlmProvider> {
            Arc::new(Self {
                parent_step: Mutex::new(0),
                child_step: Mutex::new(0),
                child_tools,
            })
        }
    }

    impl LlmProvider for MockProvider {
        fn complete<'a>(
            &'a self,
            history: &'a SessionHistory,
            _: &'a str,
            _: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            _: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let is_child = history
                .messages()
                .first()
                .is_some_and(|m| m.content.contains("bounded Tacet subagent"));
            let mut g = if is_child {
                self.child_step.lock().unwrap()
            } else {
                self.parent_step.lock().unwrap()
            };
            let step = *g;
            *g += 1;
            drop(g);
            if is_child {
                self.child_tools
                    .lock()
                    .unwrap()
                    .push(tools.iter().map(|t| t.name.to_string()).collect());
            }
            let usage = TokenUsage {
                prompt_tokens: 50,
                completion_tokens: 10,
                cached_tokens: 0,
            };
            let output = match (is_child, step) {
                (true, 0) => LlmTurnOutput::ToolCalls(vec![ToolCall {
                    id: "c1".into(),
                    name: "echo_trace".into(),
                    arguments_json: "{}".into(),
                }]),
                (true, _) => LlmTurnOutput::FinalAnswer("Child summary: verified.".into()),
                (false, 0) => LlmTurnOutput::ToolCalls(vec![ToolCall {
                    id: "p1".into(),
                    name: SUBAGENT_TOOL_NAME.into(),
                    arguments_json: r#"{"task":"Inspect","role":"auditor","max_steps":4}"#.into(),
                }]),
                (false, _) => LlmTurnOutput::FinalAnswer("Parent final answer.".into()),
            };
            Box::pin(async move { Ok(LlmResponse { output, usage }) })
        }
    }

    #[tokio::test]
    async fn child_runs_tool_and_parent_history_never_contains_child_traces() {
        let provider = MockProvider::shared(Arc::new(Mutex::new(Vec::new())));
        let subagent = SubagentTool::new(
            Arc::clone(&provider),
            Arc::new(|| vec![Box::new(StaticTool("echo_trace", "CHILD_RAW_TRACE_XYZ"))]),
            EngineConfig::default(),
        );
        let mut parent = TacetEngine::new(
            provider,
            "Parent.",
            vec![Box::new(subagent)],
            EngineConfig::default(),
        );
        let (answer, metrics) = parent.run_turn("Delegate", |_| {}).await.unwrap();
        assert_eq!(answer, "Parent final answer.");
        assert_eq!(metrics.tool_calls_count, 1);
        assert_eq!(parent.history().messages().len(), 3);
        for m in parent.history().messages() {
            assert!(
                !m.content.contains("CHILD_RAW_TRACE_XYZ") && !m.content.contains("echo_trace")
            );
        }
        let preview = parent
            .archived_turns()
            .iter()
            .flat_map(|t| t.entries.iter())
            .find_map(|e| match e {
                ScratchpadEntry::BoundedToolResult {
                    preview_for_llm, ..
                } => Some(preview_for_llm.as_str()),
                _ => None,
            })
            .expect("archived run_subagent result");
        assert!(preview.contains("Child summary: verified."));
        assert!(preview.contains("[subagent role=auditor tool_calls=1 tokens=120]"));
        assert!(!preview.contains("CHILD_RAW_TRACE_XYZ"));
    }

    #[tokio::test]
    async fn child_excludes_run_subagent_defensively() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let tool = SubagentTool::new(
            MockProvider::shared(Arc::clone(&seen)),
            Arc::new(|| {
                vec![
                    Box::new(StaticTool("echo_trace", "ok")),
                    Box::new(StaticTool(SUBAGENT_TOOL_NAME, "forbidden")),
                ]
            }),
            EngineConfig::default(),
        );
        let out = tool.execute_raw(r#"{"task":"Check"}"#).await.unwrap();
        assert!(out.contains("Child summary: verified."));
        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty());
        assert!(seen
            .iter()
            .all(|ns| !ns.iter().any(|n| n == SUBAGENT_TOOL_NAME)));
    }

    #[tokio::test]
    async fn clamps_budgets_and_rejects_empty_task() {
        assert_eq!(
            parse_args(r#"{"task":"Sum"}"#).unwrap(),
            SubagentArgs {
                task: "Sum".into(),
                role: "focused helper".into(),
                max_steps: 6,
                max_tool_calls: 10
            }
        );
        assert_eq!(
            parse_args(r#"{"task":"X","role":" ","max_steps":0,"max_tool_calls":-5}"#).unwrap(),
            SubagentArgs {
                task: "X".into(),
                role: "focused helper".into(),
                max_steps: 1,
                max_tool_calls: 1
            }
        );
        assert_eq!(
            parse_args(r#"{"task":"X","role":"rev","max_steps":99,"max_tool_calls":500}"#).unwrap(),
            SubagentArgs {
                task: "X".into(),
                role: "rev".into(),
                max_steps: 12,
                max_tool_calls: 20
            }
        );
        for bad in [r#"{"task":""}"#, r#"{"task":"  \n "}"#, r#"{}"#] {
            assert!(parse_args(bad).is_err());
        }
        let tool = SubagentTool::new(
            MockProvider::shared(Arc::new(Mutex::new(Vec::new()))),
            Arc::new(Vec::new),
            EngineConfig::default(),
        );
        assert!(tool.execute_raw(r#"{"task":"   "}"#).await.is_err());
    }
}
