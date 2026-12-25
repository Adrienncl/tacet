//! Multi-subscription driver registry, JSON config loader, and per-driver quota state.
//!
//! A machine can hold several authenticated subscriptions side by side (for
//! example Claude Max and opencode Go). Each named [`DriverProfile`] carries
//! the backend kind plus optional executable/model overrides, and the
//! [`DriverRegistry`] tracks one [`DriverQuotaStatus`] per profile so an
//! exhausted subscription only pauses its own tasks.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tacet_core::permissions::ToolPermissionGate;

use crate::{
    AcpDriver, AgyDriver, ApiDriver, ClaudeDriver, CodexDriver, Driver, DriverConfig, DriverError,
    DriverKind, DriverTransport, OpencodeDriver,
};

fn default_executable(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Claude => "claude",
        DriverKind::Codex => "codex",
        DriverKind::Agy => "agy",
        DriverKind::Opencode => "opencode",
        DriverKind::Api => "api",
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

/// One named subscription profile (one CLI backend plus optional overrides).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverProfile {
    pub kind: DriverKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub transport: DriverTransport,
}

impl DriverProfile {
    /// Executable used when the profile does not override it.
    pub fn executable(&self) -> &str {
        self.executable
            .as_deref()
            .unwrap_or_else(|| default_executable(self.kind))
    }

    /// Converts this profile into the static config consumed by drivers.
    pub fn driver_config(&self) -> DriverConfig {
        DriverConfig {
            kind: self.kind,
            executable: self.executable().to_string(),
            model: self.model.clone(),
            extra_args: self.extra_args.clone(),
            env: self.env.clone(),
            sandbox: None,
        }
    }

    /// Builds the driver backend described by this profile.
    pub fn build_driver(&self) -> Result<Box<dyn Driver>, DriverError> {
        build_driver_with_transport(&self.driver_config(), self.transport)
    }
}

/// Reserved profile name written by `PUT /v1/settings/driver` so a Settings
/// selection persists across daemon restarts.
pub const SETTINGS_SELECTED_PROFILE_NAME: &str = "tacet-settings-selected";

/// Named subscription profiles loaded from `.tacet/drivers.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriversConfig {
    #[serde(default)]
    pub profiles: BTreeMap<String, DriverProfile>,
    /// Optional profile name selected explicitly (for example the reserved
    /// Settings selection profile). Must reference one of `profiles`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    /// Optional default model per driver kind (`claude`, `codex`, `agy`,
    /// `opencode`, `api`). Absent means the driver CLI chooses automatically.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub default_models: BTreeMap<String, String>,
}

static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

impl DriversConfig {
    /// Parses a JSON config document describing all named subscriptions.
    pub fn from_json(json: &str) -> Result<Self, DriverError> {
        serde_json::from_str(json)
            .map_err(|error| DriverError::Io(format!("invalid drivers config: {error}")))
    }

    /// Loads a JSON config file such as `.tacet/drivers.json`.
    pub fn load(path: &Path) -> Result<Self, DriverError> {
        let content = std::fs::read_to_string(path).map_err(|error| {
            DriverError::Io(format!("failed to read {}: {error}", path.display()))
        })?;
        Self::from_json(&content)
    }

