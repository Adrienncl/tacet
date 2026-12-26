//! `tacet-drivers` — foundational contracts for subscription-backed CLI drivers.
//!
//! A driver wraps an already-authenticated CLI (Claude, Codex, Agy, opencode)
//! or the optional API-key path (`Api`) behind one async trait. Drivers stream
//! [`DriverEvent`] progress, stop on quota exhaustion, and kill their child
//! process group on cancellation.

pub mod acp;
pub mod agents;
pub mod agy;
pub mod api;
pub mod avatar;
pub mod claude;
mod cli;
mod cli_runner;
pub mod codex;
pub mod error;
pub mod executable;
pub mod models;
pub mod opencode;
pub mod process;
pub mod registry;
pub mod review;
pub mod sandbox;

pub use acp::AcpDriver;
pub use agy::AgyDriver;
pub use api::ApiDriver;
pub use avatar::{BotAvatarShape, BotAvatarSpec, BOT_AVATAR_EYE_PALETTE, BOT_AVATAR_YARN_PALETTE};
pub use codex::CodexDriver;
pub use registry::{
    build_driver, build_driver_with_transport, build_driver_with_transport_and_gate,
    resolve_acp_command, DriverProfile, DriverQuotaStatus, DriverRegistry, DriversConfig,
    SETTINGS_SELECTED_PROFILE_NAME,
};
pub use review::{
    parse_review_verdict, run_cross_model_review, validate_reviewer_distinct, ReviewRequest,
    ReviewVerdict,
};

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

pub use api::is_configured_api_key;
pub use claude::ClaudeDriver;
pub use error::{is_quota_limit_message, parse_quota_error, DriverError};
pub use executable::{
    command_for, executable_on_path, resolve_executable, resolve_explicit_executable,
    std_command_for,
};
pub use models::{discover_models, fallback_models, fallback_models_owned, parse_model_lines};
pub use opencode::OpencodeDriver;
pub use process::{
    configure_process_group, hide_console_window, hide_console_window_std, kill_process_group,
    kill_process_tree, terminate_child, ProcessGroupGuard,
};

/// Transport protocol used by a driver instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverTransport {
    /// Prefer ACP when an ACP-capable binary or bridge is available on `PATH`,
    /// otherwise fall back to the headless CLI runner.
    #[default]
    Auto,
    /// Require ACP (fails if no ACP binary/bridge is available).
    Acp,
    /// Force the headless CLI runner.
    Cli,
}

/// Supported driver backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverKind {
    Claude,
    Codex,
    Agy,
    Opencode,
    Api,
}

/// Static configuration for one driver instance (one subscription or key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverConfig {
    pub kind: DriverKind,
    pub executable: String,
    pub model: Option<String>,
    pub extra_args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub sandbox: Option<crate::sandbox::DriverSandboxConfig>,
}

/// One headless invocation request passed to [`Driver::run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverRunRequest {
    pub prompt: String,
    pub workdir: PathBuf,
    pub model: Option<String>,
    pub session_id: Option<String>,
}

/// Streaming event emitted while a driver runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DriverEvent {
    Progress {
        message: String,
    },
    Output {
        text: String,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: Option<u64>,
    },
    Completed {
        exit_code: i32,
    },
    Failed {
        message: String,
    },
}

/// Channel used by drivers to stream [`DriverEvent`] values to the harness.
pub type DriverEventSender = mpsc::Sender<DriverEvent>;

/// Asynchronous contract implemented by every driver backend.
///
/// Boxed futures keep the crate free of an `async-trait` dependency while
/// remaining object-safe (`Box<dyn Driver>`).
pub trait Driver: Send + Sync {
    /// Backend kind implemented by this driver.
    fn kind(&self) -> DriverKind;

    /// Active transport protocol (`Acp` or `Cli`).
    fn transport(&self) -> DriverTransport {
        DriverTransport::Cli
    }

    /// Starts one headless run, streaming events to `events`, and resolves when
    /// the run finishes or fails. Quota limits must map to
    /// [`DriverError::QuotaExhausted`] instead of retrying.
    fn run<'a>(
        &'a self,
        request: DriverRunRequest,
        events: DriverEventSender,
    ) -> Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>>;

    /// Cancels the active run and terminates its entire child process group.
    /// Calling cancel without an active run is a no-op.
    fn cancel<'a>(&'a self) -> Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>>;

    /// Synchronous cancellation request used by drop guards when an awaited
    /// run future is dropped. Implementations should mark the run cancelled
    /// and signal the process group immediately; [`Driver::cancel`] remains
    /// the async contract for explicit callers.
    fn request_cancel(&self) {}
}
