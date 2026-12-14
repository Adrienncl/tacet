//! Headless dashboard backend shared by the Tauri commands and tests.

use crate::client::ApiClient;
use crate::config::ApiConfig;
use crate::error::DashboardError;
use crate::sse::{spawn_live_stream, LiveControl, LiveOptions, LiveSink};
use crate::view::{
    archive_page_view, health_view, metrics_page_view, session_detail_view, sessions_page_view,
    ArchivePageView, HealthView, LiveStatusView, MetricsPageView, SessionDetailView,
    SessionsPageView,
};

/// Read-only wrapper around the loopback API client and view formatting.
#[derive(Clone)]
pub struct DashboardBackend {
    config: ApiConfig,
    client: ApiClient,
}

impl DashboardBackend {
    /// Resolves `TACET_DASHBOARD_API_URL` (default `http://127.0.0.1:7878`).
    pub fn from_env() -> Result<Self, DashboardError> {
        Self::from_config(ApiConfig::from_env()?)
    }

    /// Builds the backend from an already validated configuration.
    pub fn from_config(config: ApiConfig) -> Result<Self, DashboardError> {
        let client = ApiClient::new(&config)?;
        Ok(Self { config, client })
    }

    pub fn config(&self) -> &ApiConfig {
        &self.config
    }

    pub fn client(&self) -> &ApiClient {
        &self.client
    }

    /// `GET /v1/health` formatted for the header panel.
    pub async fn health(&self) -> Result<HealthView, DashboardError> {
        Ok(health_view(&self.client.health().await?))
    }

    /// `GET /v1/sessions?limit=&before=` formatted for the session list.
    pub async fn sessions(
        &self,
        limit: usize,
        before: Option<&str>,
    ) -> Result<SessionsPageView, DashboardError> {
        Ok(sessions_page_view(
            &self.client.list_sessions(limit, before).await?,
        ))
    }

    /// `GET /v1/sessions/{id}` formatted for the messages tab.
    pub async fn session_detail(&self, session: &str) -> Result<SessionDetailView, DashboardError> {
        Ok(session_detail_view(
            &self.client.session_detail(session).await?,
        ))
    }

    /// `GET /v1/sessions/{id}/archive?limit=&before=` formatted for the archive tab.
    pub async fn archive(
        &self,
        session: &str,
        limit: usize,
        before: Option<u32>,
    ) -> Result<ArchivePageView, DashboardError> {
        Ok(archive_page_view(
            &self.client.archive(session, limit, before).await?,
        ))
    }

    /// `GET /v1/sessions/{id}/metrics?limit=` formatted newest first.
    pub async fn metrics(
        &self,
        session: &str,
        limit: usize,
    ) -> Result<MetricsPageView, DashboardError> {
        Ok(metrics_page_view(
            &self.client.metrics(session, limit).await?,
        ))
    }

    /// Starts a live SSE subscription to the configured loopback daemon.
    pub fn spawn_live(&self, options: LiveOptions, sink: LiveSink) -> LiveControl {
        spawn_live_stream(self.config.clone(), options, sink)
    }

    /// Current loopback base URL label.
    pub fn api_url(&self) -> &str {
        self.config.base_url()
    }
}

/// Snapshot helper used by the Tauri command wrappers.
pub fn status_or_stopped(control: Option<&LiveControl>) -> LiveStatusView {
    control.map(LiveControl::snapshot).unwrap_or_default()
}