    /// Atomically persists this config as owner-only JSON (mode `0600` on Unix).
    pub fn save(&self, path: &Path) -> Result<(), DriverError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|error| {
                DriverError::Io(format!(
                    "failed to create drivers config directory: {error}"
                ))
            })?;
        }
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| DriverError::Io(format!("invalid drivers config: {error}")))?;
        let file_name = path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| DriverError::Io("drivers config path has no file name".to_string()))?;
        let tmp_nonce = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!(
            ".{file_name}.tmp-{}-{tmp_nonce}",
            std::process::id()
        ));
        let write_result = (|| -> std::io::Result<()> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&tmp)?;
            use std::io::Write;
            file.write_all(&bytes)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            drop(file);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
            }
            std::fs::rename(&tmp, path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        write_result
            .map_err(|error| DriverError::Io(format!("failed to save drivers config: {error}")))
    }

    /// Returns the configured default model for `kind`, if one is saved.
    pub fn default_model_for(&self, kind: DriverKind) -> Option<&str> {
        self.default_models
            .get(driver_kind_key(kind))
            .map(|model| model.trim())
            .filter(|model| !model.is_empty())
    }

    /// Saves (`Some`) or clears (`None`, meaning automatic) the default model
    /// for `kind` and returns the stored value.
    pub fn set_default_model(&mut self, kind: DriverKind, model: Option<String>) -> Option<String> {
        let key = driver_kind_key(kind).to_string();
        match model
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            Some(model) => {
                self.default_models.insert(key, model.clone());
                Some(model)
            }
            None => {
                self.default_models.remove(&key);
                None
            }
        }
    }

    /// Creates or replaces the reserved Settings selection profile and points
    /// `active` at it, preserving other profiles in the document.
    pub fn select_driver(&mut self, kind: DriverKind, model: Option<String>) -> String {
        self.profiles.insert(
            SETTINGS_SELECTED_PROFILE_NAME.to_string(),
            DriverProfile {
                kind,
                executable: None,
                model,
                extra_args: Vec::new(),
                env: BTreeMap::new(),
                transport: DriverTransport::Auto,
            },
        );
        self.active = Some(SETTINGS_SELECTED_PROFILE_NAME.to_string());
        SETTINGS_SELECTED_PROFILE_NAME.to_string()
    }

    /// Builds the driver for the named profile, if present.
    pub fn build_driver(&self, name: &str) -> Result<Box<dyn Driver>, DriverError> {
        let profile = self
            .profiles
            .get(name)
            .ok_or_else(|| DriverError::Io(format!("unknown driver profile '{name}'")))?;
        profile.build_driver()
    }
}

/// Quota status tracked independently for one subscription profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DriverQuotaStatus {
    Available,
    Exhausted {
        reset_at: Option<String>,
        message: String,
    },
}

impl DriverQuotaStatus {
    /// Returns `true` when the subscription can accept a new run.
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    /// Marks the subscription as exhausted until `reset_at` (or manual reset).
    pub fn mark_exhausted(&mut self, reset_at: Option<String>, message: impl Into<String>) {
        *self = Self::Exhausted {
            reset_at,
            message: message.into(),
        };
    }

    /// Clears an exhausted state once the quota reset is reached.
    pub fn mark_available(&mut self) {
        *self = Self::Available;
    }

    /// Converts a driver quota error into an exhausted status; other errors
    /// leaving the quota untouched return `None`.
    pub fn from_driver_error(error: &DriverError) -> Option<Self> {
        match error {
            DriverError::QuotaExhausted { reset_at, message } => Some(Self::Exhausted {
                reset_at: reset_at.clone(),
                message: message.clone(),
            }),
            _ => None,
        }
    }
}

/// Registry of named subscription profiles with per-profile quota state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriverRegistry {
    config: DriversConfig,
    quota: BTreeMap<String, DriverQuotaStatus>,
}

impl DriverRegistry {
    /// Creates an empty registry where every profile starts [`DriverQuotaStatus::Available`].
    pub fn new(config: DriversConfig) -> Self {
        Self {
            config,
            quota: BTreeMap::new(),
        }
    }

    /// Loads profiles from a JSON config file.
    pub fn load(path: &Path) -> Result<Self, DriverError> {
        Ok(Self::new(DriversConfig::load(path)?))
    }

    /// Access the underlying multi-profile configuration.
    pub fn config(&self) -> &DriversConfig {
        &self.config
    }

    /// Quota status for a profile; unknown profiles report `Available`.
    pub fn quota_status(&self, name: &str) -> DriverQuotaStatus {
        self.quota
            .get(name)
            .cloned()
            .unwrap_or(DriverQuotaStatus::Available)
    }

    /// Whether a profile is currently allowed to run (unknown profiles are not).
    pub fn is_available(&self, name: &str) -> bool {
        self.config.profiles.contains_key(name) && self.quota_status(name).is_available()
    }

