//! Loopback-only daemon API configuration for the dashboard.

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::error::DashboardError;

/// Environment variable selecting the daemon API base URL.
pub const API_URL_ENV: &str = "TACET_DASHBOARD_API_URL";
/// Environment variable overriding the owner-only daemon API token path for local auto-auth.
pub const API_TOKEN_PATH_ENV: &str = "TACET_DASHBOARD_API_TOKEN_PATH";
/// Daemon token path env var checked as fallback when `TACET_DASHBOARD_API_TOKEN_PATH` is unset.
pub const DAEMON_API_TOKEN_PATH_ENV: &str = "TACET_DAEMON_API_TOKEN_PATH";
/// Environment variable overriding the local daemon OS IPC endpoint (Unix socket path or Windows named pipe).
pub const DAEMON_API_SOCKET_ENV: &str = "TACET_DAEMON_API_SOCKET";
/// Daemon database path env var used to locate the sibling `api.sock` on Unix.
pub const DAEMON_DB_PATH_ENV: &str = "TACET_DB_PATH";
/// Environment variable overriding the owner-only persisted paired session store path.
pub const SESSION_STORE_PATH_ENV: &str = "TACET_DASHBOARD_SESSION_STORE_PATH";
/// Environment variable overriding the owner-only persisted daemon connection URL path.
pub const CONNECTION_STORE_PATH_ENV: &str = "TACET_DASHBOARD_CONNECTION_STORE_PATH";
/// Default owner-only local daemon API token path.
pub const DEFAULT_API_TOKEN_PATH: &str = ".tacet/api-token";
/// Default local Unix domain socket path for the daemon API.
pub const DEFAULT_API_SOCKET_PATH: &str = ".tacet/api.sock";
/// Default Windows named pipe prefix for the local daemon API.
#[cfg(windows)]
pub const DEFAULT_WINDOWS_PIPE_PREFIX: &str = r"\\.\pipe\tacet-daemon-api-";

/// Returns the deterministic user-scoped Windows named pipe path matching
/// `tacet-daemon`'s `pipe_name_for_identity`. The identity is hashed with
/// 64-bit FNV-1a so no raw username or domain appears in pipe paths or logs.
#[cfg(any(windows, test))]
pub(crate) fn windows_pipe_name_for_identity(identity: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in identity.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!(r"\\.\pipe\tacet-daemon-api-{hash:016x}")
}

#[cfg(windows)]
fn default_windows_pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    let identity = if user.is_empty() && domain.is_empty() {
        "default".to_string()
    } else if domain.is_empty() {
        user
    } else {
        format!("{domain}\\{user}")
    };
    windows_pipe_name_for_identity(&identity)
}
/// Default fallback session store path when no OS user data directory is available.
pub const DEFAULT_SESSION_STORE_PATH: &str = ".tacet/dashboard-sessions.json";
/// Default fallback connection store path when no OS user data directory is available.
pub const DEFAULT_CONNECTION_STORE_PATH: &str = ".tacet/dashboard-connection.json";
/// Default loopback daemon API URL, matching `TACET_DAEMON_API_BIND`.
pub const DEFAULT_API_URL: &str = "http://127.0.0.1:7878";
const MAX_CONNECTION_STORE_BYTES: usize = 4 * 1024;

/// Platform-native local OS IPC endpoint for communicating with the local daemon
/// without pairing tokens or session cookies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalIpcEndpoint {
    /// Unix domain socket path (Linux/macOS), e.g. `.tacet/api.sock`.
    UnixSocket(PathBuf),
    /// Windows named pipe path, e.g. `\\.\pipe\tacet-daemon-api-...`.
    #[cfg(windows)]
    NamedPipe(String),
}

impl LocalIpcEndpoint {
    /// Returns a safe, secret-free label describing this IPC endpoint.
    pub fn display_target(&self) -> String {
        match self {
            Self::UnixSocket(path) => format!("unix:{}", path.display()),
            #[cfg(windows)]
            Self::NamedPipe(name) => format!("pipe:{name}"),
        }
    }

