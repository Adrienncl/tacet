//! Isolated per-agent interactive browser workspace manager.
//!
//! Each agent owns at most one browser session backed by an owner-only profile
//! directory keyed by a hex-encoded agent name, so profiles never collide and
//! untrusted agent names cannot escape the configured profiles root. Browser
//! actions are bounded, default-deny per tab and blocked while a human holds
//! takeover. Navigation and downloads pass through the shared allow/deny network
//! policy before mutating session state. Every session emits bounded state and
//! preview frame events for the live side panel and writes audit rows for
//! allowed and refused browser actions without logging form input or full URLs.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard as StdMutexGuard};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tacet_core::tool::{Tool, ToolSpec};
use tacet_store::{AuditEventInput, Store};
use tacet_tools::NetworkPolicy;
use tokio::sync::Mutex as AsyncMutex;

use crate::api::{generate_hex_bytes, EventHub};
use crate::browser_cdp::{
    discover_chromium_binary, BackendFuture, BrowserBackend, BrowserBackendMode,
    BrowserBackendPreference, CapturedFrame, CdpBrowserBackend, SimulatedBrowserBackend,
};
use crate::daemon::{log_event, Clock};
use crate::protocol::EventRecord;
use crate::team::normalize_agent_name;

/// Maximum simultaneous browser sessions kept in memory.
pub const MAX_BROWSER_SESSIONS: usize = 16;
/// Maximum tabs per browser session.
pub const MAX_BROWSER_TABS: usize = 8;
/// Maximum download entries retained per session.
pub const MAX_BROWSER_DOWNLOADS: usize = 32;
/// Maximum accepted URL byte length.
pub const MAX_BROWSER_URL_BYTES: usize = 2048;
/// Maximum accepted form input byte length.
pub const MAX_BROWSER_TEXT_BYTES: usize = 4096;
/// Maximum accepted selector byte length.
pub const MAX_BROWSER_SELECTOR_BYTES: usize = 512;
/// Maximum accepted download filename byte length.
pub const MAX_BROWSER_FILENAME_BYTES: usize = 255;
/// Maximum accepted tab identifier byte length.
pub const MAX_BROWSER_TAB_ID_BYTES: usize = 64;
/// Maximum serialized preview frame payload size.
pub const MAX_PREVIEW_FRAME_BYTES: usize = 16 * 1024;
const MAX_DOWNLOAD_URL_BYTES: usize = 2048;
const FRAME_WIDTH: u32 = 960;
const FRAME_HEIGHT: u32 = 600;
const MAX_FRAME_TITLE_CHARS: usize = 80;
const MAX_FRAME_URL_CHARS: usize = 120;

/// Control mode for one isolated browser session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserControl {
    Agent,
    Human,
}

impl BrowserControl {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Human => "human",
        }
    }
}

/// Bounded action request accepted from browser API routes.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BrowserActionInput {
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub tab_id: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub selector: Option<String>,
    #[serde(default)]
    pub x: Option<i64>,
    #[serde(default)]
    pub y: Option<i64>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
}

/// Validated browser action performed on one session tab.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BrowserAction {
    Navigate {
        url: String,
    },
    Click {
        selector: Option<String>,
        x: Option<i64>,
        y: Option<i64>,
    },
    Type {
        selector: Option<String>,
        text: String,
    },
    NewTab {
        url: Option<String>,
    },
    CloseTab,
    SwitchTab,
    Download {
        filename: Option<String>,
        url: Option<String>,
    },
    Screenshot,
}

impl BrowserAction {
    fn name(&self) -> &'static str {
        match self {
            Self::Navigate { .. } => "navigate",
            Self::Click { .. } => "click",
            Self::Type { .. } => "type",
            Self::NewTab { .. } => "new_tab",
            Self::CloseTab => "close_tab",
            Self::SwitchTab => "switch_tab",
            Self::Download { .. } => "download",
            Self::Screenshot => "screenshot",
        }
    }

    fn needs_network_policy(&self) -> bool {
        matches!(
            self,
            Self::Navigate { .. } | Self::NewTab { .. } | Self::Download { .. }
        )
    }

    fn url(&self) -> Option<&str> {
        match self {
            Self::Navigate { url } => Some(url.as_str()),
            Self::NewTab { url } | Self::Download { url, .. } => url.as_deref(),
            _ => None,
        }
    }
}

impl BrowserActionInput {
    fn parse(self) -> Result<(BrowserAction, Option<String>), BrowserError> {
        let tab_id = match self.tab_id {
            None => None,
            Some(raw) => Some(validate_tab_id(&raw)?),
        };
        let action = self.action.trim().to_ascii_lowercase();
        let parsed = match action.as_str() {
            "navigate" => {
                let url = self.url.unwrap_or_default();
                validate_url_field(&url)?;
                BrowserAction::Navigate {
                    url: url.trim().to_string(),
                }
            }
            "click" => {
                let selector = match self.selector {
                    None => None,
                    Some(raw) => Some(validate_selector(&raw)?),
                };
                let coordinates_ok = self.x.is_some() && self.y.is_some();
                if selector.is_none() && !coordinates_ok {
                    return Err(BrowserError::InvalidAction(
                        "click requires a selector or both x and y coordinates".to_string(),
                    ));
                }
                if let Some(x) = self.x {
                    if !(0..=100_000).contains(&x) {
                        return Err(BrowserError::InvalidAction(
                            "click x coordinate is out of bounds".to_string(),
                        ));
                    }
                }
                if let Some(y) = self.y {
                    if !(0..=100_000).contains(&y) {
                        return Err(BrowserError::InvalidAction(
                            "click y coordinate is out of bounds".to_string(),
                        ));
                    }
                }
                BrowserAction::Click {
                    selector,
                    x: self.x,
                    y: self.y,
                }
            }
            "type" => {
                let selector = match self.selector {
                    None => None,
                    Some(raw) => Some(validate_selector(&raw)?),
                };
                let text = self.text.unwrap_or_default();
                if text.is_empty() || text.len() > MAX_BROWSER_TEXT_BYTES {
                    return Err(BrowserError::InvalidAction(
                        "type requires bounded non-empty text".to_string(),
                    ));
                }
                if text
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
                {
                    return Err(BrowserError::InvalidAction(
                        "type text must not contain control characters".to_string(),
                    ));
                }
                BrowserAction::Type { selector, text }
            }
            "new_tab" => {
                let url = self
                    .url
                    .map(|raw| raw.trim().to_string())
                    .filter(|raw| !raw.is_empty());
                if let Some(url) = &url {
                    validate_url_field(url)?;
                }
                BrowserAction::NewTab { url }
            }
            "close_tab" => BrowserAction::CloseTab,
            "switch_tab" => {
                if tab_id.is_none() {
                    return Err(BrowserError::InvalidAction(
                        "switch_tab requires tab_id".to_string(),
                    ));
                }
                BrowserAction::SwitchTab
            }
            "download" => {
                let url = self
                    .url
                    .map(|raw| raw.trim().to_string())
                    .filter(|raw| !raw.is_empty());
                if let Some(url) = &url {
                    validate_url_field(url)?;
                }
                let filename = self
                    .filename
                    .map(|raw| raw.trim().to_string())
                    .filter(|raw| !raw.is_empty());
                if let Some(filename) = &filename {
                    validate_filename(filename)?;
                }
                BrowserAction::Download { filename, url }
            }
            "screenshot" => BrowserAction::Screenshot,
            "" => {
                return Err(BrowserError::InvalidAction(
                    "action field is required".to_string(),
                ))
            }
            _ => {
                return Err(BrowserError::InvalidAction(
                    "unsupported browser action".to_string(),
                ))
            }
        };
        Ok((parsed, tab_id))
    }
}

/// Projection of one browser tab exposed by the API and side panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrowserTabView {
    pub id: String,
    pub url: String,
    pub title: String,
    pub permitted: bool,
    pub active: bool,
    pub created_at: i64,
}

/// Projection of one recorded download entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrowserDownloadView {
    pub id: String,
    pub filename: String,
    pub url: Option<String>,
    pub created_at: i64,
}

/// Bounded live preview frame rendered for the active tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrowserPreviewFrame {
    pub tab_id: String,
    pub mime: String,
    pub data_uri: String,
    pub width: u32,
    pub height: u32,
    pub captured_at: i64,
    pub sequence: u64,
}

/// Secret-free browser session snapshot exposed by the API and SSE state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrowserSessionView {
    pub agent: String,
    pub backend_mode: BrowserBackendMode,
    pub control: BrowserControl,
    pub active_tab_id: Option<String>,
    pub tabs: Vec<BrowserTabView>,
    pub downloads: Vec<BrowserDownloadView>,
    pub preview: Option<BrowserPreviewFrame>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Successful action result returned to API callers and panel refreshes.
#[derive(Debug, Clone)]
pub(crate) struct BrowserActionResult {
    pub action: &'static str,
    pub tab_id: Option<String>,
    pub view: BrowserSessionView,
}

/// Outcome of a teardown request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BrowserTeardown {
    pub agent: String,
    pub profile_removed: bool,
}

/// Structured browser refusal mapped to HTTP errors by the API layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BrowserError {
    InvalidAgent,
    InvalidAction(String),
    SessionNotFound,
    SessionExists,
    TooManySessions,
    HumanTakeoverActive,
    HumanTakeoverRequired,
    TabNotFound,
    TabPermissionRequired,
    TabLimitReached,
    NetworkDenied,
    BackendUnavailable,
    ProfileIo,
    Internal,
}

