//! Adapter that runs `tacet-daemon` chat turns through a `tacet-drivers` CLI backend.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};

use tacet_core::llm::{LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage};
use tacet_core::memory::{ConversationRole, SessionHistory, TurnScratchpad};
use tacet_core::permissions::{ToolPermissionDecision, ToolPermissionGate};
use tacet_core::redact::redact_secrets;
use tacet_core::tool::ToolSpec;
use tacet_drivers::sandbox::DriverSandboxConfig;
use tacet_drivers::{
    build_driver_with_transport_and_gate, ApiDriver, Driver, DriverConfig, DriverError,
    DriverEvent, DriverKind, DriverQuotaStatus, DriverRegistry, DriverRunRequest, DriverTransport,
};
use tokio::sync::mpsc;

/// Maximum number of Unicode scalar values of system instructions included in
/// prompts sent to subscription CLI/ACP drivers.
pub const MAX_DRIVER_SYSTEM_PROMPT_CHARS: usize = 8_000;

/// Permission gate passed to ACP drivers at startup and bound to the daemon's
/// `ApprovalManager` once `Daemon::serve` initializes it.
///
/// Fails closed (denies by default) until bound or when no interactive approval
/// gate is configured.
#[derive(Clone, Default)]
pub struct DaemonPermissionGateSlot {
    inner: Arc<StdMutex<Option<Arc<dyn ToolPermissionGate>>>>,
}

impl DaemonPermissionGateSlot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the live interactive permission gate.
    pub fn bind(&self, gate: Arc<dyn ToolPermissionGate>) {
        *self.inner.lock().unwrap_or_else(|p| p.into_inner()) = Some(gate);
    }

    fn current(&self) -> Option<Arc<dyn ToolPermissionGate>> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl ToolPermissionGate for DaemonPermissionGateSlot {
    fn check<'a>(
        &'a self,
        tool_name: &'a str,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = ToolPermissionDecision> + Send + 'a>> {
        let gate = self.current();
        let tool_name = tool_name.to_string();
        let arguments_json = arguments_json.to_string();
        Box::pin(async move {
            match gate {
                Some(inner) => inner.check(&tool_name, &arguments_json).await,
                None => ToolPermissionDecision::Deny(
                    "permission gate is not initialized (default deny)".to_string(),
                ),
            }
        })
    }
}

/// Read-only status snapshot for one driver kind exposed by `GET /v1/drivers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverStatusSnapshot {
    pub configured: bool,
    pub active: bool,
    pub transport: Option<DriverTransport>,
    pub quota: Option<DriverQuotaStatus>,
}

#[derive(Default)]
struct DriverStateInner {
    registry: DriverRegistry,
    quotas: BTreeMap<String, DriverQuotaStatus>,
    transports: BTreeMap<String, DriverTransport>,
    active_driver: Option<String>,
    active_kind: Option<DriverKind>,
}

/// Shared driver registry and live per-driver quota/transport state.
#[derive(Clone, Default)]
pub struct SharedDriverState {
    inner: Arc<StdMutex<DriverStateInner>>,
}

impl SharedDriverState {
    /// Loads a registry from `path`, falling back to an empty registry if the
    /// file is absent or unreadable.
    pub fn from_config_path(path: &Path) -> Self {
        let registry = DriverRegistry::load(path).unwrap_or_default();
        Self::from_registry(registry)
    }

    /// Creates shared state backed by an existing [`DriverRegistry`].
    pub fn from_registry(registry: DriverRegistry) -> Self {
        Self {
            inner: Arc::new(StdMutex::new(DriverStateInner {
                registry,
                ..DriverStateInner::default()
            })),
        }
    }

    /// Records the active daemon driver name, kind, and resolved transport.
    pub fn set_active(
        &self,
        name: impl Into<String>,
        kind: DriverKind,
        transport: DriverTransport,
    ) {
        let name = name.into();
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.active_driver = Some(name.clone());
        inner.active_kind = Some(kind);
        inner.transports.insert(name, transport);
    }

