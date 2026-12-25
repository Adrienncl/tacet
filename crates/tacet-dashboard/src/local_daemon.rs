//! Safe local `tacet-daemon` binary resolution and lifecycle helpers.
//!
//! All process spawning passes an explicit executable path with no shell
//! interpolation. Only loopback configurations may start a local daemon.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::backend::DashboardBackend;
use crate::config::ApiConfig;

/// Platform executable name for the Tacet daemon binary.
pub const DAEMON_BINARY_NAME: &str = if cfg!(windows) {
    "tacet-daemon.exe"
} else {
    "tacet-daemon"
};

/// Result returned by `start_local_daemon` to the desktop frontend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalDaemonStartResult {
    /// One of: `"already_running"`, `"started"`, `"not_installed"`, `"not_loopback"`, `"failed"`.
    pub status: String,
    /// `true` if this call spawned a new daemon child process owned by the app.
    pub spawned: bool,
    /// `true` if the dashboard backend is authenticated against the daemon after this call.
    pub authenticated: bool,
    /// Resolved executable path when found (never includes secrets).
    pub binary_path: Option<String>,
    /// Stable daemon failure code when a startup failure was classified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// User-facing status message (French UI string).
    pub message: String,
}

/// Resolves a local `tacet-daemon` executable using standard system locations:
/// 1. Sibling of the current desktop executable
/// 2. `$HOME/.local/bin/tacet-daemon` (or `.exe` on Windows)
/// 3. Entries in `PATH`
pub fn resolve_local_daemon_binary() -> Option<PathBuf> {
    let exe_path = std::env::current_exe().ok();
    let exe_dir = exe_path.as_deref().and_then(Path::parent);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path_var = std::env::var_os("PATH");
    resolve_local_daemon_from_sources(exe_dir, home.as_deref(), path_var.as_deref())
}

/// Deterministic resolver taking explicit lookup roots for testability.
pub fn resolve_local_daemon_from_sources(
    exe_dir: Option<&Path>,
    home_dir: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = exe_dir {
        candidates.push(dir.join(DAEMON_BINARY_NAME));
    }
    if let Some(home) = home_dir {
        candidates.push(home.join(".local").join("bin").join(DAEMON_BINARY_NAME));
    }
    if let Some(path) = path_var {
        for dir in std::env::split_paths(path) {
            if !dir.as_os_str().is_empty() {
                candidates.push(dir.join(DAEMON_BINARY_NAME));
            }
        }
    }
    candidates
        .into_iter()
        .find(|candidate| is_executable_file(candidate))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Extracts `host:port` bind address for a validated loopback `http://` base URL.
pub fn loopback_bind_addr(base_url: &str) -> Option<String> {
    let url = Url::parse(base_url).ok()?;
    if url.scheme() != "http" {
        return None;
    }
    let host = url.host_str()?;
    let port = url.port_or_known_default()?;
    Some(format!("{host}:{port}"))
}

/// File name (inside `<workdir>/.tacet/`) receiving the spawned daemon's stderr.
pub const DAEMON_LOG_FILE_NAME: &str = "daemon-desktop.log";

/// Stable working directory for a desktop-spawned daemon: the user's home
/// directory, so relative `.tacet/` paths (drivers config, token, socket)
/// resolve to the same place as with `tacet init`, regardless of the
/// desktop app's own (often read-only) launch directory.
pub fn daemon_workdir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
}

/// Dedicated message shown when another daemon already owns the local IPC
/// endpoint for this user.
pub const DAEMON_ALREADY_RUNNING_MESSAGE: &str =
    "Un daemon Tacet tourne déjà pour cet utilisateur. Utilisez le serveur déjà démarré ou arrêtez-le avant d'en lancer un nouveau.";

#[derive(Debug, Clone, PartialEq, Eq)]
struct DaemonFailureLog {
    code: Option<String>,
    reason: Option<String>,
}