impl BrowserError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::InvalidAgent => "invalid_agent",
            Self::InvalidAction(_) => "invalid_browser_action",
            Self::SessionNotFound => "browser_session_not_found",
            Self::SessionExists => "browser_session_exists",
            Self::TooManySessions => "too_many_browser_sessions",
            Self::HumanTakeoverActive => "browser_human_takeover_active",
            Self::HumanTakeoverRequired => "browser_human_takeover_required",
            Self::TabNotFound => "browser_tab_not_found",
            Self::TabPermissionRequired => "browser_tab_permission_required",
            Self::TabLimitReached => "browser_tab_limit_reached",
            Self::NetworkDenied => "browser_network_denied",
            Self::BackendUnavailable => "browser_backend_unavailable",
            Self::ProfileIo => "browser_profile_error",
            Self::Internal => "browser_internal_error",
        }
    }

    pub(crate) fn message(&self) -> String {
        match self {
            Self::InvalidAgent => "agent name is invalid or exceeds the bounded length".to_string(),
            Self::InvalidAction(reason) => reason.clone(),
            Self::SessionNotFound => "unknown browser session for this agent".to_string(),
            Self::SessionExists => "this agent already has an active browser session".to_string(),
            Self::TooManySessions => {
                format!("at most {MAX_BROWSER_SESSIONS} browser sessions may be active")
            }
            Self::HumanTakeoverActive => {
                "agent browser control is paused while a human has taken over".to_string()
            }
            Self::HumanTakeoverRequired => {
                "human browser input requires an explicit human takeover first".to_string()
            }
            Self::TabNotFound => "unknown browser tab".to_string(),
            Self::TabPermissionRequired => {
                "agent action requires explicit permission for this tab".to_string()
            }
            Self::TabLimitReached => {
                format!("at most {MAX_BROWSER_TABS} tabs may be open per session")
            }
            Self::NetworkDenied => {
                "browser navigation was blocked by the sandbox network policy".to_string()
            }
            Self::BackendUnavailable => {
                "no local headless Chromium browser binary is available".to_string()
            }
            Self::ProfileIo => "could not prepare the isolated browser profile".to_string(),
            Self::Internal => "could not update the browser session".to_string(),
        }
    }
}

#[derive(Clone)]
struct BrowserTab {
    id: String,
    url: String,
    title: String,
    permitted: bool,
    created_at: i64,
}

struct BrowserDownload {
    id: String,
    filename: String,
    url: Option<String>,
    created_at: i64,
}

struct BrowserSession {
    agent: String,
    profile_dir: PathBuf,
    backend: Arc<dyn BrowserBackend>,
    control: BrowserControl,
    tabs: Vec<BrowserTab>,
    active_tab_id: String,
    downloads: VecDeque<BrowserDownload>,
    preview: Option<BrowserPreviewFrame>,
    frame_sequence: u64,
    created_at: i64,
    updated_at: i64,
}

impl BrowserSession {
    fn view(&self) -> BrowserSessionView {
        BrowserSessionView {
            agent: self.agent.clone(),
            backend_mode: self.backend.mode(),
            control: self.control,
            active_tab_id: Some(self.active_tab_id.clone()),
            tabs: self
                .tabs
                .iter()
                .map(|tab| BrowserTabView {
                    id: tab.id.clone(),
                    url: tab.url.clone(),
                    title: tab.title.clone(),
                    permitted: tab.permitted,
                    active: tab.id == self.active_tab_id,
                    created_at: tab.created_at,
                })
                .collect(),
            downloads: self
                .downloads
                .iter()
                .map(|download| BrowserDownloadView {
                    id: download.id.clone(),
                    filename: download.filename.clone(),
                    url: download.url.clone(),
                    created_at: download.created_at,
                })
                .collect(),
            preview: self.preview.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }

    fn active_tab_index(&self) -> Result<usize, BrowserError> {
        self.tabs
            .iter()
            .position(|tab| tab.id == self.active_tab_id)
            .ok_or(BrowserError::TabNotFound)
    }

    fn target_tab_index(&self, explicit_tab_id: Option<&str>) -> Result<usize, BrowserError> {
        match explicit_tab_id {
            Some(tab_id) => self
                .tabs
                .iter()
                .position(|tab| tab.id == tab_id)
                .ok_or(BrowserError::TabNotFound),
            None => self.active_tab_index(),
        }
    }
}

/// In-memory browser workspace manager shared by daemon state, API routes, and
/// bounded agent browser tools.
pub(crate) struct BrowserManager {
    inner: StdMutex<HashMap<String, BrowserSession>>,
    events: Arc<EventHub>,
    store: Arc<AsyncMutex<Store>>,
    clock: Clock,
    profiles_dir: PathBuf,
    network_policy_path: PathBuf,
    backend_preference: BrowserBackendPreference,
}

struct AppliedAction {
    tab_id: String,
}

impl BrowserManager {
    #[cfg(test)]
    pub(crate) fn new(
        events: Arc<EventHub>,
        store: Arc<AsyncMutex<Store>>,
        clock: Clock,
        profiles_dir: PathBuf,
        network_policy_path: PathBuf,
    ) -> Self {
        Self::new_with_preference(
            events,
            store,
            clock,
            profiles_dir,
            network_policy_path,
            BrowserBackendPreference::Simulated,
        )
    }

    pub(crate) fn new_with_preference(
        events: Arc<EventHub>,
        store: Arc<AsyncMutex<Store>>,
        clock: Clock,
        profiles_dir: PathBuf,
        network_policy_path: PathBuf,
        backend_preference: BrowserBackendPreference,
    ) -> Self {
        Self {
            inner: StdMutex::new(HashMap::new()),
            events,
            store,
            clock,
            profiles_dir,
            network_policy_path,
            backend_preference,
        }
    }

    pub(crate) fn profile_dir_for(&self, raw_agent: &str) -> Result<PathBuf, BrowserError> {
        let agent = normalize_agent(raw_agent)?;
        Ok(self.profiles_dir.join(hex_component(&agent)))
    }

    pub(crate) fn list(&self) -> Vec<BrowserSessionView> {
        let inner = lock_inner(&self.inner);
        let mut views: Vec<BrowserSessionView> = inner.values().map(BrowserSession::view).collect();
        views.sort_by(|left, right| left.agent.cmp(&right.agent));
        views
    }

    pub(crate) fn get(&self, raw_agent: &str) -> Result<BrowserSessionView, BrowserError> {
        let agent = normalize_agent(raw_agent)?;
        let inner = lock_inner(&self.inner);
        inner
            .get(&agent)
            .map(BrowserSession::view)
            .ok_or(BrowserError::SessionNotFound)
    }

    pub(crate) async fn start(
        &self,
        actor: &str,
        raw_agent: &str,
    ) -> Result<BrowserSessionView, BrowserError> {
        let agent = normalize_agent(raw_agent)?;
        let (profile_dir, tab_id) = {
            let inner = lock_inner(&self.inner);
            if inner.contains_key(&agent) {
                return Err(BrowserError::SessionExists);
            }
            if inner.len() >= MAX_BROWSER_SESSIONS {
                return Err(BrowserError::TooManySessions);
            }
            let profile_dir = self.profile_dir_for(&agent)?;
            let tab_id = generate_hex_bytes(8).map_err(|_| BrowserError::Internal)?;
            (profile_dir, tab_id)
        };
        prepare_profile_dir(&profile_dir)?;
        let backend: Arc<dyn BrowserBackend> =
            match self.launch_backend(&profile_dir, &tab_id).await {
                Ok(backend) => backend,
                Err(err) => {
                    let _ = remove_profile_dir(&profile_dir);
                    return Err(err);
                }
            };
        self.register_started_session(actor, agent, profile_dir, tab_id, backend)
            .await
    }

    #[cfg(test)]
    pub(crate) async fn start_with_backend(
        &self,
        actor: &str,
        raw_agent: &str,
        initial_tab_id: String,
        backend: Arc<dyn BrowserBackend>,
    ) -> Result<BrowserSessionView, BrowserError> {
        let agent = normalize_agent(raw_agent)?;
        let profile_dir = self.profile_dir_for(&agent)?;
        prepare_profile_dir(&profile_dir)?;
        self.register_started_session(actor, agent, profile_dir, initial_tab_id, backend)
            .await
    }

    async fn launch_backend(
        &self,
        profile_dir: &Path,
        initial_tab_id: &str,
    ) -> Result<Arc<dyn BrowserBackend>, BrowserError> {
        match self.backend_preference {
            BrowserBackendPreference::Simulated => Ok(Arc::new(SimulatedBrowserBackend)),
            BrowserBackendPreference::Cdp => {
                let binary = discover_chromium_binary().ok_or(BrowserError::BackendUnavailable)?;
                let backend =
                    CdpBrowserBackend::launch(&binary, profile_dir, initial_tab_id).await?;
                Ok(Arc::new(backend))
            }
            BrowserBackendPreference::Auto => {
                if let Some(binary) = discover_chromium_binary() {
                    match CdpBrowserBackend::launch(&binary, profile_dir, initial_tab_id).await {
                        Ok(backend) => return Ok(Arc::new(backend)),
                        Err(_) => {
                            log_event(
                                "warn",
                                "browser_cdp_fallback_simulated",
                                json!({"reason": "launch_failed"}),
                            );
                        }
                    }
                }
                Ok(Arc::new(SimulatedBrowserBackend))
            }
        }
    }

