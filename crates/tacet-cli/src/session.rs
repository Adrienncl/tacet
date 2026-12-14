//! Session persistence and resume helpers for the interactive CLI.

use std::env;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tacet_core::engine::TacetEngine;
use tacet_core::events::EngineEvent;
use tacet_core::llm::LlmProvider;
use tacet_core::memory::{
    ArchivedTurn, ConversationMessage, ConversationRole, HistoryError, SessionHistory,
};
use tacet_core::metrics::TurnMetrics;
use tacet_store::{MessageRole, RetentionPolicy, Store, StoreError};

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
    Persistence(StoreError),
}

impl fmt::Display for TurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TurnError::Engine(err) => write!(f, "{err}"),
            TurnError::Persistence(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for TurnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TurnError::Engine(_) => None,
            TurnError::Persistence(err) => Some(err),
        }
    }
}

/// History and next archive index restored from stored permanent messages.
#[derive(Debug)]
pub(crate) struct ResumedSession {
    pub(crate) history: SessionHistory,
    pub(crate) next_turn_index: u32,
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

/// Loads only permanent messages for an existing session and validates the
/// restored history. A missing or empty session is rejected without creating it.
pub(crate) fn resume_session(
    store: &Store,
    session_id: &str,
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
    let history = SessionHistory::from_messages(messages)?;
    Ok(ResumedSession {
        history,
        next_turn_index,
    })
}

/// Writes a successful turn to `messages` and, when tools ran, its archive
/// payload to `archived_turns` only.
pub(crate) fn persist_turn(
    store: &mut Store,
    session_id: &str,
    prompt: &str,
    answer: &str,
    archived_turn: Option<&ArchivedTurn>,
    turn_index: u32,
) -> Result<(), StoreError> {
    store.append_message(session_id, MessageRole::User, prompt)?;
    store.append_message(session_id, MessageRole::Assistant, answer)?;
    if let Some(turn) = archived_turn {
        let payload = serde_json::to_value(turn)?;
        store.append_archived_turn(session_id, turn_index, &payload)?;
    }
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
    F: FnMut(EngineEvent),
{
    let (answer, metrics) = engine
        .run_turn(prompt, on_event)
        .await
        .map_err(TurnError::Engine)?;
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
            resume_session(&store, &session_id).unwrap()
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

        match resume_session(&store, "missing-session") {
            Err(SessionError::UnknownSession(id)) => assert_eq!(id, "missing-session"),
            other => panic!("expected UnknownSession, got {other:?}"),
        }
        assert!(!store.delete_session("missing-session").unwrap());
        assert!(store.load_messages("missing-session").unwrap().is_empty());

        drop(store);
        let _ = fs::remove_file(&path);
    }
}