    /// Marks one profile exhausted without affecting other subscriptions.
    pub fn mark_exhausted(
        &mut self,
        name: &str,
        reset_at: Option<String>,
        message: impl Into<String>,
    ) -> Result<(), DriverError> {
        if !self.config.profiles.contains_key(name) {
            return Err(DriverError::Io(format!("unknown driver profile '{name}'")));
        }
        self.quota
            .entry(name.to_string())
            .or_insert(DriverQuotaStatus::Available)
            .mark_exhausted(reset_at, message);
        Ok(())
    }

    /// Marks the profile exhausted only when `error` is a quota error.
    /// Returns `true` when the quota state changed.
    pub fn record_error(&mut self, name: &str, error: &DriverError) -> Result<bool, DriverError> {
        let Some(status) = DriverQuotaStatus::from_driver_error(error) else {
            return Ok(false);
        };
        if !self.config.profiles.contains_key(name) {
            return Err(DriverError::Io(format!("unknown driver profile '{name}'")));
        }
        self.quota.insert(name.to_string(), status);
        Ok(true)
    }

    /// Restores a profile to `Available` after its quota reset.
    pub fn mark_available(&mut self, name: &str) {
        self.quota.remove(name);
    }

    /// Builds the driver for the named profile when its quota is available.
    pub fn build_driver(&self, name: &str) -> Result<Box<dyn Driver>, DriverError> {
        if !self.config.profiles.contains_key(name) {
            return Err(DriverError::Io(format!("unknown driver profile '{name}'")));
        }
        if let DriverQuotaStatus::Exhausted { reset_at, message } = self.quota_status(name) {
            return Err(DriverError::QuotaExhausted { reset_at, message });
        }
        self.config.build_driver(name)
    }
}

fn find_executable(binary: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    crate::executable::resolve_executable(binary, path)
}

/// Resolves an ACP-capable executable and leading subcommand args for `kind`
/// against `path` (typically `std::env::var_os("PATH")`).
pub fn resolve_acp_command(
    kind: DriverKind,
    path: Option<&OsStr>,
) -> Option<(String, Vec<String>)> {
    let (binary, args): (&str, &[&str]) = match kind {
        DriverKind::Claude => ("claude-code-acp", &[]),
        DriverKind::Codex => ("codex-acp", &[]),
        DriverKind::Opencode => ("opencode", &["acp"]),
        DriverKind::Agy => ("agy-acp", &[]),
        DriverKind::Api => return None,
    };
    let resolved = find_executable(binary, path)?;
    Some((
        resolved.to_string_lossy().into_owned(),
        args.iter().map(|arg| (*arg).to_string()).collect(),
    ))
}

/// Factory building the concrete driver backend for one static config using
/// the requested transport policy (`Auto` prefers ACP and falls back to CLI).
pub fn build_driver_with_transport(
    config: &DriverConfig,
    transport: DriverTransport,
) -> Result<Box<dyn Driver>, DriverError> {
    build_driver_with_transport_and_gate(config, transport, None)
}

/// Like [`build_driver_with_transport`], attaching an interactive
/// [`ToolPermissionGate`] when the resolved backend uses ACP.
pub fn build_driver_with_transport_and_gate(
    config: &DriverConfig,
    transport: DriverTransport,
    gate: Option<Arc<dyn ToolPermissionGate>>,
) -> Result<Box<dyn Driver>, DriverError> {
    let path = env::var_os("PATH");
    build_driver_with_transport_in(config, transport, gate, path.as_deref())
}