    /// Returns `true` when this endpoint exists / is usable on the current host.
    pub fn is_available(&self) -> bool {
        match self {
            #[cfg(unix)]
            Self::UnixSocket(path) => is_unix_socket_path(path),
            #[cfg(not(unix))]
            Self::UnixSocket(_) => false,
            #[cfg(windows)]
            Self::NamedPipe(name) => name.starts_with(r"\\.\pipe\"),
        }
    }
}

/// Validated loopback, remote HTTPS, or local OS IPC API configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiConfig {
    base_url: String,
    ipc_endpoint: Option<LocalIpcEndpoint>,
}

impl ApiConfig {
    /// Default HTTP configuration pointing at `http://127.0.0.1:7878`.
    pub fn default_config() -> Self {
        Self {
            base_url: DEFAULT_API_URL.to_string(),
            ipc_endpoint: None,
        }
    }

    /// Builds a configuration targeting a local OS IPC endpoint directly.
    pub fn from_ipc(endpoint: LocalIpcEndpoint) -> Self {
        Self {
            base_url: DEFAULT_API_URL.to_string(),
            ipc_endpoint: Some(endpoint),
        }
    }

    /// Builds a configuration keeping `base_url` as fallback display URL while
    /// routing requests over `endpoint`.
    pub fn with_ipc(base_url: impl Into<String>, endpoint: LocalIpcEndpoint) -> Self {
        Self {
            base_url: base_url.into(),
            ipc_endpoint: Some(endpoint),
        }
    }

    /// Attaches the detected local OS IPC endpoint when this configuration
    /// targets a local loopback daemon. Remote URLs are never downgraded.
    pub fn with_preferred_local_ipc(mut self) -> Self {
        if self.is_loopback() && self.ipc_endpoint.is_none() {
            self.ipc_endpoint = Self::resolve_local_ipc();
        }
        self
    }

    /// Reads `TACET_DASHBOARD_API_URL` from the process environment.
    pub fn from_env() -> Result<Self, DashboardError> {
        Self::from_env_or_store(None)
    }

