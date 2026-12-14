#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Thin Tauri 2 shell around the headless `tacet-dashboard` library.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tacet_dashboard::backend::status_or_stopped;
use tacet_dashboard::client::{
    DEFAULT_ARCHIVE_LIMIT, DEFAULT_METRICS_LIMIT, DEFAULT_SESSIONS_LIMIT,
};
use tacet_dashboard::sse::{LiveControl, LiveOptions, LiveSink};
use tacet_dashboard::view::{
    config_view, ArchivePageView, DashboardConfigView, HealthView, LiveStatusView, MetricsPageView,
    SessionDetailView, SessionsPageView,
};
use tacet_dashboard::{DashboardBackend, DashboardError};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};

struct AppState {
    backend: Result<Arc<DashboardBackend>, DashboardError>,
    live: Mutex<Option<LiveControl>>,
    live_generation: AtomicU64,
}

impl AppState {
    fn new() -> Self {
        Self {
            backend: DashboardBackend::from_env().map(Arc::new),
            live: Mutex::new(None),
            live_generation: AtomicU64::new(0),
        }
    }

    fn backend(&self) -> Result<Arc<DashboardBackend>, String> {
        self.backend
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
    config_view(state.backend.as_ref().map(|backend| backend.config()))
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
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            dashboard_config,
            fetch_health,
            fetch_sessions,
            fetch_session,
            fetch_archive,
            fetch_metrics,
            start_live,
            pause_live,
            resume_live,
            stop_live,
            live_status
        ])
        .on_window_event(|window, event| {
            if matches!(
                event,
                WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
            ) {
                if let Some(state) = window.try_state::<AppState>() {
                    state.live_generation.fetch_add(1, Ordering::SeqCst);
                    state.stop_live();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tacet dashboard");
}
