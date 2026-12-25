//! `tacet-daemon` — headless local daemon for Tacet.
//!
//! The daemon exposes a Unix-domain socket with newline-delimited JSON requests,
//! persists interactive sessions through `tacet-store`, writes atomic health
//! snapshots, and shuts down gracefully on SIGTERM/SIGINT. `tacet-core` remains
//! transport-agnostic; this crate wires the engine and its events to the socket.

mod agents_admin;
mod api;
mod approval;
mod browser;
mod browser_cdp;
mod config;
mod connectors;
mod daemon;
mod dotenv;
mod driver_provider;
mod error;
mod health;
mod ipc;
mod memory_tools;
mod notifications;
mod protocol;
mod random;
mod scheduler;
mod team;
mod triggers;
mod web;

pub use api::{
    StreamEvent, API_SCHEMA_VERSION, DEFAULT_ARCHIVE_LIMIT, DEFAULT_ARCHIVE_SEARCH_LIMIT,
    DEFAULT_ARCHIVE_SEARCH_SNIPPET_CHARS, DEFAULT_AUDIT_EXPORT_LIMIT, DEFAULT_AUDIT_LIMIT,
    DEFAULT_HANDOFFS_LIMIT, DEFAULT_MEMORY_LIMIT, DEFAULT_METRICS_LIMIT, DEFAULT_ROUTINES_LIMIT,
    DEFAULT_ROUTINE_RUNS_LIMIT, DEFAULT_SESSIONS_LIMIT, DEFAULT_SESSION_SUMMARY_CHARS,
    DEFAULT_TASKS_LIMIT, MAX_ARCHIVE_LIMIT, MAX_ARCHIVE_PAYLOAD_BYTES, MAX_ARCHIVE_RESPONSE_BYTES,
    MAX_ARCHIVE_SEARCH_LIMIT, MAX_ARCHIVE_SEARCH_QUERY_BYTES, MAX_ARCHIVE_SEARCH_RESPONSE_BYTES,
    MAX_ARCHIVE_SEARCH_SNIPPET_CHARS, MAX_AUDIT_EXPORT_BYTES, MAX_AUDIT_EXPORT_LIMIT,
    MAX_AUDIT_INTEGRITY_RESPONSE_BYTES, MAX_AUDIT_LIMIT, MAX_AUDIT_RESPONSE_BYTES,
    MAX_BROWSER_RESPONSE_BYTES, MAX_CONNECTORS_RESPONSE_BYTES, MAX_HANDOFFS_LIMIT,
    MAX_HANDOFFS_RESPONSE_BYTES, MAX_HTTP_HEADERS, MAX_HTTP_HEADER_BYTES, MAX_MEMORY_CONTENT_BYTES,
    MAX_MEMORY_LIMIT, MAX_MEMORY_QUERY_BYTES, MAX_MEMORY_RESPONSE_BYTES, MAX_MEMORY_SOURCE_BYTES,
    MAX_METRICS_LIMIT, MAX_METRICS_RESPONSE_BYTES, MAX_PATH_BYTES, MAX_PLANNING_RESPONSE_BYTES,
    MAX_QUERY_BYTES, MAX_ROUTINES_LIMIT, MAX_ROUTINES_RESPONSE_BYTES,
    MAX_ROUTINE_DESCRIPTION_BYTES, MAX_ROUTINE_NAME_BYTES, MAX_ROUTINE_RUNS_LIMIT,
    MAX_ROUTINE_RUNS_RESPONSE_BYTES, MAX_ROUTINE_STEPS, MAX_ROUTINE_STEP_INSTRUCTION_BYTES,
    MAX_ROUTINE_STEP_TITLE_BYTES, MAX_ROUTINE_TRIGGER_CONFIG_BYTES, MAX_SESSIONS_LIMIT,
    MAX_SESSION_DETAIL_CONTENT_BYTES, MAX_SESSION_DETAIL_MESSAGES,
    MAX_SESSION_DETAIL_RESPONSE_BYTES, MAX_SESSION_SUMMARY_CHARS,
    MAX_SESSION_SUMMARY_RESPONSE_BYTES, MAX_SETTINGS_RESPONSE_BYTES, MAX_SSE_EVENT_BYTES,
    MAX_TASKS_LIMIT, MAX_TEAM_RESPONSE_BYTES, MAX_TRIGGERS_RESPONSE_BYTES,
};
pub use browser::{
    BrowserActionInput, BrowserControl, BrowserDownloadView, BrowserPreviewFrame,
    BrowserSessionView, BrowserTabView, MAX_BROWSER_DOWNLOADS, MAX_BROWSER_FILENAME_BYTES,
    MAX_BROWSER_SELECTOR_BYTES, MAX_BROWSER_SESSIONS, MAX_BROWSER_TABS, MAX_BROWSER_TAB_ID_BYTES,
    MAX_BROWSER_TEXT_BYTES, MAX_BROWSER_URL_BYTES, MAX_PREVIEW_FRAME_BYTES,
};
pub use browser_cdp::{BrowserBackendMode, BrowserBackendPreference};
pub use config::{
    parse_api_bind, parse_approval_timeout, parse_session_ttl_secs, parse_triggers_poll_interval,
    resolve_api_token, validate_api_bind, ApiToken, DaemonConfig, SessionLimitKind, SessionLimits,
    TaskLimits, DEFAULT_AGENTS_DIR, DEFAULT_API_EVENT_QUEUE_CAPACITY, DEFAULT_API_MAX_ACTIVE_TURNS,
    DEFAULT_API_MAX_TASK_PROCESSES, DEFAULT_API_SESSION_TTL_SECS, DEFAULT_API_SSE_KEEPALIVE,
    DEFAULT_API_TASK_TIMEOUT, DEFAULT_APPROVAL_TIMEOUT_SECS, DEFAULT_BROWSER_NETWORK_POLICY_PATH,
    DEFAULT_BROWSER_PROFILES_DIR, DEFAULT_CONNECTORS_DIR, DEFAULT_DAEMON_API_BIND,
    DEFAULT_DAEMON_API_TOKEN_PATH, DEFAULT_DAEMON_HEALTH_PATH, DEFAULT_DAEMON_SOCKET_PATH,
    DEFAULT_MCP_CONFIG_PATH, DEFAULT_SCHEDULES_PATH, DEFAULT_SESSION_MAX_TOKENS_PER_DAY,
    DEFAULT_SESSION_MAX_TURNS_PER_DAY, DEFAULT_SHUTDOWN_GRACE, DEFAULT_SYSTEM_PROMPT,
    DEFAULT_TASK_MAX_RUNS_PER_DAY, DEFAULT_TASK_MAX_TOKENS_PER_DAY,
    DEFAULT_TASK_MAX_TOKENS_PER_TASK, DEFAULT_TRIGGERS_RULES_PATH, DEFAULT_TRIGGERS_STATE_PATH,
    MAX_AGENT_NAME_BYTES, MAX_API_BODY_BYTES, MAX_API_PROMPT_BYTES, MAX_API_SESSION_TITLE_BYTES,
    MAX_API_SESSION_TTL_SECS, MAX_API_TASK_STDERR_BYTES, MAX_API_TASK_STDOUT_BYTES,
    MAX_APPROVAL_TIMEOUT_SECS, MAX_TRIGGERS_POLL_INTERVAL_SECS,
};
pub use config::{parse_api_public_url, ApiPublicUrl};
pub use daemon::{Daemon, MAX_REQUEST_BYTES};
pub use dotenv::load_dotenv_from_env;
pub use driver_provider::{
    build_driver_prompt, build_driver_provider, parse_driver_kind, resolve_api_fallback_model,
    resolve_driver_config, resolve_driver_config_with_transport,
    resolve_driver_selection_with_transport, resolve_subscription_driver,
    resolve_subscription_driver_with_gate, BuiltDriverProvider, DaemonPermissionGateSlot,
    DriverLlmProvider, DriverSelectionReason, DriverStatusSnapshot, ResolvedDriverSelection,
    SharedDriverState, MAX_DRIVER_SYSTEM_PROMPT_CHARS,
};
pub use error::DaemonError;
pub use health::{
    EmergencyStopHealth, HealthSnapshot, HealthState, SchedulerHealth, TaskBudgetHealth,
};
pub use ipc::{default_api_ipc_path, DEFAULT_DAEMON_API_SOCKET_PATH};
pub use notifications::{
    notification_text, resolve_notification_config, DiscordNotificationConfig, NotificationConfig,
    NotificationConfigStatus, NotificationDispatcher, NotificationToken,
    TelegramNotificationConfig, DEFAULT_DISCORD_API_BASE_URL, DEFAULT_NOTIFICATION_TIMEOUT,
    DEFAULT_TELEGRAM_API_BASE_URL,
};
pub use protocol::{
    DaemonResponse, ErrorInfo, EventRecord, MetricsSummary, TurnRequest, MAX_EVENT_TEXT_BYTES,
};
pub use scheduler::{CronSchedule, ScheduleJob};
pub use triggers::{SourcePollSummary, TriggerPollSummary};
