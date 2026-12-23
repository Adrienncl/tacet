//! Session persistence and resume helpers for the interactive CLI.

use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tacet_core::cancellation::CancellationToken;
use tacet_core::engine::{TacetEngine, TURN_CANCELLED};
use tacet_core::events::EngineEvent;
use tacet_core::llm::LlmProvider;
use tacet_core::memory::{
    ArchivedTurn, ConversationMessage, ConversationRole, HistoryCompaction, HistoryError,
    SessionHistory,
};
use tacet_core::metrics::TurnMetrics;
use tacet_core::permissions::{
    AgentPermissionGate, AllowAllGate, PermissionRulesConfig, RuleBasedPermissionGate,
    ToolPermissionDecision, ToolPermissionGate,
};
use tacet_drivers::agents::AgentsConfig;
use tacet_store::{MessageRole, RetentionPolicy, Store, StoreError};

/// Mutating or shell tools gated when `--confirm-writes` is enabled.
pub(crate) const GATED_TOOLS: &[&str] = &["write_file", "edit_file", "run_shell", "git_commit"];

/// Workspace permission rules file relative to the current directory.
pub(crate) const WORKSPACE_PERMISSIONS_PATH: &str = ".tacet/permissions.json";

/// Loads optional workspace permission rules. A missing file yields `None`;
/// an unreadable or invalid file returns an error so the CLI fails closed.
pub(crate) fn load_permission_rules(path: &Path) -> Result<Option<PermissionRulesConfig>, String> {
    match fs::read_to_string(path) {
        Ok(contents) => PermissionRulesConfig::from_json(&contents)
            .map(Some)
            .map_err(|err| {
                format!(
                    "règles de permissions invalides dans `{}` : {err}",
                    path.display()
                )
            }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!(
            "lecture des règles de permissions `{}` impossible : {err}",
            path.display()
        )),
    }
}

pub(crate) fn load_workspace_permission_rules() -> Result<Option<PermissionRulesConfig>, String> {
    load_permission_rules(Path::new(WORKSPACE_PERMISSIONS_PATH))
}

/// Resolves an agent profile name to its configured role for strict
/// per-agent permission lookups.
pub(crate) fn resolve_agent_identity(cwd: &Path, agent: &str) -> (String, Option<String>) {
    let role = AgentsConfig::load_dir(&cwd.join(".tacet/agents"))
        .ok()
        .and_then(|config| {
            config
                .get(agent)
                .map(|profile| profile.role.as_str().to_string())
        });
    (agent.to_string(), role)
}

/// Merges scoped permissions embedded in an agent profile when no explicit
/// per-agent entry exists in `.tacet/permissions.json`.
pub(crate) fn merge_agent_permissions(
    cwd: &Path,
    agent: Option<&str>,
    rules: Option<PermissionRulesConfig>,
) -> Option<PermissionRulesConfig> {
    let Some(agent) = agent else {
        return rules;
    };
    let profile = AgentsConfig::load_dir(&cwd.join(".tacet/agents"))
        .ok()
        .and_then(|config| config.get(agent).cloned());
    match profile {
        Some(profile) if profile.permissions.is_some() => {
            Some(profile.scoped_permission_rules(rules))
        }
        _ => rules,
    }
}

/// Builds the CLI permission gate for an optional agent identity. A named
/// agent always gets strict per-agent/per-role rules enforced before the
/// interactive approval gate; undefined agent permissions deny every call.
pub(crate) fn build_permission_gate_for_agent(
    confirm_writes: bool,
    rules: Option<PermissionRulesConfig>,
    agent: Option<(&str, Option<&str>)>,
) -> Arc<dyn ToolPermissionGate> {
    let inner: Arc<dyn ToolPermissionGate> = if confirm_writes {
        Arc::new(InteractivePermissionGate::new())
    } else {
        Arc::new(AllowAllGate)
    };
    match agent {
        Some((name, role)) => Arc::new(AgentPermissionGate::new(
            rules.unwrap_or_default(),
            name,
            role.map(str::to_string),
            inner,
        )),
        None => match rules {
            Some(rules) => Arc::new(RuleBasedPermissionGate::new(rules, inner)),
            None => inner,
        },
    }
}

/// Interactive CLI permission gate that prompts `[y/N/a]` before mutating tools.
pub(crate) struct InteractivePermissionGate {
    allow_always: AtomicBool,
}

impl InteractivePermissionGate {
    pub(crate) fn new() -> Self {
        Self {
            allow_always: AtomicBool::new(false),
        }
    }
}