    /// Records a driver error, updating quota state only for
    /// [`DriverError::QuotaExhausted`]. Returns `true` when quota state changed.
    pub fn record_error(&self, name: &str, kind: DriverKind, error: &DriverError) -> bool {
        let Some(status) = DriverQuotaStatus::from_driver_error(error) else {
            return false;
        };
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let _ = inner.registry.record_error(name, error);
        inner.quotas.insert(name.to_string(), status.clone());
        inner
            .quotas
            .insert(driver_kind_key(kind).to_string(), status);
        true
    }

    /// Clears exhausted quota state for `name` (and its `kind` fallback key).
    pub fn mark_available(&self, name: &str, kind: DriverKind) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.registry.mark_available(name);
        inner.quotas.remove(name);
        inner.quotas.remove(driver_kind_key(kind));
    }

    /// Returns the current status snapshot for one driver `kind`.
    pub fn status_for_kind(&self, kind: DriverKind) -> DriverStatusSnapshot {
        let inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let profiles: Vec<(&String, &tacet_drivers::DriverProfile)> = inner
            .registry
            .config()
            .profiles
            .iter()
            .filter(|(_, profile)| profile.kind == kind)
            .collect();
        let configured = !profiles.is_empty();
        let active = inner.active_kind == Some(kind)
            || inner.active_driver.as_ref().is_some_and(|name| {
                name == driver_kind_key(kind) || profiles.iter().any(|(p, _)| *p == name)
            });

        let transport = inner
            .active_driver
            .as_ref()
            .filter(|name| {
                inner.active_kind == Some(kind)
                    || *name == driver_kind_key(kind)
                    || profiles.iter().any(|(p, _)| *p == *name)
            })
            .and_then(|name| inner.transports.get(name).copied())
            .or_else(|| profiles.first().map(|(_, profile)| profile.transport));

        let quota = if kind == DriverKind::Api {
            None
        } else {
            let exhausted = profiles
                .iter()
                .find_map(|(name, _)| {
                    let status = inner.registry.quota_status(name);
                    if !status.is_available() {
                        Some(status)
                    } else {
                        inner
                            .quotas
                            .get(name.as_str())
                            .filter(|s| !s.is_available())
                            .cloned()
                    }
                })
                .or_else(|| {
                    inner
                        .quotas
                        .get(driver_kind_key(kind))
                        .filter(|s| !s.is_available())
                        .cloned()
                });
            if let Some(status) = exhausted {
                Some(status)
            } else if configured || active {
                Some(DriverQuotaStatus::Available)
            } else {
                None
            }
        };

        DriverStatusSnapshot {
            configured,
            active,
            transport,
            quota,
        }
    }
}

fn driver_kind_key(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Claude => "claude",
        DriverKind::Codex => "codex",
        DriverKind::Agy => "agy",
        DriverKind::Opencode => "opencode",
        DriverKind::Api => "api",
    }
}

/// Wraps a [`Driver`] as an [`LlmProvider`] so `tacet-daemon` can stream chat
/// turns through an authenticated subscription CLI without an API key.
pub struct DriverLlmProvider {
    driver: Arc<dyn Driver>,
    workdir: PathBuf,
    model: Option<String>,
    driver_name: Option<String>,
    driver_state: Option<SharedDriverState>,
}

impl DriverLlmProvider {
    pub fn new(driver: Arc<dyn Driver>, workdir: PathBuf, model: Option<String>) -> Self {
        Self {
            driver,
            workdir,
            model,
            driver_name: None,
            driver_state: None,
        }
    }

    /// Attaches shared driver state so quota exhaustion errors are recorded
    /// immediately and exposed via `GET /v1/drivers`.
    pub fn with_driver_state(mut self, name: impl Into<String>, state: SharedDriverState) -> Self {
        self.driver_name = Some(name.into());
        self.driver_state = Some(state);
        self
    }

    pub fn driver_kind(&self) -> DriverKind {
        self.driver.kind()
    }