fn build_driver_with_transport_in(
    config: &DriverConfig,
    transport: DriverTransport,
    gate: Option<Arc<dyn ToolPermissionGate>>,
    path: Option<&OsStr>,
) -> Result<Box<dyn Driver>, DriverError> {
    if config.kind == DriverKind::Api {
        return build_driver(config);
    }
    let make_acp = |executable: String, mut args: Vec<String>| -> Box<dyn Driver> {
        args.extend(config.extra_args.iter().cloned());
        let mut acp_config = config.clone();
        acp_config.executable = executable;
        acp_config.extra_args = args;
        let driver = AcpDriver::new(acp_config);
        match gate {
            Some(gate) => Box::new(driver.with_permission_gate(gate)),
            None => Box::new(driver),
        }
    };
    match transport {
        DriverTransport::Cli => build_driver(config),
        DriverTransport::Auto => {
            if let Some((executable, args)) = resolve_acp_command(config.kind, path) {
                Ok(make_acp(executable, args))
            } else {
                build_driver(config)
            }
        }
        DriverTransport::Acp => {
            let Some((executable, args)) = resolve_acp_command(config.kind, path) else {
                return Err(DriverError::Spawn {
                    command: config.executable.clone(),
                    message: format!(
                        "ACP transport required for {:?} but no ACP binary found on PATH",
                        config.kind
                    ),
                });
            };
            Ok(make_acp(executable, args))
        }
    }
}