    /// Reads `TACET_DASHBOARD_API_URL` from the process environment, falling back
    /// to a persisted desktop connection URL (if present and valid) before
    /// defaulting to `http://127.0.0.1:7878`.
    ///
    /// For local loopback targets, automatically prefers the daemon's OS IPC
    /// endpoint (`TACET_DAEMON_API_SOCKET` or sibling `api.sock` / default
    /// `.tacet/api.sock`). Explicit remote HTTPS URLs are never downgraded.
    pub fn from_env_or_store(connection_store_path: Option<&Path>) -> Result<Self, DashboardError> {
        let base = match std::env::var(API_URL_ENV) {
            Ok(value) => Self::parse(&value)?,
            Err(std::env::VarError::NotPresent) => connection_store_path
                .and_then(load_persisted_connection_url)
                .unwrap_or_else(Self::default_config),
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(DashboardError::invalid_config(format!(
                    "{API_URL_ENV} invalide : la valeur n'est pas du texte UTF-8."
                )));
            }
        };
        Ok(base.with_preferred_local_ipc())
    }

    /// Parses a raw value; only `http://localhost`, `http://127.0.0.0/8` and
    /// `http://[::1]` origins are accepted.
    pub fn parse(raw: &str) -> Result<Self, DashboardError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(invalid_url(
                "la valeur est vide. Exemple : http://127.0.0.1:7878",
            ));
        }
        let url = Url::parse(trimmed)
            .map_err(|_| invalid_url("URL illisible. Exemple : http://127.0.0.1:7878"))?;
        if url.scheme() != "http" {
            return Err(invalid_url(
                "seul le schéma http est accepté, le daemon local n'utilise pas TLS",
            ));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(invalid_url("l'URL ne doit pas contenir d'identifiants"));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(invalid_url(
                "l'URL ne doit pas contenir de requête ni de fragment",
            ));
        }
        if !matches!(url.path(), "" | "/") {
            return Err(invalid_url("l'URL ne doit pas contenir de chemin"));
        }
        if url.port() == Some(0) {
            return Err(invalid_url("le port 0 n'est pas valide"));
        }
        let host = url
            .host_str()
            .ok_or_else(|| invalid_url("l'hôte est manquant"))?;
        if !is_loopback_host(host) {
            return Err(DashboardError::invalid_config(format!(
                "Adresse API refusée : seules les adresses locales (localhost, 127.0.0.0/8 ou [::1]) sont autorisées. Reçu : {host}"
            )));
        }
        let base_url = url.origin().ascii_serialization();
        Ok(Self {
            base_url,
            ipc_endpoint: None,
        })
    }

    /// Parses a connection URL for the desktop app: accepts local loopback
    /// `http://` origins as well as remote `https://` origins (such as a
    /// Tailscale Serve VPS endpoint). Plain `http://` non-loopback hosts are
    /// always refused.
    pub fn parse_connection(raw: &str) -> Result<Self, DashboardError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(invalid_url(
                "la valeur est vide. Exemple : http://127.0.0.1:7878",
            ));
        }
        let url = Url::parse(trimmed).map_err(|_| {
            invalid_url(
                "URL illisible. Exemple : http://127.0.0.1:7878 ou https://mon-serveur.example.com",
            )
        })?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(invalid_url("l'URL ne doit pas contenir d'identifiants"));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(invalid_url(
                "l'URL ne doit pas contenir de requête ni de fragment",
            ));
        }
        if !matches!(url.path(), "" | "/") {
            return Err(invalid_url("l'URL ne doit pas contenir de chemin"));
        }
        if url.port() == Some(0) {
            return Err(invalid_url("le port 0 n'est pas valide"));
        }
        let host = url
            .host_str()
            .ok_or_else(|| invalid_url("l'hôte est manquant"))?;
        match url.scheme() {
            "http" => {
                if !is_loopback_host(host) {
                    return Err(DashboardError::invalid_config(format!(
                        "Adresse API refusée : pour un serveur distant, utilisez https:// (ex. Tailscale). HTTP est limité aux adresses locales. Reçu : {host}"
                    )));
                }
            }
            "https" => {}
            _ => {
                return Err(invalid_url(
                    "seuls http:// (local) et https:// (distant) sont acceptés",
                ));
            }
        }
        let base_url = url.origin().ascii_serialization();
        Ok(Self {
            base_url,
            ipc_endpoint: None,
        })
    }

    /// Normalized base URL without trailing slash.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Returns the active local OS IPC endpoint when configured/detected.
    pub fn ipc_endpoint(&self) -> Option<&LocalIpcEndpoint> {
        self.ipc_endpoint.as_ref()
    }

    /// Returns `true` when requests will travel over the local OS IPC transport.
    pub fn is_local_ipc(&self) -> bool {
        self.ipc_endpoint.is_some()
    }

    /// Returns `true` when this configuration targets a local loopback `http://` daemon.
    pub fn is_loopback(&self) -> bool {
        is_loopback_base_url(&self.base_url)
    }

    /// Resolves the preferred local OS IPC endpoint for the current environment.
    ///
    /// When `TACET_DAEMON_API_SOCKET` is explicitly set to a non-empty value,
    /// that endpoint is returned directly (even if the daemon has not yet
    /// created the socket) so callers fail explicitly instead of silently
    /// downgrading to HTTP/token auth. Otherwise, returns the first existing
    /// local socket (Unix) or configured default pipe (Windows).
    pub fn resolve_local_ipc() -> Option<LocalIpcEndpoint> {
        if let Some(raw) = std::env::var(DAEMON_API_SOCKET_ENV)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            #[cfg(windows)]
            {
                if raw.starts_with(r"\\.\pipe\") {
                    return Some(LocalIpcEndpoint::NamedPipe(raw));
                }
                return None;
            }
            #[cfg(not(windows))]
            {
                return Some(LocalIpcEndpoint::UnixSocket(PathBuf::from(raw)));
            }
        }
        Self::local_ipc_candidate_endpoints()
            .into_iter()
            .find(LocalIpcEndpoint::is_available)
    }

    /// Resolves candidate local OS IPC endpoints in priority order.
    pub fn local_ipc_candidate_endpoints() -> Vec<LocalIpcEndpoint> {
        if let Some(raw) = std::env::var(DAEMON_API_SOCKET_ENV)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            #[cfg(windows)]
            {
                return if raw.starts_with(r"\\.\pipe\") {
                    vec![LocalIpcEndpoint::NamedPipe(raw)]
                } else {
                    Vec::new()
                };
            }
            #[cfg(not(windows))]
            {
                return vec![LocalIpcEndpoint::UnixSocket(PathBuf::from(raw))];
            }
        }

        #[cfg(windows)]
        {
            vec![LocalIpcEndpoint::NamedPipe(default_windows_pipe_name())]
        }

        #[cfg(not(windows))]
        {
            let db_path = non_empty_env_path(DAEMON_DB_PATH_ENV);
            let xdg_data = non_empty_env_path("XDG_DATA_HOME");
            let home = non_empty_env_path("HOME");
            build_local_ipc_candidate_paths(
                db_path.as_deref(),
                xdg_data.as_deref(),
                home.as_deref(),
            )
            .into_iter()
            .map(LocalIpcEndpoint::UnixSocket)
            .collect()
        }
    }

    /// Resolves the owner-only local daemon API token file path.
    pub fn default_local_token_path() -> PathBuf {
        Self::local_token_candidate_paths()
            .into_iter()
            .next()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_API_TOKEN_PATH))
    }

    /// Resolves candidate paths for the owner-only local daemon API token file,
    /// in priority order.
    ///
    /// When `TACET_DASHBOARD_API_TOKEN_PATH` or `TACET_DAEMON_API_TOKEN_PATH` is
    /// explicitly set, only that path is returned. Otherwise, checks the current
    /// working directory (`.tacet/api-token`) followed by standard OS user data
    /// locations (e.g. `~/.local/share/tacet-daemon/api-token` and `~/.tacet/api-token`)
    /// so GUI launches whose working directory is not a project root still find
    /// the local daemon token.
    pub fn local_token_candidate_paths() -> Vec<PathBuf> {
        for key in [API_TOKEN_PATH_ENV, DAEMON_API_TOKEN_PATH_ENV] {
            if let Some(value) = std::env::var_os(key).filter(|value| !value.is_empty()) {
                return vec![PathBuf::from(value)];
            }
        }
        let xdg_data = non_empty_env_path("XDG_DATA_HOME");
        let home = non_empty_env_path("HOME");
        #[cfg(target_os = "windows")]
        let windows_data_dirs: Vec<PathBuf> = ["LOCALAPPDATA", "APPDATA"]
            .into_iter()
            .filter_map(non_empty_env_path)
            .collect();
        #[cfg(not(target_os = "windows"))]
        let windows_data_dirs: Vec<PathBuf> = Vec::new();
        #[cfg(target_os = "windows")]
        let windows_profile = resolve_windows_user_profile(
            non_empty_env_path("USERPROFILE"),
            non_empty_env_path("HOMEDRIVE"),
            non_empty_env_path("HOMEPATH"),
        );
        #[cfg(not(target_os = "windows"))]
        let windows_profile: Option<PathBuf> = None;

        build_local_token_candidate_paths(
            xdg_data.as_deref(),
            home.as_deref(),
            &windows_data_dirs,
            windows_profile.as_deref(),
        )
    }

    /// Resolves the owner-only file path used to persist paired session cookies
    /// across desktop restarts.
    pub fn default_session_store_path() -> PathBuf {
        default_dashboard_store_path(
            SESSION_STORE_PATH_ENV,
            "sessions.json",
            DEFAULT_SESSION_STORE_PATH,
        )
    }

    /// Resolves the owner-only file path used to persist the last connected
    /// daemon URL across desktop restarts.
    pub fn default_connection_store_path() -> PathBuf {
        default_dashboard_store_path(
            CONNECTION_STORE_PATH_ENV,
            "connection.json",
            DEFAULT_CONNECTION_STORE_PATH,
        )
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedConnection {
    url: String,
}

/// Loads a previously saved daemon connection URL from an owner-only JSON file.
/// Returns `None` if the file is missing, unreadable, insecure, or invalid.
pub fn load_persisted_connection_url(path: &Path) -> Option<ApiConfig> {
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
    file.take((MAX_CONNECTION_STORE_BYTES + 1) as u64)
        .read_to_string(&mut raw)
        .ok()?;
    if raw.len() > MAX_CONNECTION_STORE_BYTES {
        return None;
    }
    let record: PersistedConnection = serde_json::from_str(&raw).ok()?;
    ApiConfig::parse_connection(&record.url).ok()
}

/// Persists the validated daemon connection URL in an owner-only JSON file using
/// an atomic write so desktop restarts reconnect to the same server.
pub fn save_persisted_connection_url(path: &Path, config: &ApiConfig) -> std::io::Result<()> {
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
                "refusing to overwrite non-regular connection store file",
            ));
        }
    }
    let payload = serde_json::to_vec(&PersistedConnection {
        url: config.base_url().to_string(),
    })
    .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("connection.json");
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

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn resolve_windows_user_profile(
    userprofile: Option<PathBuf>,
    homedrive: Option<PathBuf>,
    homepath: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(profile) = userprofile {
        return Some(profile);
    }
    match (homedrive, homepath) {
        (Some(drive), Some(path)) => {
            let mut combined = drive.into_os_string();
            combined.push(path.as_os_str());
            Some(PathBuf::from(combined))
        }
        _ => None,
    }
}

