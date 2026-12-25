#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Tauri 2 desktop application shell for Tacet.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tacet_dashboard::backend::status_or_stopped;
use tacet_dashboard::client::{
    AuthStatus, DEFAULT_ARCHIVE_LIMIT, DEFAULT_ARCHIVE_SEARCH_LIMIT, DEFAULT_AUDIT_EXPORT_LIMIT,
    DEFAULT_METRICS_LIMIT, DEFAULT_SESSIONS_LIMIT,
};
use tacet_dashboard::local_daemon::{
    ensure_local_daemon_serialized, should_auto_start_local_daemon, stop_local_daemon_processes,
    stop_owned_daemon, LocalDaemonStartResult,
};
use tacet_dashboard::sse::{LiveControl, LiveOptions, LiveSink};
use tacet_dashboard::view::{
    config_view, ArchivePageView, DashboardConfigView, HealthView, LiveStatusView, MetricsPageView,
    SessionDetailView, SessionsPageView,
};
use tacet_dashboard::{ApiConfig, DashboardBackend, DashboardError};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_updater::UpdaterExt;

#[derive(serde::Serialize)]
struct DesktopUpdateView {
    current_version: String,
    available: bool,
    version: Option<String>,
    notes: Option<String>,
}

#[tauri::command]
fn desktop_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
async fn check_desktop_update(app: AppHandle) -> Result<DesktopUpdateView, String> {
    let current_version = app.package_info().version.to_string();
    let update = app
        .updater()
        .map_err(|error| error.to_string())?
        .check()
        .await
        .map_err(|error| error.to_string())?;
    Ok(match update {
        Some(update) => DesktopUpdateView {
            current_version,
            available: true,
            version: Some(update.version.clone()),
            notes: update.body.clone(),
        },
        None => DesktopUpdateView {
            current_version,
            available: false,
            version: None,
            notes: None,
        },
    })
}

#[tauri::command]
async fn install_desktop_update(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let update = app
        .updater()
        .map_err(|error| error.to_string())?
        .check()
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Aucune mise à jour disponible.".to_string())?;
    // Download and verify before stopping the daemon so a network failure does
    // not interrupt the local server.
    let bytes = update
        .download(|_, _| {}, || {})
        .await
        .map_err(|error| error.to_string())?;
    state.live_generation.fetch_add(1, Ordering::SeqCst);
    state.stop_live();
    // Release tacet-daemon.exe before the installer replaces the sidecar; the
    // NSIS pre-install hook repeats this for manual installer launches.
    stop_local_daemon_processes(&state.owned_daemon);
    update.install(&bytes).map_err(|error| error.to_string())?;
    #[cfg(not(target_os = "windows"))]
    {
        app.restart()
    }
    #[cfg(target_os = "windows")]
    {
        Ok(())
    }
}

struct AppState {
    backend: Mutex<Result<Arc<DashboardBackend>, DashboardError>>,
    live: Mutex<Option<LiveControl>>,
    live_generation: AtomicU64,
    owned_daemon: Mutex<Option<std::process::Child>>,
    daemon_start_lock: tokio::sync::Mutex<()>,
}