    async fn register_started_session(
        &self,
        actor: &str,
        agent: String,
        profile_dir: PathBuf,
        tab_id: String,
        backend: Arc<dyn BrowserBackend>,
    ) -> Result<BrowserSessionView, BrowserError> {
        let now = (self.clock)();
        let captured = backend.capture_screenshot(&tab_id).await.ok().flatten();
        let inserted = {
            let mut inner = lock_inner(&self.inner);
            if inner.contains_key(&agent) {
                Err(BrowserError::SessionExists)
            } else if inner.len() >= MAX_BROWSER_SESSIONS {
                Err(BrowserError::TooManySessions)
            } else {
                let tab = BrowserTab {
                    id: tab_id.clone(),
                    url: "about:blank".to_string(),
                    title: "Nouvel onglet".to_string(),
                    permitted: false,
                    created_at: now,
                };
                let mut session = BrowserSession {
                    agent: agent.clone(),
                    profile_dir: profile_dir.clone(),
                    backend: Arc::clone(&backend),
                    control: BrowserControl::Agent,
                    tabs: vec![tab],
                    active_tab_id: tab_id,
                    downloads: VecDeque::new(),
                    preview: None,
                    frame_sequence: 0,
                    created_at: now,
                    updated_at: now,
                };
                refresh_frame_with_capture(&mut session, now, captured);
                let frame = session.preview.clone();
                let view = session.view();
                inner.insert(agent.clone(), session);
                Ok((view, frame))
            }
        };
        let (view, frame) = match inserted {
            Ok(pair) => pair,
            Err(err) => {
                backend.shutdown().await;
                let _ = remove_profile_dir(&profile_dir);
                return Err(err);
            }
        };
        self.publish_state(&view, actor, "session_started");
        if let Some(frame) = frame {
            self.publish_frame(&view.agent, &frame);
        }
        self.record_audit(
            actor,
            "browser_session_started",
            "success",
            &audit_summary(&agent, "start", None, Some(view.backend_mode.as_str())),
        )
        .await;
        Ok(view)
    }

    pub(crate) async fn agent_action(
        &self,
        actor: &str,
        raw_agent: &str,
        input: BrowserActionInput,
    ) -> Result<BrowserActionResult, BrowserError> {
        let agent = normalize_agent(raw_agent)?;
        let parsed = input.parse();
        let action_label = parsed
            .as_ref()
            .map(|(action, _)| action.name())
            .unwrap_or("invalid");
        let outcome = self.perform_action(&agent, parsed, false).await;
        self.finish_action(
            actor,
            &agent,
            action_label,
            "browser_action_allowed",
            "browser_action_denied",
            outcome,
        )
        .await
    }

    pub(crate) async fn human_action(
        &self,
        actor: &str,
        raw_agent: &str,
        input: BrowserActionInput,
    ) -> Result<BrowserActionResult, BrowserError> {
        let agent = normalize_agent(raw_agent)?;
        let parsed = input.parse();
        let action_label = parsed
            .as_ref()
            .map(|(action, _)| action.name())
            .unwrap_or("invalid");
        let outcome = self.perform_action(&agent, parsed, true).await;
        self.finish_action(
            actor,
            &agent,
            action_label,
            "browser_human_action",
            "browser_human_action_denied",
            outcome,
        )
        .await
    }

    async fn finish_action(
        &self,
        actor: &str,
        agent: &str,
        action_label: &str,
        success_action: &str,
        denied_action: &str,
        outcome: Result<BrowserActionResult, BrowserError>,
    ) -> Result<BrowserActionResult, BrowserError> {
        match outcome {
            Ok(result) => {
                self.publish_state(&result.view, actor, &format!("action:{action_label}"));
                if let Some(frame) = result.view.preview.as_ref() {
                    self.publish_frame(agent, frame);
                }
                let summary = audit_summary(
                    agent,
                    action_label,
                    result.tab_id.as_deref(),
                    Some("allowed"),
                );
                self.record_audit(actor, success_action, "success", &summary)
                    .await;
                Ok(result)
            }
            Err(error) => {
                let summary = audit_summary(agent, action_label, None, Some(error.code()));
                self.record_audit(actor, denied_action, "denied", &summary)
                    .await;
                Err(error)
            }
        }
    }

    async fn perform_action(
        &self,
        agent: &str,
        parsed: Result<(BrowserAction, Option<String>), BrowserError>,
        human: bool,
    ) -> Result<BrowserActionResult, BrowserError> {
        let (action, tab_id) = parsed?;
        let now = (self.clock)();
        let (backend, target_tab_id, new_tab_id) = {
            let inner = lock_inner(&self.inner);
            let session = inner.get(agent).ok_or(BrowserError::SessionNotFound)?;
            if human {
                if session.control != BrowserControl::Human {
                    return Err(BrowserError::HumanTakeoverRequired);
                }
            } else if session.control == BrowserControl::Human {
                return Err(BrowserError::HumanTakeoverActive);
            }
            let index = session.target_tab_index(tab_id.as_deref())?;
            require_agent_tab_permission(session, index, human)?;
            let new_tab_id = match &action {
                BrowserAction::NewTab { .. } => {
                    if session.tabs.len() >= MAX_BROWSER_TABS {
                        return Err(BrowserError::TabLimitReached);
                    }
                    let id = generate_hex_bytes(8).map_err(|_| BrowserError::Internal)?;
                    if session.tabs.iter().any(|tab| tab.id == id) {
                        return Err(BrowserError::Internal);
                    }
                    Some(id)
                }
                BrowserAction::CloseTab => {
                    if session.tabs.len() <= 1 {
                        return Err(BrowserError::InvalidAction(
                            "cannot close the last remaining tab".to_string(),
                        ));
                    }
                    None
                }
                _ => None,
            };
            (
                Arc::clone(&session.backend),
                session.tabs[index].id.clone(),
                new_tab_id,
            )
        };

        // Enforce NetworkPolicy before any CDP call.
        let policy = if action.needs_network_policy() {
            load_network_policy(&self.network_policy_path)?
        } else {
            NetworkPolicy::default()
        };
        let authorized_url = match action.url() {
            Some(url) => Some(authorize_url(&policy, url)?),
            None => None,
        };

        // Execute backend operation outside the session map mutex.
        let backend_title = match &action {
            BrowserAction::Navigate { .. } => {
                let url = authorized_url
                    .as_deref()
                    .ok_or(BrowserError::NetworkDenied)?;
                backend.navigate(&target_tab_id, url).await?.title
            }
            BrowserAction::Click { selector, x, y } => {
                backend
                    .click(&target_tab_id, selector.as_deref(), *x, *y)
                    .await?;
                None
            }
            BrowserAction::Type { selector, text } => {
                backend
                    .type_text(&target_tab_id, selector.as_deref(), text)
                    .await?;
                None
            }
            BrowserAction::NewTab { .. } => {
                let url = authorized_url.as_deref().unwrap_or("about:blank");
                let created_id = new_tab_id.as_deref().ok_or(BrowserError::Internal)?;
                backend.new_tab(created_id, url).await?.title
            }
            BrowserAction::CloseTab => {
                backend.close_tab(&target_tab_id).await?;
                None
            }
            BrowserAction::SwitchTab => {
                backend.switch_tab(&target_tab_id).await?;
                None
            }
            BrowserAction::Download { .. } | BrowserAction::Screenshot => None,
        };

        let captured = match &action {
            BrowserAction::Download { .. } => None,
            BrowserAction::NewTab { .. } => {
                let created_id = new_tab_id.as_deref().unwrap_or(&target_tab_id);
                backend.capture_screenshot(created_id).await.ok().flatten()
            }
            BrowserAction::CloseTab => None,
            _ => backend
                .capture_screenshot(&target_tab_id)
                .await
                .ok()
                .flatten(),
        };

        let mut inner = lock_inner(&self.inner);
        let session = inner.get_mut(agent).ok_or(BrowserError::SessionNotFound)?;
        if human {
            if session.control != BrowserControl::Human {
                return Err(BrowserError::HumanTakeoverRequired);
            }
        } else if session.control == BrowserControl::Human {
            return Err(BrowserError::HumanTakeoverActive);
        }
        let applied = apply_action(
            session,
            &action,
            tab_id.as_deref(),
            human,
            &policy,
            now,
            new_tab_id,
            backend_title,
        )?;
        refresh_frame_with_capture(session, now, captured);
        let view = session.view();
        Ok(BrowserActionResult {
            action: action.name(),
            tab_id: Some(applied.tab_id),
            view,
        })
    }

    pub(crate) async fn take_over(
        &self,
        actor: &str,
        raw_agent: &str,
    ) -> Result<BrowserSessionView, BrowserError> {
        let agent = normalize_agent(raw_agent)?;
        let now = (self.clock)();
        let view = {
            let mut inner = lock_inner(&self.inner);
            let session = inner.get_mut(&agent).ok_or(BrowserError::SessionNotFound)?;
            session.control = BrowserControl::Human;
            refresh_frame(session, now);
            session.view()
        };
        self.publish_state(&view, actor, "human_takeover");
        if let Some(frame) = view.preview.as_ref() {
            self.publish_frame(&agent, frame);
        }
        self.record_audit(
            actor,
            "browser_human_takeover",
            "success",
            &audit_summary(&agent, "takeover", None, None),
        )
        .await;
        Ok(view)
    }

    pub(crate) async fn hand_back(
        &self,
        actor: &str,
        raw_agent: &str,
    ) -> Result<BrowserSessionView, BrowserError> {
        let agent = normalize_agent(raw_agent)?;
        let now = (self.clock)();
        let view = {
            let mut inner = lock_inner(&self.inner);
            let session = inner.get_mut(&agent).ok_or(BrowserError::SessionNotFound)?;
            session.control = BrowserControl::Agent;
            refresh_frame(session, now);
            session.view()
        };
        self.publish_state(&view, actor, "agent_handback");
        if let Some(frame) = view.preview.as_ref() {
            self.publish_frame(&agent, frame);
        }
        self.record_audit(
            actor,
            "browser_agent_control_resumed",
            "success",
            &audit_summary(&agent, "handback", None, None),
        )
        .await;
        Ok(view)
    }