fn build_local_token_candidate_paths(
    xdg_data: Option<&Path>,
    home: Option<&Path>,
    windows_data_dirs: &[PathBuf],
    windows_profile: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    push_unique_path(&mut candidates, PathBuf::from(DEFAULT_API_TOKEN_PATH));
    if let Some(xdg_data) = xdg_data {
        push_unique_path(
            &mut candidates,
            xdg_data.join("tacet-daemon").join("api-token"),
        );
    }
    if let Some(home) = home {
        push_unique_path(
            &mut candidates,
            home.join(".local")
                .join("share")
                .join("tacet-daemon")
                .join("api-token"),
        );
        #[cfg(target_os = "macos")]
        push_unique_path(
            &mut candidates,
            home.join("Library")
                .join("Application Support")
                .join("tacet-daemon")
                .join("api-token"),
        );
        push_unique_path(&mut candidates, home.join(".tacet").join("api-token"));
    }
    for dir in windows_data_dirs {
        push_unique_path(&mut candidates, dir.join("tacet-daemon").join("api-token"));
    }
    if let Some(profile) = windows_profile {
        push_unique_path(&mut candidates, profile.join(".tacet").join("api-token"));
        push_unique_path(
            &mut candidates,
            profile
                .join(".local")
                .join("share")
                .join("tacet-daemon")
                .join("api-token"),
        );
    }
    candidates
}

