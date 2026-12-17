//! Headless tool permission hook (Golden Rule #4).
//!
//! Frontends (CLI, daemon, Tauri) may inject a [`ToolPermissionGate`] into
//! `TacetEngine` to approve or deny tool calls before execution.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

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

/// A single allow/deny rule matching a tool name and an optional prefix.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionRule {
    /// Exact tool name the rule applies to.
    pub tool: String,
    /// Optional prefix matched against any top-level string argument value
    /// (for example the `command` argument of `run_shell` or the `path` of
    /// `write_file`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

impl PermissionRule {
    fn matches(&self, tool_name: &str, arguments_json: &str) -> bool {
        if self.tool != tool_name {
            return false;
        }
        match &self.prefix {
            None => true,
            Some(prefix) => arguments_match_prefix(arguments_json, prefix),
        }
    }
}

/// Workspace-level allow/deny rule lists loaded from `.tacet/permissions.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionRulesConfig {
    /// Rules that permit matching tool calls without consulting the inner gate.
    #[serde(default)]
    pub allow: Vec<PermissionRule>,
    /// Rules that block matching tool calls; deny always wins over allow.
    #[serde(default)]
    pub deny: Vec<PermissionRule>,
}

impl PermissionRulesConfig {
    /// Parses and validates a JSON rules document.
    pub fn from_json(json: &str) -> Result<Self, String> {
        let config: Self = serde_json::from_str(json).map_err(|err| err.to_string())?;
        if config
            .allow
            .iter()
            .chain(config.deny.iter())
            .any(|rule| rule.tool.trim().is_empty())
        {
            return Err("permission rule has an empty tool name".to_string());
        }
        Ok(config)
    }

    fn matching_deny<'a>(
        &'a self,
        tool_name: &str,
        arguments_json: &str,
    ) -> Option<&'a PermissionRule> {
        self.deny
            .iter()
            .find(|rule| rule.matches(tool_name, arguments_json))
    }

    fn allows(&self, tool_name: &str, arguments_json: &str) -> bool {
        self.allow
            .iter()
            .any(|rule| rule.matches(tool_name, arguments_json))
    }
}

fn arguments_match_prefix(arguments_json: &str, prefix: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(arguments_json) else {
        return false;
    };
    match value {
        serde_json::Value::Object(map) => map
            .values()
            .filter_map(serde_json::Value::as_str)
            .any(|value| value.starts_with(prefix)),
        _ => false,
    }
}

/// Permission gate applying workspace allow/deny rules before delegating to an
/// inner gate. Deny rules take precedence over allow rules; calls matching
/// neither fall through to `inner`.
pub struct RuleBasedPermissionGate {
    rules: PermissionRulesConfig,
    inner: Arc<dyn ToolPermissionGate>,
}

impl RuleBasedPermissionGate {
    pub fn new(rules: PermissionRulesConfig, inner: Arc<dyn ToolPermissionGate>) -> Self {
        Self { rules, inner }
    }

    pub fn rules(&self) -> &PermissionRulesConfig {
        &self.rules
    }
}

impl ToolPermissionGate for RuleBasedPermissionGate {
    fn check<'a>(
        &'a self,
        tool_name: &'a str,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = ToolPermissionDecision> + Send + 'a>> {
        if let Some(rule) = self.rules.matching_deny(tool_name, arguments_json) {
            let reason = match &rule.prefix {
                Some(prefix) => {
                    format!("denied by workspace rule for `{tool_name}` (prefix `{prefix}`)")
                }
                None => format!("denied by workspace rule for `{tool_name}`"),
            };
            return Box::pin(async move { ToolPermissionDecision::Deny(reason) });
        }
        if self.rules.allows(tool_name, arguments_json) {
            return Box::pin(async { ToolPermissionDecision::Allow });
        }
        self.inner.check(tool_name, arguments_json)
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

    struct CountingDenyGate(Arc<AtomicUsize>);
    impl ToolPermissionGate for CountingDenyGate {
        fn check<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
        ) -> Pin<Box<dyn Future<Output = ToolPermissionDecision> + Send + 'a>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { ToolPermissionDecision::Deny("fallback gate".to_string()) })
        }
    }

    #[tokio::test]
    async fn rule_gate_prefers_deny_matches_prefixes_and_delegates_unmatched_calls() {
        let config = PermissionRulesConfig::from_json(
            r#"{
                "allow": [
                    {"tool": "run_shell"},
                    {"tool": "write_file", "prefix": "src/"}
                ],
                "deny": [
                    {"tool": "run_shell", "prefix": "rm -rf"}
                ]
            }"#,
        )
        .unwrap();
        let fallback_calls = Arc::new(AtomicUsize::new(0));
        let gate = RuleBasedPermissionGate::new(
            config,
            Arc::new(CountingDenyGate(Arc::clone(&fallback_calls))),
        );

        // Caller sees matched rules, so deny wins even though an allow rule
        // matches the same tool.
        let denied = gate
            .check("run_shell", r#"{"command":"rm -rf build/"}"#)
            .await;
        assert!(
            matches!(denied, ToolPermissionDecision::Deny(ref reason) if reason.contains("rm -rf"))
        );

        // A generic allow rule permits other commands without calling inner.
        assert_eq!(
            gate.check("run_shell", r#"{"command":"cargo test"}"#).await,
            ToolPermissionDecision::Allow
        );

        // A string-argument prefix allows only matching paths.
        assert_eq!(
            gate.check(
                "write_file",
                r#"{"path":"src/lib.rs","content":"fn main() {}"}"#
            )
            .await,
            ToolPermissionDecision::Allow
        );
        let unmatched = gate
            .check("write_file", r#"{"path":"README.md","content":"hi"}"#)
            .await;
        assert_eq!(
            unmatched,
            ToolPermissionDecision::Deny("fallback gate".to_string())
        );
        // Malformed arguments cannot match a prefix rule and fall back too.
        let malformed = gate.check("write_file", "not-json").await;
        assert_eq!(
            malformed,
            ToolPermissionDecision::Deny("fallback gate".to_string())
        );
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn permission_rules_config_rejects_invalid_documents() {
        let empty = PermissionRulesConfig::from_json("{}").unwrap();
        assert!(empty.allow.is_empty() && empty.deny.is_empty());

        for invalid in [
            "{",
            r#"{"allow":[{"prefix":"cargo"}]}"#,
            r#"{"deny":[{"tool":"   "}]}"#,
            r#"{"allow":[{"tool":"run_shell","unknown":true}]}"#,
        ] {
            assert!(
                PermissionRulesConfig::from_json(invalid).is_err(),
                "expected invalid config: {invalid}"
            );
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