    pub(crate) async fn set_tab_permission(
        &self,
        actor: &str,
        raw_agent: &str,
        raw_tab_id: &str,
        granted: bool,
    ) -> Result<BrowserSessionView, BrowserError> {
        let agent = normalize_agent(raw_agent)?;
        let tab_id = validate_tab_id(raw_tab_id)?;
        let now = (self.clock)();
        let view = {
            let mut inner = lock_inner(&self.inner);
            let session = inner.get_mut(&agent).ok_or(BrowserError::SessionNotFound)?;
            let tab = session
                .tabs
                .iter_mut()
                .find(|tab| tab.id == tab_id)
                .ok_or(BrowserError::TabNotFound)?;
            tab.permitted = granted;
            refresh_frame(session, now);
            session.view()
        };
        let reason = if granted {
            "tab_permission_granted"
        } else {
            "tab_permission_revoked"
        };
        self.publish_state(&view, actor, reason);
        if let Some(frame) = view.preview.as_ref() {
            self.publish_frame(&agent, frame);
        }
        let action = if granted {
            "browser_tab_permission_granted"
        } else {
            "browser_tab_permission_revoked"
        };
        self.record_audit(
            actor,
            action,
            "success",
            &audit_summary(&agent, reason, Some(&tab_id), None),
        )
        .await;
        Ok(view)
    }

    pub(crate) async fn teardown(
        &self,
        actor: &str,
        raw_agent: &str,
    ) -> Result<BrowserTeardown, BrowserError> {
        self.teardown_with_reason(actor, raw_agent, "requested")
            .await
    }

    async fn teardown_with_reason(
        &self,
        actor: &str,
        raw_agent: &str,
        reason: &str,
    ) -> Result<BrowserTeardown, BrowserError> {
        let agent = normalize_agent(raw_agent)?;
        let removed = {
            let mut inner = lock_inner(&self.inner);
            inner.remove(&agent)
        }
        .ok_or(BrowserError::SessionNotFound)?;
        // Terminate any live CDP process group before wiping the profile directory.
        removed.backend.shutdown().await;
        let profile_removed = remove_profile_dir(&removed.profile_dir);
        let view = removed.view();
        self.publish_state_with_counts(&view, actor, reason, 0, None);
        self.record_audit(
            actor,
            "browser_session_torn_down",
            "success",
            &audit_summary(
                &agent,
                "teardown",
                None,
                Some(if profile_removed {
                    "profile_removed"
                } else {
                    "profile_cleanup_failed"
                }),
            ),
        )
        .await;
        Ok(BrowserTeardown {
            agent,
            profile_removed,
        })
    }

    pub(crate) async fn teardown_all(&self, actor: &str, reason: &str) -> usize {
        let agents: Vec<String> = {
            let inner = lock_inner(&self.inner);
            inner.keys().cloned().collect()
        };
        let mut removed = 0usize;
        for agent in agents {
            if self
                .teardown_with_reason(actor, &agent, reason)
                .await
                .is_ok()
            {
                removed += 1;
            }
        }
        removed
    }

    fn publish_state(&self, view: &BrowserSessionView, actor: &str, reason: &str) {
        self.publish_state_with_counts(
            view,
            actor,
            reason,
            view.tabs.len(),
            view.active_tab_id.clone(),
        );
    }

    fn publish_state_with_counts(
        &self,
        view: &BrowserSessionView,
        actor: &str,
        reason: &str,
        tabs_count: usize,
        active_tab_id: Option<String>,
    ) {
        let session_key = browser_event_session(&view.agent);
        self.events.publish(
            &session_key,
            EventRecord::BrowserStateChanged {
                agent: view.agent.clone(),
                control: view.control.as_str().to_string(),
                active_tab_id,
                tabs_count,
                actor: actor.to_string(),
                reason: reason.to_string(),
            },
        );
    }

    fn publish_frame(&self, agent: &str, frame: &BrowserPreviewFrame) {
        self.events.publish(
            &browser_event_session(agent),
            EventRecord::BrowserFrame {
                agent: agent.to_string(),
                tab_id: frame.tab_id.clone(),
                frame_data: frame.data_uri.clone(),
                captured_at: frame.captured_at,
            },
        );
    }

    async fn record_audit(&self, actor: &str, action: &str, outcome: &str, summary: &str) {
        let mut store = self.store.lock().await;
        if store
            .append_audit_event(&AuditEventInput {
                timestamp: (self.clock)(),
                actor,
                action,
                session_id: None,
                task_id: None,
                outcome,
                summary,
            })
            .is_err()
        {
            log_event(
                "warn",
                "audit_write_failed",
                serde_json::json!({"action": action, "kind": "store_error"}),
            );
        }
    }
}

fn lock_inner(
    inner: &StdMutex<HashMap<String, BrowserSession>>,
) -> StdMutexGuard<'_, HashMap<String, BrowserSession>> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn normalize_agent(raw: &str) -> Result<String, BrowserError> {
    normalize_agent_name(raw).map_err(|_| BrowserError::InvalidAgent)
}

fn browser_event_session(agent: &str) -> String {
    format!("browser:{agent}")
}

fn hex_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len().saturating_mul(2));
    for byte in value.as_bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn prepare_profile_dir(profile_dir: &Path) -> Result<(), BrowserError> {
    if let Some(parent) = profile_dir.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            log_event(
                "warn",
                "browser_profile_error",
                serde_json::json!({"kind": err.kind().to_string()}),
            );
            BrowserError::ProfileIo
        })?;
        #[cfg(unix)]
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    if profile_dir.exists() {
        fs::remove_dir_all(profile_dir).map_err(|_| BrowserError::ProfileIo)?;
    }
    fs::create_dir_all(profile_dir).map_err(|_| BrowserError::ProfileIo)?;
    #[cfg(unix)]
    fs::set_permissions(profile_dir, fs::Permissions::from_mode(0o700))
        .map_err(|_| BrowserError::ProfileIo)?;
    Ok(())
}

fn remove_profile_dir(profile_dir: &Path) -> bool {
    match fs::remove_dir_all(profile_dir) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(err) => {
            log_event(
                "warn",
                "browser_profile_cleanup_failed",
                serde_json::json!({"kind": err.kind().to_string()}),
            );
            false
        }
    }
}

fn load_network_policy(path: &Path) -> Result<NetworkPolicy, BrowserError> {
    match NetworkPolicy::from_file(path) {
        Ok(Some(policy)) => Ok(policy),
        Ok(None) => Ok(NetworkPolicy::default()),
        Err(_) => Err(BrowserError::NetworkDenied),
    }
}

fn validate_url_field(raw: &str) -> Result<(), BrowserError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_BROWSER_URL_BYTES
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(BrowserError::InvalidAction(
            "url must be bounded and free of whitespace or control characters".to_string(),
        ));
    }
    Ok(())
}

fn validate_selector(raw: &str) -> Result<String, BrowserError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_BROWSER_SELECTOR_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return Err(BrowserError::InvalidAction(
            "selector must be non-empty, bounded and control-free".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_tab_id(raw: &str) -> Result<String, BrowserError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_BROWSER_TAB_ID_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return Err(BrowserError::TabNotFound);
    }
    Ok(trimmed.to_string())
}

fn validate_filename(raw: &str) -> Result<(), BrowserError> {
    if raw.is_empty()
        || raw.len() > MAX_BROWSER_FILENAME_BYTES
        || raw == "."
        || raw == ".."
        || raw.contains('/')
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
    {
        return Err(BrowserError::InvalidAction(
            "download filename must be a bounded single path segment".to_string(),
        ));
    }
    Ok(())
}

fn authorize_url(policy: &NetworkPolicy, raw: &str) -> Result<String, BrowserError> {
    let trimmed = raw.trim();
    if trimmed == "about:blank" {
        return Ok(trimmed.to_string());
    }
    let url = Url::parse(trimmed).map_err(|_| BrowserError::NetworkDenied)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(BrowserError::NetworkDenied);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(BrowserError::NetworkDenied);
    }
    let host = url
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or(BrowserError::NetworkDenied)?;
    if host.is_empty() || host.len() > 255 {
        return Err(BrowserError::NetworkDenied);
    }
    if policy
        .deny_hosts
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(&host))
    {
        return Err(BrowserError::NetworkDenied);
    }
    let literal_ip = host.parse::<IpAddr>().ok().or_else(|| {
        if host == "localhost" {
            Some(IpAddr::V4(Ipv4Addr::LOCALHOST))
        } else {
            None
        }
    });
    if let Some(ip) = literal_ip {
        policy
            .authorize_ip(&host, ip)
            .map_err(|_| BrowserError::NetworkDenied)?;
    } else if host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".localdomain")
    {
        let allowed = policy
            .allow_hosts
            .iter()
            .any(|entry| entry.eq_ignore_ascii_case(&host));
        if !allowed {
            return Err(BrowserError::NetworkDenied);
        }
    }
    Ok(url.to_string())
}

fn title_for_url(url: &str) -> String {
    if url == "about:blank" {
        return "Nouvel onglet".to_string();
    }
    Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_string))
        .unwrap_or_else(|| "Page web".to_string())
}

fn sanitize_filename_with_url(
    explicit: Option<&str>,
    url: Option<&str>,
) -> Result<String, BrowserError> {
    if let Some(raw) = explicit {
        validate_filename(raw)?;
        return Ok(raw.to_string());
    }
    let from_url = url
        .and_then(|raw| Url::parse(raw).ok())
        .and_then(|parsed| {
            parsed
                .path_segments()
                .and_then(|mut segments| segments.next_back())
                .filter(|segment| !segment.is_empty())
                .map(str::to_string)
        })
        .filter(|candidate| validate_filename(candidate).is_ok())
        .unwrap_or_else(|| "download.bin".to_string());
    Ok(from_url)
}

