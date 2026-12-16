use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use tacet_core::engine::EngineConfig;
use tacet_core::openai::OpenAiCompatibleClient;
use tacet_daemon::{
    parse_api_bind, Daemon, DaemonConfig, SessionLimits, DEFAULT_API_MAX_ACTIVE_TURNS,
    DEFAULT_API_MAX_TASK_PROCESSES, DEFAULT_API_TASK_TIMEOUT, DEFAULT_DAEMON_API_BIND,
    DEFAULT_DAEMON_API_TOKEN_PATH, DEFAULT_DAEMON_HEALTH_PATH, DEFAULT_DAEMON_SOCKET_PATH,
    DEFAULT_SCHEDULES_PATH, DEFAULT_SESSION_MAX_TOKENS_PER_DAY, DEFAULT_SESSION_MAX_TURNS_PER_DAY,
    DEFAULT_SHUTDOWN_GRACE, DEFAULT_SYSTEM_PROMPT, DEFAULT_TASK_MAX_RUNS_PER_DAY,
    DEFAULT_TASK_MAX_TOKENS_PER_DAY,
};

#[tokio::main]
async fn main() {
    load_dotenv();

    let base_url =
        env::var("TACET_API_BASE_URL").unwrap_or_else(|_| "https://opencode.ai/zen/go/v1".into());
    let model = env::var("TACET_MODEL").unwrap_or_else(|_| "deepseek-v4.1-flash".into());
    let api_key = match env::var("TACET_API_KEY") {
        Ok(key) if !key.trim().is_empty() && !key.contains("colle_ta_cle") => key,
        _ => {
            log_failure("missing_api_key");
            std::process::exit(1);
        }
    };

    let default_cfg = EngineConfig::default();
    let context_token_budget = env_usize(
        "TACET_CONTEXT_TOKEN_BUDGET",
        default_cfg.context_token_budget,
    );
    let max_steps = env_usize("TACET_MAX_STEPS", default_cfg.max_steps);
    let max_tool_calls = env::var("TACET_MAX_TOOL_CALLS")
        .ok()
        .and_then(|value| value.parse().ok());
    let history_max_chars = env_usize("TACET_HISTORY_MAX_CHARS", default_cfg.history_max_chars);
    let history_keep_recent_turns = env_usize(
        "TACET_HISTORY_KEEP_RECENT_TURNS",
        default_cfg.history_keep_recent_turns,
    );
    let engine_config = EngineConfig {
        max_steps,
        max_tool_calls,
        context_token_budget,
        history_max_chars,
        history_keep_recent_turns,
        ..default_cfg
    };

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

    let grace_secs = env::var("TACET_DAEMON_SHUTDOWN_GRACE_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .unwrap_or(DEFAULT_SHUTDOWN_GRACE.as_secs());
    let task_timeout_secs = env_u64_positive(
        "TACET_DAEMON_TASK_TIMEOUT_SECS",
        DEFAULT_API_TASK_TIMEOUT.as_secs(),
    );
    let task_cli_path = env::var_os("TACET_CLI_BIN")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let config = DaemonConfig {
        socket_path: env_path("TACET_DAEMON_SOCKET", DEFAULT_DAEMON_SOCKET_PATH),
        health_path: env_path("TACET_DAEMON_HEALTH", DEFAULT_DAEMON_HEALTH_PATH),
        database_path: env_path("TACET_DB_PATH", tacet_store::default_path()),
        schedules_path: env_path("TACET_SCHEDULES_PATH", DEFAULT_SCHEDULES_PATH),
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
        },
        system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
        shutdown_grace: Duration::from_secs(grace_secs),
        api_bind,
        api_token: None,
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
        task_cli_path,
        ..DaemonConfig::default()
    };

    let client = OpenAiCompatibleClient::new(base_url, api_key, model);
    let daemon = Daemon::new(config, client);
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

fn load_dotenv() {
    let candidates = [Path::new(".env"), Path::new("../../.env")];
    for path in candidates {
        if let Ok(content) = fs::read_to_string(path) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((key, value)) = line.split_once('=') {
                    let key = key.trim();
                    let value = value.trim().trim_matches('"').trim_matches('\'');
                    if env::var(key).is_err() {
                        env::set_var(key, value);
                    }
                }
            }
            break;
        }
    }
}