fn requires_confirmation(tool_name: &str) -> bool {
    GATED_TOOLS.contains(&tool_name)
}

impl ToolPermissionGate for InteractivePermissionGate {
    fn check<'a>(
        &'a self,
        tool_name: &'a str,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = ToolPermissionDecision> + Send + 'a>> {
        Box::pin(async move {
            if !requires_confirmation(tool_name) || self.allow_always.load(Ordering::Relaxed) {
                return ToolPermissionDecision::Allow;
            }
            eprint!("  [permission] Execute `{tool_name}`({arguments_json})? [y/N/a] ");
            let _ = io::stderr().flush();
            let mut line = String::new();
            if io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
                return ToolPermissionDecision::Deny("user cancelled (EOF)".to_string());
            }
            match line.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" => ToolPermissionDecision::Allow,
                "a" | "always" => {
                    self.allow_always.store(true, Ordering::Relaxed);
                    ToolPermissionDecision::Allow
                }
                _ => ToolPermissionDecision::Deny("denied by user".to_string()),
            }
        })
    }
}

/// Errors raised while loading a stored session or rebuilding its history.
#[derive(Debug)]
pub(crate) enum SessionError {
    Store(StoreError),
    History(HistoryError),
    UnknownSession(String),
    TurnCountOverflow(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::Store(err) => write!(f, "erreur base de sessions : {err}"),
            SessionError::History(err) => write!(f, "historique stocké invalide : {err}"),
            SessionError::UnknownSession(id) => write!(f, "session inconnue `{id}`"),
            SessionError::TurnCountOverflow(id) => {
                write!(f, "trop de tours stockés pour la session `{id}`")
            }
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SessionError::Store(err) => Some(err),
            SessionError::History(err) => Some(err),
            _ => None,
        }
    }
}

impl From<StoreError> for SessionError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

impl From<HistoryError> for SessionError {
    fn from(err: HistoryError) -> Self {
        Self::History(err)
    }
}

/// Errors raised while running and persisting one interactive turn.
#[derive(Debug)]
pub(crate) enum TurnError {
    Engine(String),
    Cancelled,
    Persistence(StoreError),
}

impl fmt::Display for TurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TurnError::Engine(err) => write!(f, "{err}"),
            TurnError::Cancelled => write!(f, "turn cancelled"),
            TurnError::Persistence(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for TurnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TurnError::Engine(_) | TurnError::Cancelled => None,
            TurnError::Persistence(err) => Some(err),
        }
    }
}

/// History and next archive index restored from stored permanent messages.
#[derive(Debug)]
pub(crate) struct ResumedSession {
    pub(crate) history: SessionHistory,
    pub(crate) next_turn_index: u32,
    pub(crate) compaction: Option<HistoryCompaction>,
}

static SESSION_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn resolve_database_path(override_path: Option<&OsStr>) -> PathBuf {
    match override_path.filter(|path| !path.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => tacet_store::default_path(),
    }
}

pub(crate) fn database_path() -> PathBuf {
    let override_path = env::var_os("TACET_DB_PATH");
    resolve_database_path(override_path.as_deref())
}

pub(crate) fn open_session_store(path: &Path) -> Result<Store, StoreError> {
    Store::open_with_retention(path, RetentionPolicy::default())
}

fn generate_session_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("session-{millis}-{}-{seq}", std::process::id())
}

/// Creates a session and stores its system prompt as the first message.
pub(crate) fn create_persisted_session(
    store: &mut Store,
    system_prompt: &str,
) -> Result<String, StoreError> {
    let session_id = generate_session_id();
    store.create_session(&session_id)?;
    if let Err(err) = store.append_message(&session_id, MessageRole::System, system_prompt) {
        let _ = store.delete_session(&session_id);
        return Err(err);
    }
    Ok(session_id)
}

/// Creates the session and system message only when `session_id` is new;
/// otherwise reuses the existing persisted session deterministically.
pub(crate) fn ensure_persisted_session(
    store: &mut Store,
    session_id: Option<&str>,
    system_prompt: &str,
) -> Result<String, StoreError> {
    let Some(session_id) = session_id else {
        return create_persisted_session(store, system_prompt);
    };
    if store.load_session(session_id)?.is_some() {
        return Ok(session_id.to_string());
    }
    store.create_session(session_id)?;
    if let Err(err) = store.append_message(session_id, MessageRole::System, system_prompt) {
        let _ = store.delete_session(session_id);
        return Err(err);
    }
    Ok(session_id.to_string())
}