#[allow(clippy::too_many_arguments)]
fn apply_action(
    session: &mut BrowserSession,
    action: &BrowserAction,
    explicit_tab_id: Option<&str>,
    human: bool,
    policy: &NetworkPolicy,
    now: i64,
    preallocated_tab_id: Option<String>,
    backend_title: Option<String>,
) -> Result<AppliedAction, BrowserError> {
    match action {
        BrowserAction::Navigate { url } => {
            let index = session.target_tab_index(explicit_tab_id)?;
            require_agent_tab_permission(session, index, human)?;
            let normalized = authorize_url(policy, url)?;
            let tab = &mut session.tabs[index];
            tab.url = normalized.clone();
            tab.title = backend_title
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| title_for_url(&normalized));
            Ok(AppliedAction {
                tab_id: tab.id.clone(),
            })
        }
        BrowserAction::Click { .. } => {
            let index = session.target_tab_index(explicit_tab_id)?;
            require_agent_tab_permission(session, index, human)?;
            Ok(AppliedAction {
                tab_id: session.tabs[index].id.clone(),
            })
        }
        BrowserAction::Type { .. } => {
            let index = session.target_tab_index(explicit_tab_id)?;
            require_agent_tab_permission(session, index, human)?;
            // Form input is never stored or emitted: only the action is audited.
            Ok(AppliedAction {
                tab_id: session.tabs[index].id.clone(),
            })
        }
        BrowserAction::NewTab { url } => {
            let source_index = session.target_tab_index(explicit_tab_id)?;
            require_agent_tab_permission(session, source_index, human)?;
            if session.tabs.len() >= MAX_BROWSER_TABS {
                return Err(BrowserError::TabLimitReached);
            }
            let normalized = match url {
                Some(url) => authorize_url(policy, url)?,
                None => "about:blank".to_string(),
            };
            let tab_id = match preallocated_tab_id {
                Some(id) => id,
                None => generate_hex_bytes(8).map_err(|_| BrowserError::Internal)?,
            };
            if session.tabs.iter().any(|tab| tab.id == tab_id) {
                return Err(BrowserError::Internal);
            }
            let tab = BrowserTab {
                id: tab_id.clone(),
                title: backend_title
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or_else(|| title_for_url(&normalized)),
                url: normalized,
                permitted: false,
                created_at: now,
            };
            session.tabs.push(tab);
            session.active_tab_id = tab_id.clone();
            Ok(AppliedAction { tab_id })
        }
        BrowserAction::CloseTab => {
            let index = session.target_tab_index(explicit_tab_id)?;
            require_agent_tab_permission(session, index, human)?;
            if session.tabs.len() <= 1 {
                return Err(BrowserError::InvalidAction(
                    "cannot close the last remaining tab".to_string(),
                ));
            }
            let removed = session.tabs.remove(index);
            if session.active_tab_id == removed.id {
                let next_index = index.min(session.tabs.len().saturating_sub(1));
                session.active_tab_id = session.tabs[next_index].id.clone();
            }
            Ok(AppliedAction { tab_id: removed.id })
        }
        BrowserAction::SwitchTab => {
            let index = session.target_tab_index(explicit_tab_id)?;
            require_agent_tab_permission(session, index, human)?;
            let tab_id = session.tabs[index].id.clone();
            session.active_tab_id = tab_id.clone();
            Ok(AppliedAction { tab_id })
        }
        BrowserAction::Download { filename, url } => {
            let index = session.target_tab_index(explicit_tab_id)?;
            require_agent_tab_permission(session, index, human)?;
            let normalized_url = match url {
                Some(url) => Some(authorize_url(policy, url)?),
                None => None,
            };
            if let Some(url) = normalized_url.as_ref() {
                if url.len() > MAX_DOWNLOAD_URL_BYTES {
                    return Err(BrowserError::InvalidAction(
                        "download url exceeds the bounded length".to_string(),
                    ));
                }
            }
            let filename =
                sanitize_filename_with_url(filename.as_deref(), normalized_url.as_deref())?;
            let download_id = generate_hex_bytes(8).map_err(|_| BrowserError::Internal)?;
            session.downloads.push_front(BrowserDownload {
                id: download_id,
                filename,
                url: normalized_url,
                created_at: now,
            });
            while session.downloads.len() > MAX_BROWSER_DOWNLOADS {
                session.downloads.pop_back();
            }
            Ok(AppliedAction {
                tab_id: session.tabs[index].id.clone(),
            })
        }
        BrowserAction::Screenshot => {
            let index = session.target_tab_index(explicit_tab_id)?;
            require_agent_tab_permission(session, index, human)?;
            Ok(AppliedAction {
                tab_id: session.tabs[index].id.clone(),
            })
        }
    }
}

fn require_agent_tab_permission(
    session: &BrowserSession,
    index: usize,
    human: bool,
) -> Result<(), BrowserError> {
    if !human && !session.tabs[index].permitted {
        return Err(BrowserError::TabPermissionRequired);
    }
    Ok(())
}

fn refresh_frame(session: &mut BrowserSession, now: i64) {
    refresh_frame_with_capture(session, now, None);
}

fn refresh_frame_with_capture(
    session: &mut BrowserSession,
    now: i64,
    captured: Option<CapturedFrame>,
) {
    let active_tab = session
        .tabs
        .iter()
        .find(|tab| tab.id == session.active_tab_id)
        .cloned();
    let Some(tab) = active_tab else {
        return;
    };
    let next_sequence = session.frame_sequence.saturating_add(1);
    let frame = match captured {
        Some(captured) if captured.data_uri.len() <= MAX_PREVIEW_FRAME_BYTES => {
            BrowserPreviewFrame {
                tab_id: tab.id.clone(),
                mime: captured.mime,
                data_uri: captured.data_uri,
                width: captured.width,
                height: captured.height,
                captured_at: now,
                sequence: next_sequence,
            }
        }
        _ => render_frame(session, &tab, now, next_sequence),
    };
    session.frame_sequence = next_sequence;
    session.preview = Some(frame);
    session.updated_at = now;
}

fn render_frame(
    session: &BrowserSession,
    tab: &BrowserTab,
    captured_at: i64,
    sequence: u64,
) -> BrowserPreviewFrame {
    let control_label = match session.control {
        BrowserControl::Agent => "Controle agent",
        BrowserControl::Human => "Prise de main humaine",
    };
    let permission_label = if tab.permitted {
        "Permission agent : accordee"
    } else {
        "Permission agent : refusee"
    };
    let title = xml_escape(&truncate_chars(&tab.title, MAX_FRAME_TITLE_CHARS));
    let url = xml_escape(&truncate_chars(&tab.url, MAX_FRAME_URL_CHARS));
    let tabs_line = format!(
        "{} onglet(s) - {} telechargement(s)",
        session.tabs.len(),
        session.downloads.len()
    );
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{FRAME_WIDTH}" height="{FRAME_HEIGHT}" viewBox="0 0 {FRAME_WIDTH} {FRAME_HEIGHT}"><rect width="{FRAME_WIDTH}" height="{FRAME_HEIGHT}" fill="#0f172a"/><rect x="24" y="24" width="912" height="64" rx="14" fill="#1e293b" stroke="#334155"/><rect x="44" y="48" width="10" height="10" rx="5" fill="#38bdf8"/><text x="66" y="60" fill="#e2e8f0" font-family="sans-serif" font-size="18">{title}</text><rect x="24" y="104" width="912" height="44" rx="12" fill="#111c33" stroke="#1e293b"/><text x="44" y="132" fill="#93c5fd" font-family="monospace" font-size="15">{url}</text><rect x="24" y="172" width="912" height="360" rx="16" fill="#f8fafc"/><text x="64" y="236" fill="#0f172a" font-family="sans-serif" font-size="24">{title}</text><text x="64" y="276" fill="#475569" font-family="sans-serif" font-size="16">{control_label} - {permission_label}</text><text x="64" y="310" fill="#64748b" font-family="sans-serif" font-size="14">{tabs_line}</text><text x="24" y="570" fill="#94a3b8" font-family="sans-serif" font-size="14">Tacet - apercu navigateur isole</text></svg>"##
    );
    let data_uri = format!(
        "data:image/svg+xml;charset=utf-8,{}",
        percent_encode(svg.as_bytes())
    );
    let data_uri = if data_uri.len() > MAX_PREVIEW_FRAME_BYTES {
        let fallback = r##"<svg xmlns="http://www.w3.org/2000/svg" width="960" height="600" viewBox="0 0 960 600"><rect width="960" height="600" fill="#0f172a"/><text x="48" y="300" fill="#e2e8f0" font-family="sans-serif" font-size="22">Tacet - apercu navigateur isole</text></svg>"##;
        format!(
            "data:image/svg+xml;charset=utf-8,{}",
            percent_encode(fallback.as_bytes())
        )
    } else {
        data_uri
    };
    BrowserPreviewFrame {
        tab_id: tab.id.clone(),
        mime: "image/svg+xml".to_string(),
        data_uri,
        width: FRAME_WIDTH,
        height: FRAME_HEIGHT,
        captured_at,
        sequence,
    }
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn xml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn percent_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len().saturating_mul(3));
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

fn audit_summary(agent: &str, action: &str, tab_id: Option<&str>, detail: Option<&str>) -> String {
    let mut summary = format!(
        "agent={} action={}",
        bounded_label(agent, 64),
        bounded_label(action, 48)
    );
    if let Some(tab_id) = tab_id {
        summary.push_str(&format!(" tab={}", bounded_label(tab_id, 32)));
    }
    if let Some(detail) = detail {
        summary.push_str(&format!(" detail={}", bounded_label(detail, 96)));
    }
    summary
}

fn bounded_label(value: &str, max_bytes: usize) -> String {
    let redacted = tacet_core::redact::redact_secrets(value);
    let cleaned: String = redacted
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let mut end = max_bytes.min(cleaned.len());
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    cleaned[..end].to_string()
}

