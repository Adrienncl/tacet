//! Adapter that runs `tacet-daemon` chat turns through a `tacet-drivers` CLI backend.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage};
use tacet_core::memory::{ConversationRole, SessionHistory, TurnScratchpad};
use tacet_core::tool::ToolSpec;
use tacet_drivers::sandbox::DriverSandboxConfig;
use tacet_drivers::{
    build_driver, Driver, DriverConfig, DriverError, DriverEvent, DriverKind, DriverRegistry,
    DriverRunRequest,
};
use tokio::sync::mpsc;

/// Wraps a [`Driver`] as an [`LlmProvider`] so `tacet-daemon` can stream chat
/// turns through an authenticated subscription CLI without an API key.
pub struct DriverLlmProvider {
    driver: Arc<dyn Driver>,
    workdir: PathBuf,
    model: Option<String>,
}

impl DriverLlmProvider {
    pub fn new(driver: Arc<dyn Driver>, workdir: PathBuf, model: Option<String>) -> Self {
        Self {
            driver,
            workdir,
            model,
        }
    }

    pub fn driver_kind(&self) -> DriverKind {
        self.driver.kind()
    }

    /// Cancels any active run on the underlying CLI driver.
    pub async fn cancel(&self) -> Result<(), DriverError> {
        self.driver.cancel().await
    }
}

/// Maximum characters of system instructions forwarded to a subscription CLI driver.
const MAX_DRIVER_SYSTEM_CHARS: usize = 8_000;

fn truncate_driver_system(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Formats a compact prompt from the system instructions, conversation history
/// and current user input.
pub fn build_driver_prompt(
    history: &SessionHistory,
    current_user_input: &str,
    nudge: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    let messages = history.messages();
    let system_text = messages
        .iter()
        .filter(|m| m.role == ConversationRole::System)
        .map(|m| m.content.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !system_text.is_empty() {
        let bounded = truncate_driver_system(&system_text, MAX_DRIVER_SYSTEM_CHARS);
        parts.push(format!("System instructions:\n{bounded}"));
    }

    let non_system: Vec<_> = messages
        .iter()
        .filter(|m| m.role != ConversationRole::System)
        .collect();

    if !non_system.is_empty() {
        let mut transcript = String::from("Conversation history:\n");
        for msg in non_system {
            let role = match msg.role {
                ConversationRole::User => "User",
                ConversationRole::Assistant => "Assistant",
                ConversationRole::System => continue,
            };
            transcript.push_str(role);
            transcript.push_str(": ");
            transcript.push_str(msg.content.trim());
            transcript.push('\n');
        }
        parts.push(transcript.trim_end().to_string());
    }

    parts.push(current_user_input.trim().to_string());

    if let Some(nudge) = nudge.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(nudge.to_string());
    }

    parts.join("\n\n")
}

impl LlmProvider for DriverLlmProvider {
    fn complete<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        scratchpad: &'a TurnScratchpad,
        tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        self.complete_streaming(history, current_user_input, scratchpad, tools, nudge, None)
    }

    fn complete_streaming<'a>(
        &'a self,
        history: &'a SessionHistory,
        current_user_input: &'a str,
        _scratchpad: &'a TurnScratchpad,
        _tools: &'a [ToolSpec],
        nudge: Option<&'a str>,
        mut on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
    ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
        let prompt = build_driver_prompt(history, current_user_input, nudge);
        let request = DriverRunRequest {
            prompt,
            workdir: self.workdir.clone(),
            model: self.model.clone(),
            session_id: None,
        };
        let driver = Arc::clone(&self.driver);

        Box::pin(async move {
            let (tx, mut rx) = mpsc::channel::<DriverEvent>(64);
            let run_driver = Arc::clone(&driver);
            let run_handle = tokio::spawn(async move { run_driver.run(request, tx).await });
            let mut _cancel_guard = CancelOnDrop {
                driver: Arc::clone(&driver),
                handle: run_handle.abort_handle(),
                armed: true,
            };

            let mut answer = String::new();
            let mut usage = TokenUsage::default();
            let mut failed_message: Option<String> = None;

            while let Some(event) = rx.recv().await {
                match event {
                    DriverEvent::Output { text } => {
                        if let Some(cb) = on_delta.as_deref_mut() {
                            cb(&text);
                        }
                        answer.push_str(&text);
                    }
                    DriverEvent::Usage {
                        input_tokens,
                        output_tokens,
                        cached_input_tokens,
                    } => {
                        usage.prompt_tokens = usage
                            .prompt_tokens
                            .saturating_add(u32::try_from(input_tokens).unwrap_or(u32::MAX));
                        usage.completion_tokens = usage
                            .completion_tokens
                            .saturating_add(u32::try_from(output_tokens).unwrap_or(u32::MAX));
                        if let Some(cached) = cached_input_tokens {
                            usage.cached_tokens = usage
                                .cached_tokens
                                .saturating_add(u32::try_from(cached).unwrap_or(u32::MAX));
                        }
                    }
                    DriverEvent::Failed { message } => {
                        failed_message = Some(message);
                    }
                    DriverEvent::Progress { .. } | DriverEvent::Completed { .. } => {}
                }
            }

            let run_result = run_handle.await;
            _cancel_guard.armed = false;
            let run_result = run_result.map_err(|err| format!("driver task panicked: {err}"))?;

            match run_result {
                Ok(()) => Ok(LlmResponse {
                    output: LlmTurnOutput::FinalAnswer(answer),
                    usage,
                }),
                Err(DriverError::QuotaExhausted { message, reset_at }) => match reset_at {
                    Some(ts) => Err(format!("quota_exhausted (reset_at {ts}): {message}")),
                    None => Err(format!("quota_exhausted: {message}")),
                },
                Err(DriverError::Cancelled) => Err("driver run cancelled".to_string()),
                Err(err) => {
                    if let Some(detail) = failed_message {
                        Err(format!("{err}: {detail}"))
                    } else {
                        Err(err.to_string())
                    }
                }
            }
        })
    }
}