/// Returns the last non-empty line of a log file, truncated for UI display.
fn last_log_line(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let line = text.lines().rev().find(|l| !l.trim().is_empty())?.trim();
    Some(line.chars().take(400).collect())
}

fn last_daemon_failure(path: &Path) -> Option<DaemonFailureLog> {
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines().rev() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        if value.get("event").and_then(serde_json::Value::as_str) != Some("daemon_failed") {
            continue;
        }
        return Some(DaemonFailureLog {
            code: value
                .get("code")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            reason: value
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
        });
    }
    None
}

fn is_daemon_already_running(failure: &DaemonFailureLog) -> bool {
    match failure.code.as_deref() {
        Some("daemon_already_running") | Some("api_ipc_in_use") | Some("socket_in_use") => true,
        Some("api_bind_failed") => failure.reason.as_deref().is_some_and(|reason| {
            let lower = reason.to_ascii_lowercase();
            lower.contains("already running")
                || lower.contains("os error 5")
                || lower.contains("os error 123")
                || lower.contains("os error 231")
                || lower.contains("pipe")
        }),
        _ => failure
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("already running for this user")),
    }
}

/// Spawns `tacet-daemon` directly without a shell. Stderr goes to
/// `log_path` when provided (so startup failures can be diagnosed), else null.
pub fn spawn_daemon_process(
    binary: &Path,
    base_url: &str,
    workdir: Option<&Path>,
    log_path: Option<&Path>,
) -> std::io::Result<Child> {
    let mut command = Command::new(binary);
    let stderr = log_path
        .and_then(|path| {
            path.parent().map(fs::create_dir_all);
            fs::File::create(path).ok()
        })
        .map(Stdio::from)
        .unwrap_or_else(Stdio::null);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    if let Some(dir) = workdir {
        command.current_dir(dir);
    }
    if let Some(bind) = loopback_bind_addr(base_url) {
        command.env("TACET_DAEMON_API_BIND", bind);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The daemon keeps its console subsystem for manual terminal use, but
        // a GUI auto-start must not allocate a visible console window.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn()
}

/// Stops and reaps an owned daemon child process if one is still tracked.
pub fn stop_owned_daemon(slot: &Mutex<Option<Child>>) {
    let child = slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Stops the local daemon before an update replaces its executable.
///
/// A daemon left running from a previous app session would keep
/// `tacet-daemon.exe` locked while NSIS installs the new version. On Windows
/// this also terminates any untracked `tacet-daemon.exe` tree (the NSIS
/// pre-install hook repeats the same stop as a fallback for manual installs).
pub fn stop_local_daemon_processes(slot: &Mutex<Option<Child>>) {
    stop_owned_daemon(slot);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Keep the updater path windowless like every other daemon helper.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new("taskkill");
        command
            .args(["/F", "/T", "/IM", DAEMON_BINARY_NAME])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if let Ok(mut child) = command.spawn() {
            let _ = child.wait();
        }
    }
}

/// Returns `true` only when the configured daemon URL targets the local
/// loopback interface, which is the only case where the desktop app may
/// auto-start `tacet-daemon`. Remote HTTPS targets are never started locally.
pub fn should_auto_start_local_daemon(config: &ApiConfig) -> bool {
    config.is_loopback()
}

/// Ensures a local loopback daemon is running, spawning one if needed, then
/// waits briefly for `/v1/health` and triggers local auto-authentication.
pub async fn ensure_local_daemon(
    backend: &DashboardBackend,
    owned_daemon: &Mutex<Option<Child>>,
) -> LocalDaemonStartResult {
    if !backend.config().is_loopback() {
        return LocalDaemonStartResult {
            status: "not_loopback".to_string(),
            spawned: false,
            authenticated: backend.auth_status().authenticated,
            binary_path: None,
            error_code: None,
            message:
                "Le démarrage automatique est réservé au serveur local (loopback). Pour un VPS distant, utilisez son adresse https://."
                    .to_string(),
        };
    }

    if backend.health().await.is_ok() {
        let authenticated = maybe_auto_auth(backend).await;
        return LocalDaemonStartResult {
            status: "already_running".to_string(),
            spawned: false,
            authenticated,
            binary_path: None,
            error_code: None,
            message: "Le serveur Tacet local est déjà actif.".to_string(),
        };
    }

    let Some(binary) = resolve_local_daemon_binary() else {
        return LocalDaemonStartResult {
            status: "not_installed".to_string(),
            spawned: false,
            authenticated: false,
            binary_path: None,
            error_code: None,
            message:
                "tacet-daemon n'est pas installé sur cet ordinateur. Installez-le localement (ou via WSL sous Windows), ou connectez un serveur distant / VPS en https://."
                    .to_string(),
        };
    };

    let binary_label = binary.display().to_string();
    let workdir = daemon_workdir();
    let log_path = workdir
        .as_ref()
        .map(|dir| dir.join(".tacet").join(DAEMON_LOG_FILE_NAME));
    let child = match spawn_daemon_process(
        &binary,
        backend.config().base_url(),
        workdir.as_deref(),
        log_path.as_deref(),
    ) {
        Ok(child) => child,
        Err(err) => {
            return LocalDaemonStartResult {
                status: "failed".to_string(),
                spawned: false,
                authenticated: false,
                binary_path: Some(binary_label),
                error_code: None,
                message: format!("Impossible de démarrer tacet-daemon : {err}"),
            };
        }
    };

    // Stop any previously tracked owned child before storing the new handle.
    let previous = {
        let mut guard = owned_daemon
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.replace(child)
    };
    if let Some(mut old) = previous {
        let _ = old.kill();
        let _ = old.wait();
    }

    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let exit = {
            let mut guard = owned_daemon
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.as_mut().map(Child::try_wait) {
                Some(Ok(Some(status))) => {
                    guard.take();
                    Some(status)
                }
                _ => None,
            }
        };
        if let Some(status) = exit {
            let failure = log_path.as_deref().and_then(last_daemon_failure);
            if failure.as_ref().is_some_and(is_daemon_already_running) {
                return LocalDaemonStartResult {
                    status: "failed".to_string(),
                    spawned: true,
                    authenticated: false,
                    binary_path: Some(binary_label),
                    error_code: Some("daemon_already_running".to_string()),
                    message: DAEMON_ALREADY_RUNNING_MESSAGE.to_string(),
                };
            }
            let reason = failure
                .as_ref()
                .and_then(|failure| failure.reason.clone())
                .or_else(|| log_path.as_deref().and_then(last_log_line))
                .unwrap_or_else(|| "aucun détail disponible".to_string());
            let error_code = failure.and_then(|failure| failure.code);
            let log_hint = log_path
                .as_ref()
                .map(|p| format!(" Journal : {}", p.display()))
                .unwrap_or_default();
            return LocalDaemonStartResult {
                status: "failed".to_string(),
                spawned: true,
                authenticated: false,
                binary_path: Some(binary_label),
                error_code,
                message: format!(
                    "tacet-daemon s'est arrêté au démarrage ({status}) : {reason}. Lancez `tacet init` pour connecter un abonnement IA.{log_hint}"
                ),
            };
        }
        if backend.health().await.is_ok() {
            let authenticated = maybe_auto_auth(backend).await;
            return LocalDaemonStartResult {
                status: "started".to_string(),
                spawned: true,
                authenticated,
                binary_path: Some(binary_label),
                error_code: None,
                message: "Le serveur Tacet local a démarré.".to_string(),
            };
        }
    }

    LocalDaemonStartResult {
        status: "failed".to_string(),
        spawned: true,
        authenticated: false,
        binary_path: Some(binary_label),
        error_code: None,
        message:
            "tacet-daemon a été lancé mais ne répond pas encore sur /v1/health. Réessayez dans un instant."
                .to_string(),
    }
}