/// Next turn index for an existing session, based on persisted user turns.
pub(crate) fn next_turn_index(store: &Store, session_id: &str) -> Result<u32, StoreError> {
    let messages = store.load_messages(session_id)?;
    let turns = messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .count();
    Ok(u32::try_from(turns).unwrap_or(u32::MAX))
}

pub(crate) fn reset_persisted_session(
    store: &mut Store,
    session_id: &str,
    system_prompt: &str,
) -> Result<(), StoreError> {
    store.delete_session(session_id)?;
    store.create_session(session_id)?;
    store.append_message(session_id, MessageRole::System, system_prompt)?;
    Ok(())
}

/// Loads only permanent messages for an existing session, validates the
/// restored history, and applies the configured history compaction budget
/// before the first resumed turn. A missing or empty session is rejected
/// without creating it.
pub(crate) fn resume_session(
    store: &Store,
    session_id: &str,
    history_max_chars: usize,
    history_keep_recent_turns: usize,
) -> Result<ResumedSession, SessionError> {
    let stored_messages = store.load_messages(session_id)?;
    if stored_messages.is_empty() {
        return Err(SessionError::UnknownSession(session_id.to_string()));
    }

    let next_turn_index = u32::try_from(
        stored_messages
            .iter()
            .filter(|message| message.role == MessageRole::User)
            .count(),
    )
    .map_err(|_| SessionError::TurnCountOverflow(session_id.to_string()))?;

    let messages = stored_messages
        .into_iter()
        .map(|message| ConversationMessage {
            role: match message.role {
                MessageRole::System => ConversationRole::System,
                MessageRole::User => ConversationRole::User,
                MessageRole::Assistant => ConversationRole::Assistant,
            },
            content: message.content,
        })
        .collect();
    let mut history = SessionHistory::from_messages(messages)?;
    // Stored messages keep the raw transcript; re-apply the same deterministic
    // compaction as the engine so a long session does not start over budget.
    let compaction = history.compact_to_budget(history_max_chars, history_keep_recent_turns);
    Ok(ResumedSession {
        history,
        next_turn_index,
        compaction,
    })
}

/// Writes a successful turn's messages and optional archive payload in one
/// transaction, for `messages` and `archived_turns` respectively.
pub(crate) fn persist_turn(
    store: &mut Store,
    session_id: &str,
    prompt: &str,
    answer: &str,
    archived_turn: Option<&ArchivedTurn>,
    turn_index: u32,
) -> Result<(), StoreError> {
    let archived_payload = match archived_turn {
        Some(turn) => Some((turn_index, serde_json::to_value(turn)?)),
        None => None,
    };
    store.append_turn(
        session_id,
        prompt,
        answer,
        archived_payload
            .as_ref()
            .map(|(index, payload)| (*index, payload)),
    )?;
    Ok(())
}

/// Runs one turn and persists it only after the engine produced a final answer.
pub(crate) async fn run_turn_and_persist<P, F>(
    engine: &mut TacetEngine<P>,
    store: &mut Store,
    session_id: &str,
    next_turn_index: &mut u32,
    prompt: &str,
    on_event: F,
) -> Result<(String, TurnMetrics), TurnError>
where
    P: LlmProvider,
    F: FnMut(EngineEvent) + Send,
{
    run_turn_and_persist_cancellable(
        engine,
        store,
        session_id,
        next_turn_index,
        prompt,
        CancellationToken::new(),
        on_event,
    )
    .await
}

