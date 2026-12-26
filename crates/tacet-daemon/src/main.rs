use std::env;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tacet_core::llm::LlmProvider;
use tacet_core::openai::OpenAiCompatibleClient;
use tacet_core::permissions::ToolPermissionGate;
use tacet_core::startup::EffectiveSettings;
use tacet_daemon::{
    build_driver_provider, load_dotenv_from_env, parse_api_bind, parse_approval_timeout,
    parse_session_ttl_secs, resolve_api_fallback_model, resolve_driver_selection_with_transport,
    resolve_notification_config, Daemon, DaemonConfig, DaemonPermissionGateSlot,
    DriverSelectionReason, NotificationConfigStatus, SessionLimits, SharedDriverState,
    DEFAULT_API_MAX_ACTIVE_TURNS, DEFAULT_API_MAX_TASK_PROCESSES, DEFAULT_API_TASK_TIMEOUT,
    DEFAULT_BROWSER_NETWORK_POLICY_PATH, DEFAULT_BROWSER_PROFILES_DIR, DEFAULT_DAEMON_API_BIND,
    DEFAULT_DAEMON_API_TOKEN_PATH, DEFAULT_DAEMON_HEALTH_PATH, DEFAULT_DAEMON_SOCKET_PATH,
    DEFAULT_SCHEDULES_PATH, DEFAULT_SESSION_MAX_TOKENS_PER_DAY, DEFAULT_SESSION_MAX_TURNS_PER_DAY,
    DEFAULT_SHUTDOWN_GRACE, DEFAULT_SYSTEM_PROMPT, DEFAULT_TASK_MAX_RUNS_PER_DAY,
    DEFAULT_TASK_MAX_TOKENS_PER_DAY, DEFAULT_TASK_MAX_TOKENS_PER_TASK,
};
use tacet_drivers::{DriverKind, DriverTransport};

