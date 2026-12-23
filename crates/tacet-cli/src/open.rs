//! Local 1-click browser login (`tacet open`) and QR code pairing (`tacet pair`).
//!
//! Both commands mint a short-lived, single-use pairing code from `tacet-daemon`
//! via `POST /v1/auth/pairing-codes` using the local bearer token, and build a
//! `/v1/auth/magic?code=...` handoff URL. Pairing codes are never logged to
//! stderr or persisted on disk.

use std::env;
use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use qrcode::render::unicode;
use qrcode::QrCode;
use serde::Deserialize;

const DEFAULT_API_BIND: &str = "127.0.0.1:7878";
const DEFAULT_API_TOKEN_PATH: &str = ".tacet/api-token";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOptions {
    pub api_url: Option<String>,
    pub no_open: bool,
    pub use_public: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairOptions {
    pub api_url: Option<String>,
    pub no_qr: bool,
}

#[derive(Debug, Deserialize)]
struct MintPairingResponse {
    code: String,
    #[serde(default)]
    ttl_secs: u64,
    #[serde(default)]
    magic_path: Option<String>,
    #[serde(default)]
    magic_url: Option<String>,
    #[serde(default)]
    public_url: Option<String>,
}

pub fn print_open_help() {
    println!("Usage : tacet open [--url <http://127.0.0.1:7878>] [--public] [--no-open]");
    println!();
    println!("Génère un lien de connexion unique auprès de tacet-daemon et ouvre le navigateur.");
    println!("Options :");
    println!("  --url <origin>  Adresse locale du daemon (défaut : TACET_DAEMON_API_BIND ou http://127.0.0.1:7878)");
    println!("  --public        Utilise TACET_DAEMON_API_PUBLIC_URL au lieu de l'adresse locale");
    println!("  --no-open       Affiche le lien unique sans ouvrir le navigateur");
}

pub fn print_pair_help() {
    println!("Usage : tacet pair [--url <http://127.0.0.1:7878>] [--no-qr]");
    println!();
    println!("Génère un code QR et un lien de connexion unique pour appairer un téléphone / PWA.");
    println!("Options :");
    println!("  --url <origin>  Adresse locale du daemon (défaut : TACET_DAEMON_API_BIND ou http://127.0.0.1:7878)");
    println!("  --no-qr         Affiche uniquement le lien unique sans code QR");
}

pub fn parse_open_args(args: &[String]) -> Result<OpenOptions, String> {
    let mut api_url = None;
    let mut no_open = false;
    let mut use_public = false;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--no-open" => no_open = true,
            "--public" => use_public = true,
            "--url" => {
                idx += 1;
                let value = args
                    .get(idx)
                    .ok_or_else(|| "valeur manquante après --url".to_string())?;
                api_url = Some(value.clone());
            }
            other => {
                if let Some(value) = other.strip_prefix("--url=") {
                    api_url = Some(value.to_string());
                } else {
                    return Err(format!("option inconnue : {other}"));
                }
            }
        }
        idx += 1;
    }
    Ok(OpenOptions {
        api_url,
        no_open,
        use_public,
    })
}

pub fn parse_pair_args(args: &[String]) -> Result<PairOptions, String> {
    let mut api_url = None;
    let mut no_qr = false;
    let mut idx = 0;
    while idx < args.len() {
        match args[idx].as_str() {
            "--no-qr" => no_qr = true,
            "--url" => {
                idx += 1;
                let value = args
                    .get(idx)
                    .ok_or_else(|| "valeur manquante après --url".to_string())?;
                api_url = Some(value.clone());
            }
            other => {
                if let Some(value) = other.strip_prefix("--url=") {
                    api_url = Some(value.to_string());
                } else {
                    return Err(format!("option inconnue : {other}"));
                }
            }
        }
        idx += 1;
    }
    Ok(PairOptions { api_url, no_qr })
}