struct CancelOnDrop {
    driver: Arc<dyn Driver>,
    handle: tokio::task::AbortHandle,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            // Kill the driver process group synchronously before aborting the
            // run task so cancellation never leaves an orphaned CLI tree.
            self.driver.request_cancel();
        }
        self.handle.abort();
    }
}

fn sandbox_config_for(kind: DriverKind) -> Result<Option<DriverSandboxConfig>, String> {
    if kind == DriverKind::Api {
        return Ok(None);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is unset; refusing to run an unsandboxed driver".to_string())?;
    let worktree =
        std::env::current_dir().map_err(|err| format!("cannot resolve driver worktree: {err}"))?;
    let (credential_path, credential_home_path) = match kind {
        DriverKind::Claude => (home.join(".claude"), PathBuf::from(".claude")),
        DriverKind::Codex => (home.join(".codex"), PathBuf::from(".codex")),
        DriverKind::Agy => (home.join(".gemini"), PathBuf::from(".gemini")),
        DriverKind::Opencode => (
            home.join(".local/share/opencode/auth.json"),
            PathBuf::from(".local/share/opencode/auth.json"),
        ),
        DriverKind::Api => unreachable!(),
    };
    let mut config = DriverSandboxConfig::new(worktree, credential_path, credential_home_path);
    config.share_network = true;
    Ok(Some(config))
}

/// Parses a driver name (`claude`, `codex`, `agy`, `opencode`, `api`).
pub fn parse_driver_kind(name: &str) -> Option<DriverKind> {
    match name.trim().to_ascii_lowercase().as_str() {
        "claude" => Some(DriverKind::Claude),
        "codex" => Some(DriverKind::Codex),
        "agy" => Some(DriverKind::Agy),
        "opencode" => Some(DriverKind::Opencode),
        "api" => Some(DriverKind::Api),
        _ => None,
    }
}

/// Resolved subscription driver name and backend instance.
pub type ResolvedDriver = (String, Arc<dyn Driver>);

/// Resolves one driver configuration from an explicit name, a configured
/// profile (`.tacet/drivers.toml`), or the first supported CLI on `PATH`.
///
/// Subscription profiles are preferred over an `api` profile in automatic
/// selection; an explicit `api` name/profile always selects the API path.
pub fn resolve_driver_config(
    explicit_driver: Option<&str>,
    drivers_config_path: &Path,
    model_override: Option<String>,
) -> Result<Option<(String, DriverConfig)>, String> {
    let config_from_profile = |name: &str, profile: &tacet_drivers::DriverProfile| {
        let mut config = profile.driver_config();
        if model_override.is_some() {
            config.model.clone_from(&model_override);
        }
        config.sandbox = sandbox_config_for(config.kind)?;
        Ok::<_, String>((name.to_string(), config))
    };
    if let Some(name) = explicit_driver.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(registry) = DriverRegistry::load(drivers_config_path) {
            if let Some(profile) = registry.config().profiles.get(name) {
                return config_from_profile(name, profile).map(Some);
            }
        }
        let kind = parse_driver_kind(name)
            .ok_or_else(|| format!("unknown subscription driver: {name}"))?;
        let config = DriverConfig {
            kind,
            executable: default_executable(kind).to_string(),
            model: model_override,
            extra_args: Vec::new(),
            env: BTreeMap::new(),
            sandbox: sandbox_config_for(kind)?,
        };
        return Ok(Some((name.to_string(), config)));
    }

    if drivers_config_path.exists() {
        if let Ok(registry) = DriverRegistry::load(drivers_config_path) {
            let profiles = &registry.config().profiles;
            let selected = profiles
                .iter()
                .find(|(_, profile)| profile.kind != DriverKind::Api)
                .or_else(|| profiles.iter().next());
            if let Some((profile_name, profile)) = selected {
                return config_from_profile(profile_name, profile).map(Some);
            }
        }
    }

    for (name, kind) in [
        ("claude", DriverKind::Claude),
        ("codex", DriverKind::Codex),
        ("agy", DriverKind::Agy),
        ("opencode", DriverKind::Opencode),
    ] {
        let exe = default_executable(kind);
        if executable_on_path(exe) {
            let config = DriverConfig {
                kind,
                executable: exe.to_string(),
                model: model_override.clone(),
                extra_args: Vec::new(),
                env: BTreeMap::new(),
                sandbox: sandbox_config_for(kind)?,
            };
            return Ok(Some((name.to_string(), config)));
        }
    }

    Ok(None)
}