#[tokio::main]
async fn main() {
    let loaded_env_keys = load_dotenv_from_env();

    let base_url =
        env::var("TACET_API_BASE_URL").unwrap_or_else(|_| "https://opencode.ai/zen/go/v1".into());
    let settings = EffectiveSettings::resolve(|name| env::var(name).ok());
    let model = settings.model.clone();
    let explicit_driver = env::var("TACET_DRIVER").ok();
    let drivers_config_path = env_path("TACET_DRIVERS_CONFIG", ".tacet/drivers.json");
    let driver_state = SharedDriverState::from_config_path(&drivers_config_path);
    let permission_gate_slot = DaemonPermissionGateSlot::new();
    let driver_gate: Arc<dyn ToolPermissionGate> = Arc::new(permission_gate_slot.clone());
    let workdir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let driver_model = env::var("TACET_MODEL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    let (provider, active_driver, active_model, active_reason) =
        match resolve_driver_selection_with_transport(
            explicit_driver.as_deref(),
            &drivers_config_path,
            driver_model.clone(),
        ) {
            Ok(Some(selection)) => {
                let built = match build_driver_provider(
                    &selection.name,
                    &selection.config,
                    selection.transport,
                    workdir.clone(),
                    driver_state.clone(),
                    Some(Arc::clone(&driver_gate)),
                ) {
                    Ok(built) => built,
                    Err(err) => {
                        log_failure_with_reason("invalid_driver", &err);
                        std::process::exit(1);
                    }
                };
                driver_state.set_active(&selection.name, selection.config.kind, built.transport);
                (
                    built.provider,
                    selection.name,
                    built.model.or(driver_model),
                    selection.reason,
                )
            }
            Ok(None) => {
                let effective_path = env::var("PATH").unwrap_or_default();
                match env::var("TACET_API_KEY") {
                    Ok(key) if is_configured_api_key(&key) => {
                        log_no_subscription_cli_warning(&effective_path);
                        let fallback_model = resolve_api_fallback_model(
                            &drivers_config_path,
                            driver_model.clone(),
                            &model,
                        );
                        driver_state.set_active("api", DriverKind::Api, DriverTransport::Cli);
                        (
                            Arc::new(OpenAiCompatibleClient::new(
                                base_url,
                                key,
                                fallback_model.clone(),
                            )) as Arc<dyn LlmProvider>,
                            "api".to_string(),
                            Some(fallback_model),
                            DriverSelectionReason::ApiKeyFallback,
                        )
                    }
                    _ => {
                        let reason = missing_driver_reason(&effective_path);
                        log_failure_with_reason("missing_driver", &reason);
                        std::process::exit(1);
                    }
                }
            }
            Err(reason) => {
                log_failure_with_reason("invalid_driver", &reason);
                std::process::exit(1);
            }
        };

    let engine_config = settings.config.clone();

    let api_bind_value =
        env::var("TACET_DAEMON_API_BIND").unwrap_or_else(|_| DEFAULT_DAEMON_API_BIND.to_string());
    let api_bind = match parse_api_bind(&api_bind_value) {
        Ok(addr) => addr,
        Err(err) => {
            log_failure_with_reason(
                err.code(),
                err.reason().as_deref().unwrap_or("invalid API bind"),
            );
            std::process::exit(1);
        }
    };

    let api_public_url = env::var("TACET_DAEMON_API_PUBLIC_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|value| match tacet_daemon::parse_api_public_url(&value) {
            Ok(url) => url,
            Err(err) => {
                log_failure_with_reason(
                    err.code(),
                    err.reason().as_deref().unwrap_or("invalid API public URL"),
                );
                std::process::exit(1);
            }
        });
    let grace_secs = env::var("TACET_DAEMON_SHUTDOWN_GRACE_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .unwrap_or(DEFAULT_SHUTDOWN_GRACE.as_secs());
    let task_timeout_secs = env_u64_positive(
        "TACET_DAEMON_TASK_TIMEOUT_SECS",
        DEFAULT_API_TASK_TIMEOUT.as_secs(),
    );
    let pairing_ttl_secs =
        env_u64_positive("TACET_DAEMON_API_PAIRING_TTL_SECS", 10 * 60).min(60 * 60);
    let pairing_max_outstanding = env_usize("TACET_DAEMON_API_PAIRING_MAX_OUTSTANDING", 16).min(64);
    let task_cli_path = env::var_os("TACET_CLI_BIN")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let merge_command = env::var_os("TACET_MERGE_CMD")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let (notifications, notification_status) =
        resolve_notification_config(|name| env::var(name).ok());
    if notification_status == NotificationConfigStatus::Invalid {
        log_notification_config();
    }
    let database_path = env_path("TACET_DB_PATH", tacet_store::default_path());
    let api_socket_path = env::var_os("TACET_DAEMON_API_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| tacet_daemon::default_api_ipc_path(&database_path));
    let config = DaemonConfig {
        socket_path: env_path("TACET_DAEMON_SOCKET", DEFAULT_DAEMON_SOCKET_PATH),
        health_path: env_path("TACET_DAEMON_HEALTH", DEFAULT_DAEMON_HEALTH_PATH),
        database_path,
        schedules_path: env_path("TACET_SCHEDULES_PATH", DEFAULT_SCHEDULES_PATH),
        browser_profiles_dir: env_path("TACET_BROWSER_PROFILES_DIR", DEFAULT_BROWSER_PROFILES_DIR),
        browser_network_policy_path: env_path(
            "TACET_BROWSER_NETWORK_POLICY",
            DEFAULT_BROWSER_NETWORK_POLICY_PATH,
        ),
        browser_backend_preference: tacet_daemon::BrowserBackendPreference::parse(
            env::var("TACET_BROWSER_MODE").ok().as_deref(),
        ),
        triggers_rules_path: env_path("TACET_TRIGGERS_RULES_PATH", ".tacet/triggers.json"),
        triggers_state_path: env_path("TACET_TRIGGERS_STATE_PATH", ".tacet/triggers-state.json"),
        triggers_poll_interval: tacet_daemon::parse_triggers_poll_interval(
            env::var("TACET_TRIGGERS_POLL_INTERVAL_SECS")
                .ok()
                .as_deref(),
        ),
        engine_config,
        retention_policy: tacet_store::RetentionPolicy::default(),
        session_limits: SessionLimits {
            max_turns_per_day: env_u64(
                "TACET_SESSION_MAX_TURNS_PER_DAY",
                DEFAULT_SESSION_MAX_TURNS_PER_DAY,
            ),
            max_tokens_per_day: env_u64(
                "TACET_SESSION_MAX_TOKENS_PER_DAY",
                DEFAULT_SESSION_MAX_TOKENS_PER_DAY,
            ),
        },
        task_limits: tacet_daemon::TaskLimits {
            max_runs_per_day: env_u64("TACET_TASK_MAX_RUNS_PER_DAY", DEFAULT_TASK_MAX_RUNS_PER_DAY),
            max_tokens_per_day: env_u64(
                "TACET_TASK_MAX_TOKENS_PER_DAY",
                DEFAULT_TASK_MAX_TOKENS_PER_DAY,
            ),
            max_tokens_per_task: env_u64(
                "TACET_TASK_MAX_TOKENS_PER_TASK",
                DEFAULT_TASK_MAX_TOKENS_PER_TASK,
            ),
        },
        system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
        shutdown_grace: Duration::from_secs(grace_secs),
        api_bind,
        api_socket_path,
        api_token: None,
        api_public_url,
        api_token_path: env_path("TACET_DAEMON_API_TOKEN_PATH", DEFAULT_DAEMON_API_TOKEN_PATH),
        api_max_active_turns: env_usize(
            "TACET_DAEMON_API_MAX_ACTIVE_TURNS",
            DEFAULT_API_MAX_ACTIVE_TURNS,
        ),
        api_max_task_processes: env_usize(
            "TACET_DAEMON_API_MAX_TASK_PROCESSES",
            DEFAULT_API_MAX_TASK_PROCESSES,
        ),
        api_task_timeout: Duration::from_secs(task_timeout_secs),
        api_pairing_code_ttl: Duration::from_secs(pairing_ttl_secs),
        api_pairing_code_max_outstanding: pairing_max_outstanding,
        api_session_ttl: parse_session_ttl_secs(
            env::var("TACET_DAEMON_SESSION_TTL_SECS").ok().as_deref(),
        ),
        approval_timeout: parse_approval_timeout(
            env::var("TACET_DAEMON_APPROVAL_TIMEOUT_SECS")
                .ok()
                .as_deref(),
        ),
        task_cli_path,
        merge_command,
        notifications,
        active_driver: Some(active_driver),
        active_model,
        active_driver_reason: Some(active_reason.as_str().to_string()),
        drivers_config_path,
        effective_config_summary: Some(settings.render_summary_with_env_file(&loaded_env_keys)),
        effective_config_env_file_overrides: settings
            .loaded_env_overrides(&loaded_env_keys)
            .into_iter()
            .map(str::to_string)
            .collect(),
        ..DaemonConfig::default()
    };

    let daemon = Daemon::new(config, provider)
        .with_permission_gate_slot(permission_gate_slot)
        .with_driver_state(driver_state)
        .with_dynamic_driver_switching();
    if let Err(err) = daemon.run().await {
        match err.reason() {
            Some(reason) => log_failure_with_reason(err.code(), &reason),
            None => log_failure(err.code()),
        }
        std::process::exit(1);
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|&value| value > 0)
        .unwrap_or(default)
}

fn env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_u64_positive(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|&value| value > 0)
        .unwrap_or(default)
}

fn env_path(name: &str, default: impl Into<PathBuf>) -> PathBuf {
    match env::var_os(name) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => default.into(),
    }
}

