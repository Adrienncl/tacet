//! Bounded HTTP client for the Tacet daemon API (read and write).

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, COOKIE, SET_COOKIE};
use reqwest::{redirect::Policy, Client, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{is_loopback_base_url, ApiConfig, LocalIpcEndpoint};
use crate::error::{DashboardError, ErrorKind};
use crate::ipc::send_ipc_request;
use crate::models::{ArchivePage, HealthSnapshot, MetricsPage, SessionDetail, SessionsPage};

/// Default page size for `GET /v1/sessions`.
pub const DEFAULT_SESSIONS_LIMIT: usize = 50;
/// Maximum page size accepted by the daemon for sessions.
pub const MAX_SESSIONS_LIMIT: usize = 200;
/// Default page size for `GET /v1/sessions/{id}/archive`.
pub const DEFAULT_ARCHIVE_LIMIT: usize = 20;
/// Maximum page size accepted by the daemon for archived turns.
pub const MAX_ARCHIVE_LIMIT: usize = 100;
/// Default page size for `GET /v1/sessions/{id}/metrics`.
pub const DEFAULT_METRICS_LIMIT: usize = 50;
/// Maximum page size accepted by the daemon for turn metrics.
pub const MAX_METRICS_LIMIT: usize = 200;
/// Default number of events returned by `GET /v1/audit/export`.
pub const DEFAULT_AUDIT_EXPORT_LIMIT: usize = 100;
/// Maximum number of events accepted by the daemon for audit export.
pub const MAX_AUDIT_EXPORT_LIMIT: usize = 500;
/// Default number of matches returned by `GET /v1/archive/search`.
pub const DEFAULT_ARCHIVE_SEARCH_LIMIT: usize = 20;
/// Maximum number of matches accepted by the daemon for archive search.
pub const MAX_ARCHIVE_SEARCH_LIMIT: usize = 100;
/// Maximum character budget accepted by the daemon for session summaries.
pub const MAX_SESSION_SUMMARY_CHARS: usize = 4_000;

const MAX_SESSION_ID_BYTES: usize = 2048;
const MAX_CURSOR_BYTES: usize = 1024;
const MAX_LOCAL_TOKEN_BYTES: usize = 1024;
const MAX_SESSION_STORE_BYTES: usize = 64 * 1024;
const DEFAULT_JSON_MAX_BYTES: usize = 2 * 1024 * 1024;
const TURN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Timeout for `POST /v1/prs/{number}/validate`, exceeding the daemon's 60s merge timeout.
pub const PR_VALIDATE_TIMEOUT: Duration = Duration::from_secs(70);

/// In-memory authentication credentials attached to daemon API requests.
#[derive(Debug, Default, Clone)]
struct AuthCredentials {
    bearer_token: Option<String>,
    session_cookie: Option<String>,
    auto_auth_suppressed: bool,
}

/// Safe, secret-free summary of the current client authentication mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatus {
    pub authenticated: bool,
    pub mode: String,
    pub requires_pairing: bool,
}

/// Bounds applied to every HTTP request and response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientLimits {
    pub request_timeout: Duration,
    pub connect_timeout: Duration,
    pub max_error_body_bytes: usize,
    pub max_health_bytes: usize,
    pub max_sessions_bytes: usize,
    pub max_session_detail_bytes: usize,
    pub max_archive_bytes: usize,
    pub max_metrics_bytes: usize,
}

impl Default for ClientLimits {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(2),
            max_error_body_bytes: 8 * 1024,
            max_health_bytes: 16 * 1024,
            max_sessions_bytes: 256 * 1024,
            max_session_detail_bytes: 4 * 1024 * 1024,
            max_archive_bytes: 1024 * 1024,
            max_metrics_bytes: 1024 * 1024,
        }
    }
}

/// Bounded daemon API client supporting both read and write operations.
#[derive(Clone)]
pub struct ApiClient {
    base_url: String,
    ipc_endpoint: Option<LocalIpcEndpoint>,
    http: Client,
    pr_validate_http: Client,
    turn_http: Client,
    stream_http: Client,
    limits: ClientLimits,
    auth: Arc<RwLock<AuthCredentials>>,
    session_store_path: Option<PathBuf>,
}

impl ApiClient {
    /// Builds a client with default bounds and no on-disk session persistence.
    pub fn new(config: &ApiConfig) -> Result<Self, DashboardError> {
        Self::with_limits(config, ClientLimits::default())
    }

    /// Builds a client with default bounds and optional on-disk paired session persistence.
    pub fn with_session_store(
        config: &ApiConfig,
        session_store_path: Option<PathBuf>,
    ) -> Result<Self, DashboardError> {
        Self::with_limits_and_session_store(config, ClientLimits::default(), session_store_path)
    }

    /// Builds a client with explicit bounds (used by tests as well).
    pub fn with_limits(config: &ApiConfig, limits: ClientLimits) -> Result<Self, DashboardError> {
        Self::with_limits_and_session_store(config, limits, None)
    }

    /// Builds a client with explicit bounds and optional on-disk paired session persistence.
    pub fn with_limits_and_session_store(
        config: &ApiConfig,
        limits: ClientLimits,
        session_store_path: Option<PathBuf>,
    ) -> Result<Self, DashboardError> {
        let http = build_client(limits.request_timeout, limits.connect_timeout)?;
        let pr_validate_http = build_client(
            PR_VALIDATE_TIMEOUT.max(limits.request_timeout),
            limits.connect_timeout,
        )?;
        let turn_http = build_client(TURN_TIMEOUT, limits.connect_timeout)?;
        // Streaming responses outlive normal request timeouts; cancellation is
        // driven explicitly by the live controller.
        let stream_http = build_client(
            Duration::from_secs(365 * 24 * 60 * 60),
            limits.connect_timeout,
        )?;
        let base_url = config.base_url().to_string();
        let ipc_endpoint = config.ipc_endpoint().cloned();
        // On the OS IPC transport, never load persisted pairing cookies.
        let initial_cookie = if ipc_endpoint.is_some() {
            None
        } else {
            session_store_path
                .as_deref()
                .and_then(|path| load_persisted_session_cookie(path, &base_url))
        };
        let auth = AuthCredentials {
            bearer_token: None,
            session_cookie: initial_cookie,
            auto_auth_suppressed: false,
        };
        Ok(Self {
            base_url,
            ipc_endpoint,
            http,
            pr_validate_http,
            turn_http,
            stream_http,
            limits,
            auth: Arc::new(RwLock::new(auth)),
            session_store_path,
        })
    }

    /// Returns the configured local OS IPC endpoint, if any.
    pub fn ipc_endpoint(&self) -> Option<&LocalIpcEndpoint> {
        self.ipc_endpoint.as_ref()
    }

    /// Returns `true` when this client communicates over local OS IPC.
    pub fn is_local_ipc(&self) -> bool {
        self.ipc_endpoint.is_some()
    }

    /// Returns a secret-free summary of whether write auth is configured.
    pub fn auth_status(&self) -> AuthStatus {
        if self.ipc_endpoint.is_some() {
            return AuthStatus {
                authenticated: true,
                mode: "local_ipc".to_string(),
                requires_pairing: false,
            };
        }
        let guard = self
            .auth
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.session_cookie.is_some() {
            AuthStatus {
                authenticated: true,
                mode: "paired".to_string(),
                requires_pairing: false,
            }
        } else if guard.bearer_token.is_some() {
            AuthStatus {
                authenticated: true,
                mode: "token".to_string(),
                requires_pairing: false,
            }
        } else {
            AuthStatus {
                authenticated: false,
                mode: "none".to_string(),
                requires_pairing: true,
            }
        }
    }

    /// Configures or clears a static API Bearer token in memory.
    pub fn set_bearer_token(&self, token: Option<String>) {
        let mut guard = self
            .auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.bearer_token = token
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        if guard.bearer_token.is_some() {
            guard.auto_auth_suppressed = false;
        }
    }

    /// Returns `true` when the user explicitly logged out of this client session.
    pub fn is_auto_auth_suppressed(&self) -> bool {
        let guard = self
            .auth
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.auto_auth_suppressed
    }

    /// Clears all in-memory credentials.
    pub fn clear_auth(&self) {
        let mut guard = self
            .auth
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.bearer_token = None;
        guard.session_cookie = None;
    }