fn default_dashboard_store_path(env_key: &str, file_name: &str, fallback: &str) -> PathBuf {
    if let Some(value) = non_empty_env_path(env_key) {
        return value;
    }
    if let Some(xdg_data) = non_empty_env_path("XDG_DATA_HOME") {
        return xdg_data.join("tacet-dashboard").join(file_name);
    }
    #[cfg(target_os = "windows")]
    {
        for key in ["LOCALAPPDATA", "APPDATA"] {
            if let Some(dir) = non_empty_env_path(key) {
                return dir.join("tacet-dashboard").join(file_name);
            }
        }
        if let Some(profile) = resolve_windows_user_profile(
            non_empty_env_path("USERPROFILE"),
            non_empty_env_path("HOMEDRIVE"),
            non_empty_env_path("HOMEPATH"),
        ) {
            return profile.join(".tacet").join(file_name);
        }
    }
    if let Some(home) = non_empty_env_path("HOME") {
        #[cfg(target_os = "macos")]
        return home
            .join("Library")
            .join("Application Support")
            .join("tacet-dashboard")
            .join(file_name);
        #[cfg(not(target_os = "macos"))]
        return home
            .join(".local")
            .join("share")
            .join("tacet-dashboard")
            .join(file_name);
    }
    PathBuf::from(fallback)
}