/// Resolves a driver backend (subscription CLI or optional `api`) from an
/// explicit name, configured profiles, or the first supported CLI on `PATH`.
pub fn resolve_subscription_driver(
    explicit_driver: Option<&str>,
    drivers_config_path: &Path,
    model_override: Option<String>,
) -> Result<Option<ResolvedDriver>, String> {
    let Some((name, config)) =
        resolve_driver_config(explicit_driver, drivers_config_path, model_override)?
    else {
        return Ok(None);
    };
    let driver = build_driver(&config).map_err(|err| err.to_string())?;
    Ok(Some((name, Arc::from(driver))))
}

fn default_executable(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Claude => "claude",
        DriverKind::Codex => "codex",
        DriverKind::Agy => "agy",
        DriverKind::Opencode => "opencode",
        DriverKind::Api => "api",
    }
}

fn executable_on_path(exe: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(exe).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tacet_core::memory::ConversationMessage;

    struct MockDriver {
        kind: DriverKind,
        events: Vec<DriverEvent>,
        result: Result<(), DriverError>,
    }

    impl Driver for MockDriver {
        fn kind(&self) -> DriverKind {
            self.kind
        }

        fn run<'a>(
            &'a self,
            _request: DriverRunRequest,
            events: mpsc::Sender<DriverEvent>,
        ) -> Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>> {
            let emitted = self.events.clone();
            let outcome = match &self.result {
                Ok(()) => Ok(()),
                Err(DriverError::QuotaExhausted { message, reset_at }) => {
                    Err(DriverError::QuotaExhausted {
                        message: message.clone(),
                        reset_at: reset_at.clone(),
                    })
                }
                Err(DriverError::Cancelled) => Err(DriverError::Cancelled),
                Err(err) => Err(DriverError::Io(err.to_string())),
            };
            Box::pin(async move {
                for ev in emitted {
                    let _ = events.send(ev).await;
                }
                outcome
            })
        }

        fn cancel<'a>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn streams_output_and_usage_from_driver() {
        let driver = Arc::new(MockDriver {
            kind: DriverKind::Claude,
            events: vec![
                DriverEvent::Output {
                    text: "Hello ".to_string(),
                },
                DriverEvent::Output {
                    text: "world!".to_string(),
                },
                DriverEvent::Usage {
                    input_tokens: 120,
                    output_tokens: 45,
                    cached_input_tokens: Some(30),
                },
                DriverEvent::Completed { exit_code: 0 },
            ],
            result: Ok(()),
        });

        let provider = DriverLlmProvider::new(driver, PathBuf::from("."), None);
        let history = SessionHistory::with_system_prompt("sys");
        let scratchpad = TurnScratchpad::default();
        let mut streamed = Vec::new();
        let mut on_delta = |chunk: &str| streamed.push(chunk.to_string());

        let resp = provider
            .complete_streaming(
                &history,
                "Say hi",
                &scratchpad,
                &[],
                None,
                Some(&mut on_delta),
            )
            .await
            .expect("driver completion should succeed");

        assert_eq!(streamed, vec!["Hello ", "world!"]);
        assert_eq!(
            resp.output,
            LlmTurnOutput::FinalAnswer("Hello world!".into())
        );
        assert_eq!(resp.usage.prompt_tokens, 120);
        assert_eq!(resp.usage.completion_tokens, 45);
        assert_eq!(resp.usage.cached_tokens, 30);
    }

    #[tokio::test]
    async fn maps_quota_exhausted_without_retrying() {
        let driver = Arc::new(MockDriver {
            kind: DriverKind::Opencode,
            events: vec![],
            result: Err(DriverError::QuotaExhausted {
                message: "usage limit reached".to_string(),
                reset_at: Some("2026-12-21T19:00:00Z".to_string()),
            }),
        });

        let provider = DriverLlmProvider::new(driver, PathBuf::from("."), None);
        let history = SessionHistory::with_system_prompt("sys");
        let scratchpad = TurnScratchpad::default();

        let err = provider
            .complete(&history, "Fix bug", &scratchpad, &[], None)
            .await
            .expect_err("quota exhaustion must fail cleanly");

        assert!(err.contains("quota_exhausted"), "unexpected error: {err}");
        assert!(
            err.contains("2026-12-21T19:00:00Z"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn maps_cancellation_cleanly() {
        let driver = Arc::new(MockDriver {
            kind: DriverKind::Agy,
            events: vec![],
            result: Err(DriverError::Cancelled),
        });

        let provider = DriverLlmProvider::new(driver, PathBuf::from("."), None);
        let history = SessionHistory::with_system_prompt("sys");
        let scratchpad = TurnScratchpad::default();

        let err = provider
            .complete(&history, "Stop me", &scratchpad, &[], None)
            .await
            .expect_err("cancellation must return error");

        assert!(err.contains("cancelled"), "unexpected error: {err}");
    }

    struct BlockingDriver {
        started: Arc<tokio::sync::Notify>,
        dropped: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Driver for BlockingDriver {
        fn kind(&self) -> DriverKind {
            DriverKind::Claude
        }

        fn run<'a>(
            &'a self,
            _request: DriverRunRequest,
            _events: mpsc::Sender<DriverEvent>,
        ) -> Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>> {
            let started = Arc::clone(&self.started);
            let dropped = Arc::clone(&self.dropped);
            struct DropFlag(Arc<std::sync::atomic::AtomicBool>);
            impl Drop for DropFlag {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            Box::pin(async move {
                let _flag = DropFlag(dropped);
                started.notify_one();
                std::future::pending::<()>().await;
                Ok(())
            })
        }

        fn cancel<'a>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn dropping_completion_aborts_driver_run() {
        let started = Arc::new(tokio::sync::Notify::new());
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let driver = Arc::new(BlockingDriver {
            started: Arc::clone(&started),
            dropped: Arc::clone(&dropped),
        });
        let provider = DriverLlmProvider::new(driver, PathBuf::from("."), None);
        let history = SessionHistory::with_system_prompt("sys");
        let scratchpad = TurnScratchpad::default();

        {
            let completion = provider.complete(&history, "Wait", &scratchpad, &[], None);
            tokio::pin!(completion);
            tokio::select! {
                biased;
                _ = started.notified() => {}
                result = &mut completion => panic!("driver completed unexpectedly: {result:?}"),
            }
        }

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !dropped.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("dropping the provider future must abort the driver task");
    }

    #[test]
    fn builds_prompt_with_history_and_nudge() {
        let history = SessionHistory::from_messages(vec![
            ConversationMessage {
                role: ConversationRole::System,
                content: "system prompt".to_string(),
            },
            ConversationMessage {
                role: ConversationRole::User,
                content: "First question".to_string(),
            },
            ConversationMessage {
                role: ConversationRole::Assistant,
                content: "First answer".to_string(),
            },
        ])
        .expect("valid history");

        let prompt = build_driver_prompt(&history, "Follow up", Some("Be brief."));
        assert!(prompt.starts_with("System instructions:\nsystem prompt"));
        assert!(prompt.contains("User: First question"));
        assert!(prompt.contains("Assistant: First answer"));
        assert!(prompt.contains("Follow up"));
        assert!(prompt.contains("Be brief."));
    }

    #[tokio::test]
    async fn driver_provider_forwards_injected_system_instructions_and_scoped_memory() {
        struct CaptureDriver {
            captured_prompt: Arc<std::sync::Mutex<Option<String>>>,
        }

        impl Driver for CaptureDriver {
            fn kind(&self) -> DriverKind {
                DriverKind::Claude
            }

            fn run<'a>(
                &'a self,
                request: DriverRunRequest,
                events: mpsc::Sender<DriverEvent>,
            ) -> Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>> {
                *self.captured_prompt.lock().unwrap() = Some(request.prompt);
                Box::pin(async move {
                    let _ = events
                        .send(DriverEvent::Output {
                            text: "ok".to_string(),
                        })
                        .await;
                    Ok(())
                })
            }

            fn cancel<'a>(
                &'a self,
            ) -> Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>> {
                Box::pin(async { Ok(()) })
            }
        }

        let captured = Arc::new(std::sync::Mutex::new(None));
        let provider = DriverLlmProvider::new(
            Arc::new(CaptureDriver {
                captured_prompt: Arc::clone(&captured),
            }),
            PathBuf::from("."),
            Some("claude-sonnet-4".to_string()),
        );
        let history = SessionHistory::from_messages(vec![ConversationMessage {
            role: ConversationRole::System,
            content: "Base prompt.\n\n## Active Agent Profile\n- Instructions: Be concise.\n\n## Scoped Long-Term Memory\n- [fact|alpha] User prefers French.".to_string(),
        }])
        .expect("valid history");
        let scratchpad = TurnScratchpad::new();

        let response = provider
            .complete(&history, "Hello", &scratchpad, &[], None)
            .await
            .expect("driver call should succeed");
        assert!(matches!(response.output, LlmTurnOutput::FinalAnswer(ref s) if s == "ok"));

        let prompt = captured
            .lock()
            .unwrap()
            .clone()
            .expect("driver should capture prompt");
        assert!(prompt.starts_with("System instructions:\nBase prompt."));
        assert!(prompt.contains("## Active Agent Profile"));
        assert!(prompt.contains("Instructions: Be concise."));
        assert!(prompt.contains("[fact|alpha] User prefers French."));
        assert!(prompt.contains("Hello"));
    }

    #[test]
    fn resolves_explicit_driver_without_api_key() {
        let missing_cfg = PathBuf::from("/nonexistent/drivers.toml");
        let resolved = resolve_subscription_driver(Some("claude"), &missing_cfg, None)
            .expect("explicit claude driver should resolve")
            .expect("driver should be Some");
        assert_eq!(resolved.0, "claude");
        assert_eq!(resolved.1.kind(), DriverKind::Claude);
    }

    #[test]
    fn resolves_api_driver_explicitly_and_from_config() {
        assert_eq!(parse_driver_kind("api"), Some(DriverKind::Api));
        let path = std::env::temp_dir().join(format!(
            "tacet-daemon-api-drivers-{}.json",
            std::process::id()
        ));
        std::fs::write(
            &path,
            r#"{
                "profiles": {
                    "api-backup": {
                        "kind": "api",
                        "model": "stub-model",
                        "env": {
                            "TACET_API_BASE_URL": "http://127.0.0.1:1/v1",
                            "TACET_API_KEY": "synthetic-placeholder"
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        let configured = resolve_subscription_driver(None, &path, None)
            .expect("configured api profile should resolve")
            .expect("driver should be Some");
        assert_eq!(configured.0, "api-backup");
        assert_eq!(configured.1.kind(), DriverKind::Api);

        let path_explicit = std::env::temp_dir().join(format!(
            "tacet-daemon-api-explicit-{}.json",
            std::process::id()
        ));
        std::fs::write(
            &path_explicit,
            r#"{
                "profiles": {
                    "api": {
                        "kind": "api",
                        "env": {
                            "TACET_API_BASE_URL": "http://127.0.0.1:1/v1",
                            "TACET_API_KEY": "synthetic-placeholder"
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        let explicit = resolve_subscription_driver(Some("api"), &path_explicit, None)
            .expect("explicit api driver should resolve")
            .expect("driver should be Some");
        assert_eq!(explicit.0, "api");
        assert_eq!(explicit.1.kind(), DriverKind::Api);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&path_explicit);
    }
}
