//! Headless tool permission hook (Golden Rule #4).
//!
//! Frontends (CLI, daemon, Tauri) may inject a [`ToolPermissionGate`] into
//! `TacetEngine` to approve or deny tool calls before execution.

use std::collections::BTreeMap;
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

/// Allow/deny rules for one agent or one role. Unlike the daemon-wide rules,
/// these are an explicit allowlist: a tool that matches no allow rule is
/// denied, never delegated to a permissive fallback gate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPermissionRules {
    /// Rules that permit matching tool calls.
    #[serde(default)]
    pub allow: Vec<PermissionRule>,
    /// Rules that block matching tool calls; deny always wins over allow.
    #[serde(default)]
    pub deny: Vec<PermissionRule>,
}

impl AgentPermissionRules {
    fn validate(&self, scope: &str) -> Result<(), String> {
        if self
            .allow
            .iter()
            .chain(self.deny.iter())
            .any(|rule| rule.tool.trim().is_empty())
        {
            return Err(format!(
                "permission rule for {scope} has an empty tool name"
            ));
        }
        Ok(())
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

/// Workspace-level allow/deny rule lists loaded from `.tacet/permissions.json`.
/// Optional `agents` and `roles` maps hold strict per-agent/per-role tool
/// permissions that are independent from the daemon-wide allow/deny lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionRulesConfig {
    /// Rules that permit matching tool calls; matching calls still consult the
    /// inner gate (for example interactive approval) before execution.
    #[serde(default)]
    pub allow: Vec<PermissionRule>,
    /// Rules that block matching tool calls; deny always wins over allow and
    /// blocks without consulting the inner gate.
    #[serde(default)]
    pub deny: Vec<PermissionRule>,
    /// Optional strict permissions keyed by agent profile name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, AgentPermissionRules>,
    /// Optional strict permissions keyed by role (`dev`, `reviewer`, `ops`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub roles: BTreeMap<String, AgentPermissionRules>,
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
        for (scope, entries) in [("agent", &config.agents), ("role", &config.roles)] {
            for (name, rules) in entries {
                if name.trim().is_empty()
                    || name != name.trim()
                    || name.chars().any(char::is_control)
                {
                    return Err(format!("invalid {scope} key for permission rules"));
                }
                rules.validate(&format!("{scope} `{name}`"))?;
            }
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

    /// Returns the agent-specific strict rules, falling back to the role rules
    /// when the agent has no dedicated entry. Returns `None` when neither is
    /// defined so callers can fail closed explicitly.
    pub fn agent_rules(
        &self,
        agent: &str,
        role: Option<&str>,
    ) -> Option<(&AgentPermissionRules, String)> {
        if let Some(rules) = self.agents.get(agent) {
            return Some((rules, format!("agent `{agent}`")));
        }
        if let Some(role) = role {
            if let Some(rules) = self.roles.get(role) {
                return Some((rules, format!("role `{role}` (agent `{agent}`)")));
            }
        }
        None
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
/// inner gate. Deny rules take precedence over allow rules and block without
/// consulting the inner gate; matching allow rules and calls matching neither
/// still delegate to `inner` (so an interactive approval gate is never bypassed).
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
        // Matching allow rules still delegate to the inner gate so an
        // interactive approval gate is never bypassed; unmatched calls do too.
        self.inner.check(tool_name, arguments_json)
    }
}

/// Strict permission gate for a named agent/profile. The daemon-wide rules do
/// not apply to the agent: its dedicated entry (or its role entry) is an
/// explicit allowlist, and a missing entry denies every tool call explicitly
/// instead of silently falling back to allow-all.
pub struct AgentPermissionGate {
    rules: PermissionRulesConfig,
    agent: String,
    role: Option<String>,
    inner: Arc<dyn ToolPermissionGate>,
}

impl AgentPermissionGate {
    pub fn new(
        rules: PermissionRulesConfig,
        agent: impl Into<String>,
        role: Option<String>,
        inner: Arc<dyn ToolPermissionGate>,
    ) -> Self {
        Self {
            rules,
            agent: agent.into(),
            role,
            inner,
        }
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }

    pub fn role(&self) -> Option<&str> {
        self.role.as_deref()
    }
}

impl ToolPermissionGate for AgentPermissionGate {
    fn check<'a>(
        &'a self,
        tool_name: &'a str,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = ToolPermissionDecision> + Send + 'a>> {
        let Some((rules, scope)) = self.rules.agent_rules(&self.agent, self.role.as_deref()) else {
            let reason = match &self.role {
                Some(role) => format!(
                    "denied: no permissions configured for agent `{}` or role `{role}` in .tacet/permissions.json",
                    self.agent
                ),
                None => format!(
                    "denied: no permissions configured for agent `{}` in .tacet/permissions.json",
                    self.agent
                ),
            };
            return Box::pin(async move { ToolPermissionDecision::Deny(reason) });
        };
        if let Some(rule) = rules.matching_deny(tool_name, arguments_json) {
            let reason = match &rule.prefix {
                Some(prefix) => {
                    format!("denied by {scope} rule for `{tool_name}` (prefix `{prefix}`)")
                }
                None => format!("denied by {scope} rule for `{tool_name}`"),
            };
            return Box::pin(async move { ToolPermissionDecision::Deny(reason) });
        }
        if rules.allows(tool_name, arguments_json) {
            return self.inner.check(tool_name, arguments_json);
        }
        let reason = format!("denied: tool `{tool_name}` is not allowed for {scope}");
        Box::pin(async move { ToolPermissionDecision::Deny(reason) })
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
    async fn rule_gate_prefers_deny_and_delegates_allowed_and_unmatched_calls() {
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

        // A generic allow rule delegates to the inner gate so interactive
        // approval cannot be bypassed; the counting gate denies here.
        assert_eq!(
            gate.check("run_shell", r#"{"command":"cargo test"}"#).await,
            ToolPermissionDecision::Deny("fallback gate".to_string())
        );

        // A string-argument prefix allows only matching paths and also
        // delegates the final decision to the inner gate.
        assert_eq!(
            gate.check(
                "write_file",
                r#"{"path":"src/lib.rs","content":"fn main() {}"}"#
            )
            .await,
            ToolPermissionDecision::Deny("fallback gate".to_string())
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
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 4);

        // With a permissive inner gate, matching allow rules still allow.
        let allowed_gate = RuleBasedPermissionGate::new(
            PermissionRulesConfig::from_json(r#"{"allow":[{"tool":"run_shell"}]}"#).unwrap(),
            Arc::new(AllowAllGate),
        );
        assert_eq!(
            allowed_gate
                .check("run_shell", r#"{"command":"cargo test"}"#)
                .await,
            ToolPermissionDecision::Allow
        );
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

    #[tokio::test]
    async fn agent_permission_gate_is_strict_and_fails_closed_when_undefined() {
        let rules = PermissionRulesConfig::from_json(
            r#"{
                "allow": [{"tool": "run_shell"}],
                "agents": {
                    "dev-agent": {
                        "allow": [{"tool": "read_file"}, {"tool": "write_file", "prefix": "src/"}],
                        "deny": [{"tool": "write_file", "prefix": "src/secret"}]
                    }
                },
                "roles": {
                    "reviewer": {"allow": [{"tool": "read_file"}]}
                }
            }"#,
        )
        .unwrap();
        let inner_calls = Arc::new(AtomicUsize::new(0));
        let inner: Arc<dyn ToolPermissionGate> =
            Arc::new(CountingDenyGate(Arc::clone(&inner_calls)));

        let agent_gate = AgentPermissionGate::new(
            rules.clone(),
            "dev-agent",
            Some("dev".to_string()),
            Arc::clone(&inner),
        );
        // Agent rules are distinct from the daemon allow list: an agent that
        // is not explicitly allowed to run_shell is denied even though the
        // workspace rules allow it.
        assert!(matches!(
            agent_gate.check("run_shell", r#"{"command":"echo hi"}"#).await,
            ToolPermissionDecision::Deny(reason) if reason.contains("not allowed")
        ));
        assert_eq!(
            agent_gate.check("read_file", r#"{"path":"a.txt"}"#).await,
            ToolPermissionDecision::Deny("fallback gate".to_string())
        );
        assert_eq!(inner_calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            agent_gate
                .check("write_file", r#"{"path":"src/secret.rs"}"#)
                .await,
            ToolPermissionDecision::Deny(reason) if reason.contains("dev-agent")
        ));

        // Role fallback applies when the agent has no dedicated entry.
        let role_gate = AgentPermissionGate::new(
            rules.clone(),
            "gemini-reviewer",
            Some("reviewer".to_string()),
            Arc::clone(&inner),
        );
        assert_eq!(
            role_gate.check("read_file", r#"{"path":"a.txt"}"#).await,
            ToolPermissionDecision::Deny("fallback gate".to_string())
        );
        assert!(matches!(
            role_gate.check("write_file", r#"{"path":"a.txt"}"#).await,
            ToolPermissionDecision::Deny(reason) if reason.contains("not allowed")
        ));

        // Undefined agent/role refuses explicitly, never falls back to
        // workspace allow-all or the inner gate.
        let undefined_gate =
            AgentPermissionGate::new(rules, "ghost", Some("ops".to_string()), inner);
        assert!(matches!(
            undefined_gate
                .check("read_file", r#"{"path":"a.txt"}"#)
                .await,
            ToolPermissionDecision::Deny(reason)
                if reason.contains("no permissions configured") && reason.contains("ghost")
        ));
    }

    #[test]
    fn permission_rules_config_validates_agent_and_role_maps() {
        let parsed = PermissionRulesConfig::from_json(
            r#"{"agents":{"a":{"allow":[{"tool":"read_file"}]}},"roles":{"ops":{"deny":[{"tool":"run_shell"}]}}}"#,
        )
        .unwrap();
        assert_eq!(parsed.agents.len(), 1);
        assert_eq!(parsed.roles.len(), 1);
        for invalid in [
            r#"{"agents":{"":{"allow":[{"tool":"read_file"}]}}}"#,
            r#"{"agents":{" a":{"allow":[{"tool":"read_file"}]}}}"#,
            r#"{"roles":{"dev":{"allow":[{"tool":" "}]}}}"#,
            r#"{"agents":{"a":{"unknown":[]}}}"#,
        ] {
            assert!(
                PermissionRulesConfig::from_json(invalid).is_err(),
                "expected invalid config: {invalid}"
            );
        }
    }
}