/// Normalizes a daemon base URL (`scheme://host[:port]`), rejecting paths,
/// query strings, fragments, or non-HTTP schemes.
pub fn normalize_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, authority) = trimmed
        .split_once("://")
        .ok_or_else(|| "l'URL du daemon doit commencer par http:// ou https://".to_string())?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return Err("seuls les schémas http:// et https:// sont autorisés".to_string());
    }
    if authority.is_empty()
        || authority
            .bytes()
            .any(|byte| matches!(byte, b'/' | b'?' | b'#' | b'@' | b' ' | b'\r' | b'\n'))
    {
        return Err(
            "l'URL du daemon ne doit pas contenir de chemin, identifiants ou paramètres"
                .to_string(),
        );
    }
    Ok(format!("{scheme_lower}://{authority}"))
}

/// Checks whether a normalized origin points to loopback (`localhost`, `127.0.0.0/8`, `[::1]`).
pub fn is_loopback_origin(origin: &str) -> bool {
    let Some((_, authority)) = origin.split_once("://") else {
        return false;
    };
    let host = if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6, after)) = rest.split_once(']') else {
            return false;
        };
        if !after.is_empty() && !after.starts_with(':') {
            return false;
        }
        ipv6
    } else {
        authority
            .split_once(':')
            .map_or(authority, |(host, _)| host)
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn resolve_api_base(explicit: Option<&str>) -> Result<String, String> {
    let candidate = if let Some(url) = explicit {
        url.to_string()
    } else if let Ok(bind) = env::var("TACET_DAEMON_API_BIND") {
        let bind = bind.trim();
        if bind.is_empty() {
            format!("http://{DEFAULT_API_BIND}")
        } else if bind.contains("://") {
            bind.to_string()
        } else {
            format!("http://{bind}")
        }
    } else {
        format!("http://{DEFAULT_API_BIND}")
    };
    let normalized = normalize_origin(&candidate)?;
    let public_match = env::var("TACET_DAEMON_API_PUBLIC_URL")
        .ok()
        .and_then(|value| normalize_origin(&value).ok())
        .is_some_and(|public| public.eq_ignore_ascii_case(&normalized));
    if !is_loopback_origin(&normalized) && !public_match {
        return Err(
            "refus d'envoyer le jeton API local vers une adresse distante non configurée dans TACET_DAEMON_API_PUBLIC_URL"
                .to_string(),
        );
    }
    Ok(normalized)
}

fn resolve_bearer_token() -> Result<String, String> {
    if let Ok(token) = env::var("TACET_DAEMON_API_TOKEN") {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    let path = env::var_os("TACET_DAEMON_API_TOKEN_PATH")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_API_TOKEN_PATH));
    let raw = fs::read_to_string(&path).map_err(|_| {
        format!(
            "jeton API daemon introuvable ({}). Démarrez tacet-daemon ou définissez TACET_DAEMON_API_TOKEN.",
            path.display()
        )
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("fichier de jeton API vide ({})", path.display()));
    }
    Ok(trimmed.to_string())
}

async fn mint_pairing(api_base: &str, token: &str) -> Result<MintPairingResponse, String> {
    let client = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "impossible d'initialiser le client HTTP local".to_string())?;
    let endpoint = format!("{api_base}/v1/auth/pairing-codes");
    let response = client
        .post(&endpoint)
        .bearer_auth(token)
        .header("Origin", api_base)
        .json(&serde_json::json!({}))
        .send()
        .await
        .map_err(|_| {
            format!(
                "impossible de joindre tacet-daemon sur {api_base} (vérifiez qu'il est démarré)"
            )
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(match status.as_u16() {
            401 => "jeton API refusé par tacet-daemon (401)".to_string(),
            403 => "origine refusée par tacet-daemon (403)".to_string(),
            429 => {
                "trop de codes d'appairage actifs (429) ; réessayez après expiration".to_string()
            }
            code => format!("échec de génération du code d'appairage (HTTP {code})"),
        });
    }
    let parsed: MintPairingResponse = response
        .json()
        .await
        .map_err(|_| "réponse d'appairage invalide reçue de tacet-daemon".to_string())?;
    if parsed.code.trim().is_empty() {
        return Err("code d'appairage vide reçu de tacet-daemon".to_string());
    }
    Ok(parsed)
}