    fn attach_auth(&self, mut builder: RequestBuilder) -> RequestBuilder {
        let guard = self
            .auth
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cookie) = guard.session_cookie.as_deref() {
            builder = builder.header(COOKIE, cookie);
        } else if let Some(token) = guard.bearer_token.as_deref() {
            builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        builder
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn limits(&self) -> ClientLimits {
        self.limits
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    async fn get_bytes(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, DashboardError> {
        if let Some(endpoint) = &self.ipc_endpoint {
            let response = send_ipc_request(
                endpoint,
                "GET",
                path,
                None,
                "application/json",
                self.limits.request_timeout,
                self.limits.connect_timeout,
                max_bytes,
            )
            .await?;
            if !response.status.is_success() {
                let err = parse_error_from_bytes(&response.body);
                return Err(error_for_status(
                    response.status,
                    err.code.as_deref(),
                    err.message.as_deref(),
                ));
            }
            return Ok(response.body);
        }
        let url = self.endpoint(path);
        let request = self
            .attach_auth(self.http.get(&url))
            .header(ACCEPT, "application/json");
        let response = request
            .send()
            .await
            .map_err(|err| map_transport_error(&self.base_url, &err))?;
        let status = response.status();
        if !status.is_success() {
            if status == StatusCode::UNAUTHORIZED {
                self.clear_stale_session_cookie();
            }
            return Err(self.response_error(status, response).await);
        }
        read_bounded(response, max_bytes, &self.base_url).await
    }

    async fn send_json_request(
        &self,
        client: &Client,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, Vec<String>), DashboardError> {
        self.send_json_request_with_timeout(
            client,
            method,
            path,
            body,
            max_bytes,
            self.limits.request_timeout,
        )
        .await
    }

    async fn send_json_request_with_timeout(
        &self,
        client: &Client,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<(Vec<u8>, Vec<String>), DashboardError> {
        if let Some(endpoint) = &self.ipc_endpoint {
            let encoded_body = body
                .map(serde_json::to_vec)
                .transpose()
                .map_err(|_| invalid_json_error())?;
            let response = send_ipc_request(
                endpoint,
                method.as_str(),
                path,
                encoded_body.as_deref(),
                "application/json",
                timeout,
                self.limits.connect_timeout,
                max_bytes,
            )
            .await?;
            if !response.status.is_success() {
                let err = parse_error_from_bytes(&response.body);
                return Err(error_for_status(
                    response.status,
                    err.code.as_deref(),
                    err.message.as_deref(),
                ));
            }
            let set_cookies = response
                .headers
                .into_iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
                .map(|(_, value)| value)
                .collect();
            return Ok((response.body, set_cookies));
        }
        let url = self.endpoint(path);
        let mut request = self
            .attach_auth(client.request(method, &url))
            .header(ACCEPT, "application/json");
        if let Some(payload) = body {
            request = request
                .header(CONTENT_TYPE, "application/json")
                .json(payload);
        }
        let response = request
            .send()
            .await
            .map_err(|err| map_transport_error(&self.base_url, &err))?;
        let status = response.status();
        if !status.is_success() {
            if status == StatusCode::UNAUTHORIZED {
                self.clear_stale_session_cookie();
            }
            return Err(self.response_error(status, response).await);
        }
        let set_cookies: Vec<String> = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|val| val.to_str().ok().map(str::to_string))
            .collect();
        let bytes = read_bounded(response, max_bytes, &self.base_url).await?;
        Ok((bytes, set_cookies))
    }

    /// Performs a bounded `GET` returning an arbitrary JSON value.
    pub async fn get_json_value(&self, path: &str) -> Result<Value, DashboardError> {
        let bytes = self.get_bytes(path, DEFAULT_JSON_MAX_BYTES).await?;
        serde_json::from_slice::<Value>(&bytes).map_err(|_| invalid_json_error())
    }

    /// Performs a bounded `POST` with a JSON body returning a JSON value.
    /// Defaults to an empty JSON object (`{}`) when `body` is `None` so daemon
    /// write routes expecting `read_json_body` always receive `application/json`.
    pub async fn post_json_value(
        &self,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, DashboardError> {
        let empty = json!({});
        let payload = body.unwrap_or(&empty);
        let (bytes, _) = self
            .send_json_request(
                &self.http,
                reqwest::Method::POST,
                path,
                Some(payload),
                DEFAULT_JSON_MAX_BYTES,
            )
            .await?;
        serde_json::from_slice::<Value>(&bytes).map_err(|_| invalid_json_error())
    }

    /// Performs a bounded `POST` using the long-running turn/task timeout.
    /// Defaults to an empty JSON object (`{}`) when `body` is `None`.
    pub async fn post_long_json_value(
        &self,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, DashboardError> {
        let empty = json!({});
        let payload = body.unwrap_or(&empty);
        let (bytes, _) = self
            .send_json_request_with_timeout(
                &self.turn_http,
                reqwest::Method::POST,
                path,
                Some(payload),
                self.limits.max_session_detail_bytes,
                TURN_TIMEOUT,
            )
            .await?;
        serde_json::from_slice::<Value>(&bytes).map_err(|_| invalid_json_error())
    }

    /// Performs a bounded `PUT` with a JSON body returning a JSON value.
    pub async fn put_json_value(&self, path: &str, body: &Value) -> Result<Value, DashboardError> {
        let (bytes, _) = self
            .send_json_request(
                &self.http,
                reqwest::Method::PUT,
                path,
                Some(body),
                DEFAULT_JSON_MAX_BYTES,
            )
            .await?;
        serde_json::from_slice::<Value>(&bytes).map_err(|_| invalid_json_error())
    }

    pub async fn patch_json_value(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<Value, DashboardError> {
        let (bytes, _) = self
            .send_json_request(
                &self.http,
                reqwest::Method::PATCH,
                path,
                Some(body),
                DEFAULT_JSON_MAX_BYTES,
            )
            .await?;
        serde_json::from_slice::<Value>(&bytes).map_err(|_| invalid_json_error())
    }

    /// Performs a bounded `DELETE` returning a JSON value.
    pub async fn delete_json_value(&self, path: &str) -> Result<Value, DashboardError> {
        let (bytes, _) = self
            .send_json_request(
                &self.http,
                reqwest::Method::DELETE,
                path,
                None,
                DEFAULT_JSON_MAX_BYTES,
            )
            .await?;
        serde_json::from_slice::<Value>(&bytes).map_err(|_| invalid_json_error())
    }

    /// Exchanges a one-time pairing code via `POST /v1/auth/pair` and stores
    /// the returned `tacet_session` cookie in memory.
    pub async fn pair_with_code(&self, code: &str) -> Result<AuthStatus, DashboardError> {
        let payload = json!({ "code": code.trim() });
        let (_, set_cookies) = self
            .send_json_request(
                &self.http,
                reqwest::Method::POST,
                "/v1/auth/pair",
                Some(&payload),
                self.limits.max_health_bytes,
            )
            .await?;
        let cookie_pair = extract_session_cookie(&set_cookies).ok_or_else(|| {
            DashboardError::invalid_response(
                "Réponse d'appairage invalide : cookie de session absent.",
            )
        })?;
        {
            let mut guard = self
                .auth
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.session_cookie = Some(cookie_pair.clone());
            guard.bearer_token = None;
            guard.auto_auth_suppressed = false;
        }
        if let Some(path) = self.session_store_path.as_deref() {
            let _ = save_persisted_session_cookie(path, &self.base_url, &cookie_pair);
        }
        Ok(self.auth_status())
    }

    /// Silently authenticates against a local loopback daemon.
    ///
    /// When the client is connected over local OS IPC, returns the trusted
    /// `local_ipc` status immediately without reading any token file or
    /// performing pairing. Remote daemon URLs are always refused.
    pub async fn auto_authenticate_local(&self) -> Result<AuthStatus, DashboardError> {
        if self.ipc_endpoint.is_some() {
            return Ok(self.auth_status());
        }
        let candidates = ApiConfig::local_token_candidate_paths();
        self.auto_authenticate_local_from_candidates(&candidates)
            .await
    }

    /// Silently authenticates against a local loopback daemon by trying each
    /// candidate token path in order, skipping missing files and refusing
    /// insecure or non-regular files.
    ///
    /// Skipped immediately when using the local OS IPC transport.
    pub async fn auto_authenticate_local_from_candidates(
        &self,
        candidates: &[PathBuf],
    ) -> Result<AuthStatus, DashboardError> {
        if self.ipc_endpoint.is_some() {
            return Ok(self.auth_status());
        }
        if !is_loopback_base_url(&self.base_url) {
            return Err(DashboardError::new(
                ErrorKind::InvalidConfig,
                "Authentification locale automatique refusée pour un serveur distant.",
            ));
        }
        let mut last_unauthorized: Option<DashboardError> = None;
        for path in candidates {
            match fs::symlink_metadata(path) {
                Ok(_) => match self.auto_authenticate_local_from_path(path).await {
                    Ok(status) => return Ok(status),
                    Err(err) if err.kind == ErrorKind::Unauthorized => {
                        last_unauthorized = Some(err);
                    }
                    Err(err) => return Err(err),
                },
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => continue,
            }
        }
        Err(last_unauthorized.unwrap_or_else(|| {
            DashboardError::new(
                ErrorKind::InvalidConfig,
                "Jeton local introuvable pour l'authentification automatique.",
            )
        }))
    }

    /// Silently authenticates against a local loopback daemon using the given
    /// owner-only token file path. The static token is dropped immediately after
    /// minting the single-use pairing code and is never stored or exposed to JS.
    ///
    /// Skipped immediately when using the local OS IPC transport.
    pub async fn auto_authenticate_local_from_path(
        &self,
        token_path: &Path,
    ) -> Result<AuthStatus, DashboardError> {
        if self.ipc_endpoint.is_some() {
            return Ok(self.auth_status());
        }
        if !is_loopback_base_url(&self.base_url) {
            return Err(DashboardError::new(
                ErrorKind::InvalidConfig,
                "Authentification locale automatique refusée pour un serveur distant.",
            ));
        }
        let token = read_owner_only_token(token_path)?;
        self.auto_pair_local_with_token(&token).await
    }

    async fn auto_pair_local_with_token(
        &self,
        bearer_token: &str,
    ) -> Result<AuthStatus, DashboardError> {
        let url = self.endpoint("/v1/auth/pairing-codes");
        let response = self
            .http
            .post(&url)
            .header(ACCEPT, "application/json")
            .header(CONTENT_TYPE, "application/json")
            .header(AUTHORIZATION, format!("Bearer {bearer_token}"))
            .json(&json!({}))
            .send()
            .await
            .map_err(|err| map_transport_error(&self.base_url, &err))?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.response_error(status, response).await);
        }
        let bytes = read_bounded(response, self.limits.max_health_bytes, &self.base_url).await?;
        let body: Value = serde_json::from_slice(&bytes).map_err(|_| invalid_json_error())?;
        let code = body
            .get("code")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                DashboardError::invalid_response("Réponse d'appairage invalide : code absent.")
            })?;
        self.pair_with_code(code).await
    }

    /// Logs out of the paired session on the daemon and clears local auth.
    /// No-op on the OS-trusted local IPC transport.
    pub async fn logout(&self) -> Result<AuthStatus, DashboardError> {
        if self.ipc_endpoint.is_some() {
            return Ok(self.auth_status());
        }
        let payload = json!({});
        let _ = self
            .post_json_value("/v1/auth/logout", Some(&payload))
            .await;
        {
            let mut guard = self
                .auth
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.bearer_token = None;
            guard.session_cookie = None;
            guard.auto_auth_suppressed = true;
        }
        if let Some(path) = self.session_store_path.as_deref() {
            let _ = delete_persisted_session_cookie(path, &self.base_url);
        }
        Ok(self.auth_status())
    }

    /// Checks that paired session credentials are still accepted by the
    /// current local daemon. Stale persisted cookies are cleared so callers can
    /// re-authenticate after the daemon restarts with fresh state. Local OS IPC
    /// and explicit bearer tokens are trusted without a probe.
    pub async fn has_valid_local_auth(&self) -> bool {
        if self.ipc_endpoint.is_some() {
            return true;
        }
        match self.auth_status().mode.as_str() {
            "token" => true,
            "paired" => match self.auth_sessions().await {
                Ok(value) => {
                    if value
                        .get("current_session_id")
                        .and_then(Value::as_str)
                        .is_some()
                    {
                        true
                    } else {
                        self.clear_stale_session_cookie();
                        false
                    }
                }
                Err(_) => false,
            },
            _ => false,
        }
    }

    fn clear_stale_session_cookie(&self) {
        let had_cookie = {
            let mut guard = self
                .auth
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.session_cookie.take().is_some()
        };
        if had_cookie {
            if let Some(path) = self.session_store_path.as_deref() {
                let _ = delete_persisted_session_cookie(path, &self.base_url);
            }
        }
    }

    /// Lists active paired browser/desktop sessions via `GET /v1/auth/sessions`.
    pub async fn auth_sessions(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/auth/sessions").await
    }

    /// Mints a short-lived single-use pairing code via `POST /v1/auth/pairing-codes`.
    pub async fn mint_pairing_code(&self) -> Result<Value, DashboardError> {
        let payload = json!({});
        self.post_json_value("/v1/auth/pairing-codes", Some(&payload))
            .await
    }

    /// Revokes a paired session via `POST /v1/auth/sessions/revoke`.
    pub async fn revoke_auth_session(&self, session_id: &str) -> Result<Value, DashboardError> {
        let trimmed = session_id.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_SESSION_ID_BYTES {
            return Err(DashboardError::new(
                ErrorKind::Protocol,
                "Identifiant de session invalide.",
            ));
        }
        let payload = json!({ "session_id": trimmed });
        let (bytes, set_cookies) = self
            .send_json_request(
                &self.http,
                reqwest::Method::POST,
                "/v1/auth/sessions/revoke",
                Some(&payload),
                DEFAULT_JSON_MAX_BYTES,
            )
            .await?;
        if set_cookies
            .iter()
            .any(|header| is_cleared_session_cookie(header))
        {
            let mut guard = self
                .auth
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.session_cookie = None;
            if let Some(path) = self.session_store_path.as_deref() {
                let _ = delete_persisted_session_cookie(path, &self.base_url);
            }
        }
        serde_json::from_slice::<Value>(&bytes).map_err(|_| invalid_json_error())
    }

    /// Creates a new chat session via `POST /v1/sessions`.
    pub async fn create_session(&self, title: Option<&str>) -> Result<Value, DashboardError> {
        let payload = match title.map(str::trim).filter(|value| !value.is_empty()) {
            Some(title) => json!({ "title": title }),
            None => json!({}),
        };
        self.post_json_value("/v1/sessions", Some(&payload)).await
    }

    /// Renames a chat session via `PATCH /v1/sessions/{id}`.
    pub async fn rename_session(
        &self,
        session_id: &str,
        title: &str,
    ) -> Result<Value, DashboardError> {
        let segment = encode_session_id(session_id)?;
        let path = format!("/v1/sessions/{segment}");
        let payload = json!({ "title": title.trim() });
        self.patch_json_value(&path, &payload).await
    }

    /// Deletes a chat session via `DELETE /v1/sessions/{id}`.
    pub async fn delete_session(&self, session_id: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(session_id)?;
        let path = format!("/v1/sessions/{segment}");
        self.delete_json_value(&path).await
    }

    /// Sends a user prompt to a session via `POST /v1/sessions/{id}/turns`.
    pub async fn send_turn(
        &self,
        session_id: &str,
        prompt: &str,
        agent: Option<&str>,
        attachments: Option<&[Value]>,
    ) -> Result<Value, DashboardError> {
        let segment = encode_session_id(session_id)?;
        let path = format!("/v1/sessions/{segment}/turns");
        let mut payload = json!({ "prompt": prompt });
        if let Some(agent) = agent.map(str::trim).filter(|value| !value.is_empty()) {
            payload["agent"] = json!(agent);
        }
        if let Some(attachments) = attachments.filter(|items| !items.is_empty()) {
            payload["attachments"] = json!(attachments);
        }
        self.post_long_json_value(&path, Some(&payload)).await
    }

    /// Interrupts an active turn via `POST /v1/sessions/{id}/interrupt`.
    pub async fn interrupt_session(&self, session_id: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(session_id)?;
        let path = format!("/v1/sessions/{segment}/interrupt");
        let payload = json!({});
        self.post_json_value(&path, Some(&payload)).await
    }

    /// Fetches `GET /v1/approvals`.
    pub async fn list_approvals(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/approvals").await
    }

    /// Fetches `GET /v1/routines`.
    pub async fn list_routines(&self, limit: usize) -> Result<Value, DashboardError> {
        let limit = clamp_limit(limit, 200);
        self.get_json_value(&format!("/v1/routines?limit={limit}"))
            .await
    }

    /// Fetches `GET /v1/routines/{id}`.
    pub async fn get_routine(&self, id: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(id)?;
        self.get_json_value(&format!("/v1/routines/{segment}"))
            .await
    }

    /// Creates a guided routine via `POST /v1/routines`.
    pub async fn create_routine(&self, payload: &Value) -> Result<Value, DashboardError> {
        self.post_json_value("/v1/routines", Some(payload)).await
    }

    /// Updates a guided routine via `PUT /v1/routines/{id}`.
    pub async fn update_routine(&self, id: &str, payload: &Value) -> Result<Value, DashboardError> {
        let segment = encode_session_id(id)?;
        self.put_json_value(&format!("/v1/routines/{segment}"), payload)
            .await
    }

    /// Deletes a guided routine via `DELETE /v1/routines/{id}`.
    pub async fn delete_routine(&self, id: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(id)?;
        self.delete_json_value(&format!("/v1/routines/{segment}"))
            .await
    }

    /// Starts a guided routine run via `POST /v1/routines/{id}/run`.
    pub async fn run_routine(&self, id: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(id)?;
        let payload = json!({});
        self.post_json_value(&format!("/v1/routines/{segment}/run"), Some(&payload))
            .await
    }

    /// Fetches `GET /v1/routines/{id}/runs`.
    pub async fn list_routine_runs(&self, id: &str, limit: usize) -> Result<Value, DashboardError> {
        let segment = encode_session_id(id)?;
        let limit = clamp_limit(limit, 100);
        self.get_json_value(&format!("/v1/routines/{segment}/runs?limit={limit}"))
            .await
    }

    /// Approves or denies a pending tool approval via `POST /v1/approvals/{id}/approve|deny`.
    pub async fn decide_approval(&self, id: &str, approve: bool) -> Result<Value, DashboardError> {
        let segment = encode_session_id(id)?;
        let action = if approve { "approve" } else { "deny" };
        let path = format!("/v1/approvals/{segment}/{action}");
        let payload = json!({});
        self.post_json_value(&path, Some(&payload)).await
    }

    /// Fetches `GET /v1/triggers`.
    pub async fn get_triggers(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/triggers").await
    }

    /// Triggers an immediate bounded multi-source poll via `POST /v1/triggers/poll`.
    pub async fn poll_triggers(&self) -> Result<Value, DashboardError> {
        let payload = json!({});
        self.post_json_value("/v1/triggers/poll", Some(&payload))
            .await
    }

    /// Lists isolated per-agent browser sessions via `GET /v1/browser/sessions`.
    pub async fn list_browser_sessions(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/browser/sessions").await
    }

    /// Fetches one browser session via `GET /v1/browser/sessions/{agent}`.
    pub async fn get_browser_session(&self, agent: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(agent)?;
        self.get_json_value(&format!("/v1/browser/sessions/{segment}"))
            .await
    }

    /// Starts an isolated browser session via `POST /v1/browser/sessions`.
    pub async fn start_browser_session(&self, agent: &str) -> Result<Value, DashboardError> {
        let payload = json!({ "agent": agent });
        self.post_json_value("/v1/browser/sessions", Some(&payload))
            .await
    }

    /// Sends a bounded agent browser action through `POST .../actions`.
    pub async fn browser_action(
        &self,
        agent: &str,
        payload: &Value,
    ) -> Result<Value, DashboardError> {
        let segment = encode_session_id(agent)?;
        self.post_json_value(
            &format!("/v1/browser/sessions/{segment}/actions"),
            Some(payload),
        )
        .await
    }

    /// Sends a human browser action through `POST .../human-actions`.
    pub async fn browser_human_action(
        &self,
        agent: &str,
        payload: &Value,
    ) -> Result<Value, DashboardError> {
        let segment = encode_session_id(agent)?;
        self.post_json_value(
            &format!("/v1/browser/sessions/{segment}/human-actions"),
            Some(payload),
        )
        .await
    }

    /// Pauses agent browser control for human takeover via `POST .../takeover`.
    pub async fn browser_takeover(&self, agent: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(agent)?;
        let payload = json!({});
        self.post_json_value(
            &format!("/v1/browser/sessions/{segment}/takeover"),
            Some(&payload),
        )
        .await
    }

    /// Resumes agent browser control via `POST .../handback`.
    pub async fn browser_handback(&self, agent: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(agent)?;
        let payload = json!({});
        self.post_json_value(
            &format!("/v1/browser/sessions/{segment}/handback"),
            Some(&payload),
        )
        .await
    }

    /// Grants or revokes explicit per-tab agent permission via `POST .../tabs/{id}/permission`.
    pub async fn set_browser_tab_permission(
        &self,
        agent: &str,
        tab_id: &str,
        granted: bool,
    ) -> Result<Value, DashboardError> {
        let agent_segment = encode_session_id(agent)?;
        let tab_segment = encode_session_id(tab_id)?;
        let payload = json!({ "granted": granted });
        self.post_json_value(
            &format!("/v1/browser/sessions/{agent_segment}/tabs/{tab_segment}/permission"),
            Some(&payload),
        )
        .await
    }

    /// Tears down one browser session and its isolated profile via `POST .../teardown`.
    pub async fn teardown_browser_session(&self, agent: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(agent)?;
        let payload = json!({});
        self.post_json_value(
            &format!("/v1/browser/sessions/{segment}/teardown"),
            Some(&payload),
        )
        .await
    }

    /// Fetches `GET /v1/tasks`.
    pub async fn list_tasks(&self, limit: usize) -> Result<Value, DashboardError> {
        let limit = limit.clamp(1, 100);
        self.get_json_value(&format!("/v1/tasks?limit={limit}"))
            .await
    }

    /// Fetches `GET /v1/tasks/{id}`.
    pub async fn get_task(&self, task_id: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(task_id)?;
        self.get_json_value(&format!("/v1/tasks/{segment}")).await
    }

    /// Launches a background task via `POST /v1/tasks`.
    pub async fn launch_task(
        &self,
        input: &str,
        push: bool,
        pr: bool,
        agent: Option<&str>,
    ) -> Result<Value, DashboardError> {
        let mut payload = json!({
            "input": input,
            "push": push,
            "pr": pr,
        });
        if let Some(agent) = agent.map(str::trim).filter(|value| !value.is_empty()) {
            payload["agent"] = json!(agent);
        }
        self.post_long_json_value("/v1/tasks", Some(&payload)).await
    }

    /// Validates and merges a PR via `POST /v1/prs/{number}/validate`.
    pub async fn validate_pr(&self, number: u64) -> Result<Value, DashboardError> {
        let payload = json!({});
        let (bytes, _) = self
            .send_json_request_with_timeout(
                &self.pr_validate_http,
                reqwest::Method::POST,
                &format!("/v1/prs/{number}/validate"),
                Some(&payload),
                DEFAULT_JSON_MAX_BYTES,
                PR_VALIDATE_TIMEOUT.max(self.limits.request_timeout),
            )
            .await?;
        serde_json::from_slice::<Value>(&bytes).map_err(|_| invalid_json_error())
    }

    /// Lists connector templates and agent bindings via `GET /v1/connectors`.
    pub async fn list_connectors(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/connectors").await
    }

    /// Fetches one connector binding status via `GET /v1/connectors/{id}`.
    pub async fn get_connector(&self, id: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(id.trim())?;
        self.get_json_value(&format!("/v1/connectors/{segment}"))
            .await
    }

    /// Activates a connector for one agent via `POST /v1/connectors`.
    pub async fn activate_connector(&self, payload: &Value) -> Result<Value, DashboardError> {
        self.post_json_value("/v1/connectors", Some(payload)).await
    }

    /// Revokes (disconnects) a connector binding via `DELETE /v1/connectors/{id}`.
    pub async fn revoke_connector(&self, id: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(id.trim())?;
        self.delete_json_value(&format!("/v1/connectors/{segment}"))
            .await
    }

    /// Lists memory entries via `GET /v1/memory`, optionally filtered by scope.
    pub async fn list_memory_scoped(
        &self,
        query: Option<&str>,
        category: Option<&str>,
        scope: Option<&str>,
    ) -> Result<Value, DashboardError> {
        let mut params = Vec::new();
        if let Some(q) = query.map(str::trim).filter(|v| !v.is_empty()) {
            params.push(format!("q={}", encode_query_component(q)));
        }
        if let Some(cat) = category.map(str::trim).filter(|v| !v.is_empty()) {
            params.push(format!("category={}", encode_query_component(cat)));
        }
        if let Some(scope) = scope.map(str::trim).filter(|v| !v.is_empty()) {
            params.push(format!("scope={}", encode_query_component(scope)));
        }
        let path = if params.is_empty() {
            "/v1/memory".to_string()
        } else {
            format!("/v1/memory?{}", params.join("&"))
        };
        self.get_json_value(&path).await
    }

    /// Lists memory entries via `GET /v1/memory`.
    pub async fn list_memory(
        &self,
        query: Option<&str>,
        category: Option<&str>,
    ) -> Result<Value, DashboardError> {
        self.list_memory_scoped(query, category, None).await
    }

    /// Creates a long-term memory entry in a dedicated scope.
    pub async fn create_memory_scoped(
        &self,
        category: &str,
        content: &str,
        source: &str,
        scope: Option<&str>,
    ) -> Result<Value, DashboardError> {
        let mut payload = json!({
            "category": category,
            "content": content,
            "source": source,
        });
        if let Some(scope) = scope.map(str::trim).filter(|v| !v.is_empty()) {
            payload["scope"] = json!(scope);
        }
        self.post_json_value("/v1/memory", Some(&payload)).await
    }

    /// Creates a long-term memory entry via `POST /v1/memory`.
    pub async fn create_memory(
        &self,
        category: &str,
        content: &str,
        source: &str,
    ) -> Result<Value, DashboardError> {
        self.create_memory_scoped(category, content, source, None)
            .await
    }

    /// Updates a long-term memory entry via `PUT /v1/memory/{id}`.
    pub async fn update_memory(
        &self,
        id: i64,
        category: &str,
        content: &str,
        source: &str,
    ) -> Result<Value, DashboardError> {
        let payload = json!({
            "category": category,
            "content": content,
            "source": source,
        });
        self.put_json_value(&format!("/v1/memory/{id}"), &payload)
            .await
    }

    /// Deletes a memory entry via `DELETE /v1/memory/{id}`.
    pub async fn delete_memory(&self, id: i64) -> Result<Value, DashboardError> {
        self.delete_json_value(&format!("/v1/memory/{id}")).await
    }

    /// Purges memory entries via `POST /v1/memory/purge`.
    pub async fn purge_memory(&self, category: Option<&str>) -> Result<Value, DashboardError> {
        let payload = match category.map(str::trim).filter(|v| !v.is_empty()) {
            Some(cat) => json!({ "category": cat }),
            None => json!({}),
        };
        self.post_json_value("/v1/memory/purge", Some(&payload))
            .await
    }

    /// Fetches `GET /v1/drivers`.
    pub async fn drivers(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/drivers").await
    }

    /// Fetches `GET /v1/planning`.
    pub async fn planning(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/planning").await
    }

    /// Fetches `GET /v1/settings`.
    pub async fn settings(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/settings").await
    }

    /// Updates the active default driver and optional model via `PUT /v1/settings/driver`.
    pub async fn save_active_driver(
        &self,
        driver: &str,
        model: Option<&str>,
    ) -> Result<Value, DashboardError> {
        let mut payload = json!({ "driver": driver.trim() });
        if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
            payload["model"] = json!(model);
        } else {
            payload["model"] = Value::Null;
        }
        self.put_json_value("/v1/settings/driver", &payload).await
    }

    /// Updates one provider's default model via
    /// `PUT /v1/settings/drivers/{kind}/default-model`.
    pub async fn save_driver_default_model(
        &self,
        kind: &str,
        model: Option<&str>,
    ) -> Result<Value, DashboardError> {
        let mut payload = json!({ "model": Value::Null });
        if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
            payload["model"] = json!(model);
        }
        let kind = kind.trim().to_ascii_lowercase();
        self.put_json_value(
            &format!("/v1/settings/drivers/{kind}/default-model"),
            &payload,
        )
        .await
    }