    /// Cancels any active run on the underlying CLI driver.
    pub async fn cancel(&self) -> Result<(), DriverError> {
        self.driver.cancel().await
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let truncated: String = text.chars().take(max_chars).collect();
    format!("{}…", truncated.trim_end())
}

/// Formats a compact prompt from system instructions, conversation history,
/// and current user input.
///
/// System instructions are redacted for secrets and bounded to
/// [`MAX_DRIVER_SYSTEM_PROMPT_CHARS`] so subscription CLI/ACP drivers receive
/// assistant instructions cleanly without unbounded payloads or secret leaks.
pub fn build_driver_prompt(
    history: &SessionHistory,
    current_user_input: &str,
    nudge: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    let messages = history.messages();

    let system_chunks: Vec<String> = messages
        .iter()
        .filter(|m| m.role == ConversationRole::System)
        .map(|m| m.content.trim())
        .filter(|s| !s.is_empty())
        .map(redact_secrets)
        .collect();
    if !system_chunks.is_empty() {
        let joined = system_chunks.join("\n\n");
        let bounded = truncate_chars(&joined, MAX_DRIVER_SYSTEM_PROMPT_CHARS);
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
        let driver_state = self.driver_state.clone();
        let driver_name = self
            .driver_name
            .clone()
            .unwrap_or_else(|| driver_kind_key(self.driver.kind()).to_string());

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
                Err(err @ DriverError::QuotaExhausted { .. }) => {
                    if let Some(state) = driver_state.as_ref() {
                        state.record_error(&driver_name, driver.kind(), &err);
                    }
                    match err {
                        DriverError::QuotaExhausted {
                            message,
                            reset_at: Some(ts),
                        } => Err(format!("quota_exhausted (reset_at {ts}): {message}")),
                        DriverError::QuotaExhausted {
                            message,
                            reset_at: None,
                        } => Err(format!("quota_exhausted: {message}")),
                        _ => unreachable!(),
                    }
                }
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

#[cfg(target_os = "linux")]
pub(crate) fn sandbox_config_for(kind: DriverKind) -> Result<Option<DriverSandboxConfig>, String> {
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

#[cfg(not(target_os = "linux"))]
pub(crate) fn sandbox_config_for(_kind: DriverKind) -> Result<Option<DriverSandboxConfig>, String> {
    // `bwrap` sandboxing is Linux-only. On Windows and macOS, fall back to the
    // driver runner's sanitized environment so the desktop daemon can start.
    Ok(None)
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

/// Stable reason code explaining why a driver was selected at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverSelectionReason {
    /// Explicit `TACET_DRIVER` environment variable/profile name.
    EnvOverride,
    /// First configured profile in `.tacet/drivers.json`.
    Profile,
    /// Reserved profile written by the Settings driver selector.
    SavedSelection,
    /// First authenticated subscription CLI found on `PATH`.
    DetectedCli,
    /// `TACET_API_KEY` fallback after no CLI/profile was available.
    ApiKeyFallback,
    /// Updated at runtime through `PUT /v1/settings/driver`.
    SettingsSelection,
    /// Reason unknown (for example a manually constructed `DaemonConfig`).
    Unknown,
}

impl DriverSelectionReason {
    /// Stable lowercase identifier returned by `GET /v1/settings`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EnvOverride => "env_override",
            Self::Profile => "profile",
            Self::SavedSelection => "saved_selection",
            Self::DetectedCli => "detected_cli",
            Self::ApiKeyFallback => "api_key_fallback",
            Self::SettingsSelection => "settings_selection",
            Self::Unknown => "unknown",
        }
    }
}

/// Canonical lowercase name for a driver kind (`claude`, `codex`, `agy`,
/// `opencode`, `api`).
pub(crate) fn driver_kind_name(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Claude => "claude",
        DriverKind::Codex => "codex",
        DriverKind::Agy => "agy",
        DriverKind::Opencode => "opencode",
        DriverKind::Api => "api",
    }
}

/// Builds the static driver configuration for one profile, applying an
/// optional model override and the platform sandbox settings.
pub(crate) fn profile_driver_config(
    profile: &tacet_drivers::DriverProfile,
    model_override: Option<String>,
) -> Result<DriverConfig, String> {
    let mut config = profile.driver_config();
    if model_override.is_some() {
        config.model = model_override;
    }
    config.sandbox = sandbox_config_for(config.kind)?;
    Ok(config)
}

/// Complete result of driver resolution including why it was selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDriverSelection {
    pub name: String,
    pub config: DriverConfig,
    pub transport: DriverTransport,
    pub reason: DriverSelectionReason,
}