fn build_magic_url(api_base: &str, minted: &MintPairingResponse, prefer_public: bool) -> String {
    if prefer_public {
        if let Some(url) = minted.magic_url.as_deref().filter(|u| !u.trim().is_empty()) {
            return url.trim().to_string();
        }
        if let Some(public) = minted
            .public_url
            .as_deref()
            .and_then(|u| normalize_origin(u).ok())
        {
            let path = minted
                .magic_path
                .as_deref()
                .filter(|p| p.starts_with('/'))
                .map(str::to_string)
                .unwrap_or_else(|| format!("/v1/auth/magic?code={}", minted.code.trim()));
            return format!("{public}{path}");
        }
        if let Ok(public_env) = env::var("TACET_DAEMON_API_PUBLIC_URL") {
            if let Ok(public) = normalize_origin(&public_env) {
                let path = minted
                    .magic_path
                    .as_deref()
                    .filter(|p| p.starts_with('/'))
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("/v1/auth/magic?code={}", minted.code.trim()));
                return format!("{public}{path}");
            }
        }
    }
    let path = minted
        .magic_path
        .as_deref()
        .filter(|p| p.starts_with('/'))
        .map(str::to_string)
        .unwrap_or_else(|| format!("/v1/auth/magic?code={}", minted.code.trim()));
    format!("{api_base}{path}")
}

/// Renders a compact Unicode QR code suitable for terminal display.
pub fn render_terminal_qr(payload: &str) -> Result<String, String> {
    let qr = QrCode::new(payload.as_bytes())
        .map_err(|_| "impossible d'encoder le lien en code QR".to_string())?;
    let rendered = qr
        .render::<unicode::Dense1x2>()
        .dark_color(unicode::Dense1x2::Light)
        .light_color(unicode::Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    Ok(rendered)
}

fn open_in_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.spawn().map(|_| ()).map_err(|_| {
        "impossible d'ouvrir le navigateur automatiquement (essayez --no-open)".to_string()
    })
}

pub async fn run_open(args: &[String]) -> i32 {
    let options = match parse_open_args(args) {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!("Erreur : {err}");
            return 2;
        }
    };
    let api_base = match resolve_api_base(options.api_url.as_deref()) {
        Ok(url) => url,
        Err(err) => {
            eprintln!("Erreur : {err}");
            return 2;
        }
    };
    let token = match resolve_bearer_token() {
        Ok(token) => token,
        Err(err) => {
            eprintln!("Erreur : {err}");
            return 1;
        }
    };
    let minted = match mint_pairing(&api_base, &token).await {
        Ok(value) => value,
        Err(err) => {
            eprintln!("Erreur : {err}");
            return 1;
        }
    };
    let magic_url = build_magic_url(&api_base, &minted, options.use_public);
    let ttl_note = if minted.ttl_secs > 0 {
        format!(" (expire dans {} s, usage unique)", minted.ttl_secs)
    } else {
        " (usage unique)".to_string()
    };
    if options.no_open {
        println!("Lien de connexion Tacet{ttl_note} :");
        println!("{magic_url}");
        return 0;
    }
    println!("Ouverture du navigateur avec un lien de connexion Tacet{ttl_note}...");
    if let Err(err) = open_in_browser(&magic_url) {
        eprintln!("Erreur : {err}");
        println!("Ouvrez ce lien manuellement :");
        println!("{magic_url}");
        return 1;
    }
    0
}