    /// Fetches `GET /v1/permissions`.
    pub async fn permissions(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/permissions").await
    }

    /// Saves permissions rules via `PUT /v1/permissions`.
    pub async fn save_permissions(&self, rules: &Value) -> Result<Value, DashboardError> {
        self.put_json_value("/v1/permissions", rules).await
    }

    /// Fetches `GET /v1/team`.
    pub async fn team(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/team").await
    }

    /// Stops all active agents via `POST /v1/team/stop`.
    pub async fn stop_team(&self) -> Result<Value, DashboardError> {
        let payload = json!({ "source": "ui" });
        self.post_json_value("/v1/team/stop", Some(&payload)).await
    }

    /// Stops one agent via `POST /v1/agents/{name}/stop`.
    pub async fn stop_agent(&self, name: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(name)?;
        let payload = json!({ "source": "ui" });
        self.post_json_value(&format!("/v1/agents/{segment}/stop"), Some(&payload))
            .await
    }

    /// Lists generalist teammate profiles via `GET /v1/agents`.
    pub async fn list_agents(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/agents").await
    }

    /// Fetches built-in generalist presets via `GET /v1/agents/presets`.
    pub async fn agent_presets(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/agents/presets").await
    }

    /// Fetches one teammate profile via `GET /v1/agents/{name}`.
    pub async fn get_agent(&self, name: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(name)?;
        self.get_json_value(&format!("/v1/agents/{segment}")).await
    }

