//! Headless tool permission hook (Golden Rule #4).
//!
//! Frontends (CLI, daemon, Tauri) may inject a [`ToolPermissionGate`] into
//! `TacetEngine` to approve or deny tool calls before execution.

use std::future::Future;
use std::pin::Pin;

/// Result of evaluating a tool call against a [`ToolPermissionGate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolPermissionDecision {
    /// Permit the tool call to execute.
    Allow,
    /// Block the tool call and return the reason to the model.
    Deny(String),
}

/// Async permission hook invoked before executing a tool call.
pub trait ToolPermissionGate: Send + Sync {
    fn check<'a>(
        &'a self,
        tool_name: &'a str,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = ToolPermissionDecision> + Send + 'a>>;
}

/// Default gate that permits every tool call without prompting.
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAllGate;

impl ToolPermissionGate for AllowAllGate {
    fn check<'a>(
        &'a self,
        _tool_name: &'a str,
        _arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = ToolPermissionDecision> + Send + 'a>> {
        Box::pin(async { ToolPermissionDecision::Allow })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::engine::{EngineConfig, TacetEngine};
    use crate::events::EngineEvent;
    use crate::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall};
    use crate::memory::{ScratchpadEntry, SessionHistory, TurnScratchpad};
    use crate::tool::{Tool, ToolSpec};

    struct CountingTool(&'static str, Arc<AtomicUsize>);
    impl Tool for CountingTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.0,
                short_description: "Counts executions",
                parameters_json_schema: r#"{"type":"object","properties":{}}"#,
            }
        }
        fn execute_raw<'a>(
            &'a self,
            _: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok("ok".to_string()) })
        }
    }

    struct OneCallProvider(&'static str, Mutex<usize>);
    impl LlmProvider for OneCallProvider {
        fn complete<'a>(
            &'a self,
            _: &'a SessionHistory,
            _: &'a str,
            _: &'a TurnScratchpad,
            _: &'a [ToolSpec],
            _: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let mut g = self.1.lock().unwrap();
            let step = *g;
            *g += 1;
            let name = self.0;
            Box::pin(async move {
                let output = if step == 0 {
                    LlmTurnOutput::ToolCalls(vec![ToolCall {
                        id: "c1".into(),
                        name: name.into(),
                        arguments_json: "{}".into(),
                    }])
                } else {
                    LlmTurnOutput::FinalAnswer("done".into())
                };
                Ok(LlmResponse {
                    output,
                    usage: TokenUsage::default(),
                })
            })
        }
    }

    struct DenyGate(&'static str);
    impl ToolPermissionGate for DenyGate {
        fn check<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
        ) -> Pin<Box<dyn Future<Output = ToolPermissionDecision> + Send + 'a>> {
            let reason = self.0.to_string();
            Box::pin(async move { ToolPermissionDecision::Deny(reason) })
        }
    }

    #[tokio::test]
    async fn allow_and_deny_gates_enforce_tool_permissions() {
        let allow_runs = Arc::new(AtomicUsize::new(0));
        let mut allowed_engine = TacetEngine::new(
            OneCallProvider("write_file", Mutex::new(0)),
            "You are Tacet.",
            vec![Box::new(CountingTool(
                "write_file",
                Arc::clone(&allow_runs),
            ))],
            EngineConfig::default(),
        )
        .with_permission_gate(Arc::new(AllowAllGate));
        let mut denied_count = 0usize;
        let (ans, _) = allowed_engine
            .run_turn("go", |ev| {
                if matches!(ev, EngineEvent::ToolPermissionDenied { .. }) {
                    denied_count += 1;
                }
            })
            .await
            .unwrap();
        assert_eq!(ans, "done");
        assert_eq!(allow_runs.load(Ordering::SeqCst), 1);
        assert_eq!(denied_count, 0);

        let deny_runs = Arc::new(AtomicUsize::new(0));
        let mut denied_engine = TacetEngine::new(
            OneCallProvider("run_shell", Mutex::new(0)),
            "You are Tacet.",
            vec![Box::new(CountingTool("run_shell", Arc::clone(&deny_runs)))],
            EngineConfig::default(),
        )
        .with_permission_gate(Arc::new(DenyGate("blocked by policy")));
        let (mut denied_ev, mut started, mut completed) = (None, 0usize, 0usize);
        let (ans, _) = denied_engine
            .run_turn("go", |ev| match ev {
                EngineEvent::ToolPermissionDenied { tool_name, reason } => {
                    denied_ev = Some((tool_name, reason));
                }
                EngineEvent::ToolStarted { .. } => started += 1,
                EngineEvent::ToolCompleted { .. } => completed += 1,
                _ => {}
            })
            .await
            .unwrap();
        assert_eq!(ans, "done");
        assert_eq!(deny_runs.load(Ordering::SeqCst), 0);
        assert_eq!((started, completed), (0, 0));
        assert_eq!(
            denied_ev,
            Some(("run_shell".into(), "blocked by policy".into()))
        );
        let preview = denied_engine
            .archived_turns()
            .iter()
            .flat_map(|t| t.entries.iter())
            .find_map(|e| match e {
                ScratchpadEntry::BoundedToolResult {
                    preview_for_llm, ..
                } => Some(preview_for_llm.as_str()),
                _ => None,
            })
            .expect("denied tool must record a bounded result");
        assert!(preview.contains("permission denied") && preview.contains("blocked by policy"));
    }
}
