//! Loopback-only daemon API configuration for the dashboard.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;

use reqwest::Url;

use crate::error::DashboardError;

/// Environment variable selecting the daemon API base URL.
pub const API_URL_ENV: &str = "TACET_DASHBOARD_API_URL";
/// Environment variable overriding the owner-only daemon API token path for local auto-auth.
pub const API_TOKEN_PATH_ENV: &str = "TACET_DASHBOARD_API_TOKEN_PATH";
/// Daemon token path env var checked as fallback when `TACET_DASHBOARD_API_TOKEN_PATH` is unset.
pub const DAEMON_API_TOKEN_PATH_ENV: &str = "TACET_DAEMON_API_TOKEN_PATH";
/// Environment variable overriding the owner-only persisted paired session store path.
pub const SESSION_STORE_PATH_ENV: &str = "TACET_DASHBOARD_SESSION_STORE_PATH";
/// Default owner-only local daemon API token path.
pub const DEFAULT_API_TOKEN_PATH: &str = ".tacet/api-token";
/// Default fallback session store path when no OS user data directory is available.
pub const DEFAULT_SESSION_STORE_PATH: &str = ".tacet/dashboard-sessions.json";
/// Default loopback daemon API URL, matching `TACET_DAEMON_API_BIND`.
pub const DEFAULT_API_URL: &str = "http://127.0.0.1:7878";

/// Validated loopback API configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiConfig {
    base_url: String,
}

impl ApiConfig {
    /// Default configuration pointing at `http://127.0.0.1:7878`.
    pub fn default_config() -> Self {
        Self {
            base_url: DEFAULT_API_URL.to_string(),
        }
    }

    /// Reads `TACET_DASHBOARD_API_URL` from the process environment.
    pub fn from_env() -> Result<Self, DashboardError> {
        match std::env::var(API_URL_ENV) {
            Ok(value) => Self::parse(&value),
            Err(std::env::VarError::NotPresent) => Ok(Self::default_config()),
            Err(std::env::VarError::NotUnicode(_)) => Err(DashboardError::invalid_config(format!(
                "{API_URL_ENV} invalide : la valeur n'est pas du texte UTF-8."
            ))),
        }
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
        Ok(Self { base_url })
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
        Ok(Self { base_url })
    }

    /// Normalized base URL without trailing slash.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Returns `true` when this configuration targets a local loopback `http://` daemon.
    pub fn is_loopback(&self) -> bool {
        is_loopback_base_url(&self.base_url)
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
        let mut candidates = Vec::new();
        push_unique_path(&mut candidates, PathBuf::from(DEFAULT_API_TOKEN_PATH));
        if let Some(xdg_data) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            push_unique_path(
                &mut candidates,
                PathBuf::from(xdg_data)
                    .join("tacet-daemon")
                    .join("api-token"),
            );
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let home = PathBuf::from(home);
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
        #[cfg(target_os = "windows")]
        {
            for key in ["LOCALAPPDATA", "APPDATA"] {
                if let Some(dir) = std::env::var_os(key).filter(|v| !v.is_empty()) {
                    push_unique_path(
                        &mut candidates,
                        PathBuf::from(dir).join("tacet-daemon").join("api-token"),
                    );
                }
            }
        }
        candidates
    }

    /// Resolves the owner-only file path used to persist paired session cookies
    /// across desktop restarts.
    pub fn default_session_store_path() -> PathBuf {
        if let Some(value) =
            std::env::var_os(SESSION_STORE_PATH_ENV).filter(|value| !value.is_empty())
        {
            return PathBuf::from(value);
        }
        if let Some(xdg_data) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg_data)
                .join("tacet-dashboard")
                .join("sessions.json");
        }
        #[cfg(target_os = "windows")]
        {
            for key in ["LOCALAPPDATA", "APPDATA"] {
                if let Some(dir) = std::env::var_os(key).filter(|v| !v.is_empty()) {
                    return PathBuf::from(dir)
                        .join("tacet-dashboard")
                        .join("sessions.json");
                }
            }
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let home = PathBuf::from(home);
            #[cfg(target_os = "macos")]
            return home
                .join("Library")
                .join("Application Support")
                .join("tacet-dashboard")
                .join("sessions.json");
            #[cfg(not(target_os = "macos"))]
            return home
                .join(".local")
                .join("share")
                .join("tacet-dashboard")
                .join("sessions.json");
        }
        PathBuf::from(DEFAULT_SESSION_STORE_PATH)
    }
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
}