    /// Creates a teammate profile via `POST /v1/agents`.
    pub async fn create_agent(&self, profile: &Value) -> Result<Value, DashboardError> {
        self.post_json_value("/v1/agents", Some(profile)).await
    }

    /// Updates a teammate profile via `PUT /v1/agents/{name}`.
    pub async fn update_agent(&self, name: &str, profile: &Value) -> Result<Value, DashboardError> {
        let segment = encode_session_id(name)?;
        self.put_json_value(&format!("/v1/agents/{segment}"), profile)
            .await
    }

    /// Deletes a teammate profile via `DELETE /v1/agents/{name}`.
    pub async fn delete_agent(&self, name: &str) -> Result<Value, DashboardError> {
        let segment = encode_session_id(name)?;
        self.delete_json_value(&format!("/v1/agents/{segment}"))
            .await
    }

    /// Lists structured handoffs for a session via `GET /v1/sessions/{id}/handoffs`.
    pub async fn session_handoffs(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Value, DashboardError> {
        let segment = encode_session_id(session_id)?;
        let limit = limit.clamp(1, 100);
        self.get_json_value(&format!("/v1/sessions/{segment}/handoffs?limit={limit}"))
            .await
    }

    /// Fetches `GET /v1/audit`.
    pub async fn audit(&self, limit: usize) -> Result<Value, DashboardError> {
        let limit = limit.clamp(1, 200);
        self.get_json_value(&format!("/v1/audit?limit={limit}"))
            .await
    }

    /// Fetches `GET /v1/audit/integrity`.
    pub async fn audit_integrity(&self) -> Result<Value, DashboardError> {
        self.get_json_value("/v1/audit/integrity").await
    }

    /// Exports recent audit events as JSON via `GET /v1/audit/export`.
    pub async fn export_audit(&self, limit: usize) -> Result<Value, DashboardError> {
        let limit = limit.clamp(1, MAX_AUDIT_EXPORT_LIMIT);
        self.get_json_value(&format!("/v1/audit/export?limit={limit}"))
            .await
    }

    /// Searches archived tool turns via `GET /v1/archive/search`.
    pub async fn search_archive(
        &self,
        query: Option<&str>,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Value, DashboardError> {
        let limit = limit.clamp(1, MAX_ARCHIVE_SEARCH_LIMIT);
        let mut params = vec![format!("limit={limit}")];
        if let Some(q) = query.map(str::trim).filter(|v| !v.is_empty()) {
            params.push(format!("query={}", encode_query_component(q)));
        }
        if let Some(sid) = session_id.map(str::trim).filter(|v| !v.is_empty()) {
            params.push(format!("session_id={}", encode_query_component(sid)));
        }
        self.get_json_value(&format!("/v1/archive/search?{}", params.join("&")))
            .await
    }

    /// Fetches a deterministic session summary via `GET /v1/sessions/{id}/summary`.
    pub async fn session_summary(
        &self,
        session_id: &str,
        max_chars: Option<usize>,
    ) -> Result<Value, DashboardError> {
        let segment = encode_session_id(session_id)?;
        let path = match max_chars {
            Some(chars) => {
                let bounded = chars.clamp(1, MAX_SESSION_SUMMARY_CHARS);
                format!("/v1/sessions/{segment}/summary?max_chars={bounded}")
            }
            None => format!("/v1/sessions/{segment}/summary"),
        };
        self.get_json_value(&path).await
    }

    /// Activates persistent emergency stop via `POST /v1/emergency-stop`.
    pub async fn emergency_stop(&self) -> Result<Value, DashboardError> {
        let payload = json!({ "source": "ui" });
        self.post_json_value("/v1/emergency-stop", Some(&payload))
            .await
    }

    /// Resets persistent emergency stop via `POST /v1/emergency-stop/reset`.
    pub async fn emergency_reset(&self) -> Result<Value, DashboardError> {
        let payload = json!({ "source": "ui" });
        self.post_json_value("/v1/emergency-stop/reset", Some(&payload))
            .await
    }

    async fn response_error(&self, status: StatusCode, response: Response) -> DashboardError {
        let err = read_error_details(response, self.limits.max_error_body_bytes).await;
        error_for_status(status, err.code.as_deref(), err.message.as_deref())
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        max_bytes: usize,
    ) -> Result<T, DashboardError> {
        let bytes = self.get_bytes(path, max_bytes).await?;
        serde_json::from_slice::<T>(&bytes).map_err(|_| invalid_json_error())
    }

    /// Fetches `GET /v1/health`.
    pub async fn health(&self) -> Result<HealthSnapshot, DashboardError> {
        self.get_json("/v1/health", self.limits.max_health_bytes)
            .await
    }

    /// Fetches `GET /v1/sessions` with a bounded page size and optional cursor.
    pub async fn list_sessions(
        &self,
        limit: usize,
        before: Option<&str>,
    ) -> Result<SessionsPage, DashboardError> {
        let limit = clamp_limit(limit, MAX_SESSIONS_LIMIT);
        let mut path = format!("/v1/sessions?limit={limit}");
        if let Some(cursor) = before {
            validate_sessions_cursor(cursor)?;
            path.push_str("&before=");
            // The daemon emits `next_before` already percent-encoded; appending
            // it verbatim lets the server decode the cursor exactly once.
            path.push_str(cursor);
        }
        self.get_json(&path, self.limits.max_sessions_bytes).await
    }

    /// Fetches `GET /v1/sessions/{id}` with permanent messages only.
    pub async fn session_detail(&self, session_id: &str) -> Result<SessionDetail, DashboardError> {
        let segment = encode_session_id(session_id)?;
        let path = format!("/v1/sessions/{segment}");
        self.get_json(&path, self.limits.max_session_detail_bytes)
            .await
    }

    /// Fetches `GET /v1/sessions/{id}/archive` with bounded pagination.
    pub async fn archive(
        &self,
        session_id: &str,
        limit: usize,
        before: Option<u32>,
    ) -> Result<ArchivePage, DashboardError> {
        let segment = encode_session_id(session_id)?;
        let limit = clamp_limit(limit, MAX_ARCHIVE_LIMIT);
        let mut path = format!("/v1/sessions/{segment}/archive?limit={limit}");
        if let Some(turn_index) = before {
            path.push_str("&before=");
            path.push_str(&turn_index.to_string());
        }
        self.get_json(&path, self.limits.max_archive_bytes).await
    }

    /// Fetches `GET /v1/sessions/{id}/metrics` with a bounded page size.
    pub async fn metrics(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<MetricsPage, DashboardError> {
        let segment = encode_session_id(session_id)?;
        let limit = clamp_limit(limit, MAX_METRICS_LIMIT);
        let path = format!("/v1/sessions/{segment}/metrics?limit={limit}");
        self.get_json(&path, self.limits.max_metrics_bytes).await
    }

    /// Opens `GET /v1/events` and returns the streaming response once headers arrive.
    pub async fn connect_events(&self) -> Result<Response, DashboardError> {
        let url = self.endpoint("/v1/events");
        let request = self
            .attach_auth(self.stream_http.get(&url))
            .header(ACCEPT, "text/event-stream");
        let response = match tokio::time::timeout(self.limits.request_timeout, request.send()).await
        {
            Err(_) => return Err(timeout_error(&self.base_url)),
            Ok(Err(err)) => return Err(map_transport_error(&self.base_url, &err)),
            Ok(Ok(response)) => response,
        };
        let status = response.status();
        if !status.is_success() {
            return Err(self.response_error(status, response).await);
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if !content_type
            .to_ascii_lowercase()
            .starts_with("text/event-stream")
        {
            return Err(DashboardError::invalid_response(
                "Réponse invalide du daemon : flux SSE attendu.",
            ));
        }
        Ok(response)
    }
}

fn build_client(timeout: Duration, connect_timeout: Duration) -> Result<Client, DashboardError> {
    let connect_timeout = if timeout.is_zero() {
        connect_timeout
    } else {
        connect_timeout.min(timeout)
    };
    Client::builder()
        .timeout(timeout)
        .connect_timeout(connect_timeout)
        .redirect(Policy::none())
        .no_proxy()
        .http1_only()
        .build()
        .map_err(|_| {
            DashboardError::invalid_config(
                "Impossible d'initialiser le client HTTP local du dashboard.",
            )
        })
}

fn clamp_limit(limit: usize, max: usize) -> usize {
    limit.clamp(1, max)
}

fn validate_sessions_cursor(cursor: &str) -> Result<(), DashboardError> {
    if cursor.is_empty()
        || cursor.len() > MAX_CURSOR_BYTES
        || !cursor
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'&' && byte != b'#')
    {
        return Err(DashboardError::new(
            ErrorKind::Protocol,
            "Curseur de pagination invalide reçu du daemon.",
        ));
    }
    Ok(())
}

fn extract_session_cookie(set_cookies: &[String]) -> Option<String> {
    set_cookies
        .iter()
        .filter_map(|header| header.split(';').next().map(str::trim))
        .find(|pair| pair.starts_with("tacet_session="))
        .map(str::to_string)
}

fn is_cleared_session_cookie(header: &str) -> bool {
    let pair = header.split(';').next().map(str::trim).unwrap_or("");
    pair == "tacet_session="
        || (pair.starts_with("tacet_session=") && header.to_ascii_lowercase().contains("max-age=0"))
}

fn read_owner_only_token(path: &Path) -> Result<String, DashboardError> {
    let meta = fs::symlink_metadata(path).map_err(|_| {
        DashboardError::new(
            ErrorKind::InvalidConfig,
            "Jeton local introuvable pour l'authentification automatique.",
        )
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(DashboardError::new(
            ErrorKind::InvalidConfig,
            "Fichier de jeton local refusé (doit être un fichier régulier).",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(DashboardError::new(
                ErrorKind::InvalidConfig,
                "Fichier de jeton local refusé : permissions trop larges (0600 requis).",
            ));
        }
    }
    let file = fs::File::open(path).map_err(|_| {
        DashboardError::new(
            ErrorKind::InvalidConfig,
            "Impossible de lire le fichier de jeton local.",
        )
    })?;
    let mut raw = String::new();
    file.take((MAX_LOCAL_TOKEN_BYTES + 1) as u64)
        .read_to_string(&mut raw)
        .map_err(|_| {
            DashboardError::new(
                ErrorKind::InvalidConfig,
                "Contenu du fichier de jeton local invalide.",
            )
        })?;
    if raw.len() > MAX_LOCAL_TOKEN_BYTES {
        return Err(DashboardError::new(
            ErrorKind::InvalidConfig,
            "Fichier de jeton local trop volumineux.",
        ));
    }
    let token = raw.trim();
    if token.is_empty()
        || token
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(DashboardError::new(
            ErrorKind::InvalidConfig,
            "Jeton local vide ou mal formé.",
        ));
    }
    Ok(token.to_string())
}

fn is_valid_session_cookie_pair(value: &str) -> bool {
    let Some(token) = value.strip_prefix("tacet_session=") else {
        return false;
    };
    !token.is_empty()
        && token.len() <= MAX_LOCAL_TOKEN_BYTES
        && !token
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || ch == ';')
}

fn read_session_store(path: &Path) -> Option<BTreeMap<String, String>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if (meta.permissions().mode() & 0o077) != 0 {
            return None;
        }
    }
    let file = fs::File::open(path).ok()?;
    let mut raw = String::new();
    file.take((MAX_SESSION_STORE_BYTES + 1) as u64)
        .read_to_string(&mut raw)
        .ok()?;
    if raw.len() > MAX_SESSION_STORE_BYTES {
        return None;
    }
    serde_json::from_str::<BTreeMap<String, String>>(&raw).ok()
}

fn write_session_store(path: &Path, map: &BTreeMap<String, String>) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing to overwrite non-regular session store file",
            ));
        }
    }
    let payload = serde_json::to_vec(map)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("sessions.json");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp_path)?;
    file.write_all(&payload)?;
    file.sync_all()?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp_path, path)
}