impl AppState {
    fn new() -> Self {
        Self {
            backend: Mutex::new(DashboardBackend::from_env().map(Arc::new)),
            live: Mutex::new(None),
            live_generation: AtomicU64::new(0),
            owned_daemon: Mutex::new(None),
            daemon_start_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn backend(&self) -> Result<Arc<DashboardBackend>, String> {
        let guard = self
            .backend
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .map(Arc::clone)
            .map_err(|error| error.message.clone())
    }

    fn stop_live(&self) {
        let guard = self
            .live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(control) = guard.as_ref() {
            control.stop();
        }
    }
}

#[tauri::command]
fn dashboard_config(state: State<'_, AppState>) -> DashboardConfigView {
    let guard = state
        .backend
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    config_view(guard.as_ref().map(|backend| backend.config()))
}

#[tauri::command]
async fn start_local_daemon(state: State<'_, AppState>) -> Result<LocalDaemonStartResult, String> {
    let backend = state.backend()?;
    Ok(
        ensure_local_daemon_serialized(&state.daemon_start_lock, &backend, &state.owned_daemon)
            .await,
    )
}

#[tauri::command]
async fn connect_daemon(
    state: State<'_, AppState>,
    url: String,
) -> Result<DashboardConfigView, String> {
    let config = ApiConfig::parse_connection(&url)
        .map(ApiConfig::with_preferred_local_ipc)
        .map_err(|error| error.message)?;
    let next_backend = DashboardBackend::from_config_with_session_store(
        config,
        Some(ApiConfig::default_session_store_path()),
    )
    .map(Arc::new)
    .map_err(|error| error.message)?;
    let _ = tacet_dashboard::config::save_persisted_connection_url(
        &ApiConfig::default_connection_store_path(),
        next_backend.config(),
    );
    if !next_backend.auth_status().authenticated && next_backend.config().is_loopback() {
        let _ = next_backend.auto_authenticate_local().await;
    }
    state.live_generation.fetch_add(1, Ordering::SeqCst);
    state.stop_live();
    let view = config_view(Ok(next_backend.config()));
    let mut guard = state
        .backend
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Ok(next_backend);
    Ok(view)
}

#[tauri::command]
async fn auth_status(state: State<'_, AppState>) -> Result<AuthStatus, String> {
    let backend = state.backend()?;
    let status = backend.auth_status();
    if !status.authenticated
        && !backend.client().is_auto_auth_suppressed()
        && backend.config().is_loopback()
    {
        if let Ok(paired) = backend.auto_authenticate_local().await {
            return Ok(paired);
        }
    }
    Ok(status)
}

#[tauri::command]
fn set_bearer_token(
    state: State<'_, AppState>,
    token: Option<String>,
) -> Result<AuthStatus, String> {
    Ok(state.backend()?.set_bearer_token(token))
}

#[tauri::command]
async fn pair_with_code(state: State<'_, AppState>, code: String) -> Result<AuthStatus, String> {
    let backend = state.backend()?;
    backend
        .pair_with_code(&code)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn logout_auth(state: State<'_, AppState>) -> Result<AuthStatus, String> {
    let backend = state.backend()?;
    backend.logout().await.map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_auth_sessions(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.auth_sessions().await.map_err(|error| error.message)
}

#[tauri::command]
async fn mint_pairing_code(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .mint_pairing_code()
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn revoke_auth_session(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .revoke_auth_session(&id)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_health(state: State<'_, AppState>) -> Result<HealthView, String> {
    let backend = state.backend()?;
    backend.health().await.map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_sessions(
    state: State<'_, AppState>,
    limit: Option<usize>,
    before: Option<String>,
) -> Result<SessionsPageView, String> {
    let backend = state.backend()?;
    let limit = limit.unwrap_or(DEFAULT_SESSIONS_LIMIT);
    backend
        .sessions(limit, before.as_deref())
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn create_session(
    state: State<'_, AppState>,
    title: Option<String>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .create_session(title.as_deref())
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn rename_session(
    state: State<'_, AppState>,
    session: String,
    title: String,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .rename_session(&session, &title)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn delete_session(state: State<'_, AppState>, session: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .delete_session(&session)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_session(
    state: State<'_, AppState>,
    session: String,
) -> Result<SessionDetailView, String> {
    let backend = state.backend()?;
    backend
        .session_detail(&session)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn send_turn(
    state: State<'_, AppState>,
    session: String,
    prompt: String,
    agent: Option<String>,
    attachments: Option<Vec<Value>>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .send_turn(&session, &prompt, agent.as_deref(), attachments.as_deref())
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn interrupt_session(state: State<'_, AppState>, session: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .interrupt_session(&session)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_archive(
    state: State<'_, AppState>,
    session: String,
    limit: Option<usize>,
    before: Option<u32>,
) -> Result<ArchivePageView, String> {
    let backend = state.backend()?;
    let limit = limit.unwrap_or(DEFAULT_ARCHIVE_LIMIT);
    backend
        .archive(&session, limit, before)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_metrics(
    state: State<'_, AppState>,
    session: String,
    limit: Option<usize>,
) -> Result<MetricsPageView, String> {
    let backend = state.backend()?;
    let limit = limit.unwrap_or(DEFAULT_METRICS_LIMIT);
    backend
        .metrics(&session, limit)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_approvals(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .list_approvals()
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn decide_approval(
    state: State<'_, AppState>,
    id: String,
    approve: bool,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .decide_approval(&id, approve)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_browser_sessions(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .list_browser_sessions()
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_browser_session(state: State<'_, AppState>, agent: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .get_browser_session(&agent)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn start_browser_session(state: State<'_, AppState>, agent: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .start_browser_session(&agent)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn browser_action(
    state: State<'_, AppState>,
    agent: String,
    payload: Value,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .browser_action(&agent, &payload)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn browser_human_action(
    state: State<'_, AppState>,
    agent: String,
    payload: Value,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .browser_human_action(&agent, &payload)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn browser_takeover(state: State<'_, AppState>, agent: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .browser_takeover(&agent)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn browser_handback(state: State<'_, AppState>, agent: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .browser_handback(&agent)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn set_browser_tab_permission(
    state: State<'_, AppState>,
    agent: String,
    tab_id: String,
    granted: bool,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .set_browser_tab_permission(&agent, &tab_id, granted)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn teardown_browser_session(
    state: State<'_, AppState>,
    agent: String,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .teardown_browser_session(&agent)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_tasks(state: State<'_, AppState>, limit: Option<usize>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .list_tasks(limit.unwrap_or(30))
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_routines(state: State<'_, AppState>, limit: Option<usize>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .list_routines(limit.unwrap_or(50))
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_routine(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .get_routine(&id)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn create_routine(state: State<'_, AppState>, payload: Value) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .create_routine(&payload)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn update_routine(
    state: State<'_, AppState>,
    id: String,
    payload: Value,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .update_routine(&id, &payload)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn delete_routine(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .delete_routine(&id)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn run_routine(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .run_routine(&id)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_routine_runs(
    state: State<'_, AppState>,
    id: String,
    limit: Option<usize>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .list_routine_runs(&id, limit.unwrap_or(20))
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_triggers(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.get_triggers().await.map_err(|error| error.message)
}

#[tauri::command]
async fn poll_triggers(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.poll_triggers().await.map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_task(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.get_task(&id).await.map_err(|error| error.message)
}

#[tauri::command]
async fn launch_task(
    state: State<'_, AppState>,
    input: String,
    push: Option<bool>,
    pr: Option<bool>,
    agent: Option<String>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .launch_task(
            &input,
            push.unwrap_or(false),
            pr.unwrap_or(false),
            agent.as_deref(),
        )
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn validate_pr(state: State<'_, AppState>, number: u64) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .validate_pr(number)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_memory(
    state: State<'_, AppState>,
    query: Option<String>,
    category: Option<String>,
    scope: Option<String>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .list_memory_scoped(query.as_deref(), category.as_deref(), scope.as_deref())
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn create_memory(
    state: State<'_, AppState>,
    category: String,
    content: String,
    source: String,
    scope: Option<String>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .create_memory_scoped(&category, &content, &source, scope.as_deref())
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn update_memory(
    state: State<'_, AppState>,
    id: i64,
    category: String,
    content: String,
    source: String,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .update_memory(id, &category, &content, &source)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn delete_memory(state: State<'_, AppState>, id: i64) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .delete_memory(id)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn purge_memory(
    state: State<'_, AppState>,
    category: Option<String>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .purge_memory(category.as_deref())
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_connectors(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .list_connectors()
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_connector(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .get_connector(&id)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn activate_connector(state: State<'_, AppState>, payload: Value) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .activate_connector(&payload)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn revoke_connector(state: State<'_, AppState>, id: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .revoke_connector(&id)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_drivers(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.drivers().await.map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_planning(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.planning().await.map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_settings(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.settings().await.map_err(|error| error.message)
}

#[tauri::command]
async fn save_active_driver(
    state: State<'_, AppState>,
    driver: String,
    model: Option<String>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .save_active_driver(&driver, model.as_deref())
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn save_driver_default_model(
    state: State<'_, AppState>,
    kind: String,
    model: Option<String>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .save_driver_default_model(&kind, model.as_deref())
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_permissions(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.permissions().await.map_err(|error| error.message)
}

#[tauri::command]
async fn save_permissions(state: State<'_, AppState>, rules: Value) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .save_permissions(&rules)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_team(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.team().await.map_err(|error| error.message)
}

#[tauri::command]
async fn stop_team(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.stop_team().await.map_err(|error| error.message)
}

#[tauri::command]
async fn stop_agent(state: State<'_, AppState>, name: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .stop_agent(&name)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_agents(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.list_agents().await.map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_agent_presets(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend.agent_presets().await.map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_agent(state: State<'_, AppState>, name: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .get_agent(&name)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn create_agent(state: State<'_, AppState>, profile: Value) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .create_agent(&profile)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn update_agent(
    state: State<'_, AppState>,
    name: String,
    profile: Value,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .update_agent(&name, &profile)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn delete_agent(state: State<'_, AppState>, name: String) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .delete_agent(&name)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_session_handoffs(
    state: State<'_, AppState>,
    session: String,
    limit: Option<usize>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .session_handoffs(&session, limit.unwrap_or(20))
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_audit(state: State<'_, AppState>, limit: Option<usize>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .audit(limit.unwrap_or(50))
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_audit_integrity(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .audit_integrity()
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn export_audit(state: State<'_, AppState>, limit: Option<usize>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .export_audit(limit.unwrap_or(DEFAULT_AUDIT_EXPORT_LIMIT))
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn search_archive(
    state: State<'_, AppState>,
    query: Option<String>,
    session: Option<String>,
    limit: Option<usize>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .search_archive(
            query.as_deref(),
            session.as_deref(),
            limit.unwrap_or(DEFAULT_ARCHIVE_SEARCH_LIMIT),
        )
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn fetch_session_summary(
    state: State<'_, AppState>,
    session: String,
    max_chars: Option<usize>,
) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .session_summary(&session, max_chars)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn emergency_stop(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .emergency_stop()
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn emergency_reset(state: State<'_, AppState>) -> Result<Value, String> {
    let backend = state.backend()?;
    backend
        .emergency_reset()
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
async fn start_live(app: AppHandle, state: State<'_, AppState>) -> Result<LiveStatusView, String> {
    let backend = state.backend()?;
    let generation = state.live_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let mut guard = state
        .live
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(previous) = guard.as_ref() {
        previous.stop();
    }
    let sink: LiveSink = Arc::new(move |update| {
        let current = app
            .try_state::<AppState>()
            .map(|state| state.live_generation.load(Ordering::SeqCst))
            .unwrap_or(0);
        if current == generation {
            let _ = app.emit("live-update", update);
        }
    });
    let control = backend.spawn_live(LiveOptions::default(), sink);
    let snapshot = control.snapshot();
    *guard = Some(control);
    Ok(snapshot)
}

#[tauri::command]
fn pause_live(state: State<'_, AppState>) -> Result<LiveStatusView, String> {
    let guard = state
        .live
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let control = guard
        .as_ref()
        .ok_or_else(|| "Aucun flux live actif.".to_string())?;
    Ok(control.pause())
}

#[tauri::command]
fn resume_live(state: State<'_, AppState>) -> Result<LiveStatusView, String> {
    let guard = state
        .live
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let control = guard
        .as_ref()
        .ok_or_else(|| "Aucun flux live actif.".to_string())?;
    Ok(control.resume())
}

#[tauri::command]
fn stop_live(state: State<'_, AppState>) -> Result<LiveStatusView, String> {
    state.live_generation.fetch_add(1, Ordering::SeqCst);
    state.stop_live();
    Ok(LiveStatusView::default())
}

#[tauri::command]
fn live_status(state: State<'_, AppState>) -> LiveStatusView {
    let guard = state
        .live
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    status_or_stopped(guard.as_ref())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(AppState::new())
        .setup(|app| {
            if let Ok(backend) = app.state::<AppState>().backend() {
                // Remote HTTPS targets never trigger a local spawn; pairing
                // stays explicit for remote daemons.
                if should_auto_start_local_daemon(backend.config()) {
                    let handle = app.handle().clone();
                    tauri::async_runtime::spawn(async move {
                        let state = handle.state::<AppState>();
                        let _ = ensure_local_daemon_serialized(
                            &state.daemon_start_lock,
                            &backend,
                            &state.owned_daemon,
                        )
                        .await;
                    });
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            dashboard_config,
            start_local_daemon,
            connect_daemon,
            auth_status,
            set_bearer_token,
            pair_with_code,
            logout_auth,
            fetch_auth_sessions,
            mint_pairing_code,
            revoke_auth_session,
            fetch_health,
            fetch_sessions,
            create_session,
            rename_session,
            delete_session,
            fetch_session,
            send_turn,
            interrupt_session,
            fetch_archive,
            fetch_metrics,
            fetch_approvals,
            decide_approval,
            fetch_browser_sessions,
            fetch_browser_session,
            start_browser_session,
            browser_action,
            browser_human_action,
            browser_takeover,
            browser_handback,
            set_browser_tab_permission,
            teardown_browser_session,
            fetch_tasks,
            fetch_task,
            fetch_routines,
            fetch_routine,
            create_routine,
            update_routine,
            delete_routine,
            run_routine,
            fetch_triggers,
            poll_triggers,
            fetch_routine_runs,
            launch_task,
            validate_pr,
            fetch_memory,
            create_memory,
            update_memory,
            delete_memory,
            purge_memory,
            fetch_connectors,
            fetch_connector,
            activate_connector,
            revoke_connector,
            fetch_drivers,
            fetch_planning,
            fetch_settings,
            save_active_driver,
            save_driver_default_model,
            fetch_permissions,
            save_permissions,
            fetch_team,
            stop_team,
            stop_agent,
            fetch_agents,
            fetch_agent_presets,
            fetch_agent,
            create_agent,
            update_agent,
            delete_agent,
            fetch_session_handoffs,
            fetch_audit,
            fetch_audit_integrity,
            export_audit,
            search_archive,
            fetch_session_summary,
            emergency_stop,
            emergency_reset,
            start_live,
            pause_live,
            resume_live,
            stop_live,
            live_status,
            desktop_version,
            check_desktop_update,
            install_desktop_update
        ])
        .on_window_event(|window, event| {
            if matches!(
                event,
                WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
            ) {
                if let Some(state) = window.try_state::<AppState>() {
                    state.live_generation.fetch_add(1, Ordering::SeqCst);
                    state.stop_live();
                    stop_owned_daemon(&state.owned_daemon);
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tacet app")
        .run(|app, event| {
            if matches!(
                event,
                tauri::RunEvent::Exit | tauri::RunEvent::ExitRequested { .. }
            ) {
                if let Some(state) = app.try_state::<AppState>() {
                    state.live_generation.fetch_add(1, Ordering::SeqCst);
                    state.stop_live();
                    stop_owned_daemon(&state.owned_daemon);
                }
            }
        });
}