/// Serialized variant of [`ensure_local_daemon`] shared by the desktop
/// startup hook and the `start_local_daemon` command so concurrent recovery
/// attempts cannot race and spawn duplicate daemon processes.
pub async fn ensure_local_daemon_serialized(
    start_lock: &tokio::sync::Mutex<()>,
    backend: &DashboardBackend,
    owned_daemon: &Mutex<Option<Child>>,
) -> LocalDaemonStartResult {
    let _start_guard = start_lock.lock().await;
    ensure_local_daemon(backend, owned_daemon).await
}

async fn maybe_auto_auth(backend: &DashboardBackend) -> bool {
    if backend.auth_status().authenticated && backend.client().has_valid_local_auth().await {
        return true;
    }
    if backend.client().is_auto_auth_suppressed() {
        return false;
    }
    backend
        .auto_authenticate_local()
        .await
        .map(|status| status.authenticated)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ApiConfig;

    fn make_temp_dir(label: &str) -> PathBuf {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "tacet_local_daemon_{label}_{}_{ts}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_fake_binary(path: &Path, executable: bool) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
    }

    #[test]
    fn resolves_binary_in_priority_order_exe_home_path() {
        let root = make_temp_dir("priority");
        let exe_dir = root.join("exe");
        let home_dir = root.join("home");
        let path_dir = root.join("bin");

        let exe_bin = exe_dir.join(DAEMON_BINARY_NAME);
        let home_bin = home_dir.join(".local").join("bin").join(DAEMON_BINARY_NAME);
        let path_bin = path_dir.join(DAEMON_BINARY_NAME);

        // Nothing present yet.
        assert_eq!(
            resolve_local_daemon_from_sources(
                Some(&exe_dir),
                Some(&home_dir),
                Some(path_dir.as_os_str()),
            ),
            None
        );

        // Only PATH present.
        write_fake_binary(&path_bin, true);
        assert_eq!(
            resolve_local_daemon_from_sources(
                Some(&exe_dir),
                Some(&home_dir),
                Some(path_dir.as_os_str()),
            ),
            Some(path_bin.clone())
        );

        // $HOME/.local/bin beats PATH.
        write_fake_binary(&home_bin, true);
        assert_eq!(
            resolve_local_daemon_from_sources(
                Some(&exe_dir),
                Some(&home_dir),
                Some(path_dir.as_os_str()),
            ),
            Some(home_bin.clone())
        );

        // Sibling of current executable beats $HOME/.local/bin.
        write_fake_binary(&exe_bin, true);
        assert_eq!(
            resolve_local_daemon_from_sources(
                Some(&exe_dir),
                Some(&home_dir),
                Some(path_dir.as_os_str()),
            ),
            Some(exe_bin)
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn skips_non_executable_files_and_directories() {
        let root = make_temp_dir("skip_invalid");
        let exe_dir = root.join("exe");
        let home_dir = root.join("home");
        let path_dir = root.join("bin");

        // Directory with matching name must be ignored.
        fs::create_dir_all(exe_dir.join(DAEMON_BINARY_NAME)).unwrap();
        // Non-executable file must be ignored.
        write_fake_binary(
            &home_dir.join(".local").join("bin").join(DAEMON_BINARY_NAME),
            false,
        );
        // Valid executable in PATH is selected.
        let valid = path_dir.join(DAEMON_BINARY_NAME);
        write_fake_binary(&valid, true);

        assert_eq!(
            resolve_local_daemon_from_sources(
                Some(&exe_dir),
                Some(&home_dir),
                Some(path_dir.as_os_str()),
            ),
            Some(valid)
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn last_log_line_returns_trailing_non_empty_line() {
        let root = make_temp_dir("log_line");
        let log = root.join("d.log");
        fs::write(&log, "first\n{\"code\":\"missing_driver\"}\n\n").unwrap();
        assert_eq!(
            last_log_line(&log).as_deref(),
            Some("{\"code\":\"missing_driver\"}")
        );
        assert_eq!(last_log_line(&root.join("absent.log")), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn classifies_already_running_daemon_failures_from_structured_log() {
        let root = make_temp_dir("already_running");
        let log = root.join("daemon.log");
        fs::write(
            &log,
            concat!(
                "{\"level\":\"info\",\"event\":\"effective_config\"}\n",
                "{\"level\":\"error\",\"event\":\"daemon_failed\",\"code\":\"daemon_already_running\",\"reason\":\"a Tacet daemon is already running for this user\"}\n"
            ),
        )
        .unwrap();
        let failure = last_daemon_failure(&log).expect("failure log should parse");
        assert_eq!(failure.code.as_deref(), Some("daemon_already_running"));
        assert!(is_daemon_already_running(&failure));

        fs::write(
            &log,
            "{\"level\":\"error\",\"event\":\"daemon_failed\",\"code\":\"api_bind_failed\",\"reason\":\"could not bind API listener: ... (os error 5)\"}\n",
        )
        .unwrap();
        let legacy = last_daemon_failure(&log).expect("legacy failure should parse");
        assert!(is_daemon_already_running(&legacy));

        fs::write(
            &log,
            "{\"level\":\"error\",\"event\":\"daemon_failed\",\"code\":\"missing_driver\",\"reason\":\"no CLI\"}\n",
        )
        .unwrap();
        let other = last_daemon_failure(&log).expect("other failure should parse");
        assert!(!is_daemon_already_running(&other));
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn stop_local_daemon_processes_reaps_tracked_child() {
        let child = Command::new("sh")
            .arg("-c")
            .arg("sleep 30")
            .spawn()
            .expect("fake daemon should spawn");
        let pid = child.id();
        let slot = Mutex::new(Some(child));
        stop_local_daemon_processes(&slot);
        assert!(slot.lock().unwrap().is_none());
        let status = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("kill probe should run");
        assert!(!status.success(), "tracked daemon child is still running");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawned_daemon_stderr_is_captured_in_log() {
        let root = make_temp_dir("spawn_log");
        let bin = root.join("fake-daemon");
        fs::write(&bin, b"#!/bin/sh\necho boom-reason >&2\nexit 1\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let log = root.join(".tacet").join(DAEMON_LOG_FILE_NAME);
        let mut child =
            spawn_daemon_process(&bin, "http://127.0.0.1:1", Some(&root), Some(&log)).unwrap();
        assert!(!child.wait().unwrap().success());
        assert_eq!(last_log_line(&log).as_deref(), Some("boom-reason"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn loopback_bind_addr_extracts_http_loopback_only() {
        assert_eq!(
            loopback_bind_addr("http://127.0.0.1:7878"),
            Some("127.0.0.1:7878".to_string())
        );
        assert_eq!(
            loopback_bind_addr("http://localhost:8080/"),
            Some("localhost:8080".to_string())
        );
        assert_eq!(loopback_bind_addr("https://tacet.example.com"), None);
    }

    #[test]
    fn auto_start_is_enabled_for_loopback_targets_only() {
        let loopback_ip = ApiConfig::parse_connection("http://127.0.0.1:7878").unwrap();
        let loopback_name = ApiConfig::parse_connection("http://localhost:7878").unwrap();
        let remote = ApiConfig::parse_connection("https://tacet.example.com").unwrap();

        assert!(should_auto_start_local_daemon(&loopback_ip));
        assert!(should_auto_start_local_daemon(&loopback_name));
        assert!(!should_auto_start_local_daemon(&remote));
    }

    #[tokio::test]
    async fn ensure_local_daemon_refuses_remote_https_target() {
        let config = ApiConfig::parse_connection("https://tacet.example.com").unwrap();
        let backend = DashboardBackend::from_config(config).unwrap();
        let owned = Mutex::new(None);
        let result = ensure_local_daemon(&backend, &owned).await;
        assert_eq!(result.status, "not_loopback");
        assert!(!result.spawned);
    }

    #[cfg(windows)]
    const CONSOLE_PROBE_SOURCE: &str = r#"use std::env;
use std::ffi::c_void;
use std::fs;

#[link(name = "kernel32")]
extern "system" {
    fn GetConsoleWindow() -> *mut c_void;
}

#[link(name = "user32")]
extern "system" {
    fn IsWindowVisible(hwnd: *mut c_void) -> i32;
}

fn main() {
    let out = env::var("TACET_CONSOLE_PROBE_OUT").expect("probe output path");
    let hwnd = unsafe { GetConsoleWindow() };
    let outcome = if hwnd.is_null() {
        "no-console"
    } else if unsafe { IsWindowVisible(hwnd) } != 0 {
        "visible"
    } else {
        "hidden-window"
    };
    fs::write(out, outcome).expect("write probe result");
}
"#;

    #[cfg(windows)]
    fn compile_console_probe(dir: &Path) -> PathBuf {
        let source = dir.join("console_probe.rs");
        fs::write(&source, CONSOLE_PROBE_SOURCE).unwrap();
        let exe = dir.join("console_probe.exe");
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| std::ffi::OsString::from("rustc"));
        let compiled = std::process::Command::new(&rustc)
            .arg("--edition=2021")
            .arg("-o")
            .arg(&exe)
            .arg(&source)
            .output()
            .expect("rustc should be available for the console probe fixture");
        assert!(
            compiled.status.success(),
            "console probe compile failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        exe
    }

    #[cfg(windows)]
    #[test]
    fn windows_daemon_spawn_hides_console_window() {
        const CHILD_ENV: &str = "TACET_DAEMON_CONSOLE_PROBE_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            // Re-run this test without a console so a daemon spawned without
            // CREATE_NO_WINDOW would allocate its own console window.
            use std::os::windows::process::CommandExt;
            let root = make_temp_dir("daemon_console_parent");
            let probe_out = root.join("probe.txt");
            let test_exe = std::env::current_exe().expect("current test binary");
            let output = std::process::Command::new(test_exe)
                .arg("--nocapture")
                .arg("windows_daemon_spawn_hides_console_window")
                .env(CHILD_ENV, "1")
                .env("TACET_CONSOLE_PROBE_OUT", &probe_out)
                .creation_flags(0x0000_0008)
                .output()
                .expect("detached test process should spawn");
            let _ = fs::remove_dir_all(&root);
            assert!(
                output.status.success(),
                "detached probe failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let probe_out = PathBuf::from(
            std::env::var_os("TACET_CONSOLE_PROBE_OUT").expect("probe output path from parent"),
        );
        let root = make_temp_dir("daemon_console_child");
        let probe = compile_console_probe(&root);
        let mut child = spawn_daemon_process(&probe, "http://127.0.0.1:1", Some(&root), None)
            .expect("console probe should spawn as daemon");
        let status = child.wait().expect("daemon probe should exit");
        assert!(status.success(), "daemon probe failed");
        let outcome = fs::read_to_string(&probe_out).expect("probe should report visibility");
        assert_eq!(
            outcome, "no-console",
            "daemon process allocated a console window"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn serialized_recovery_refuses_remote_https_target() {
        let config = ApiConfig::parse_connection("https://tacet.example.com").unwrap();
        let backend = DashboardBackend::from_config(config).unwrap();
        let owned = Mutex::new(None);
        let start_lock = tokio::sync::Mutex::new(());
        let (first, second) = tokio::join!(
            ensure_local_daemon_serialized(&start_lock, &backend, &owned),
            ensure_local_daemon_serialized(&start_lock, &backend, &owned),
        );
        for result in [first, second] {
            assert_eq!(result.status, "not_loopback");
            assert!(!result.spawned);
        }
    }
}