/// Resolves the effective model for the automatic API-key fallback:
/// explicit model (`TACET_MODEL`) > provider default > engine default.
pub fn resolve_api_fallback_model(
    drivers_config_path: &Path,
    explicit_model: Option<String>,
    settings_model: &str,
) -> String {
    explicit_model
        .or_else(|| {
            DriverRegistry::load(drivers_config_path)
                .ok()
                .and_then(|registry| {
                    registry
                        .config()
                        .default_model_for(DriverKind::Api)
                        .map(str::to_string)
                })
        })
        .unwrap_or_else(|| settings_model.to_string())
}

/// Resolves one driver configuration and its requested transport policy from an
/// explicit name, a configured profile (`.tacet/drivers.json`), or the first
/// supported CLI on `PATH`.
///
/// Subscription profiles are preferred over an `api` profile in automatic
/// selection; an explicit active profile, settings-saved profile, or `api`
/// name/profile selects the requested backend.
pub fn resolve_driver_selection_with_transport(
    explicit_driver: Option<&str>,
    drivers_config_path: &Path,
    model_override: Option<String>,
) -> Result<Option<ResolvedDriverSelection>, String> {
    let loaded_config = drivers_config_path
        .exists()
        .then(|| DriverRegistry::load(drivers_config_path).ok())
        .flatten();
    let default_model_for = |kind: DriverKind| -> Option<String> {
        loaded_config
            .as_ref()
            .and_then(|registry| registry.config().default_model_for(kind))
            .map(str::to_string)
    };
    let config_from_profile =
        |name: &str, profile: &tacet_drivers::DriverProfile, reason: DriverSelectionReason| {
            let mut config = profile_driver_config(profile, model_override.clone())?;
            if config.model.is_none() {
                config.model = default_model_for(config.kind);
            }
            let active_name = if reason == DriverSelectionReason::SavedSelection {
                driver_kind_name(config.kind)
            } else {
                name
            };
            Ok::<_, String>(ResolvedDriverSelection {
                name: active_name.to_string(),
                config,
                transport: profile.transport,
                reason,
            })
        };
    if let Some(name) = explicit_driver.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(registry) = loaded_config.as_ref() {
            if let Some(profile) = registry.config().profiles.get(name) {
                return config_from_profile(name, profile, DriverSelectionReason::EnvOverride)
                    .map(Some);
            }
        }
        let kind = parse_driver_kind(name)
            .ok_or_else(|| format!("unknown subscription driver: {name}"))?;
        let config = DriverConfig {
            kind,
            executable: default_executable(kind).to_string(),
            model: model_override.or_else(|| default_model_for(kind)),
            extra_args: Vec::new(),
            env: BTreeMap::new(),
            sandbox: sandbox_config_for(kind)?,
        };
        return Ok(Some(ResolvedDriverSelection {
            name: name.to_string(),
            config,
            transport: DriverTransport::Auto,
            reason: DriverSelectionReason::EnvOverride,
        }));
    }

    if let Some(registry) = loaded_config.as_ref() {
        let profiles = &registry.config().profiles;
        if let Some(active) = registry
            .config()
            .active
            .as_deref()
            .filter(|name| profiles.contains_key(*name))
        {
            let reason = if active == tacet_drivers::SETTINGS_SELECTED_PROFILE_NAME {
                DriverSelectionReason::SavedSelection
            } else {
                DriverSelectionReason::Profile
            };
            return config_from_profile(active, &profiles[active], reason).map(Some);
        }
        let selected = profiles
            .iter()
            .find(|(_, profile)| profile.kind != DriverKind::Api)
            .or_else(|| profiles.iter().next());
        if let Some((profile_name, profile)) = selected {
            let reason = if profile_name.as_str() == tacet_drivers::SETTINGS_SELECTED_PROFILE_NAME {
                DriverSelectionReason::SavedSelection
            } else {
                DriverSelectionReason::Profile
            };
            return config_from_profile(profile_name, profile, reason).map(Some);
        }
    }

    for (name, kind) in [
        ("claude", DriverKind::Claude),
        ("codex", DriverKind::Codex),
        ("agy", DriverKind::Agy),
        ("opencode", DriverKind::Opencode),
    ] {
        let exe = default_executable(kind);
        if tacet_drivers::executable_on_path(exe) {
            let config = DriverConfig {
                kind,
                executable: exe.to_string(),
                model: model_override.clone().or_else(|| default_model_for(kind)),
                extra_args: Vec::new(),
                env: BTreeMap::new(),
                sandbox: sandbox_config_for(kind)?,
            };
            return Ok(Some(ResolvedDriverSelection {
                name: name.to_string(),
                config,
                transport: DriverTransport::Auto,
                reason: DriverSelectionReason::DetectedCli,
            }));
        }
    }

    Ok(None)
}