#[cfg(unix)]
pub(crate) fn is_unix_socket_path(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_socket() && !meta.file_type().is_symlink(),
        Err(_) => false,
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn build_local_ipc_candidate_paths(
    db_path: Option<&Path>,
    xdg_data: Option<&Path>,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(parent) = db_path
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
    {
        push_unique_path(&mut candidates, parent.join("api.sock"));
    }
    push_unique_path(&mut candidates, PathBuf::from(DEFAULT_API_SOCKET_PATH));
    if let Some(xdg_data) = xdg_data {
        push_unique_path(
            &mut candidates,
            xdg_data.join("tacet-daemon").join("api.sock"),
        );
    }
    if let Some(home) = home {
        push_unique_path(
            &mut candidates,
            home.join(".local")
                .join("share")
                .join("tacet-daemon")
                .join("api.sock"),
        );
        #[cfg(target_os = "macos")]
        push_unique_path(
            &mut candidates,
            home.join("Library")
                .join("Application Support")
                .join("tacet-daemon")
                .join("api.sock"),
        );
        push_unique_path(&mut candidates, home.join(".tacet").join("api.sock"));
    }
    candidates
}

fn push_unique_path(paths: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !paths.contains(&candidate) {
        paths.push(candidate);
    }
}

/// Returns `true` when `raw_url` is a plain `http://` origin targeting localhost/loopback.
pub(crate) fn is_loopback_base_url(raw_url: &str) -> bool {
    let Ok(url) = Url::parse(raw_url) else {
        return false;
    };
    url.scheme() == "http" && url.host_str().is_some_and(is_loopback_host)
}

fn invalid_url(reason: &str) -> DashboardError {
    DashboardError::invalid_config(format!("{API_URL_ENV} invalide : {reason}."))
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ipv4) = host.parse::<Ipv4Addr>() {
        return ipv4.is_loopback();
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse::<Ipv6Addr>()
        .is_ok_and(|ipv6| ipv6 == Ipv6Addr::LOCALHOST)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    #[test]
    fn default_is_loopback_daemon_address() {
        let config = ApiConfig::default_config();
        assert_eq!(config.base_url(), "http://127.0.0.1:7878");
        assert_eq!(config, ApiConfig::parse("http://127.0.0.1:7878/").unwrap());
    }

    #[test]
    fn accepts_only_loopback_http_origins() {
        for (raw, expected) in [
            ("http://localhost:7878", "http://localhost:7878"),
            ("http://LOCALHOST:7878/", "http://localhost:7878"),
            ("http://127.0.0.1:7878", "http://127.0.0.1:7878"),
            ("http://127.42.0.9:1", "http://127.42.0.9:1"),
            ("http://127.1.2.3", "http://127.1.2.3"),
            ("http://[::1]:7878", "http://[::1]:7878"),
            ("http://[::1]:7878/", "http://[::1]:7878"),
            ("http://[::1]", "http://[::1]"),
            (" http://127.0.0.1:7878 ", "http://127.0.0.1:7878"),
        ] {
            let config = ApiConfig::parse(raw).unwrap_or_else(|err| panic!("{raw}: {err}"));
            assert_eq!(config.base_url(), expected, "raw: {raw}");
        }
    }

    #[test]
    fn refuses_non_loopback_and_malformed_values_with_french_errors() {
        for raw in [
            "",
            "   ",
            "not a url",
            "ftp://127.0.0.1:7878",
            "https://127.0.0.1:7878",
            "http://192.0.2.10:7878",
            "http://0.0.0.0:7878",
            "http://example.com:7878",
            "http://localhost.evil.example:7878",
            "http://localhost@evil.example:7878",
            "http://user:pass@127.0.0.1:7878",
            "http://127.0.0.1:7878/v1",
            "http://127.0.0.1:7878/?x=1",
            "http://127.0.0.1:7878/#fragment",
            "http://127.0.0.1:0",
            "http://[::1]:0",
            "http://[::1]evil",
        ] {
            let err = ApiConfig::parse(raw).expect_err(raw);
            assert_eq!(err.kind, ErrorKind::InvalidConfig, "raw: {raw}");
            assert!(
                err.message.contains("TACET_DASHBOARD_API_URL invalide")
                    || err.message.contains("Adresse API refusée"),
                "raw: {raw}, message: {}",
                err.message
            );
        }
        let non_loopback = ApiConfig::parse("http://198.51.100.7:7878").unwrap_err();
        assert!(non_loopback.message.contains("Adresse API refusée"));
        assert!(non_loopback.message.contains("localhost"));
        assert!(non_loopback.message.contains("[::1]"));
    }

    #[test]
    fn parse_connection_accepts_loopback_http_and_remote_https_only() {
        assert_eq!(
            ApiConfig::parse_connection("http://127.0.0.1:7878")
                .unwrap()
                .base_url(),
            "http://127.0.0.1:7878"
        );
        assert_eq!(
            ApiConfig::parse_connection("https://tacet.example.com/")
                .unwrap()
                .base_url(),
            "https://tacet.example.com"
        );
        assert!(ApiConfig::parse_connection("http://tacet.example.com").is_err());
        assert!(ApiConfig::parse_connection("ftp://tacet.example.com").is_err());
        assert!(ApiConfig::parse_connection("https://tacet.example.com/v1").is_err());
    }

    #[test]
    fn persisted_connection_url_round_trips_and_refuses_symlinks_and_insecure_perms() {
        let dir = std::env::temp_dir().join(format!("tacet-conn-persist-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store_path = dir.join("connection.json");

        let remote = ApiConfig::parse_connection("https://tacet.example.com:8448/").unwrap();
        save_persisted_connection_url(&store_path, &remote).unwrap();
        assert_eq!(load_persisted_connection_url(&store_path), Some(remote));

        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            let mode = fs::metadata(&store_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);

            fs::set_permissions(&store_path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(load_persisted_connection_url(&store_path).is_none());

            fs::set_permissions(&store_path, fs::Permissions::from_mode(0o600)).unwrap();
            let link = dir.join("connection-link.json");
            symlink(&store_path, &link).unwrap();
            assert!(load_persisted_connection_url(&link).is_none());
            let loopback = ApiConfig::default_config();
            assert!(save_persisted_connection_url(&link, &loopback).is_err());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_userprofile_and_homedrive_resolve_token_candidates() {
        let profile = resolve_windows_user_profile(
            None,
            Some(PathBuf::from("X:")),
            Some(PathBuf::from("\\profile")),
        )
        .unwrap();
        assert_eq!(profile, PathBuf::from("X:\\profile"));

        let data_dirs = vec![PathBuf::from("example-localappdata")];
        let explicit_profile = PathBuf::from("example-userprofile");
        let candidates =
            build_local_token_candidate_paths(None, None, &data_dirs, Some(&explicit_profile));
        assert!(candidates.contains(&PathBuf::from(DEFAULT_API_TOKEN_PATH)));
        assert!(candidates.contains(&PathBuf::from(
            "example-localappdata/tacet-daemon/api-token"
        )));
        assert!(candidates.contains(&PathBuf::from("example-userprofile/.tacet/api-token")));
        assert!(candidates.contains(&PathBuf::from(
            "example-userprofile/.local/share/tacet-daemon/api-token"
        )));
    }

    #[test]
    fn local_ipc_candidate_paths_prefer_db_sibling_then_defaults() {
        let db_path = Path::new("example-data/custom/tacet.db");
        let xdg_data = Path::new("example-xdg");
        let home = Path::new("example-home");

        let candidates = build_local_ipc_candidate_paths(Some(db_path), Some(xdg_data), Some(home));
        assert_eq!(candidates[0], PathBuf::from("example-data/custom/api.sock"));
        assert_eq!(candidates[1], PathBuf::from(DEFAULT_API_SOCKET_PATH));
        assert!(candidates.contains(&PathBuf::from("example-xdg/tacet-daemon/api.sock")));
        assert!(candidates.contains(&PathBuf::from(
            "example-home/.local/share/tacet-daemon/api.sock"
        )));
        assert!(candidates.contains(&PathBuf::from("example-home/.tacet/api.sock")));
    }

    #[test]
    fn remote_config_never_downgrades_to_local_ipc() {
        let remote = ApiConfig::parse_connection("https://tacet.example.com")
            .unwrap()
            .with_preferred_local_ipc();
        assert!(!remote.is_local_ipc());
        assert!(remote.ipc_endpoint().is_none());
        assert!(!remote.is_loopback());
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_availability_checks_socket_type_and_refuses_symlinks_and_files() {
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("tacet-ipc-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let regular = dir.join("regular.sock");
        fs::write(&regular, "not a socket").unwrap();
        assert!(!LocalIpcEndpoint::UnixSocket(regular.clone()).is_available());

        let sock = dir.join("api.sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        assert!(LocalIpcEndpoint::UnixSocket(sock.clone()).is_available());

        let link = dir.join("api-link.sock");
        std::os::unix::fs::symlink(&sock, &link).unwrap();
        assert!(!LocalIpcEndpoint::UnixSocket(link).is_available());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_pipe_name_matches_daemon_fnv1a_contract() {
        let a = windows_pipe_name_for_identity("EXAMPLE\\alice");
        let b = windows_pipe_name_for_identity("EXAMPLE\\bob");
        assert!(a.starts_with(r"\\.\pipe\tacet-daemon-api-"));
        assert_eq!(
            a.len(),
            r"\\.\pipe\tacet-daemon-api-".len() + 16,
            "pipe suffix must be 16 lowercase hex chars"
        );
        assert_eq!(a, windows_pipe_name_for_identity("EXAMPLE\\alice"));
        assert_ne!(a, b);
        assert!(!a.to_ascii_lowercase().contains("alice"));
    }
}