/// Builds the bounded set of browser workspace tools bound to `agent`.
///
/// Every mutating call routes through [`BrowserManager::agent_action`], so
/// `NetworkPolicy`, default-deny per-tab permission, human takeover lock,
/// secret-free auditing, and bounded previews are always enforced.
pub(crate) fn build_browser_tools(
    browsers: Arc<BrowserManager>,
    agent: &str,
) -> Vec<Box<dyn Tool>> {
    let agent = agent.to_string();
    vec![
        Box::new(BrowserNavigateTool {
            browsers: Arc::clone(&browsers),
            agent: agent.clone(),
        }),
        Box::new(BrowserClickTool {
            browsers: Arc::clone(&browsers),
            agent: agent.clone(),
        }),
        Box::new(BrowserTypeTool {
            browsers: Arc::clone(&browsers),
            agent: agent.clone(),
        }),
        Box::new(BrowserScreenshotTool {
            browsers: Arc::clone(&browsers),
            agent: agent.clone(),
        }),
        Box::new(BrowserTabsTool { browsers, agent }),
    ]
}

fn format_browser_tool_error(err: BrowserError) -> String {
    format!("{}: {}", err.code(), err.message())
}

fn parse_tool_args(arguments_json: &str) -> Result<Value, String> {
    if arguments_json.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(arguments_json).map_err(|err| format!("invalid JSON arguments: {err}"))
}

fn opt_string_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_string)
}

struct BrowserNavigateTool {
    browsers: Arc<BrowserManager>,
    agent: String,
}

impl Tool for BrowserNavigateTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser_navigate",
            short_description: "Navigate a permitted isolated browser tab to an http/https URL.",
            parameters_json_schema: r#"{"type":"object","properties":{"url":{"type":"string"},"tab_id":{"type":"string"}},"required":["url"],"additionalProperties":false}"#,
        }
    }

    fn is_network_tool(&self) -> bool {
        true
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> BackendFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let args = parse_tool_args(arguments_json)?;
            let url = opt_string_arg(&args, "url")
                .ok_or_else(|| "missing required string field 'url'".to_string())?;
            let tab_id = opt_string_arg(&args, "tab_id");
            let result = self
                .browsers
                .agent_action(
                    "agent",
                    &self.agent,
                    BrowserActionInput {
                        action: "navigate".to_string(),
                        tab_id,
                        url: Some(url),
                        ..BrowserActionInput::default()
                    },
                )
                .await
                .map_err(format_browser_tool_error)?;
            let tab = result
                .tab_id
                .as_deref()
                .and_then(|id| result.view.tabs.iter().find(|tab| tab.id == id));
            Ok(json!({
                "ok": true,
                "agent": result.view.agent,
                "backend_mode": result.view.backend_mode,
                "control": result.view.control,
                "tab_id": result.tab_id,
                "url": tab.map(|tab| tab.url.as_str()),
                "title": tab.map(|tab| tab.title.as_str()),
            })
            .to_string())
        })
    }
}

struct BrowserClickTool {
    browsers: Arc<BrowserManager>,
    agent: String,
}

impl Tool for BrowserClickTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser_click",
            short_description: "Click a CSS selector or (x, y) point on a permitted browser tab.",
            parameters_json_schema: r#"{"type":"object","properties":{"selector":{"type":"string"},"x":{"type":"integer"},"y":{"type":"integer"},"tab_id":{"type":"string"}},"additionalProperties":false}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> BackendFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let args = parse_tool_args(arguments_json)?;
            let result = self
                .browsers
                .agent_action(
                    "agent",
                    &self.agent,
                    BrowserActionInput {
                        action: "click".to_string(),
                        tab_id: opt_string_arg(&args, "tab_id"),
                        selector: opt_string_arg(&args, "selector"),
                        x: args.get("x").and_then(Value::as_i64),
                        y: args.get("y").and_then(Value::as_i64),
                        ..BrowserActionInput::default()
                    },
                )
                .await
                .map_err(format_browser_tool_error)?;
            Ok(json!({
                "ok": true,
                "agent": result.view.agent,
                "backend_mode": result.view.backend_mode,
                "tab_id": result.tab_id,
                "action": "click",
            })
            .to_string())
        })
    }
}

struct BrowserTypeTool {
    browsers: Arc<BrowserManager>,
    agent: String,
}

impl Tool for BrowserTypeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser_type",
            short_description: "Type text into a permitted browser tab without echoing the text.",
            parameters_json_schema: r#"{"type":"object","properties":{"text":{"type":"string"},"selector":{"type":"string"},"tab_id":{"type":"string"}},"required":["text"],"additionalProperties":false}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> BackendFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let args = parse_tool_args(arguments_json)?;
            let text = opt_string_arg(&args, "text")
                .ok_or_else(|| "missing required string field 'text'".to_string())?;
            let result = self
                .browsers
                .agent_action(
                    "agent",
                    &self.agent,
                    BrowserActionInput {
                        action: "type".to_string(),
                        tab_id: opt_string_arg(&args, "tab_id"),
                        selector: opt_string_arg(&args, "selector"),
                        text: Some(text),
                        ..BrowserActionInput::default()
                    },
                )
                .await
                .map_err(format_browser_tool_error)?;
            // Never echo typed form text back into tool output or logs.
            Ok(json!({
                "ok": true,
                "agent": result.view.agent,
                "backend_mode": result.view.backend_mode,
                "tab_id": result.tab_id,
                "action": "type",
            })
            .to_string())
        })
    }
}

struct BrowserScreenshotTool {
    browsers: Arc<BrowserManager>,
    agent: String,
}

impl Tool for BrowserScreenshotTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser_screenshot",
            short_description: "Capture a bounded preview screenshot of a permitted browser tab.",
            parameters_json_schema: r#"{"type":"object","properties":{"tab_id":{"type":"string"}},"additionalProperties":false}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> BackendFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let args = parse_tool_args(arguments_json)?;
            let result = self
                .browsers
                .agent_action(
                    "agent",
                    &self.agent,
                    BrowserActionInput {
                        action: "screenshot".to_string(),
                        tab_id: opt_string_arg(&args, "tab_id"),
                        ..BrowserActionInput::default()
                    },
                )
                .await
                .map_err(format_browser_tool_error)?;
            let preview = result.view.preview.as_ref();
            Ok(json!({
                "ok": true,
                "agent": result.view.agent,
                "backend_mode": result.view.backend_mode,
                "tab_id": result.tab_id,
                "mime": preview.map(|frame| frame.mime.as_str()),
                "width": preview.map(|frame| frame.width),
                "height": preview.map(|frame| frame.height),
                "bytes": preview.map(|frame| frame.data_uri.len()),
                "captured_at": preview.map(|frame| frame.captured_at),
                "sequence": preview.map(|frame| frame.sequence),
            })
            .to_string())
        })
    }
}

struct BrowserTabsTool {
    browsers: Arc<BrowserManager>,
    agent: String,
}