/// Cancellable variant: a cancelled turn persists nothing to the session store.
pub(crate) async fn run_turn_and_persist_cancellable<P, F>(
    engine: &mut TacetEngine<P>,
    store: &mut Store,
    session_id: &str,
    next_turn_index: &mut u32,
    prompt: &str,
    cancellation: CancellationToken,
    on_event: F,
) -> Result<(String, TurnMetrics), TurnError>
where
    P: LlmProvider,
    F: FnMut(EngineEvent) + Send,
{
    let (answer, metrics) = engine
        .run_turn_with_cancellation(prompt, cancellation, on_event)
        .await
        .map_err(|err| {
            if err == TURN_CANCELLED {
                TurnError::Cancelled
            } else {
                TurnError::Engine(err)
            }
        })?;
    let archived_turn = if metrics.tool_calls_count > 0 {
        engine.archived_turns().last()
    } else {
        None
    };
    persist_turn(
        store,
        session_id,
        prompt,
        &answer,
        archived_turn,
        *next_turn_index,
    )
    .map_err(TurnError::Persistence)?;
    *next_turn_index = next_turn_index.saturating_add(1);
    Ok((answer, metrics))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    use serde_json::Value;
    use tacet_core::engine::EngineConfig;
    use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall};
    use tacet_core::memory::{ConversationMessage, ConversationRole, SessionHistory};
    use tacet_core::tool::{Tool, ToolSpec};

    use super::*;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_db_path(label: &str) -> PathBuf {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "tacet_cli_session_{label}_{}_{ts}_{seq}.sqlite",
            std::process::id()
        ))
    }

    fn system_message(content: &str) -> ConversationMessage {
        ConversationMessage {
            role: ConversationRole::System,
            content: content.to_string(),
        }
    }

    type SeenCalls = Arc<Mutex<Vec<(Vec<ConversationMessage>, String)>>>;

    #[derive(Default)]
    struct EchoProvider {
        seen: SeenCalls,
    }

    impl LlmProvider for EchoProvider {
        fn complete<'a>(
            &'a self,
            history: &'a SessionHistory,
            current_user_input: &'a str,
            _scratchpad: &'a tacet_core::memory::TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            self.seen
                .lock()
                .unwrap()
                .push((history.messages().to_vec(), current_user_input.to_string()));
            let answer = format!("answer:{current_user_input}");
            Box::pin(async move {
                Ok(LlmResponse {
                    output: LlmTurnOutput::FinalAnswer(answer),
                    usage: TokenUsage::default(),
                })
            })
        }
    }

    struct FailingProvider;

    impl LlmProvider for FailingProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a tacet_core::memory::TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            Box::pin(async { Err("panne simulée du fournisseur".to_string()) })
        }
    }

    struct StaticTool;

    impl Tool for StaticTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "mock_tool",
                short_description: "Returns a deterministic test output",
                parameters_json_schema: r#"{"type":"object","properties":{}}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            Box::pin(async move { Ok(format!("RAW_TOOL_OUTPUT:{arguments_json}")) })
        }
    }

    struct LargeTool;

    impl Tool for LargeTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "mock_tool",
                short_description: "Returns a large deterministic test output",
                parameters_json_schema: r#"{"type":"object","properties":{}}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            _arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            Box::pin(async move { Ok("LARGE_TOOL_OUTPUT ".repeat(400)) })
        }
    }

    struct ToolThenAnswerProvider {
        step: Mutex<usize>,
        answer: String,
        api_key: String,
    }

    impl ToolThenAnswerProvider {
        fn new(answer: &str, api_key: &str) -> Self {
            Self {
                step: Mutex::new(0),
                answer: answer.to_string(),
                api_key: api_key.to_string(),
            }
        }
    }

    impl LlmProvider for ToolThenAnswerProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a tacet_core::memory::TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            assert!(!self.api_key.is_empty());
            let step = {
                let mut guard = self.step.lock().unwrap();
                let current = *guard;
                *guard += 1;
                current
            };
            let answer = self.answer.clone();
            Box::pin(async move {
                if step % 2 == 0 {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: format!("call_{step}"),
                            name: "mock_tool".to_string(),
                            arguments_json: r#"{"value":"trace"}"#.to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer(answer),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    fn engine_from_history<P: LlmProvider>(
        provider: P,
        history: SessionHistory,
        tools: Vec<Box<dyn Tool>>,
    ) -> TacetEngine<P> {
        TacetEngine::with_history(provider, history, tools, EngineConfig::default()).unwrap()
    }

    fn temp_permissions_path(label: &str) -> PathBuf {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "tacet_cli_permissions_{label}_{}_{ts}_{seq}.json",
            std::process::id()
        ))
    }

    #[test]
    fn workspace_permission_rules_handle_missing_valid_and_invalid_config() {
        let missing = temp_permissions_path("missing");
        let _ = fs::remove_file(&missing);
        assert_eq!(load_permission_rules(&missing).unwrap(), None);

        let valid = temp_permissions_path("valid");
        fs::write(
            &valid,
            r#"{"allow":[{"tool":"read_file"}],"deny":[{"tool":"run_shell","prefix":"rm -rf"}]}"#,
        )
        .unwrap();
        let loaded = load_permission_rules(&valid).unwrap().unwrap();
        assert_eq!(loaded.allow.len(), 1);
        assert_eq!(loaded.deny.len(), 1);
        assert_eq!(loaded.deny[0].prefix.as_deref(), Some("rm -rf"));
        let _ = fs::remove_file(&valid);

        let invalid = temp_permissions_path("invalid");
        fs::write(&invalid, r#"{"allow":[{"prefix":"cargo"}]}"#).unwrap();
        let err = load_permission_rules(&invalid).unwrap_err();
        assert!(err.contains("règles de permissions invalides"));
        let _ = fs::remove_file(&invalid);
    }

    #[tokio::test]
    async fn build_permission_gate_wraps_active_gate_with_rules() {
        let rules = PermissionRulesConfig::from_json(
            r#"{"allow":[{"tool":"read_file"}],"deny":[{"tool":"run_shell","prefix":"rm -rf"}]}"#,
        )
        .unwrap();
        let gate = build_permission_gate_for_agent(false, Some(rules), None);
        assert_eq!(
            gate.check("read_file", r#"{"path":"a.txt"}"#).await,
            ToolPermissionDecision::Allow
        );
        assert!(matches!(
            gate.check("run_shell", r#"{"command":"rm -rf /"}"#).await,
            ToolPermissionDecision::Deny(_)
        ));

        let open = build_permission_gate_for_agent(false, None, None);
        assert_eq!(
            open.check("run_shell", r#"{"command":"rm -rf /"}"#).await,
            ToolPermissionDecision::Allow
        );
    }

    #[tokio::test]
    async fn agent_permissions_apply_to_interactive_gate_and_refuse_when_undefined() {
        let rules = PermissionRulesConfig::from_json(
            r#"{
                "allow": [{"tool": "run_shell"}],
                "agents": {
                    "dev-agent": {
                        "allow": [{"tool": "read_file"}, {"tool": "write_file"}],
                        "deny": [{"tool": "write_file", "prefix": "secrets/"}]
                    }
                },
                "roles": {
                    "reviewer": {"allow": [{"tool": "read_file"}]}
                }
            }"#,
        )
        .unwrap();

        // With interactive confirmation enabled, explicit per-agent deny rules
        // refuse before any prompt, and allowed non-gated tools stay allowed.
        let gate = build_permission_gate_for_agent(
            true,
            Some(rules.clone()),
            Some(("dev-agent", Some("dev"))),
        );
        assert_eq!(
            gate.check("read_file", r#"{"path":"src/lib.rs"}"#).await,
            ToolPermissionDecision::Allow
        );
        assert!(matches!(
            gate.check("write_file", r#"{"path":"secrets/key","content":"x"}"#)
                .await,
            ToolPermissionDecision::Deny(reason) if reason.contains("dev-agent")
        ));
        assert!(matches!(
            gate.check("run_shell", r#"{"command":"echo hi"}"#).await,
            ToolPermissionDecision::Deny(reason) if reason.contains("not allowed")
        ));

        // Role rules apply to a reviewer profile without an agent entry.
        let role_gate = build_permission_gate_for_agent(
            true,
            Some(rules.clone()),
            Some(("gemini-reviewer", Some("reviewer"))),
        );
        assert_eq!(
            role_gate.check("read_file", r#"{"path":"a.txt"}"#).await,
            ToolPermissionDecision::Allow
        );
        assert!(matches!(
            role_gate.check("write_file", r#"{"path":"a.txt"}"#).await,
            ToolPermissionDecision::Deny(_)
        ));

        // No entry for the agent/role: explicit refusal, no allow-all fallback.
        for (rules, agent, role) in [
            (
                Some(rules.clone()),
                Some(("ghost", Some("ops"))),
                "undefined agent with rules",
            ),
            (None, Some(("ghost", None)), "undefined agent without file"),
            (
                None,
                Some(("dev-agent", Some("dev"))),
                "no permissions file",
            ),
        ] {
            let gate = build_permission_gate_for_agent(false, rules, agent);
            assert!(
                matches!(
                    gate.check("read_file", r#"{"path":"a.txt"}"#).await,
                    ToolPermissionDecision::Deny(reason) if reason.contains("no permissions configured")
                ),
                "expected explicit refusal for {role}"
            );
        }
    }

    #[test]
    fn database_path_prefers_override_and_falls_back_to_store_default() {
        let default = tacet_store::default_path();
        assert_eq!(resolve_database_path(None), default);
        assert_eq!(resolve_database_path(Some(OsStr::new(""))), default);
        assert_eq!(
            resolve_database_path(Some(OsStr::new("custom/sessions.sqlite"))),
            PathBuf::from("custom/sessions.sqlite")
        );
    }

    #[tokio::test]
    async fn session_round_trips_through_file_and_resumes_before_continuing() {
        let path = temp_db_path("roundtrip");
        let _ = fs::remove_file(&path);
        let session_id;
        let echo_seen = Arc::new(Mutex::new(Vec::new()));

        {
            let mut store = open_session_store(&path).unwrap();
            session_id = create_persisted_session(&mut store, "SYS").unwrap();
            assert!(session_id.starts_with("session-"));
            let history = SessionHistory::from_messages(vec![system_message("SYS")]).unwrap();
            let mut engine = engine_from_history(
                EchoProvider {
                    seen: Arc::clone(&echo_seen),
                },
                history,
                Vec::new(),
            );
            let mut next_turn_index = 0;
            for prompt in ["q1", "q2"] {
                run_turn_and_persist(
                    &mut engine,
                    &mut store,
                    &session_id,
                    &mut next_turn_index,
                    prompt,
                    |_| {},
                )
                .await
                .unwrap();
            }
            assert_eq!(next_turn_index, 2);
        }

        let resumed = {
            let store = open_session_store(&path).unwrap();
            let config = EngineConfig::default();
            resume_session(
                &store,
                &session_id,
                config.history_max_chars,
                config.history_keep_recent_turns,
            )
            .unwrap()
        };
        assert_eq!(resumed.next_turn_index, 2);
        let restored_messages = resumed.history.messages().to_vec();
        assert_eq!(
            restored_messages,
            vec![
                system_message("SYS"),
                ConversationMessage {
                    role: ConversationRole::User,
                    content: "q1".to_string(),
                },
                ConversationMessage {
                    role: ConversationRole::Assistant,
                    content: "answer:q1".to_string(),
                },
                ConversationMessage {
                    role: ConversationRole::User,
                    content: "q2".to_string(),
                },
                ConversationMessage {
                    role: ConversationRole::Assistant,
                    content: "answer:q2".to_string(),
                },
            ]
        );

        let mut store = open_session_store(&path).unwrap();
        let resume_seen = Arc::new(Mutex::new(Vec::new()));
        let mut engine = engine_from_history(
            EchoProvider {
                seen: Arc::clone(&resume_seen),
            },
            resumed.history,
            Vec::new(),
        );
        let mut next_turn_index = resumed.next_turn_index;
        run_turn_and_persist(
            &mut engine,
            &mut store,
            &session_id,
            &mut next_turn_index,
            "q3",
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(next_turn_index, 3);
        {
            let seen = resume_seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].0, restored_messages);
            assert_eq!(seen[0].1, "q3");
        }

        let messages = store.load_messages(&session_id).unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|message| message.role)
                .collect::<Vec<_>>(),
            vec![
                MessageRole::System,
                MessageRole::User,
                MessageRole::Assistant,
                MessageRole::User,
                MessageRole::Assistant,
                MessageRole::User,
                MessageRole::Assistant,
            ]
        );
        assert_eq!(
            messages
                .iter()
                .map(|message| message.position)
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4, 5, 6]
        );
        assert_eq!(messages[5].content, "q3");
        assert_eq!(messages[6].content, "answer:q3");
        assert!(store.load_archived_turns(&session_id).unwrap().is_empty());

        drop(store);
        let _ = fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tool_archive_is_persisted_only_in_archived_turns_with_increasing_index() {
        let path = temp_db_path("archive");
        let _ = fs::remove_file(&path);
        let secret = "synthetic-secret-marker-not-persisted".to_string();
        let session_id;

        {
            let mut store = open_session_store(&path).unwrap();
            session_id = create_persisted_session(&mut store, "SYS").unwrap();
            let history = SessionHistory::from_messages(vec![system_message("SYS")]).unwrap();
            let mut engine = engine_from_history(
                ToolThenAnswerProvider::new("final answer", &secret),
                history,
                vec![Box::new(StaticTool)],
            );
            let mut next_turn_index = 0;
            for prompt in ["use tool one", "use tool two"] {
                run_turn_and_persist(
                    &mut engine,
                    &mut store,
                    &session_id,
                    &mut next_turn_index,
                    prompt,
                    |_| {},
                )
                .await
                .unwrap();
            }
            assert_eq!(next_turn_index, 2);
        }

        let conn = rusqlite::Connection::open(&path).unwrap();
        let messages: Vec<(String, String)> = conn
            .prepare("SELECT role, content FROM messages ORDER BY position ASC")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            messages
                .iter()
                .map(|(role, _)| role.as_str())
                .collect::<Vec<_>>(),
            vec!["system", "user", "assistant", "user", "assistant"]
        );
        assert!(messages.iter().all(|(role, content)| {
            matches!(role.as_str(), "system" | "user" | "assistant")
                && !content.contains("RAW_TOOL_OUTPUT")
                && !content.contains("mock_tool")
        }));

        let archives: Vec<(i64, String)> = conn
            .prepare("SELECT turn_index, payload FROM archived_turns ORDER BY turn_index ASC")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            archives.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            vec![0, 1]
        );
        for (_, payload) in &archives {
            let parsed: Value = serde_json::from_str(payload).unwrap();
            assert!(parsed.get("entries").and_then(Value::as_array).is_some());
            assert!(payload.contains("mock_tool"));
            assert!(payload.contains("RAW_TOOL_OUTPUT"));
        }

        let settings: Vec<(String, String)> = conn
            .prepare("SELECT key, value FROM settings ORDER BY key ASC")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(
            settings.is_empty(),
            "interactive persistence stores no settings"
        );
        drop(conn);

        let raw_db = fs::read(&path).unwrap();
        assert!(!raw_db
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()));
        assert!(!raw_db
            .windows(b"TACET_API_KEY".len())
            .any(|window| window == b"TACET_API_KEY"));

        let store = open_session_store(&path).unwrap();
        assert_eq!(store.load_archived_turns(&session_id).unwrap().len(), 2);
        assert_eq!(
            store.get_setting("TACET_API_KEY").unwrap(),
            None,
            "no API key may be persisted"
        );
        assert_eq!(store.get_setting("api_key").unwrap(), None);
        assert!(store
            .load_messages(&session_id)
            .unwrap()
            .iter()
            .all(|message| !message.content.contains("RAW_TOOL_OUTPUT")));

        drop(store);
        let _ = fs::remove_file(&path);
    }

    #[tokio::test]
    async fn failed_turn_writes_nothing_and_unknown_resume_creates_no_session() {
        let path = temp_db_path("failure");
        let _ = fs::remove_file(&path);
        let mut store = open_session_store(&path).unwrap();
        let session_id = create_persisted_session(&mut store, "SYS").unwrap();
        let history = SessionHistory::from_messages(vec![system_message("SYS")]).unwrap();
        let mut engine = engine_from_history(FailingProvider, history, Vec::new());
        let mut next_turn_index = 0;

        let err = run_turn_and_persist(
            &mut engine,
            &mut store,
            &session_id,
            &mut next_turn_index,
            "prompt that fails",
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err, TurnError::Engine(_)));
        assert_eq!(next_turn_index, 0);
        let messages = store.load_messages(&session_id).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, MessageRole::System);
        assert_eq!(messages[0].content, "SYS");
        assert!(store.load_archived_turns(&session_id).unwrap().is_empty());

        let config = EngineConfig::default();
        match resume_session(
            &store,
            "missing-session",
            config.history_max_chars,
            config.history_keep_recent_turns,
        ) {
            Err(SessionError::UnknownSession(id)) => assert_eq!(id, "missing-session"),
            other => panic!("expected UnknownSession, got {other:?}"),
        }
        assert!(!store.delete_session("missing-session").unwrap());
        assert!(store.load_messages("missing-session").unwrap().is_empty());

        drop(store);
        let _ = fs::remove_file(&path);
    }

    #[tokio::test]
    async fn resume_compacts_over_budget_history_before_first_turn() {
        let mut store = Store::open_in_memory().unwrap();
        let session_id = create_persisted_session(&mut store, "SYS").unwrap();

        for index in 0..3 {
            let user = format!("old-user-{index} {}", "u".repeat(500));
            let answer = format!("old-answer-{index} {}", "a".repeat(500));
            store
                .append_message(&session_id, MessageRole::User, &user)
                .unwrap();
            store
                .append_message(&session_id, MessageRole::Assistant, &answer)
                .unwrap();
        }
        let recent = [
            ("recent-user-1", "recent-answer-1"),
            ("recent-user-2", "recent-answer-2"),
        ];
        for (user, answer) in recent {
            store
                .append_message(&session_id, MessageRole::User, user)
                .unwrap();
            store
                .append_message(&session_id, MessageRole::Assistant, answer)
                .unwrap();
        }

        let raw_messages = store.load_messages(&session_id).unwrap();
        let raw_chars: usize = raw_messages
            .iter()
            .map(|message| message.content.chars().count())
            .sum();
        let max_chars = 1500;
        assert!(raw_chars > max_chars);

        let resumed = resume_session(&store, &session_id, max_chars, 2).unwrap();
        assert_eq!(resumed.next_turn_index, 5);
        assert!(
            resumed.compaction.is_some(),
            "an over-budget restored history must be compacted"
        );
        assert!(resumed.history.total_chars() <= max_chars);
        let compacted_messages = resumed.history.messages();
        assert_eq!(compacted_messages[0], system_message("SYS"));
        assert_eq!(compacted_messages[1].role, ConversationRole::Assistant);
        assert!(compacted_messages[1]
            .content
            .starts_with("[Mémoire compactée :"));
        assert_eq!(compacted_messages.len(), 6);
        assert_eq!(compacted_messages[2].content, recent[0].0);
        assert_eq!(compacted_messages[3].content, recent[0].1);
        assert_eq!(compacted_messages[4].content, recent[1].0);
        assert_eq!(compacted_messages[5].content, recent[1].1);
        assert_eq!(
            store.load_messages(&session_id).unwrap().len(),
            11,
            "compaction on resume must not rewrite the raw stored transcript"
        );

        let restored_messages = compacted_messages.to_vec();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut engine = TacetEngine::with_history(
            EchoProvider {
                seen: Arc::clone(&seen),
            },
            resumed.history,
            Vec::new(),
            EngineConfig {
                history_max_chars: max_chars,
                history_keep_recent_turns: 2,
                ..EngineConfig::default()
            },
        )
        .unwrap();
        let mut next_turn_index = resumed.next_turn_index;
        run_turn_and_persist(
            &mut engine,
            &mut store,
            &session_id,
            &mut next_turn_index,
            "follow-up",
            |_| {},
        )
        .await
        .unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, restored_messages);
        let first_prompt_chars: usize = seen[0]
            .0
            .iter()
            .map(|message| message.content.chars().count())
            .sum();
        assert!(first_prompt_chars <= max_chars);
        drop(seen);
        assert_eq!(next_turn_index, 6);
        assert_eq!(store.load_messages(&session_id).unwrap().len(), 13);
    }

    #[test]
    fn ensure_persisted_session_reuses_explicit_session_and_track_turns() {
        let mut store = Store::open_in_memory().unwrap();
        let id = ensure_persisted_session(&mut store, Some("session-route"), "SYS").unwrap();
        assert_eq!(id, "session-route");
        store.append_turn(&id, "question", "answer", None).unwrap();
        let same = ensure_persisted_session(&mut store, Some("session-route"), "OTHER").unwrap();
        assert_eq!(same, "session-route");
        let messages = store.load_messages(&id).unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].content, "SYS");
        assert_eq!(next_turn_index(&store, &id).unwrap(), 1);
    }

    #[tokio::test]
    async fn archive_persistence_failure_rolls_back_turn_and_keeps_turn_index() {
        let policy = RetentionPolicy::new(32, 32, 256).unwrap();
        let mut store = Store::open_in_memory_with_retention(policy).unwrap();
        let session_id = create_persisted_session(&mut store, "SYS").unwrap();
        let history = SessionHistory::from_messages(vec![system_message("SYS")]).unwrap();
        let mut engine = engine_from_history(
            ToolThenAnswerProvider::new("final answer", "synthetic-placeholder"),
            history,
            vec![Box::new(LargeTool)],
        );
        let mut next_turn_index = 0;

        let err = run_turn_and_persist(
            &mut engine,
            &mut store,
            &session_id,
            &mut next_turn_index,
            "use large tool",
            |_| {},
        )
        .await
        .unwrap_err();

        match err {
            TurnError::Persistence(StoreError::ArchivedPayloadTooLarge { bytes, max_bytes }) => {
                assert!(bytes > max_bytes);
                assert_eq!(max_bytes, 256);
            }
            other => panic!("expected ArchivedPayloadTooLarge, got {other:?}"),
        }
        assert_eq!(next_turn_index, 0);
        let messages = store.load_messages(&session_id).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, MessageRole::System);
        assert_eq!(messages[0].content, "SYS");
        assert!(store.load_archived_turns(&session_id).unwrap().is_empty());
    }
}
