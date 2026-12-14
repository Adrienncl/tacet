//! Bounded, read-only HTTP client for the local Tacet daemon API.

use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::{redirect::Policy, Client, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::config::ApiConfig;
use crate::error::{DashboardError, ErrorKind};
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

const MAX_SESSION_ID_BYTES: usize = 2048;
const MAX_CURSOR_BYTES: usize = 1024;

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

/// Read-only loopback API client. It performs only `GET` requests.
#[derive(Clone)]
pub struct ApiClient {
    base_url: String,
    http: Client,
    stream_http: Client,
    limits: ClientLimits,
}

impl ApiClient {
    /// Builds a client with default bounds.
    pub fn new(config: &ApiConfig) -> Result<Self, DashboardError> {
        Self::with_limits(config, ClientLimits::default())
    }

    /// Builds a client with explicit bounds (used by tests as well).
    pub fn with_limits(config: &ApiConfig, limits: ClientLimits) -> Result<Self, DashboardError> {
        let http = build_client(limits.request_timeout, limits.connect_timeout)?;
        // Streaming responses outlive normal request timeouts; cancellation is
        // driven explicitly by the live controller.
        let stream_http = build_client(
            Duration::from_secs(365 * 24 * 60 * 60),
            limits.connect_timeout,
        )?;
        Ok(Self {
            base_url: config.base_url().to_string(),
            http,
            stream_http,
            limits,
        })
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
        let url = self.endpoint(path);
        let response = self
            .http
            .get(&url)
            .header(ACCEPT, "application/json")
            .send()
            .await
            .map_err(|err| map_transport_error(&self.base_url, &err))?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.response_error(status, response).await);
        }
        read_bounded(response, max_bytes, &self.base_url).await
    }

    async fn response_error(&self, status: StatusCode, response: Response) -> DashboardError {
        let code = read_error_code(response, self.limits.max_error_body_bytes).await;
        error_for_status(status, code.as_deref())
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
            .stream_http
            .get(&url)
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

async fn read_error_code(response: Response, max_bytes: usize) -> Option<String> {
    let body = read_bounded(response, max_bytes, "").await.ok()?;
    #[derive(Deserialize)]
    struct ErrorEnvelope {
        error: ErrorDetail,
    }
    #[derive(Deserialize)]
    struct ErrorDetail {
        code: String,
    }
    let envelope: ErrorEnvelope = serde_json::from_slice(&body).ok()?;
    let code = envelope.error.code;
    if code.is_empty()
        || code.len() > 48
        || !code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return None;
    }
    Some(code)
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

fn error_for_status(status: StatusCode, code: Option<&str>) -> DashboardError {
    let suffix = code.map(|code| format!(", {code}")).unwrap_or_default();
    let code_num = status.as_u16();
    match code_num {
        403 => DashboardError::new(
            ErrorKind::ForbiddenHost,
            format!(
                "Accès refusé par le daemon : l'en-tête Host doit désigner une adresse locale (403{suffix})."
            ),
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
        500..=599 => DashboardError::new(
            ErrorKind::ServerError,
            format!("Erreur interne du daemon ({code_num}{suffix}). Réessayez plus tard."),
        ),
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
}