impl Tool for BrowserTabsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser_tabs",
            short_description: "List, open, switch, or close tabs in the isolated browser session.",
            parameters_json_schema: r#"{"type":"object","properties":{"action":{"type":"string","enum":["list","new_tab","close_tab","switch_tab"]},"tab_id":{"type":"string"},"url":{"type":"string"}},"additionalProperties":false}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> BackendFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let args = parse_tool_args(arguments_json)?;
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("list")
                .to_ascii_lowercase();
            let view = if action == "list" {
                self.browsers
                    .get(&self.agent)
                    .map_err(format_browser_tool_error)?
            } else if matches!(action.as_str(), "new_tab" | "close_tab" | "switch_tab") {
                self.browsers
                    .agent_action(
                        "agent",
                        &self.agent,
                        BrowserActionInput {
                            action,
                            tab_id: opt_string_arg(&args, "tab_id"),
                            url: opt_string_arg(&args, "url"),
                            ..BrowserActionInput::default()
                        },
                    )
                    .await
                    .map_err(format_browser_tool_error)?
                    .view
            } else {
                return Err(
                    "invalid_browser_action: browser_tabs action must be list, new_tab, close_tab, or switch_tab"
                        .to_string(),
                );
            };
            Ok(json!({
                "ok": true,
                "agent": view.agent,
                "backend_mode": view.backend_mode,
                "control": view.control,
                "active_tab_id": view.active_tab_id,
                "tabs": view.tabs,
            })
            .to_string())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let seq = TEST_SEQ.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "tacet_browser_{label}_{}_{timestamp}_{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Harness {
        _dir: TestDir,
        manager: BrowserManager,
        store: Arc<AsyncMutex<Store>>,
        profiles_dir: PathBuf,
    }

    fn harness(label: &str) -> Harness {
        let dir = TestDir::new(label);
        let profiles_dir = dir.path().join("browser-profiles");
        let store = Arc::new(AsyncMutex::new(
            Store::open(dir.path().join("sessions.sqlite")).unwrap(),
        ));
        let events = Arc::new(EventHub::new(16, Arc::new(|| 1_700_000_000)));
        let manager = BrowserManager::new(
            events,
            Arc::clone(&store),
            Arc::new(|| 1_700_000_000),
            profiles_dir.clone(),
            dir.path().join("browser-network.json"),
        );
        Harness {
            _dir: dir,
            manager,
            store,
            profiles_dir,
        }
    }

    fn navigate(url: &str) -> BrowserActionInput {
        BrowserActionInput {
            action: "navigate".to_string(),
            url: Some(url.to_string()),
            ..BrowserActionInput::default()
        }
    }

    #[tokio::test]
    async fn sessions_are_isolated_by_agent_and_profiles_are_owner_only() {
        let h = harness("isolation");
        let alpha = h.manager.start("api", "alpha").await.unwrap();
        let beta = h.manager.start("api", "beta").await.unwrap();
        assert_ne!(alpha.agent, beta.agent);
        assert_eq!(h.manager.list().len(), 2);
        assert!(matches!(
            h.manager.start("api", "alpha").await,
            Err(BrowserError::SessionExists)
        ));
        assert!(matches!(
            h.manager.start("api", "../escape").await,
            Err(BrowserError::InvalidAgent)
        ));

        let alpha_dir = h.manager.profile_dir_for("alpha").unwrap();
        let beta_dir = h.manager.profile_dir_for("beta").unwrap();
        assert_ne!(alpha_dir, beta_dir);
        assert!(alpha_dir.starts_with(&h.profiles_dir));
        assert!(beta_dir.starts_with(&h.profiles_dir));
        assert_eq!(
            fs::metadata(&alpha_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::write(alpha_dir.join("cookies.txt"), "alpha-only").unwrap();
        assert!(!beta_dir.join("cookies.txt").exists());

        let torn = h.manager.teardown("api", "alpha").await.unwrap();
        assert!(torn.profile_removed);
        assert!(!alpha_dir.exists());
        assert!(beta_dir.exists());
        assert!(matches!(
            h.manager.get("alpha"),
            Err(BrowserError::SessionNotFound)
        ));
        assert_eq!(h.manager.list().len(), 1);
        assert!(
            h.manager
                .teardown("api", "beta")
                .await
                .unwrap()
                .profile_removed
        );
        assert!(!beta_dir.exists());
    }

    #[tokio::test]
    async fn agent_actions_are_refused_by_default_until_tab_permission_is_granted() {
        let h = harness("permission");
        let view = h.manager.start("api", "research").await.unwrap();
        let tab_id = view.tabs[0].id.clone();
        assert!(!view.tabs[0].permitted);
        assert_eq!(view.tabs[0].url, "about:blank");

        let denied = h
            .manager
            .agent_action("api", "research", navigate("https://example.com"))
            .await
            .unwrap_err();
        assert_eq!(denied, BrowserError::TabPermissionRequired);
        assert_eq!(
            h.manager.get("research").unwrap().tabs[0].url,
            "about:blank"
        );

        let granted = h
            .manager
            .set_tab_permission("panel", "research", &tab_id, true)
            .await
            .unwrap();
        assert!(granted.tabs[0].permitted);
        let navigated = h
            .manager
            .agent_action("api", "research", navigate("https://example.com"))
            .await
            .unwrap();
        assert_eq!(navigated.view.tabs[0].url, "https://example.com/");
        assert_eq!(navigated.view.tabs[0].title, "example.com");
        let frame = navigated.view.preview.expect("frame expected");
        assert!(frame
            .data_uri
            .starts_with("data:image/svg+xml;charset=utf-8,"));
        assert!(frame.data_uri.len() <= MAX_PREVIEW_FRAME_BYTES);

        h.manager
            .set_tab_permission("panel", "research", &tab_id, false)
            .await
            .unwrap();
        let click = BrowserActionInput {
            action: "click".to_string(),
            selector: Some("#submit".to_string()),
            ..BrowserActionInput::default()
        };
        assert!(matches!(
            h.manager.agent_action("api", "research", click).await,
            Err(BrowserError::TabPermissionRequired)
        ));
        let audit = h.store.lock().await.list_audit_events(50, None).unwrap();
        let actions: Vec<_> = audit.iter().map(|event| event.action.as_str()).collect();
        assert!(actions.contains(&"browser_action_denied"));
        assert!(actions.contains(&"browser_tab_permission_granted"));
        assert!(actions.contains(&"browser_tab_permission_revoked"));
    }

    #[tokio::test]
    async fn human_takeover_blocks_agent_actions_until_hand_back() {
        let h = harness("takeover");
        let view = h.manager.start("api", "assistant").await.unwrap();
        let tab_id = view.tabs[0].id.clone();
        h.manager
            .set_tab_permission("panel", "assistant", &tab_id, true)
            .await
            .unwrap();

        assert!(matches!(
            h.manager
                .human_action("panel", "assistant", navigate("https://example.com"))
                .await,
            Err(BrowserError::HumanTakeoverRequired)
        ));

        let taken = h.manager.take_over("panel", "assistant").await.unwrap();
        assert_eq!(taken.control, BrowserControl::Human);
        let blocked = h
            .manager
            .agent_action("api", "assistant", navigate("https://example.com"))
            .await
            .unwrap_err();
        assert_eq!(blocked, BrowserError::HumanTakeoverActive);
        let human = h
            .manager
            .human_action("panel", "assistant", navigate("https://example.com"))
            .await
            .unwrap();
        assert_eq!(human.view.tabs[0].url, "https://example.com/");

        let handed = h.manager.hand_back("panel", "assistant").await.unwrap();
        assert_eq!(handed.control, BrowserControl::Agent);
        let resumed = h
            .manager
            .agent_action("api", "assistant", navigate("https://example.org"))
            .await
            .unwrap();
        assert_eq!(resumed.view.tabs[0].url, "https://example.org/");
    }

    #[tokio::test]
    async fn network_policy_downloads_tabs_and_bounds_are_enforced() {
        let h = harness("policy");
        let view = h.manager.start("api", "navigator").await.unwrap();
        let tab_id = view.tabs[0].id.clone();
        h.manager
            .set_tab_permission("panel", "navigator", &tab_id, true)
            .await
            .unwrap();

        for blocked in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "http://localhost:7878/",
            "http://169.254.169.254/latest/meta-data",
            "https://user:password@example.com/",
            "https://service.local/",
        ] {
            assert!(
                matches!(
                    h.manager
                        .agent_action("api", "navigator", navigate(blocked))
                        .await,
                    Err(BrowserError::NetworkDenied)
                ),
                "expected deny for {blocked}"
            );
        }
        fs::write(
            h._dir.path().join("browser-network.json"),
            r#"{"deny_hosts":["blocked.example"]}"#,
        )
        .unwrap();
        assert!(matches!(
            h.manager
                .agent_action("api", "navigator", navigate("https://blocked.example/"))
                .await,
            Err(BrowserError::NetworkDenied)
        ));
        h.manager
            .agent_action("api", "navigator", navigate("https://example.com/"))
            .await
            .unwrap();

        let bad_download = BrowserActionInput {
            action: "download".to_string(),
            filename: Some("../secret".to_string()),
            ..BrowserActionInput::default()
        };
        assert!(matches!(
            h.manager
                .agent_action("api", "navigator", bad_download)
                .await,
            Err(BrowserError::InvalidAction(_))
        ));
        let download = BrowserActionInput {
            action: "download".to_string(),
            filename: Some("report.pdf".to_string()),
            url: Some("https://example.com/report.pdf".to_string()),
            ..BrowserActionInput::default()
        };
        let downloaded = h
            .manager
            .agent_action("api", "navigator", download)
            .await
            .unwrap();
        assert_eq!(downloaded.view.downloads.len(), 1);
        assert_eq!(downloaded.view.downloads[0].filename, "report.pdf");

        let new_tab = || BrowserActionInput {
            action: "new_tab".to_string(),
            tab_id: Some(tab_id.clone()),
            ..BrowserActionInput::default()
        };
        for expected in 2..=MAX_BROWSER_TABS {
            let opened = h
                .manager
                .agent_action("api", "navigator", new_tab())
                .await
                .unwrap();
            assert_eq!(opened.view.tabs.len(), expected);
        }
        let full = h
            .manager
            .agent_action("api", "navigator", new_tab())
            .await
            .unwrap_err();
        assert_eq!(full, BrowserError::TabLimitReached);
        assert_eq!(
            h.manager.get("navigator").unwrap().tabs.len(),
            MAX_BROWSER_TABS
        );

        let screenshot = BrowserActionInput {
            action: "screenshot".to_string(),
            tab_id: Some(tab_id),
            ..BrowserActionInput::default()
        };
        let screenshot = h
            .manager
            .agent_action("api", "navigator", screenshot)
            .await
            .unwrap();
        assert!(screenshot.view.preview.unwrap().data_uri.len() <= MAX_PREVIEW_FRAME_BYTES);
    }

    #[tokio::test]
    async fn telemetry_events_are_bounded_and_never_include_typed_text() {
        let h = harness("secret_text");
        let view = h.manager.start("api", "form").await.unwrap();
        let tab_id = view.tabs[0].id.clone();
        h.manager
            .set_tab_permission("panel", "form", &tab_id, true)
            .await
            .unwrap();
        let mut receiver = h.manager.events.subscribe();
        let secret = "synthetic-form-value-not-for-logs";
        let typed = BrowserActionInput {
            action: "type".to_string(),
            selector: Some("#password".to_string()),
            text: Some(secret.to_string()),
            ..BrowserActionInput::default()
        };
        h.manager.agent_action("api", "form", typed).await.unwrap();
        let mut frames = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            frames.push(event);
        }
        assert!(frames
            .iter()
            .any(|event| matches!(event.event, EventRecord::BrowserStateChanged { .. })));
        assert!(frames
            .iter()
            .any(|event| matches!(event.event, EventRecord::BrowserFrame { .. })));
        let serialized = serde_json::to_string(&frames).unwrap();
        assert!(!serialized.contains(secret));
        assert!(!serialized.contains("#password"));
    }

    #[tokio::test]
    async fn mock_cdp_backend_executes_actions_enforces_guards_and_tears_down() {
        use futures_util::{SinkExt, StreamExt};
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;
        use tokio_tungstenite::tungstenite::Message;

        const TINY_PNG_BASE64: &str =
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(StdMutex::new(Vec::<Value>::new()));
        let recorded_server = Arc::clone(&recorded);
        let oversize_screenshot = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let oversize_server = Arc::clone(&oversize_screenshot);

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let mut target_seq = 1u64;
            while let Some(Ok(message)) = ws.next().await {
                let Message::Text(text) = message else {
                    if matches!(message, Message::Close(_)) {
                        break;
                    }
                    continue;
                };
                let req: Value = serde_json::from_str(&text).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap_or_default();
                recorded_server.lock().unwrap().push(req.clone());

                let result = match method {
                    "Target.getTargets" => json!({
                        "targetInfos": [{
                            "targetId": "target-1",
                            "type": "page",
                            "url": "about:blank"
                        }]
                    }),
                    "Target.createTarget" => {
                        target_seq += 1;
                        json!({ "targetId": format!("target-{target_seq}") })
                    }
                    "Target.attachToTarget" => {
                        let target_id = req["params"]["targetId"].as_str().unwrap_or("target-1");
                        json!({ "sessionId": format!("session-{target_id}") })
                    }
                    "Target.closeTarget" => json!({ "success": true }),
                    "Target.activateTarget" => json!({}),
                    "Page.enable" | "Runtime.enable" => json!({}),
                    "Page.navigate" => json!({ "frameId": "frame-1" }),
                    "Runtime.evaluate" => {
                        let expr = req["params"]["expression"].as_str().unwrap_or_default();
                        if expr == "document.title" {
                            json!({ "result": { "type": "string", "value": "Example Title" } })
                        } else {
                            json!({ "result": { "type": "boolean", "value": true } })
                        }
                    }
                    "Input.dispatchMouseEvent" | "Input.insertText" => json!({}),
                    "Page.captureScreenshot" => {
                        if oversize_server.load(Ordering::SeqCst) {
                            json!({ "data": "A".repeat(MAX_PREVIEW_FRAME_BYTES + 2048) })
                        } else {
                            json!({ "data": TINY_PNG_BASE64 })
                        }
                    }
                    _ => json!({}),
                };
                let reply = json!({ "id": id, "result": result }).to_string();
                if ws.send(Message::Text(reply.into())).await.is_err() {
                    break;
                }
            }
        });

        let h = harness("mock_cdp");
        let ws_url = format!("ws://{addr}/devtools/browser/mock");
        let backend = Arc::new(
            CdpBrowserBackend::connect_ws(&ws_url, "tab-initial")
                .await
                .unwrap(),
        );
        let view = h
            .manager
            .start_with_backend("api", "cdp_agent", "tab-initial".to_string(), backend)
            .await
            .unwrap();
        assert_eq!(view.backend_mode, BrowserBackendMode::Cdp);
        assert_eq!(
            view.preview.as_ref().unwrap().mime,
            "image/png",
            "expected real PNG screenshot from mock CDP"
        );
        assert!(view
            .preview
            .as_ref()
            .unwrap()
            .data_uri
            .starts_with("data:image/png;base64,"));

        // Tab permission refusal happens before any CDP navigate call.
        let count_before_denied = recorded.lock().unwrap().len();
        assert_eq!(
            h.manager
                .agent_action("api", "cdp_agent", navigate("https://example.com"))
                .await
                .unwrap_err(),
            BrowserError::TabPermissionRequired
        );
        assert_eq!(recorded.lock().unwrap().len(), count_before_denied);

        h.manager
            .set_tab_permission("panel", "cdp_agent", "tab-initial", true)
            .await
            .unwrap();

        // Network policy refusal happens before any CDP navigate call.
        let count_before_policy = recorded.lock().unwrap().len();
        assert_eq!(
            h.manager
                .agent_action("api", "cdp_agent", navigate("http://127.0.0.1:9222/"))
                .await
                .unwrap_err(),
            BrowserError::NetworkDenied
        );
        assert_eq!(recorded.lock().unwrap().len(), count_before_policy);

        // Allowed navigate updates URL, title from CDP Runtime.evaluate, and screenshot.
        let navigated = h
            .manager
            .agent_action("api", "cdp_agent", navigate("https://example.com"))
            .await
            .unwrap();
        assert_eq!(navigated.view.tabs[0].url, "https://example.com/");
        assert_eq!(navigated.view.tabs[0].title, "Example Title");
        assert_eq!(navigated.view.preview.as_ref().unwrap().mime, "image/png");

        // Click by selector and type text (secret must never appear in audit events).
        let secret = "synthetic-cdp-input-never-logged";
        h.manager
            .agent_action(
                "api",
                "cdp_agent",
                BrowserActionInput {
                    action: "click".to_string(),
                    selector: Some("#submit".to_string()),
                    ..BrowserActionInput::default()
                },
            )
            .await
            .unwrap();
        h.manager
            .agent_action(
                "api",
                "cdp_agent",
                BrowserActionInput {
                    action: "type".to_string(),
                    selector: Some("#secret".to_string()),
                    text: Some(secret.to_string()),
                    ..BrowserActionInput::default()
                },
            )
            .await
            .unwrap();

        // Human takeover blocks agent actions before hitting CDP.
        h.manager.take_over("panel", "cdp_agent").await.unwrap();
        let count_before_lock = recorded.lock().unwrap().len();
        assert_eq!(
            h.manager
                .agent_action("api", "cdp_agent", navigate("https://example.org"))
                .await
                .unwrap_err(),
            BrowserError::HumanTakeoverActive
        );
        assert_eq!(recorded.lock().unwrap().len(), count_before_lock);
        h.manager.hand_back("panel", "cdp_agent").await.unwrap();

        // Oversized screenshot falls back safely to bounded SVG preview.
        oversize_screenshot.store(true, Ordering::SeqCst);
        let bounded = h
            .manager
            .agent_action(
                "api",
                "cdp_agent",
                BrowserActionInput {
                    action: "screenshot".to_string(),
                    tab_id: Some("tab-initial".to_string()),
                    ..BrowserActionInput::default()
                },
            )
            .await
            .unwrap();
        let frame = bounded.view.preview.unwrap();
        assert!(frame.data_uri.len() <= MAX_PREVIEW_FRAME_BYTES);
        assert_eq!(frame.mime, "image/svg+xml");

        // Teardown removes profile directory and closes WS cleanly.
        let profile_dir = h.manager.profile_dir_for("cdp_agent").unwrap();
        assert!(profile_dir.exists());
        let torn = h.manager.teardown("api", "cdp_agent").await.unwrap();
        assert!(torn.profile_removed);
        assert!(!profile_dir.exists());
        let _ = server.await;

        let methods: Vec<String> = recorded
            .lock()
            .unwrap()
            .iter()
            .filter_map(|req| req["method"].as_str().map(str::to_string))
            .collect();
        assert!(methods.contains(&"Page.navigate".to_string()));
        assert!(methods.contains(&"Input.insertText".to_string()));
        assert!(methods.contains(&"Page.captureScreenshot".to_string()));

        let audit = h.store.lock().await.list_audit_events(50, None).unwrap();
        let audit_debug = format!("{audit:?}");
        assert!(!audit_debug.contains(secret));
    }

    #[tokio::test]
    async fn agent_browser_tools_enforce_guards_and_never_echo_typed_text() {
        let h = harness("agent_tools");
        let browsers = Arc::new(h.manager);
        let view = browsers.start("api", "helper").await.unwrap();
        let tab_id = view.tabs[0].id.clone();

        let tools = build_browser_tools(Arc::clone(&browsers), "helper");
        let by_name = |name: &str| {
            tools
                .iter()
                .find(|tool| tool.spec().name == name)
                .unwrap_or_else(|| panic!("missing tool {name}"))
        };

        // List tabs works and reports simulated mode truthfully.
        let listed = by_name("browser_tabs")
            .execute_raw(r#"{"action":"list"}"#)
            .await
            .unwrap();
        let listed_json: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(listed_json["ok"], true);
        assert_eq!(listed_json["backend_mode"], "simulated");
        assert_eq!(listed_json["tabs"].as_array().unwrap().len(), 1);

        // Navigate is denied before per-tab permission is granted.
        let err = by_name("browser_navigate")
            .execute_raw(r#"{"url":"https://example.com"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("browser_tab_permission_required"));

        browsers
            .set_tab_permission("panel", "helper", &tab_id, true)
            .await
            .unwrap();

        // Blocked scheme is denied by NetworkPolicy.
        let err = by_name("browser_navigate")
            .execute_raw(r#"{"url":"javascript:alert(1)"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("browser_network_denied"));

        let nav = by_name("browser_navigate")
            .execute_raw(r#"{"url":"https://example.com"}"#)
            .await
            .unwrap();
        let nav_json: Value = serde_json::from_str(&nav).unwrap();
        assert_eq!(nav_json["url"], "https://example.com/");

        let secret = "synthetic-tool-secret-value";
        let typed = by_name("browser_type")
            .execute_raw(&json!({"selector": "#email", "text": secret}).to_string())
            .await
            .unwrap();
        assert!(!typed.contains(secret));
        assert!(typed.contains("\"ok\":true"));

        let clicked = by_name("browser_click")
            .execute_raw(r##"{"selector":"#submit"}"##)
            .await
            .unwrap();
        assert!(clicked.contains("\"action\":\"click\""));

        let shot = by_name("browser_screenshot")
            .execute_raw("{}")
            .await
            .unwrap();
        let shot_json: Value = serde_json::from_str(&shot).unwrap();
        assert!(shot_json["bytes"].as_u64().unwrap() <= MAX_PREVIEW_FRAME_BYTES as u64);
    }

    #[test]
    fn cdp_ws_url_parser_and_preference_parser_validate_inputs() {
        use crate::browser_cdp::parse_devtools_ws_url;

        assert_eq!(
            parse_devtools_ws_url(
                "DevTools listening on ws://127.0.0.1:43210/devtools/browser/abc-123"
            )
            .as_deref(),
            Some("ws://127.0.0.1:43210/devtools/browser/abc-123")
        );
        assert!(parse_devtools_ws_url(
            "DevTools listening on ws://0.0.0.0:9222/devtools/browser/abc"
        )
        .is_none());
        assert!(parse_devtools_ws_url(
            "DevTools listening on wss://example.com/devtools/browser/abc"
        )
        .is_none());
        assert_eq!(
            BrowserBackendPreference::parse(Some("cdp")),
            BrowserBackendPreference::Cdp
        );
        assert_eq!(
            BrowserBackendPreference::parse(Some("SIMULATED")),
            BrowserBackendPreference::Simulated
        );
        assert_eq!(
            BrowserBackendPreference::parse(None),
            BrowserBackendPreference::Auto
        );
    }
}