fn log_failure(code: &str) {
    eprintln!(
        "{}",
        json!({"level": "error", "event": "daemon_failed", "code": code})
    );
}

fn log_failure_with_reason(code: &str, reason: &str) {
    eprintln!(
        "{}",
        json!({"level": "error", "event": "daemon_failed", "code": code, "reason": reason})
    );
}

fn is_configured_api_key(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && !trimmed.contains("colle_ta_cle")
        && !trimmed.contains("your_api_key_here")
}

fn missing_driver_reason(effective_path: &str) -> String {
    let display_path = if effective_path.trim().is_empty() {
        "<unset>"
    } else {
        effective_path
    };
    format!(
        "no authenticated subscription CLI driver (claude, codex, agy, opencode) found on PATH ({display_path}) and TACET_API_KEY is unset; under systemd, ensure Environment=\"PATH=...\" includes ~/.local/bin and ~/.opencode/bin"
    )
}

fn log_no_subscription_cli_warning(effective_path: &str) {
    let display_path = if effective_path.trim().is_empty() {
        "<unset>"
    } else {
        effective_path
    };
    eprintln!(
        "{}",
        json!({
            "level": "warn",
            "event": "no_subscription_cli_found",
            "path": display_path,
            "hint": "no subscription CLI (claude, codex, agy, opencode) was resolved on PATH; falling back to TACET_API_KEY. Under systemd, ensure Environment=\"PATH=...\" includes ~/.local/bin and ~/.opencode/bin",
        })
    );
}

fn log_notification_config() {
    eprintln!(
        "{}",
        json!({
            "level": "warn",
            "event": "notification_config",
            "code": NotificationConfigStatus::Invalid.log_code().unwrap_or("invalid_config"),
        })
    );
}

#[cfg(test)]
mod tests {
    use super::{is_configured_api_key, missing_driver_reason};

    #[test]
    fn api_key_validation_rejects_empty_and_placeholders() {
        assert!(!is_configured_api_key(""));
        assert!(!is_configured_api_key("   "));
        assert!(!is_configured_api_key("colle_ta_cle_ici"));
        assert!(!is_configured_api_key("your_api_key_here"));
        assert!(is_configured_api_key("synthetic-token-value"));
    }

    #[test]
    fn missing_driver_reason_mentions_path_and_user_cli_hint() {
        let reason = missing_driver_reason("/usr/bin:/bin");
        assert!(reason.contains("/usr/bin:/bin"));
        assert!(reason.contains("~/.opencode/bin"));
        assert!(reason.contains("~/.local/bin"));
        assert!(reason.contains("systemd"));

        let unset_reason = missing_driver_reason("");
        assert!(unset_reason.contains("<unset>"));
    }
}
