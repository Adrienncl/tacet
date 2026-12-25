//! Headless backend shared by the Tauri commands and tests.

use serde_json::Value;

use crate::client::{ApiClient, AuthStatus};
use crate::config::{ApiConfig, LocalIpcEndpoint};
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
    /// Resolves `TACET_DASHBOARD_API_URL` (or the persisted desktop connection
    /// URL, defaulting to `http://127.0.0.1:7878`) and enables owner-only paired
    /// session persistence across restarts.
    pub fn from_env() -> Result<Self, DashboardError> {
        let config =
            ApiConfig::from_env_or_store(Some(&ApiConfig::default_connection_store_path()))?;
        Self::from_config_with_session_store(config, Some(ApiConfig::default_session_store_path()))
    }

    /// Builds the backend from an already validated configuration (no on-disk
    /// session persistence, suitable for isolated tests).
    pub fn from_config(config: ApiConfig) -> Result<Self, DashboardError> {
        Self::from_config_with_session_store(config, None)
    }

    /// Builds the backend from an already validated configuration with optional
    /// on-disk paired session persistence.
    pub fn from_config_with_session_store(
        config: ApiConfig,
        session_store_path: Option<std::path::PathBuf>,
    ) -> Result<Self, DashboardError> {
        let client = ApiClient::with_session_store(&config, session_store_path)?;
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

    /// Current base URL label.
    pub fn api_url(&self) -> &str {
        self.config.base_url()
    }

    /// Returns `true` when the backend uses the local OS IPC transport.
    pub fn is_local_ipc(&self) -> bool {
        self.client.is_local_ipc()
    }

    /// Returns the configured local OS IPC endpoint, if active.
    pub fn ipc_endpoint(&self) -> Option<&LocalIpcEndpoint> {
        self.client.ipc_endpoint()
    }

    pub fn auth_status(&self) -> AuthStatus {
        self.client.auth_status()
    }

    pub fn set_bearer_token(&self, token: Option<String>) -> AuthStatus {
        self.client.set_bearer_token(token);
        self.client.auth_status()
    }

    pub async fn pair_with_code(&self, code: &str) -> Result<AuthStatus, DashboardError> {
        self.client.pair_with_code(code).await
    }

    pub async fn auto_authenticate_local(&self) -> Result<AuthStatus, DashboardError> {
        self.client.auto_authenticate_local().await
    }

    pub async fn auto_authenticate_local_from_path(
        &self,
        path: &std::path::Path,
    ) -> Result<AuthStatus, DashboardError> {
        self.client.auto_authenticate_local_from_path(path).await
    }

    pub async fn logout(&self) -> Result<AuthStatus, DashboardError> {
        self.client.logout().await
    }

    pub async fn auth_sessions(&self) -> Result<Value, DashboardError> {
        self.client.auth_sessions().await
    }

    pub async fn mint_pairing_code(&self) -> Result<Value, DashboardError> {
        self.client.mint_pairing_code().await
    }

    pub async fn revoke_auth_session(&self, session_id: &str) -> Result<Value, DashboardError> {
        self.client.revoke_auth_session(session_id).await
    }

    pub async fn create_session(&self, title: Option<&str>) -> Result<Value, DashboardError> {
        self.client.create_session(title).await
    }

    pub async fn rename_session(
        &self,
        session_id: &str,
        title: &str,
    ) -> Result<Value, DashboardError> {
        self.client.rename_session(session_id, title).await
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<Value, DashboardError> {
        self.client.delete_session(session_id).await
    }

    pub async fn send_turn(
        &self,
        session_id: &str,
        prompt: &str,
        agent: Option<&str>,
        attachments: Option<&[Value]>,
    ) -> Result<Value, DashboardError> {
        self.client
            .send_turn(session_id, prompt, agent, attachments)
            .await
    }

    pub async fn interrupt_session(&self, session_id: &str) -> Result<Value, DashboardError> {
        self.client.interrupt_session(session_id).await
    }

    pub async fn list_approvals(&self) -> Result<Value, DashboardError> {
        self.client.list_approvals().await
    }

    pub async fn decide_approval(&self, id: &str, approve: bool) -> Result<Value, DashboardError> {
        self.client.decide_approval(id, approve).await
    }

    pub async fn list_browser_sessions(&self) -> Result<Value, DashboardError> {
        self.client.list_browser_sessions().await
    }

    pub async fn get_browser_session(&self, agent: &str) -> Result<Value, DashboardError> {
        self.client.get_browser_session(agent).await
    }

    pub async fn start_browser_session(&self, agent: &str) -> Result<Value, DashboardError> {
        self.client.start_browser_session(agent).await
    }

    pub async fn browser_action(
        &self,
        agent: &str,
        payload: &Value,
    ) -> Result<Value, DashboardError> {
        self.client.browser_action(agent, payload).await
    }

    pub async fn browser_human_action(
        &self,
        agent: &str,
        payload: &Value,
    ) -> Result<Value, DashboardError> {
        self.client.browser_human_action(agent, payload).await
    }

    pub async fn browser_takeover(&self, agent: &str) -> Result<Value, DashboardError> {
        self.client.browser_takeover(agent).await
    }

    pub async fn browser_handback(&self, agent: &str) -> Result<Value, DashboardError> {
        self.client.browser_handback(agent).await
    }

    pub async fn set_browser_tab_permission(
        &self,
        agent: &str,
        tab_id: &str,
        granted: bool,
    ) -> Result<Value, DashboardError> {
        self.client
            .set_browser_tab_permission(agent, tab_id, granted)
            .await
    }

    pub async fn teardown_browser_session(&self, agent: &str) -> Result<Value, DashboardError> {
        self.client.teardown_browser_session(agent).await
    }

    pub async fn list_tasks(&self, limit: usize) -> Result<Value, DashboardError> {
        self.client.list_tasks(limit).await
    }

    pub async fn list_routines(&self, limit: usize) -> Result<Value, DashboardError> {
        self.client.list_routines(limit).await
    }

    pub async fn get_routine(&self, id: &str) -> Result<Value, DashboardError> {
        self.client.get_routine(id).await
    }

    pub async fn create_routine(&self, payload: &Value) -> Result<Value, DashboardError> {
        self.client.create_routine(payload).await
    }

    pub async fn update_routine(&self, id: &str, payload: &Value) -> Result<Value, DashboardError> {
        self.client.update_routine(id, payload).await
    }

    pub async fn delete_routine(&self, id: &str) -> Result<Value, DashboardError> {
        self.client.delete_routine(id).await
    }

    pub async fn run_routine(&self, id: &str) -> Result<Value, DashboardError> {
        self.client.run_routine(id).await
    }

    pub async fn list_routine_runs(&self, id: &str, limit: usize) -> Result<Value, DashboardError> {
        self.client.list_routine_runs(id, limit).await
    }

    pub async fn get_triggers(&self) -> Result<Value, DashboardError> {
        self.client.get_triggers().await
    }

    pub async fn poll_triggers(&self) -> Result<Value, DashboardError> {
        self.client.poll_triggers().await
    }

    pub async fn get_task(&self, task_id: &str) -> Result<Value, DashboardError> {
        self.client.get_task(task_id).await
    }

    pub async fn launch_task(
        &self,
        input: &str,
        push: bool,
        pr: bool,
        agent: Option<&str>,
    ) -> Result<Value, DashboardError> {
        self.client.launch_task(input, push, pr, agent).await
    }

    pub async fn validate_pr(&self, number: u64) -> Result<Value, DashboardError> {
        self.client.validate_pr(number).await
    }

    pub async fn list_connectors(&self) -> Result<Value, DashboardError> {
        self.client.list_connectors().await
    }

    pub async fn get_connector(&self, id: &str) -> Result<Value, DashboardError> {
        self.client.get_connector(id).await
    }

    pub async fn activate_connector(&self, payload: &Value) -> Result<Value, DashboardError> {
        self.client.activate_connector(payload).await
    }

    pub async fn revoke_connector(&self, id: &str) -> Result<Value, DashboardError> {
        self.client.revoke_connector(id).await
    }

    pub async fn list_memory(
        &self,
        query: Option<&str>,
        category: Option<&str>,
    ) -> Result<Value, DashboardError> {
        self.client.list_memory(query, category).await
    }

    pub async fn list_memory_scoped(
        &self,
        query: Option<&str>,
        category: Option<&str>,
        scope: Option<&str>,
    ) -> Result<Value, DashboardError> {
        self.client.list_memory_scoped(query, category, scope).await
    }

    pub async fn create_memory(
        &self,
        category: &str,
        content: &str,
        source: &str,
    ) -> Result<Value, DashboardError> {
        self.client.create_memory(category, content, source).await
    }

    pub async fn create_memory_scoped(
        &self,
        category: &str,
        content: &str,
        source: &str,
        scope: Option<&str>,
    ) -> Result<Value, DashboardError> {
        self.client
            .create_memory_scoped(category, content, source, scope)
            .await
    }

    pub async fn update_memory(
        &self,
        id: i64,
        category: &str,
        content: &str,
        source: &str,
    ) -> Result<Value, DashboardError> {
        self.client
            .update_memory(id, category, content, source)
            .await
    }

    pub async fn delete_memory(&self, id: i64) -> Result<Value, DashboardError> {
        self.client.delete_memory(id).await
    }

    pub async fn purge_memory(&self, category: Option<&str>) -> Result<Value, DashboardError> {
        self.client.purge_memory(category).await
    }

    pub async fn drivers(&self) -> Result<Value, DashboardError> {
        self.client.drivers().await
    }

    pub async fn planning(&self) -> Result<Value, DashboardError> {
        self.client.planning().await
    }

    pub async fn settings(&self) -> Result<Value, DashboardError> {
        self.client.settings().await
    }

    pub async fn save_active_driver(
        &self,
        driver: &str,
        model: Option<&str>,
    ) -> Result<Value, DashboardError> {
        self.client.save_active_driver(driver, model).await
    }

    pub async fn save_driver_default_model(
        &self,
        kind: &str,
        model: Option<&str>,
    ) -> Result<Value, DashboardError> {
        self.client.save_driver_default_model(kind, model).await
    }

    pub async fn permissions(&self) -> Result<Value, DashboardError> {
        self.client.permissions().await
    }

    pub async fn save_permissions(&self, rules: &Value) -> Result<Value, DashboardError> {
        self.client.save_permissions(rules).await
    }

    pub async fn team(&self) -> Result<Value, DashboardError> {
        self.client.team().await
    }

    pub async fn stop_team(&self) -> Result<Value, DashboardError> {
        self.client.stop_team().await
    }

    pub async fn stop_agent(&self, name: &str) -> Result<Value, DashboardError> {
        self.client.stop_agent(name).await
    }

    pub async fn list_agents(&self) -> Result<Value, DashboardError> {
        self.client.list_agents().await
    }

    pub async fn agent_presets(&self) -> Result<Value, DashboardError> {
        self.client.agent_presets().await
    }

    pub async fn get_agent(&self, name: &str) -> Result<Value, DashboardError> {
        self.client.get_agent(name).await
    }

    pub async fn create_agent(&self, profile: &Value) -> Result<Value, DashboardError> {
        self.client.create_agent(profile).await
    }

    pub async fn update_agent(&self, name: &str, profile: &Value) -> Result<Value, DashboardError> {
        self.client.update_agent(name, profile).await
    }

    pub async fn delete_agent(&self, name: &str) -> Result<Value, DashboardError> {
        self.client.delete_agent(name).await
    }

    pub async fn session_handoffs(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Value, DashboardError> {
        self.client.session_handoffs(session_id, limit).await
    }

    pub async fn audit(&self, limit: usize) -> Result<Value, DashboardError> {
        self.client.audit(limit).await
    }

    pub async fn audit_integrity(&self) -> Result<Value, DashboardError> {
        self.client.audit_integrity().await
    }

    pub async fn export_audit(&self, limit: usize) -> Result<Value, DashboardError> {
        self.client.export_audit(limit).await
    }

    pub async fn search_archive(
        &self,
        query: Option<&str>,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Value, DashboardError> {
        self.client.search_archive(query, session_id, limit).await
    }

    pub async fn session_summary(
        &self,
        session_id: &str,
        max_chars: Option<usize>,
    ) -> Result<Value, DashboardError> {
        self.client.session_summary(session_id, max_chars).await
    }

    pub async fn emergency_stop(&self) -> Result<Value, DashboardError> {
        self.client.emergency_stop().await
    }

    pub async fn emergency_reset(&self) -> Result<Value, DashboardError> {
        self.client.emergency_reset().await
    }
}

/// Snapshot helper used by the Tauri command wrappers.
pub fn status_or_stopped(control: Option<&LiveControl>) -> LiveStatusView {
    control.map(LiveControl::snapshot).unwrap_or_default()
}