fn load_persisted_session_cookie(path: &Path, base_url: &str) -> Option<String> {
    let map = read_session_store(path)?;
    let value = map.get(base_url)?.trim();
    if is_valid_session_cookie_pair(value) {
        Some(value.to_string())
    } else {
        None
    }
}

fn save_persisted_session_cookie(path: &Path, base_url: &str, cookie: &str) -> std::io::Result<()> {
    if !is_valid_session_cookie_pair(cookie) {
        return Ok(());
    }
    let mut map = read_session_store(path).unwrap_or_default();
    map.insert(base_url.to_string(), cookie.to_string());
    write_session_store(path, &map)
}

fn delete_persisted_session_cookie(path: &Path, base_url: &str) -> std::io::Result<()> {
    let Some(mut map) = read_session_store(path) else {
        return Ok(());
    };
    if map.remove(base_url).is_some() {
        write_session_store(path, &map)?;
    }
    Ok(())
}

fn encode_query_component(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(raw.len());
    for &byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    encoded
}

fn encode_session_id(session_id: &str) -> Result<String, DashboardError> {
    if session_id.is_empty() || session_id.len() > MAX_SESSION_ID_BYTES {
        return Err(DashboardError::new(
            ErrorKind::Protocol,
            "Identifiant de session invalide.",
        ));
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(session_id.len());
    for &byte in session_id.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    Ok(encoded)
}

async fn read_bounded(
    mut response: Response,
    max_bytes: usize,
    base_url: &str,
) -> Result<Vec<u8>, DashboardError> {
    if let Some(length) = response.content_length() {
        if length > max_bytes as u64 {
            return Err(response_too_large(max_bytes));
        }
    }
    let mut body = Vec::new();
    loop {
        let chunk = response
            .chunk()
            .await
            .map_err(|err| map_transport_error(base_url, &err))?;
        let Some(chunk) = chunk else {
            break;
        };
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(response_too_large(max_bytes));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedErrorEnvelope {
    code: Option<String>,
    message: Option<String>,
}

async fn read_error_details(response: Response, max_bytes: usize) -> ParsedErrorEnvelope {
    let Ok(body) = read_bounded(response, max_bytes, "").await else {
        return ParsedErrorEnvelope::default();
    };
    parse_error_from_bytes(&body)
}

fn parse_error_from_bytes(body: &[u8]) -> ParsedErrorEnvelope {
    #[derive(Deserialize)]
    struct ErrorEnvelope {
        error: ErrorDetail,
    }
    #[derive(Deserialize)]
    struct ErrorDetail {
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        message: Option<String>,
    }
    let Ok(envelope) = serde_json::from_slice::<ErrorEnvelope>(body) else {
        return ParsedErrorEnvelope::default();
    };
    let code = envelope.error.code.filter(|code| {
        !code.is_empty()
            && code.len() <= 48
            && code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    });
    let message = envelope
        .error
        .message
        .map(|msg| msg.trim().to_string())
        .filter(|msg| !msg.is_empty());
    ParsedErrorEnvelope { code, message }
}

fn response_too_large(max_bytes: usize) -> DashboardError {
    DashboardError::new(
        ErrorKind::ResponseTooLarge,
        format!("Réponse trop volumineuse pour le dashboard ({max_bytes} octets maximum)."),
    )
}

fn invalid_json_error() -> DashboardError {
    DashboardError::invalid_response(
        "Réponse invalide du daemon : JSON illisible ou champs manquants.",
    )
}

fn timeout_error(base_url: &str) -> DashboardError {
    DashboardError::new(
        ErrorKind::Timeout,
        format!("Le daemon ne répond pas à temps ({base_url}). Vérifiez qu'il est démarré."),
    )
}

fn map_transport_error(base_url: &str, err: &reqwest::Error) -> DashboardError {
    if err.is_timeout() {
        timeout_error(base_url)
    } else if err.is_connect() {
        DashboardError::new(
            ErrorKind::Offline,
            format!(
                "Impossible de joindre le daemon local sur {base_url}. Vérifiez qu'il est démarré."
            ),
        )
    } else {
        DashboardError::new(
            ErrorKind::Transport,
            format!("Erreur réseau avec le daemon local ({base_url})."),
        )
    }
}

fn error_for_status(
    status: StatusCode,
    code: Option<&str>,
    detail_message: Option<&str>,
) -> DashboardError {
    let suffix = code.map(|code| format!(", {code}")).unwrap_or_default();
    let code_num = status.as_u16();
    match code_num {
        401 => DashboardError::new(
            ErrorKind::Unauthorized,
            format!(
                "Authentification requise : appairez l'application ou saisissez un jeton API (401{suffix})."
            ),
        ),
        403 => DashboardError::new(
            ErrorKind::ForbiddenHost,
            format!(
                "Accès refusé par le daemon : l'en-tête Host/Origin doit désigner une adresse locale ou l'URL publique configurée (403{suffix})."
            ),
        ),
        429 => DashboardError::new(
            ErrorKind::TooManyRequests,
            format!("Limite atteinte côté daemon (429{suffix}). Réessayez dans un instant."),
        ),
        404 => {
            let message = if code == Some("session_not_found") {
                "Session introuvable sur le daemon (404, session_not_found).".to_string()
            } else {
                format!("Ressource introuvable sur le daemon (404{suffix}).")
            };
            DashboardError::new(ErrorKind::NotFound, message)
        }
        405 => DashboardError::new(
            ErrorKind::MethodNotAllowed,
            "Le daemon a refusé la méthode HTTP (405, seule la lecture GET est autorisée)."
                .to_string(),
        ),
        400 => DashboardError::new(
            ErrorKind::BadRequest,
            format!("Requête refusée par le daemon (400{suffix})."),
        ),
        413 => DashboardError::new(
            ErrorKind::PayloadTooLarge,
            format!("Réponse trop volumineuse refusée par le daemon (413{suffix})."),
        ),
        500..=599 => {
            let message = detail_message
                .map(str::trim)
                .filter(|msg| !msg.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| {
                    format!("Erreur interne du daemon ({code_num}{suffix}). Réessayez plus tard.")
                });
            DashboardError::new(ErrorKind::ServerError, message)
        }
        _ => DashboardError::new(
            ErrorKind::UnexpectedStatus,
            format!("Réponse inattendue du daemon ({code_num}{suffix})."),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_limits_are_capped_to_server_bounds() {
        assert_eq!(clamp_limit(10, MAX_SESSIONS_LIMIT), 10);
        assert_eq!(clamp_limit(9999, MAX_SESSIONS_LIMIT), 200);
        assert_eq!(clamp_limit(0, MAX_ARCHIVE_LIMIT), 1);
        assert_eq!(clamp_limit(9999, MAX_ARCHIVE_LIMIT), 100);
        assert_eq!(clamp_limit(9999, MAX_METRICS_LIMIT), 200);
    }

    #[test]
    fn session_ids_are_percent_encoded_as_one_path_segment() {
        assert_eq!(encode_session_id("demo-1").unwrap(), "demo-1");
        assert_eq!(encode_session_id("a/b?c#d").unwrap(), "a%2Fb%3Fc%23d");
        assert_eq!(encode_session_id("séance").unwrap(), "s%C3%A9ance");
        assert!(encode_session_id("").is_err());
        assert!(encode_session_id(&"x".repeat(MAX_SESSION_ID_BYTES + 1)).is_err());
    }

    #[test]
    fn cursors_refuse_query_injection_characters() {
        assert!(validate_sessions_cursor("1700000000:demo").is_ok());
        assert!(validate_sessions_cursor("1700000000:s%2F1").is_ok());
        assert!(validate_sessions_cursor("1700:demo&limit=1").is_err());
        assert!(validate_sessions_cursor("1700:demo#x").is_err());
        assert!(validate_sessions_cursor("1700:demo x").is_err());
        assert!(validate_sessions_cursor("").is_err());
    }

    #[test]
    fn extract_session_cookie_scans_past_other_cookies() {
        let headers = vec![
            "other_cookie=abc; Path=/; HttpOnly".to_string(),
            "tacet_session=demo_val; Path=/; HttpOnly; SameSite=Strict".to_string(),
        ];
        assert_eq!(
            extract_session_cookie(&headers).as_deref(),
            Some("tacet_session=demo_val")
        );
        assert_eq!(extract_session_cookie(&["foo=bar".to_string()]), None);
    }

    #[test]
    fn encode_query_component_escapes_reserved_characters() {
        assert_eq!(encode_query_component("hello world"), "hello%20world");
        assert_eq!(encode_query_component("a&b=c#d"), "a%26b%3Dc%23d");
        assert_eq!(encode_query_component("safe_1-2.3~"), "safe_1-2.3~");
    }

    #[test]
    fn error_for_status_maps_unauthorized_and_rate_limit() {
        let unauth = error_for_status(StatusCode::UNAUTHORIZED, Some("unauthorized"), None);
        assert_eq!(unauth.kind, ErrorKind::Unauthorized);
        assert!(unauth.message.contains("401"));

        let limited = error_for_status(
            StatusCode::TOO_MANY_REQUESTS,
            Some("too_many_attempts"),
            None,
        );
        assert_eq!(limited.kind, ErrorKind::TooManyRequests);
        assert!(limited.message.contains("429"));
    }

    #[test]
    fn error_for_status_surfaces_server_error_message_when_present() {
        let body = br#"{"error":{"code":"provider_error","message":"CLI exited with status 1"}}"#;
        let parsed = parse_error_from_bytes(body);
        assert_eq!(parsed.code.as_deref(), Some("provider_error"));
        assert_eq!(parsed.message.as_deref(), Some("CLI exited with status 1"));

        let err = error_for_status(
            StatusCode::BAD_GATEWAY,
            parsed.code.as_deref(),
            parsed.message.as_deref(),
        );
        assert_eq!(err.kind, ErrorKind::ServerError);
        assert_eq!(err.message, "CLI exited with status 1");

        let fallback = error_for_status(StatusCode::BAD_GATEWAY, Some("provider_error"), None);
        assert_eq!(fallback.kind, ErrorKind::ServerError);
        assert_eq!(
            fallback.message,
            "Erreur interne du daemon (502, provider_error). Réessayez plus tard."
        );
    }

    #[test]
    fn auth_status_reflects_bearer_token_and_clear() {
        let client = ApiClient::new(&ApiConfig::default_config()).unwrap();
        assert!(!client.auth_status().authenticated);
        assert_eq!(client.auth_status().mode, "none");

        client.set_bearer_token(Some("  synthetic_token  ".to_string()));
        assert!(client.auth_status().authenticated);
        assert_eq!(client.auth_status().mode, "token");

        client.clear_auth();
        assert!(!client.auth_status().authenticated);
        assert_eq!(client.auth_status().mode, "none");
    }

    #[tokio::test]
    async fn auto_authenticate_local_refuses_remote_url_and_insecure_token_file() {
        let remote = ApiConfig::parse_connection("https://tacet.example.com").unwrap();
        let remote_client = ApiClient::new(&remote).unwrap();
        let missing = std::env::temp_dir().join("tacet-nonexistent-token-file");
        let err = remote_client
            .auto_authenticate_local_from_path(&missing)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidConfig);
        assert!(err.message.contains("distant"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let unique = format!("tacet-token-perm-{}", std::process::id());
            let dir = std::env::temp_dir().join(unique);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let insecure = dir.join("api-token");
            fs::write(&insecure, "synthetic_token_value\n").unwrap();
            fs::set_permissions(&insecure, fs::Permissions::from_mode(0o644)).unwrap();

            let local_client = ApiClient::new(&ApiConfig::default_config()).unwrap();
            let err = local_client
                .auto_authenticate_local_from_path(&insecure)
                .await
                .unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidConfig);
            assert!(err.message.contains("permissions"));

            let link = dir.join("api-token-link");
            std::os::unix::fs::symlink(&insecure, &link).unwrap();
            let err = local_client
                .auto_authenticate_local_from_path(&link)
                .await
                .unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidConfig);
            assert!(err.message.contains("régulier"));

            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[tokio::test]
    async fn auto_authenticate_local_exchanges_token_for_paired_cookie_only() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut saw_bearer = false;
            let mut saw_pair_code = false;
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("POST /v1/auth/pairing-codes ") {
                    saw_bearer = req
                        .to_ascii_lowercase()
                        .contains("authorization: bearer synthetic_local_token");
                    let body = r#"{"ok":true,"code":"synthetic_pair_code"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    socket.write_all(resp.as_bytes()).await.unwrap();
                } else if req.starts_with("POST /v1/auth/pair ") {
                    saw_pair_code = req.contains("synthetic_pair_code");
                    let body = r#"{"ok":true}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: tacet_session=demo_val; HttpOnly; SameSite=Strict; Path=/; Max-Age=2592000\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    socket.write_all(resp.as_bytes()).await.unwrap();
                }
            }
            (saw_bearer, saw_pair_code)
        });

        let unique = format!("tacet-token-ok-{}", std::process::id());
        let dir = std::env::temp_dir().join(unique);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let token_file = dir.join("api-token");
        fs::write(&token_file, "synthetic_local_token\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&token_file, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let config = ApiConfig::parse(&format!("http://{addr}")).unwrap();
        let client = ApiClient::new(&config).unwrap();
        let status = client
            .auto_authenticate_local_from_path(&token_file)
            .await
            .unwrap();
        assert!(status.authenticated);
        assert_eq!(status.mode, "paired");
        {
            let guard = client.auth.read().unwrap();
            assert!(guard.bearer_token.is_none());
            assert_eq!(
                guard.session_cookie.as_deref(),
                Some("tacet_session=demo_val")
            );
        }

        let (saw_bearer, saw_pair_code) = server.await.unwrap();
        assert!(saw_bearer);
        assert!(saw_pair_code);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn persisted_session_survives_restart_and_clears_on_logout_and_401() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for step in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                match step {
                    0 => {
                        assert!(req.starts_with("POST /v1/auth/pair "));
                        let body = r#"{"status":"paired"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: tacet_session=persisted_val; HttpOnly; SameSite=Strict; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        socket.write_all(resp.as_bytes()).await.unwrap();
                    }
                    1 => {
                        assert!(req.contains("cookie: tacet_session=persisted_val"));
                        let body = r#"{"error":"unauthorized"}"#;
                        let resp = format!(
                            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        socket.write_all(resp.as_bytes()).await.unwrap();
                    }
                    _ => {
                        assert!(req.starts_with("POST /v1/auth/logout "));
                        let body = r#"{"status":"logged_out"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        socket.write_all(resp.as_bytes()).await.unwrap();
                    }
                }
            }
        });

        let dir = std::env::temp_dir().join(format!("tacet-sess-persist-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store_path = dir.join("sessions.json");

        let config = ApiConfig::parse(&format!("http://{addr}")).unwrap();
        let client1 = ApiClient::with_session_store(&config, Some(store_path.clone())).unwrap();
        let status = client1.pair_with_code("synthetic_code").await.unwrap();
        assert!(status.authenticated);
        assert_eq!(status.mode, "paired");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&store_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Simulate app restart: a brand-new client loads the persisted cookie.
        let client2 = ApiClient::with_session_store(&config, Some(store_path.clone())).unwrap();
        let restarted_status = client2.auth_status();
        assert!(restarted_status.authenticated);
        assert_eq!(restarted_status.mode, "paired");

        // A 401 Unauthorized clears both in-memory and on-disk stale cookie.
        assert!(client2.auth_sessions().await.is_err());
        assert!(!client2.auth_status().authenticated);
        let client3 = ApiClient::with_session_store(&config, Some(store_path.clone())).unwrap();
        assert!(!client3.auth_status().authenticated);

        // Save again for a remote HTTPS URL and verify logout clears it.
        save_persisted_session_cookie(
            &store_path,
            config.base_url(),
            "tacet_session=persisted_val",
        )
        .unwrap();
        let client4 = ApiClient::with_session_store(&config, Some(store_path.clone())).unwrap();
        assert!(client4.auth_status().authenticated);
        let after_logout = client4.logout().await.unwrap();
        assert!(!after_logout.authenticated);
        let client5 = ApiClient::with_session_store(&config, Some(store_path.clone())).unwrap();
        assert!(!client5.auth_status().authenticated);

        server.await.unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn invalid_persisted_session_cookie_is_cleared_before_reauthentication() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]);
            assert!(request.starts_with("GET /v1/auth/sessions "));
            assert!(request.contains("cookie: tacet_session=stale_val"));
            let body = r#"{"sessions":[],"current_session_id":null}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let dir = std::env::temp_dir().join(format!(
            "tacet-stale-auth-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let store_path = dir.join("sessions.json");
        let config = ApiConfig::parse(&format!("http://{addr}")).unwrap();
        save_persisted_session_cookie(&store_path, config.base_url(), "tacet_session=stale_val")
            .unwrap();

        let client = ApiClient::with_session_store(&config, Some(store_path.clone())).unwrap();
        assert!(client.auth_status().authenticated);
        assert_eq!(client.auth_status().mode, "paired");
        assert!(!client.has_valid_local_auth().await);
        assert!(!client.auth_status().authenticated);
        assert!(load_persisted_session_cookie(&store_path, config.base_url()).is_none());

        server.await.unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_store_refuses_insecure_permissions_and_symlinks() {
        let dir = std::env::temp_dir().join(format!("tacet-sess-sec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let remote_url = "https://vps.example.com:8448";

        let store_path = dir.join("sessions.json");
        save_persisted_session_cookie(&store_path, remote_url, "tacet_session=remote_cookie")
            .unwrap();
        assert_eq!(
            load_persisted_session_cookie(&store_path, remote_url).as_deref(),
            Some("tacet_session=remote_cookie")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            fs::set_permissions(&store_path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(load_persisted_session_cookie(&store_path, remote_url).is_none());

            fs::set_permissions(&store_path, fs::Permissions::from_mode(0o600)).unwrap();
            let link = dir.join("sessions-link.json");
            symlink(&store_path, &link).unwrap();
            assert!(load_persisted_session_cookie(&link, remote_url).is_none());
            assert!(save_persisted_session_cookie(&link, remote_url, "tacet_session=x").is_err());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn auto_authenticate_local_from_candidates_skips_missing_paths() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for step in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await.unwrap();
                let resp = if step == 0 {
                    let body = r#"{"code":"cand_code","expires_in_secs":600}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    let body = r#"{"status":"paired"}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: tacet_session=cand_val; HttpOnly; SameSite=Strict; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let dir = std::env::temp_dir().join(format!("tacet-cand-ok-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing-token");
        let valid = dir.join("api-token");
        fs::write(&valid, "synthetic_cand_token\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&valid, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let config = ApiConfig::parse(&format!("http://{addr}")).unwrap();
        let client = ApiClient::new(&config).unwrap();
        let status = client
            .auto_authenticate_local_from_candidates(&[missing, valid])
            .await
            .unwrap();
        assert!(status.authenticated);
        assert_eq!(status.mode, "paired");

        server.await.unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn auto_authenticate_local_from_candidates_falls_back_past_stale_token() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for step in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = match step {
                    0 => {
                        assert!(req
                            .to_ascii_lowercase()
                            .contains("authorization: bearer stale_token"));
                        let body = r#"{"error":{"code":"unauthorized"}}"#;
                        format!(
                            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                    1 => {
                        assert!(req
                            .to_ascii_lowercase()
                            .contains("authorization: bearer fresh_token"));
                        let body = r#"{"code":"fresh_pair_code","expires_in_secs":600}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                    _ => {
                        let body = r#"{"status":"paired"}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: tacet_session=fresh_val; HttpOnly; SameSite=Strict; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                };
                socket.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let dir = std::env::temp_dir().join(format!("tacet-cand-stale-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let stale = dir.join("stale-token");
        let fresh = dir.join("fresh-token");
        fs::write(&stale, "stale_token\n").unwrap();
        fs::write(&fresh, "fresh_token\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&stale, fs::Permissions::from_mode(0o600)).unwrap();
            fs::set_permissions(&fresh, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let config = ApiConfig::parse(&format!("http://{addr}")).unwrap();
        let client = ApiClient::new(&config).unwrap();
        let status = client
            .auto_authenticate_local_from_candidates(&[stale, fresh])
            .await
            .unwrap();
        assert!(status.authenticated);
        assert_eq!(status.mode, "paired");

        server.await.unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_ipc_client_executes_requests_without_token_or_auth_headers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("tacet-ipc-client-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("api.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            for step in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                assert!(!req.contains("authorization:"));
                assert!(!req.contains("cookie:"));

                let resp = if step == 0 {
                    assert!(req.starts_with("get /v1/settings "));
                    let body = r#"{"ok":true,"transport":"local_ipc"}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    assert!(req.starts_with("post /v1/sessions "));
                    let body = r#"{"session_id":"ipc-demo-1"}"#;
                    format!(
                        "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let config = ApiConfig::from_ipc(LocalIpcEndpoint::UnixSocket(sock.clone()));
        assert!(config.is_local_ipc());
        let store_path = dir.join("sessions.json");
        save_persisted_session_cookie(&store_path, config.base_url(), "tacet_session=stale_cookie")
            .unwrap();

        let client = ApiClient::with_session_store(&config, Some(store_path)).unwrap();
        assert!(client.is_local_ipc());

        let status = client.auth_status();
        assert_eq!(
            status,
            AuthStatus {
                authenticated: true,
                mode: "local_ipc".to_string(),
                requires_pairing: false,
            }
        );

        // Even with a missing token path, auto-auth succeeds immediately via IPC.
        let missing_token = dir.join("does-not-exist-api-token");
        let auto_status = client
            .auto_authenticate_local_from_path(&missing_token)
            .await
            .unwrap();
        assert_eq!(auto_status.mode, "local_ipc");
        assert!(!auto_status.requires_pairing);

        let settings = client.settings().await.unwrap();
        assert_eq!(settings["transport"], "local_ipc");

        let created = client.create_session(Some("IPC Session")).await.unwrap();
        assert_eq!(created["session_id"], "ipc-demo-1");

        // Logout is a safe no-op on OS-trusted local IPC.
        let after_logout = client.logout().await.unwrap();
        assert!(after_logout.authenticated);
        assert_eq!(after_logout.mode, "local_ipc");
        assert!(!after_logout.requires_pairing);

        server.await.unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auth_status_requires_pairing_only_when_unauthenticated_over_http() {
        let client = ApiClient::new(&ApiConfig::default_config()).unwrap();
        assert_eq!(
            client.auth_status(),
            AuthStatus {
                authenticated: false,
                mode: "none".to_string(),
                requires_pairing: true,
            }
        );

        client.set_bearer_token(Some("synthetic_token".to_string()));
        assert_eq!(
            client.auth_status(),
            AuthStatus {
                authenticated: true,
                mode: "token".to_string(),
                requires_pairing: false,
            }
        );

        client.clear_auth();
        assert!(client.auth_status().requires_pairing);
    }
}