pub async fn run_pair(args: &[String]) -> i32 {
    let options = match parse_pair_args(args) {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!("Erreur : {err}");
            return 2;
        }
    };
    let api_base = match resolve_api_base(options.api_url.as_deref()) {
        Ok(url) => url,
        Err(err) => {
            eprintln!("Erreur : {err}");
            return 2;
        }
    };
    let token = match resolve_bearer_token() {
        Ok(token) => token,
        Err(err) => {
            eprintln!("Erreur : {err}");
            return 1;
        }
    };
    let minted = match mint_pairing(&api_base, &token).await {
        Ok(value) => value,
        Err(err) => {
            eprintln!("Erreur : {err}");
            return 1;
        }
    };
    let magic_url = build_magic_url(&api_base, &minted, true);
    let ttl_note = if minted.ttl_secs > 0 {
        format!("expire dans {} s, usage unique", minted.ttl_secs)
    } else {
        "usage unique".to_string()
    };
    println!("Appairage mobile / PWA Tacet ({ttl_note})");
    if !options.no_qr {
        match render_terminal_qr(&magic_url) {
            Ok(qr) => {
                println!();
                println!("{qr}");
            }
            Err(err) => {
                eprintln!("Avertissement : {err}");
            }
        }
    }
    println!();
    println!("Lien de connexion : {magic_url}");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_origin_accepts_clean_http_and_https() {
        assert_eq!(
            normalize_origin("http://127.0.0.1:7878/").unwrap(),
            "http://127.0.0.1:7878"
        );
        assert_eq!(
            normalize_origin("HTTPS://tacet.example.com").unwrap(),
            "https://tacet.example.com"
        );
    }

    #[test]
    fn normalize_origin_refuses_paths_queries_and_credentials() {
        assert!(normalize_origin("http://127.0.0.1:7878/v1/health").is_err());
        assert!(normalize_origin("http://127.0.0.1:7878?token=leak").is_err());
        assert!(normalize_origin("http://user:pass@127.0.0.1:7878").is_err());
        assert!(normalize_origin("ftp://127.0.0.1:7878").is_err());
    }

    #[test]
    fn loopback_origin_detection_is_strict() {
        assert!(is_loopback_origin("http://127.0.0.1:7878"));
        assert!(is_loopback_origin("http://localhost:7878"));
        assert!(is_loopback_origin("http://[::1]:7878"));
        assert!(!is_loopback_origin("https://tacet.example.com"));
        assert!(!is_loopback_origin("http://127.0.0.1.evil.example:7878"));
        assert!(!is_loopback_origin("http://localhost.evil.example"));
    }

    #[test]
    fn parse_open_and_pair_args_handle_flags() {
        let open = parse_open_args(&[
            "--url".into(),
            "http://127.0.0.1:9000".into(),
            "--no-open".into(),
            "--public".into(),
        ])
        .unwrap();
        assert_eq!(open.api_url.as_deref(), Some("http://127.0.0.1:9000"));
        assert!(open.no_open);
        assert!(open.use_public);

        let pair =
            parse_pair_args(&["--url=http://127.0.0.1:9001".into(), "--no-qr".into()]).unwrap();
        assert_eq!(pair.api_url.as_deref(), Some("http://127.0.0.1:9001"));
        assert!(pair.no_qr);

        assert!(parse_open_args(&["--bogus".into()]).is_err());
        assert!(parse_pair_args(&["--url".into()]).is_err());
    }

    #[test]
    fn build_magic_url_prefers_public_url_when_requested() {
        let minted = MintPairingResponse {
            code: "abc123".into(),
            ttl_secs: 600,
            magic_path: Some("/v1/auth/magic?code=abc123".into()),
            magic_url: Some("https://tacet.example.com/v1/auth/magic?code=abc123".into()),
            public_url: Some("https://tacet.example.com".into()),
        };
        assert_eq!(
            build_magic_url("http://127.0.0.1:7878", &minted, false),
            "http://127.0.0.1:7878/v1/auth/magic?code=abc123"
        );
        assert_eq!(
            build_magic_url("http://127.0.0.1:7878", &minted, true),
            "https://tacet.example.com/v1/auth/magic?code=abc123"
        );
    }

    #[test]
    fn terminal_qr_renders_non_empty_grid() {
        let qr =
            render_terminal_qr("https://tacet.example.com/v1/auth/magic?code=deadbeef").unwrap();
        assert!(!qr.is_empty());
        assert!(qr.lines().count() > 10);
    }

    #[test]
    fn resolve_api_base_refuses_unconfigured_remote_host() {
        let err = resolve_api_base(Some("https://evil.example")).unwrap_err();
        assert!(err.contains("refus"));
    }
}