/// Factory building the concrete driver backend for one static config.
///
/// Subscription CLIs and the optional API-key engine are both valid drivers
/// behind the same trait; the API driver requires `TACET_API_KEY` (or a
/// profile env override) and fails cleanly when the key is missing.
pub fn build_driver(config: &DriverConfig) -> Result<Box<dyn Driver>, DriverError> {
    match config.kind {
        DriverKind::Claude => Ok(Box::new(ClaudeDriver::new(config.clone()))),
        DriverKind::Codex => Ok(Box::new(CodexDriver::new(config.clone()))),
        DriverKind::Agy => Ok(Box::new(AgyDriver::new(config.clone()))),
        DriverKind::Opencode => Ok(Box::new(OpencodeDriver::new(config.clone()))),
        DriverKind::Api => {
            ApiDriver::from_config(config).map(|driver| Box::new(driver) as Box<dyn Driver>)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MULTI_PROFILE_JSON: &str = r#"{
        "profiles": {
            "claude-max": {"kind": "claude", "model": "claude-opus"},
            "codex-work": {"kind": "codex", "executable": "/opt/codex/bin/codex"},
            "gemini-ai": {"kind": "agy"},
            "opencode-go": {
                "kind": "opencode",
                "extra_args": ["--verbose"],
                "env": {"TACET_PROFILE": "opencode-go"}
            }
        }
    }"#;

    #[test]
    fn loads_multiple_named_profiles_side_by_side() {
        let config = DriversConfig::from_json(MULTI_PROFILE_JSON).unwrap();
        assert_eq!(config.profiles.len(), 4);
        assert_eq!(config.profiles["claude-max"].kind, DriverKind::Claude);
        assert_eq!(config.profiles["claude-max"].executable(), "claude");
        assert_eq!(
            config.profiles["claude-max"].model.as_deref(),
            Some("claude-opus")
        );
        assert_eq!(
            config.profiles["codex-work"].executable(),
            "/opt/codex/bin/codex"
        );
        assert_eq!(config.profiles["gemini-ai"].executable(), "agy");
        assert_eq!(config.profiles["opencode-go"].executable(), "opencode");
        assert_eq!(config.profiles["opencode-go"].extra_args, vec!["--verbose"]);
        assert_eq!(
            config.profiles["opencode-go"]
                .env
                .get("TACET_PROFILE")
                .map(String::as_str),
            Some("opencode-go")
        );
    }

    #[test]
    fn loads_profiles_from_json_file() {
        let path =
            std::env::temp_dir().join(format!("tacet-drivers-config-{}.json", std::process::id()));
        std::fs::write(&path, MULTI_PROFILE_JSON).unwrap();
        let registry = DriverRegistry::load(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(registry.config().profiles.len(), 4);
        assert!(registry.is_available("claude-max"));
    }

    #[test]
    fn saves_and_selects_active_settings_profile_without_losing_other_profiles() {
        let dir = std::env::temp_dir().join(format!(
            "tacet-drivers-select-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drivers.json");
        std::fs::write(&path, MULTI_PROFILE_JSON).unwrap();

        let mut config = DriversConfig::load(&path).unwrap();
        let selected = config.select_driver(DriverKind::Api, Some("stub-model".to_string()));
        assert_eq!(selected, SETTINGS_SELECTED_PROFILE_NAME);
        assert_eq!(config.active.as_deref(), Some(selected.as_str()));
        config.save(&path).unwrap();

        let reloaded = DriversConfig::load(&path).unwrap();
        assert_eq!(reloaded.profiles.len(), 5);
        assert_eq!(
            reloaded.active.as_deref(),
            Some(SETTINGS_SELECTED_PROFILE_NAME)
        );
        let selected_profile = &reloaded.profiles[SETTINGS_SELECTED_PROFILE_NAME];
        assert_eq!(selected_profile.kind, DriverKind::Api);
        assert_eq!(selected_profile.model.as_deref(), Some("stub-model"));
        assert!(reloaded.profiles.contains_key("claude-max"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn factory_builds_each_subscription_backend() {
        for (kind, expected) in [
            (DriverKind::Claude, DriverKind::Claude),
            (DriverKind::Codex, DriverKind::Codex),
            (DriverKind::Agy, DriverKind::Agy),
            (DriverKind::Opencode, DriverKind::Opencode),
        ] {
            let config = DriverConfig {
                kind,
                executable: default_executable(kind).to_string(),
                model: Some("model-x".to_string()),
                extra_args: vec!["--flag".to_string()],
                env: BTreeMap::from([("TACET_PROFILE".to_string(), "test".to_string())]),
                sandbox: None,
            };
            let driver = build_driver(&config).unwrap();
            assert_eq!(driver.kind(), expected);
        }
        let api = DriverConfig {
            kind: DriverKind::Api,
            executable: "api".to_string(),
            model: Some("stub-model".to_string()),
            extra_args: Vec::new(),
            env: BTreeMap::from([
                (
                    "TACET_API_BASE_URL".to_string(),
                    "http://127.0.0.1:1/v1".to_string(),
                ),
                (
                    "TACET_API_KEY".to_string(),
                    "synthetic-placeholder".to_string(),
                ),
            ]),
            sandbox: None,
        };
        assert_eq!(build_driver(&api).unwrap().kind(), DriverKind::Api);
    }

    #[test]
    fn quota_state_is_tracked_per_profile() {
        let config = DriversConfig::from_json(MULTI_PROFILE_JSON).unwrap();
        let mut registry = DriverRegistry::new(config);
        assert!(registry.is_available("claude-max"));
        assert!(registry.is_available("opencode-go"));

        registry
            .mark_exhausted(
                "claude-max",
                Some("2026-12-22T00:00:00Z".to_string()),
                "usage limit reached",
            )
            .unwrap();
        assert!(!registry.is_available("claude-max"));
        assert!(registry.is_available("opencode-go"));
        assert_eq!(
            registry.quota_status("claude-max"),
            DriverQuotaStatus::Exhausted {
                reset_at: Some("2026-12-22T00:00:00Z".to_string()),
                message: "usage limit reached".to_string(),
            }
        );
        assert!(matches!(
            registry.build_driver("claude-max"),
            Err(DriverError::QuotaExhausted { .. })
        ));
        assert_eq!(
            registry.build_driver("opencode-go").unwrap().kind(),
            DriverKind::Opencode
        );

        registry.mark_available("claude-max");
        assert!(registry.is_available("claude-max"));
        assert_eq!(
            registry.quota_status("claude-max"),
            DriverQuotaStatus::Available
        );
        assert!(registry.mark_exhausted("missing", None, "nope").is_err());
        assert!(!registry.is_available("missing"));
    }

    #[test]
    fn quota_error_marks_state_and_other_errors_do_not() {
        let config = DriversConfig::from_json(MULTI_PROFILE_JSON).unwrap();
        let mut registry = DriverRegistry::new(config);
        let non_quota = DriverError::Exit {
            code: Some(1),
            message: "compilation failed".to_string(),
        };
        assert!(!registry.record_error("gemini-ai", &non_quota).unwrap());
        assert!(registry.is_available("gemini-ai"));

        let quota = DriverError::QuotaExhausted {
            reset_at: Some("2 hours".to_string()),
            message: "rate limit exceeded".to_string(),
        };
        assert!(registry.record_error("gemini-ai", &quota).unwrap());
        assert!(!registry.is_available("gemini-ai"));
        assert_eq!(
            registry.quota_status("gemini-ai"),
            DriverQuotaStatus::Exhausted {
                reset_at: Some("2 hours".to_string()),
                message: "rate limit exceeded".to_string(),
            }
        );
        assert_eq!(DriverQuotaStatus::from_driver_error(&non_quota), None);
    }

    #[test]
    fn default_models_round_trip_and_clear_to_automatic() {
        let mut config = DriversConfig::default();
        assert_eq!(config.default_model_for(DriverKind::Claude), None);
        assert_eq!(
            config.set_default_model(DriverKind::Claude, Some(" claude-sonnet ".to_string())),
            Some("claude-sonnet".to_string())
        );
        assert_eq!(
            config.default_model_for(DriverKind::Claude),
            Some("claude-sonnet")
        );
        let json = serde_json::to_string(&config).unwrap();
        let reloaded = DriversConfig::from_json(&json).unwrap();
        assert_eq!(
            reloaded.default_model_for(DriverKind::Claude),
            Some("claude-sonnet")
        );
        assert_eq!(reloaded.default_model_for(DriverKind::Agy), None);
        let mut reloaded = reloaded;
        assert_eq!(reloaded.set_default_model(DriverKind::Claude, None), None);
        assert_eq!(reloaded.default_model_for(DriverKind::Claude), None);
        assert!(!serde_json::to_string(&reloaded)
            .unwrap()
            .contains("default_models"));
    }

    #[test]
    fn transport_auto_prefers_acp_and_falls_back_to_cli() {
        let dir = std::env::temp_dir().join(format!("tacet-acp-resolve-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(windows)]
        let acp_bin = dir.join("claude-code-acp.cmd");
        #[cfg(not(windows))]
        let acp_bin = dir.join("claude-code-acp");
        #[cfg(windows)]
        std::fs::write(&acp_bin, "@echo off\r\nexit /b 0\r\n").unwrap();
        #[cfg(not(windows))]
        std::fs::write(&acp_bin, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&acp_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path_with_acp = env::join_paths([&dir]).unwrap();
        let empty_path = OsStr::new("");

        let config = DriverConfig {
            kind: DriverKind::Claude,
            executable: "claude".into(),
            model: None,
            extra_args: Vec::new(),
            env: BTreeMap::new(),
            sandbox: None,
        };

        // Auto with ACP binary on PATH -> Acp
        let d_acp = build_driver_with_transport_in(
            &config,
            DriverTransport::Auto,
            None,
            Some(path_with_acp.as_os_str()),
        )
        .unwrap();
        assert_eq!(d_acp.kind(), DriverKind::Claude);
        assert_eq!(d_acp.transport(), DriverTransport::Acp);

        // Auto without ACP binary on PATH -> Cli fallback
        let d_cli =
            build_driver_with_transport_in(&config, DriverTransport::Auto, None, Some(empty_path))
                .unwrap();
        assert_eq!(d_cli.kind(), DriverKind::Claude);
        assert_eq!(d_cli.transport(), DriverTransport::Cli);

        // Explicit Cli ignores ACP binary on PATH
        let d_forced_cli = build_driver_with_transport_in(
            &config,
            DriverTransport::Cli,
            None,
            Some(path_with_acp.as_os_str()),
        )
        .unwrap();
        assert_eq!(d_forced_cli.transport(), DriverTransport::Cli);

        // Explicit Acp fails when ACP binary is missing
        let err =
            build_driver_with_transport_in(&config, DriverTransport::Acp, None, Some(empty_path));
        assert!(matches!(err, Err(DriverError::Spawn { .. })));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