/// Compatibility wrapper returning `(name, config, transport)` without reason.
pub fn resolve_driver_config_with_transport(
    explicit_driver: Option<&str>,
    drivers_config_path: &Path,
    model_override: Option<String>,
) -> Result<Option<(String, DriverConfig, DriverTransport)>, String> {
    Ok(resolve_driver_selection_with_transport(
        explicit_driver,
        drivers_config_path,
        model_override,
    )?
    .map(|selection| (selection.name, selection.config, selection.transport)))
}

/// Resolves one driver configuration from an explicit name, a configured
/// profile (`.tacet/drivers.json`), or the first supported CLI on `PATH`.
pub fn resolve_driver_config(
    explicit_driver: Option<&str>,
    drivers_config_path: &Path,
    model_override: Option<String>,
) -> Result<Option<(String, DriverConfig)>, String> {
    resolve_driver_config_with_transport(explicit_driver, drivers_config_path, model_override)
        .map(|opt| opt.map(|(name, config, _)| (name, config)))
}

/// Result of building one runnable driver provider.
pub struct BuiltDriverProvider {
    pub provider: Arc<dyn LlmProvider>,
    pub model: Option<String>,
    pub transport: DriverTransport,
}

/// Builds a runnable `LlmProvider` for one resolved driver configuration.
///
/// Subscription CLI/ACP drivers run through [`DriverLlmProvider`]; the optional
/// `api` driver is exposed directly as an [`LlmProvider`] so the engine keeps
/// its native tool loop and permission gate.
pub fn build_driver_provider(
    name: &str,
    config: &DriverConfig,
    transport: DriverTransport,
    workdir: PathBuf,
    driver_state: SharedDriverState,
    permission_gate: Option<Arc<dyn ToolPermissionGate>>,
) -> Result<BuiltDriverProvider, String> {
    if config.kind == DriverKind::Api {
        let driver = ApiDriver::from_config(config).map_err(|err| err.to_string())?;
        let model = Some(driver.model().to_string());
        Ok(BuiltDriverProvider {
            provider: Arc::new(driver),
            model,
            transport: DriverTransport::Cli,
        })
    } else {
        let driver = build_driver_with_transport_and_gate(config, transport, permission_gate)
            .map_err(|err| err.to_string())?;
        let model = config.model.clone();
        let provider = DriverLlmProvider::new(Arc::from(driver), workdir, model.clone())
            .with_driver_state(name.to_string(), driver_state);
        Ok(BuiltDriverProvider {
            provider: Arc::new(provider),
            model,
            transport,
        })
    }
}

/// Resolves a driver backend (subscription CLI/ACP or optional `api`), using
/// `DriverTransport::Auto` (or the profile's configured transport) and wiring
/// `gate` for ACP permission requests.
pub fn resolve_subscription_driver_with_gate(
    explicit_driver: Option<&str>,
    drivers_config_path: &Path,
    model_override: Option<String>,
    gate: Option<Arc<dyn ToolPermissionGate>>,
) -> Result<Option<ResolvedDriver>, String> {
    let Some((name, config, transport)) =
        resolve_driver_config_with_transport(explicit_driver, drivers_config_path, model_override)?
    else {
        return Ok(None);
    };
    let driver = build_driver_with_transport_and_gate(&config, transport, gate)
        .map_err(|err| err.to_string())?;
    Ok(Some((name, Arc::from(driver))))
}

/// Resolves a driver backend (subscription CLI/ACP or optional `api`) from an
/// explicit name, configured profiles, or the first supported CLI on `PATH`.
pub fn resolve_subscription_driver(
    explicit_driver: Option<&str>,
    drivers_config_path: &Path,
    model_override: Option<String>,
) -> Result<Option<ResolvedDriver>, String> {
    resolve_subscription_driver_with_gate(
        explicit_driver,
        drivers_config_path,
        model_override,
        None,
    )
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
    fn builds_prompt_with_system_instructions_history_and_nudge() {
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
        let sys_pos = prompt
            .find("System instructions:\nsystem prompt")
            .expect("system instructions must be preserved");
        let hist_pos = prompt
            .find("Conversation history:")
            .expect("history must be included");
        assert!(sys_pos < hist_pos, "system instructions must come first");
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
    fn bounds_and_redacts_system_prompt() {
        let secret = format!("{}-{}", "sk", "abcdefghijklmnopqrstuvwxyz123456");
        let long_sys = format!(
            "Be helpful. Token: {secret}. {}",
            "a".repeat(MAX_DRIVER_SYSTEM_PROMPT_CHARS + 500)
        );
        let history = SessionHistory::from_messages(vec![ConversationMessage {
            role: ConversationRole::System,
            content: long_sys,
        }])
        .expect("valid history");

        let prompt = build_driver_prompt(&history, "Hello", None);
        assert!(!prompt.contains(&secret), "secrets must be redacted");
        assert!(prompt.contains("[redacted]"));
        let sys_section = prompt
            .strip_prefix("System instructions:\n")
            .unwrap()
            .split("\n\nHello")
            .next()
            .unwrap();
        assert!(
            sys_section.chars().count() <= MAX_DRIVER_SYSTEM_PROMPT_CHARS + 1,
            "system prompt must be bounded, got {} chars",
            sys_section.chars().count()
        );
    }

    #[tokio::test]
    async fn permission_gate_slot_denies_by_default_and_delegates_when_bound() {
        let slot = DaemonPermissionGateSlot::new();
        let denied = slot.check("write_file", "{}").await;
        assert!(
            matches!(denied, ToolPermissionDecision::Deny(_)),
            "unbound slot must deny by default, got {denied:?}"
        );

        slot.bind(Arc::new(tacet_core::permissions::AllowAllGate));
        let allowed = slot.check("write_file", "{}").await;
        assert_eq!(allowed, ToolPermissionDecision::Allow);
    }

    #[tokio::test]
    async fn records_quota_exhausted_in_shared_driver_state() {
        let state = SharedDriverState::default();
        let driver = Arc::new(MockDriver {
            kind: DriverKind::Claude,
            events: vec![],
            result: Err(DriverError::QuotaExhausted {
                message: "rate limit exceeded".to_string(),
                reset_at: Some("2026-12-25T00:00:00Z".to_string()),
            }),
        });
        let provider = DriverLlmProvider::new(driver, PathBuf::from("."), None)
            .with_driver_state("claude", state.clone());
        let history = SessionHistory::with_system_prompt("sys");
        let scratchpad = TurnScratchpad::default();

        let err = provider
            .complete(&history, "Hi", &scratchpad, &[], None)
            .await
            .expect_err("quota exhausted must fail");
        assert!(err.contains("quota_exhausted"));

        let snap = state.status_for_kind(DriverKind::Claude);
        assert_eq!(
            snap.quota,
            Some(DriverQuotaStatus::Exhausted {
                reset_at: Some("2026-12-25T00:00:00Z".to_string()),
                message: "rate limit exceeded".to_string(),
            })
        );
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

    #[test]
    fn reports_explicit_profile_and_saved_selection_reasons() {
        let dir = std::env::temp_dir().join(format!(
            "tacet-daemon-selection-reason-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drivers.json");
        std::fs::write(
            &path,
            r#"{"profiles":{"claude-main":{"kind":"claude","model":"claude-opus"}}}"#,
        )
        .unwrap();

        let automatic = resolve_driver_selection_with_transport(None, &path, None)
            .unwrap()
            .expect("profile should resolve");
        assert_eq!(automatic.name, "claude-main");
        assert_eq!(automatic.reason, DriverSelectionReason::Profile);

        let explicit = resolve_driver_selection_with_transport(Some("api"), &path, None)
            .unwrap()
            .expect("explicit api should resolve");
        assert_eq!(explicit.reason, DriverSelectionReason::EnvOverride);
        assert_eq!(explicit.config.kind, DriverKind::Api);

        std::fs::write(
            &path,
            r#"{"profiles":{"claude-main":{"kind":"claude"},"tacet-settings-selected":{"kind":"api","model":"stub-model"}},"active":"tacet-settings-selected"}"#,
        )
        .unwrap();
        let saved = resolve_driver_selection_with_transport(None, &path, None)
            .unwrap()
            .expect("saved selection should resolve");
        assert_eq!(saved.name, "api");
        assert_ne!(saved.name, tacet_drivers::SETTINGS_SELECTED_PROFILE_NAME);
        assert_eq!(saved.config.kind, DriverKind::Api);
        assert_eq!(saved.config.model.as_deref(), Some("stub-model"));
        assert_eq!(saved.reason, DriverSelectionReason::SavedSelection);

        std::fs::write(
            &path,
            r#"{"profiles":{"claude-main":{"kind":"claude"},"tacet-settings-selected":{"kind":"claude"}},"active":"tacet-settings-selected"}"#,
        )
        .unwrap();
        let saved_cli = resolve_driver_selection_with_transport(None, &path, None)
            .unwrap()
            .expect("saved CLI selection should resolve");
        assert_eq!(saved_cli.name, "claude");
        assert_eq!(saved_cli.config.kind, DriverKind::Claude);
        assert_eq!(saved_cli.reason, DriverSelectionReason::SavedSelection);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_default_model_applies_below_explicit_models() {
        let dir = std::env::temp_dir().join(format!(
            "tacet-daemon-default-models-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drivers.json");
        std::fs::write(
            &path,
            r#"{"default_models":{"claude":"claude-sonnet","opencode":"deepseek-v4"},"profiles":{"claude-main":{"kind":"claude"}}}"#,
        )
        .unwrap();

        let inherited = resolve_driver_selection_with_transport(None, &path, None)
            .unwrap()
            .expect("profile should resolve");
        assert_eq!(inherited.name, "claude-main");
        assert_eq!(inherited.config.model.as_deref(), Some("claude-sonnet"));

        let explicit_kind = resolve_driver_selection_with_transport(Some("claude"), &path, None)
            .unwrap()
            .expect("explicit claude should resolve");
        assert_eq!(explicit_kind.config.model.as_deref(), Some("claude-sonnet"));

        let explicit_model = resolve_driver_selection_with_transport(
            Some("claude"),
            &path,
            Some("claude-haiku".into()),
        )
        .unwrap()
        .expect("explicit claude with model should resolve");
        assert_eq!(explicit_model.config.model.as_deref(), Some("claude-haiku"));

        let api_without_default = resolve_driver_selection_with_transport(Some("api"), &path, None)
            .unwrap()
            .expect("explicit api should resolve");
        assert_eq!(api_without_default.config.model, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn api_fallback_model_uses_provider_default_below_explicit_models() {
        let dir = std::env::temp_dir().join(format!(
            "tacet-daemon-api-fallback-models-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drivers.json");
        std::fs::write(&path, r#"{"default_models":{"api":"deepseek-v4"}}"#).unwrap();

        assert_eq!(
            resolve_api_fallback_model(&path, None, "settings-default"),
            "deepseek-v4"
        );
        assert_eq!(
            resolve_api_fallback_model(
                &path,
                Some("explicit-model".to_string()),
                "settings-default",
            ),
            "explicit-model"
        );
        let missing = dir.join("missing.json");
        assert_eq!(
            resolve_api_fallback_model(&missing, None, "settings-default"),
            "settings-default"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
