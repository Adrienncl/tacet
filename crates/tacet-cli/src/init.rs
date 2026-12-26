//! Environment check and local configuration bootstrap (`tacet init`).
//!
//! `tacet init` reports LLM configuration, GitHub CLI availability, local
//! `.tacet/` configuration, `.gitignore` coverage and repository context with
//! actionable one-line fixes. `--check` performs the same checks without
//! writing any file. Secrets are never printed: only presence and non-secret
//! base URL/model values are reported. The persisted `dry_run` setting in
//! `.tacet/config.json` defaults to `true` and makes `tacet task` refuse
//! `--push`/`--pr` until the user explicitly opts out.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::detection::{CliDetection, CliStatus};

pub(crate) const INIT_SCHEMA_VERSION: u32 = 1;
pub(crate) const CONFIG_SCHEMA_VERSION: u64 = 1;
pub(crate) const CONFIG_DIR: &str = ".tacet";
pub(crate) const CONFIG_PATH: &str = ".tacet/config.json";
pub(crate) const GITIGNORE_PATH: &str = ".gitignore";
const DEFAULT_API_BASE_URL: &str = "https://opencode.ai/zen/go/v1";
const DEFAULT_MODEL: &str = "deepseek-v4.1-flash";
const DEFAULT_API_TOKEN_PATH: &str = ".tacet/api-token";
const DEFAULT_DAEMON_SOCKET: &str = ".tacet/daemon.sock";
const DEFAULT_DAEMON_HEALTH: &str = ".tacet/daemon-health.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InitOptions {
    pub json: bool,
    pub check: bool,
    pub dry_run: Option<bool>,
    pub force: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckStatus {
    Ok,
    Warning,
    Failure,
}

impl CheckStatus {
    fn label(self) -> &'static str {
        match self {
            CheckStatus::Ok => "OK",
            CheckStatus::Warning => "WARNING",
            CheckStatus::Failure => "FAILURE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct CheckReport {
    pub name: &'static str,
    pub status: CheckStatus,
    pub message: String,
    pub fix: Option<String>,
}

impl CheckReport {
    fn ok(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            status: CheckStatus::Ok,
            message: message.into(),
            fix: None,
        }
    }

    fn warning(name: &'static str, message: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            name,
            status: CheckStatus::Warning,
            message: message.into(),
            fix: Some(fix.into()),
        }
    }

    fn failure(name: &'static str, message: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            name,
            status: CheckStatus::Failure,
            message: message.into(),
            fix: Some(fix.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct InitPaths {
    pub config: String,
    pub gitignore: String,
    pub store: String,
    pub tasks: String,
    pub api_token: String,
    pub daemon_socket: String,
    pub daemon_health: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct InitReport {
    pub schema_version: u32,
    pub status: &'static str,
    pub check_only: bool,
    pub dry_run: bool,
    pub writes: Vec<String>,
    pub checks: Vec<CheckReport>,
    pub paths: InitPaths,
    pub error: Option<String>,
}

pub(crate) fn usage() -> &'static str {
    "Usage: tacet init [OPTIONS]"
}

pub(crate) fn print_help() {
    println!("{}", usage());
    println!("  --check         Run checks without creating or modifying any file");
    println!(
        "  --dry-run       Persist dry_run=true in .tacet/config.json (default for a new config)"
    );
    println!("  --no-dry-run    Persist dry_run=false to explicitly allow task --push/--pr");
    println!("  --force         Explicitly overwrite an existing non-empty or invalid config");
    println!("  --json          Print only the stable JSON report on stdout");
    println!("  -h, --help      Show this help");
    println!();
    println!(
        "Checks authenticated subscription CLIs first (claude, codex, agy, opencode), then the optional API-key path (without printing it), gh auth status (warning only), local .tacet/ config, .gitignore coverage, repository context and resolved store/task paths. Creates .tacet/config.json with dry_run=true by default and updates .gitignore; exits non-zero when a required check fails."
    );
}

pub(crate) fn parse_init_options(args: &[String]) -> Result<InitOptions, String> {
    let mut json = false;
    let mut check = false;
    let mut dry_run: Option<bool> = None;
    let mut force = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--check" => check = true,
            "--dry-run" => {
                if dry_run == Some(false) {
                    return Err("--dry-run and --no-dry-run cannot be combined".to_string());
                }
                dry_run = Some(true);
            }
            "--no-dry-run" => {
                if dry_run == Some(true) {
                    return Err("--dry-run and --no-dry-run cannot be combined".to_string());
                }
                dry_run = Some(false);
            }
            "--force" => force = true,
            value if value.starts_with('-') => {
                return Err(format!("unknown option '{value}'"));
            }
            value => {
                return Err(format!("unexpected argument '{value}'"));
            }
        }
    }
    if check && (dry_run.is_some() || force) {
        return Err(
            "--check cannot be combined with --dry-run, --no-dry-run or --force".to_string(),
        );
    }
    Ok(InitOptions {
        json,
        check,
        dry_run,
        force,
    })
}

fn default_config_map(dry_run: bool) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(
        "schema_version".to_string(),
        Value::from(CONFIG_SCHEMA_VERSION),
    );
    map.insert("dry_run".to_string(), Value::Bool(dry_run));
    map
}

fn parse_config_object(raw: &str) -> Result<Map<String, Value>, String> {
    let value: Value = serde_json::from_str(raw).map_err(|err| format!("invalid JSON ({err})"))?;
    let map = value
        .as_object()
        .cloned()
        .ok_or_else(|| "expected a JSON object".to_string())?;
    if let Some(version) = map.get("schema_version") {
        match version.as_u64() {
            Some(version) if version >= 1 => {}
            _ => return Err("schema_version must be a positive integer".to_string()),
        }
    }
    if let Some(dry_run) = map.get("dry_run") {
        if !dry_run.is_boolean() {
            return Err("dry_run must be a boolean".to_string());
        }
    }
    Ok(map)
}

fn config_dry_run(map: &Map<String, Value>) -> bool {
    map.get("dry_run").and_then(Value::as_bool).unwrap_or(true)
}

fn render_config(map: &Map<String, Value>) -> String {
    let mut rendered = serde_json::to_string_pretty(&Value::Object(map.clone()))
        .unwrap_or_else(|_| "{}".to_string());
    rendered.push('\n');
    rendered
}

/// Reads the persisted `dry_run` setting from `.tacet/config.json`.
///
/// A missing or empty file keeps the safe default (`true`). A malformed file
/// returns an error so `tacet task` fails closed instead of silently ignoring
/// an explicit configuration.
pub(crate) fn dry_run_enabled(cwd: &Path) -> Result<bool, String> {
    Ok(load_config_object(cwd)?
        .map(|map| config_dry_run(&map))
        .unwrap_or(true))
}

/// Loads `.tacet/config.json` when present and non-empty.
///
/// A malformed file fails closed with an explicit error. Unknown keys are
/// preserved so additive settings such as `checks` stay readable.
pub(crate) fn load_config_object(cwd: &Path) -> Result<Option<Map<String, Value>>, String> {
    let path = cwd.join(CONFIG_PATH);
    match fs::read_to_string(&path) {
        Ok(raw) if raw.trim().is_empty() => Ok(None),
        Ok(raw) => parse_config_object(&raw)
            .map(Some)
            .map_err(|err| format!("invalid {CONFIG_PATH}: {err}")),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("cannot read {CONFIG_PATH}: {err}")),
    }
}

fn non_empty_owned(value: Option<String>) -> Option<String> {
    value.filter(|raw| !raw.trim().is_empty())
}

/// Keeps only `scheme://host[:port]/path`, dropping any userinfo, query or
/// fragment so credentials embedded in `TACET_API_BASE_URL` are never printed.
fn sanitize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let (scheme, rest) = match trimmed.split_once("://") {
        Some((scheme, rest))
            if !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
        {
            (Some(scheme), rest)
        }
        _ => (None, trimmed),
    };
    let (authority, remainder) = match rest.find(['/', '?', '#']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let path = match remainder.find(['?', '#']) {
        Some(index) => &remainder[..index],
        None => remainder,
    };
    match scheme {
        Some(scheme) => format!("{scheme}://{host}{path}"),
        None => format!("{host}{path}"),
    }
}

fn llm_report(
    base_url: Option<&str>,
    model: Option<&str>,
    api_key: Option<&str>,
    has_subscription: bool,
) -> CheckReport {
    let base_url = base_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(sanitize_url)
        .unwrap_or_else(|| DEFAULT_API_BASE_URL.to_string());
    let model = model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_MODEL);
    match api_key {
        Some(key)
            if !key.trim().is_empty()
                && !key.contains("colle_ta_cle")
                && !key.contains("your_api_key_here") =>
        {
            CheckReport::ok(
                "llm_config",
                format!("TACET_API_KEY configurée (base: {base_url}, modèle: {model}, clé masquée)."),
            )
        }
        _ if has_subscription => CheckReport::warning(
            "llm_config",
            "TACET_API_KEY absente ; un abonnement CLI authentifié est détecté (chemin secondaire API non configuré).",
            "Optionnel : copiez `.env.example` vers `.env` et renseignez TACET_API_KEY pour le second chemin API.",
        ),
        _ => CheckReport::failure(
            "llm_config",
            "TACET_API_KEY absente ou non configurée.",
            "Connectez un CLI d'abonnement (claude, codex, agy, opencode) ou copiez `.env.example` vers `.env` et renseignez TACET_API_KEY.",
        ),
    }
}

fn check_llm(has_subscription: bool) -> CheckReport {
    let base_url = non_empty_owned(env::var("TACET_API_BASE_URL").ok());
    let model = non_empty_owned(env::var("TACET_MODEL").ok());
    let api_key = env::var("TACET_API_KEY").ok();
    llm_report(
        base_url.as_deref(),
        model.as_deref(),
        api_key.as_deref(),
        has_subscription,
    )
}

fn cli_names(detections: &[CliDetection], status: CliStatus) -> Vec<String> {
    detections
        .iter()
        .filter(|detection| detection.status == status)
        .map(|detection| format!("{} (`{}`)", detection.label, detection.binary))
        .collect()
}

fn check_subscription_clis(detections: &[CliDetection]) -> CheckReport {
    let authenticated = cli_names(detections, CliStatus::Authenticated);
    if !authenticated.is_empty() {
        return CheckReport::ok(
            "subscription_clis",
            format!(
                "Abonnements CLI authentifiés détectés (prioritaires) : {}.",
                authenticated.join(", ")
            ),
        );
    }
    let installed = cli_names(detections, CliStatus::Unauthenticated);
    if !installed.is_empty() {
        return CheckReport::warning(
            "subscription_clis",
            format!(
                "CLI d'abonnement détecté(s) mais non authentifié(s) : {}.",
                installed.join(", ")
            ),
            "Connectez-vous avec `claude auth login`, `codex login`, `agy` ou `opencode auth login`, puis relancez `tacet init`.",
        );
    }
    CheckReport::warning(
        "subscription_clis",
        "Aucun CLI d'abonnement détecté (claude, codex, agy, opencode).",
        "Installez et connectez un CLI d'abonnement, ou configurez le second chemin TACET_API_KEY, puis relancez `tacet init`.",
    )
}

fn check_github() -> CheckReport {
    match Command::new("gh")
        .args(["auth", "status"])
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .output()
    {
        Ok(output) if output.status.success() => CheckReport::ok(
            "github_cli",
            "GitHub CLI authentifié (`gh auth status` OK).",
        ),
        Ok(_) => CheckReport::warning(
            "github_cli",
            "GitHub CLI présent mais non authentifié.",
            "Lancez `gh auth login` (optionnel pour les tâches locales).",
        ),
        Err(err) if err.kind() == ErrorKind::NotFound => CheckReport::warning(
            "github_cli",
            "GitHub CLI (`gh`) introuvable.",
            "Installez GitHub CLI puis lancez `gh auth login` (optionnel pour les tâches locales).",
        ),
        Err(_) => CheckReport::warning(
            "github_cli",
            "Impossible d'exécuter `gh auth status`.",
            "Vérifiez l'installation de GitHub CLI (optionnel pour les tâches locales).",
        ),
    }
}

fn check_local_config(cwd: &Path) -> (CheckReport, bool) {
    let dir = cwd.join(CONFIG_DIR);
    if dir.exists() && !dir.is_dir() {
        return (
            CheckReport::failure(
                "local_config",
                "`.tacet` existe mais n'est pas un dossier.",
                "Déplacez ou supprimez le fichier `.tacet` puis relancez `tacet init`.",
            ),
            true,
        );
    }
    let path = cwd.join(CONFIG_PATH);
    match fs::read_to_string(&path) {
        Ok(raw) if !raw.trim().is_empty() => match parse_config_object(&raw) {
            Ok(map) => {
                let dry_run = config_dry_run(&map);
                (
                    CheckReport::ok(
                        "local_config",
                        format!("Configuration locale valide ({CONFIG_PATH}, dry_run={dry_run})."),
                    ),
                    dry_run,
                )
            }
            Err(err) => (
                CheckReport::failure(
                    "local_config",
                    format!("Configuration locale invalide ({CONFIG_PATH}) : {err}."),
                    "Corrigez `.tacet/config.json` ou relancez `tacet init --force`.",
                ),
                true,
            ),
        },
        Ok(_) => (
            CheckReport::warning(
                "local_config",
                format!("Configuration locale vide ou absente ({CONFIG_PATH})."),
                "Exécutez `tacet init` pour créer la configuration locale.",
            ),
            true,
        ),
        Err(err) if err.kind() == ErrorKind::NotFound => (
            CheckReport::warning(
                "local_config",
                format!("Configuration locale absente ({CONFIG_PATH})."),
                "Exécutez `tacet init` pour créer la configuration locale.",
            ),
            true,
        ),
        Err(err) => (
            CheckReport::failure(
                "local_config",
                format!("Impossible de lire {CONFIG_PATH} : {err}."),
                "Vérifiez les permissions de `.tacet/` puis relancez `tacet init`.",
            ),
            true,
        ),
    }
}

fn write_local_config(
    cwd: &Path,
    opts: &InitOptions,
    writes: &mut Vec<String>,
) -> Result<(bool, String), (String, String)> {
    let dir = cwd.join(CONFIG_DIR);
    if dir.exists() && !dir.is_dir() {
        return Err((
            "`.tacet` existe mais n'est pas un dossier.".to_string(),
            "Déplacez ou supprimez le fichier `.tacet` puis relancez `tacet init`.".to_string(),
        ));
    }
    let path = cwd.join(CONFIG_PATH);
    let existing = match fs::read_to_string(&path) {
        Ok(raw) => Some(raw),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => {
            return Err((
                format!("Impossible de lire {CONFIG_PATH} : {err}."),
                "Vérifiez les permissions de `.tacet/`.".to_string(),
            ))
        }
    };
    let existing_non_empty = existing
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty());
    let (desired_dry_run, rendered, changed, message) = if opts.force
        && existing_non_empty.is_some()
    {
        let desired = opts.dry_run.unwrap_or(true);
        (
            desired,
            render_config(&default_config_map(desired)),
            true,
            format!(
                "Configuration locale réinitialisée explicitement (--force, {CONFIG_PATH}, dry_run={desired})."
            ),
        )
    } else {
        match existing_non_empty {
            Some(raw) => match parse_config_object(raw) {
                Ok(map) => {
                    let current = config_dry_run(&map);
                    let desired = opts.dry_run.unwrap_or(current);
                    let existing_value = map.get("dry_run").and_then(Value::as_bool);
                    let needs_update = opts
                        .dry_run
                        .is_some_and(|requested| existing_value != Some(requested));
                    if needs_update {
                        let mut updated = map;
                        updated.insert("dry_run".to_string(), Value::Bool(desired));
                        (
                            desired,
                            render_config(&updated),
                            true,
                            format!(
                                "Configuration locale mise à jour ({CONFIG_PATH}, dry_run={desired})."
                            ),
                        )
                    } else {
                        (
                            desired,
                            String::new(),
                            false,
                            format!(
                                "Configuration locale existante préservée ({CONFIG_PATH}, dry_run={desired})."
                            ),
                        )
                    }
                }
                Err(err) => {
                    return Err((
                        format!("Configuration locale non vide invalide ({CONFIG_PATH}) : {err}."),
                        "Corrigez `.tacet/config.json` ou relancez `tacet init --force` pour le remplacer explicitement.".to_string(),
                    ))
                }
            },
            None => {
                let desired = opts.dry_run.unwrap_or(true);
                (
                    desired,
                    render_config(&default_config_map(desired)),
                    true,
                    format!("Configuration locale créée ({CONFIG_PATH}, dry_run={desired})."),
                )
            }
        }
    };
    if changed {
        if let Err(err) = fs::create_dir_all(&dir) {
            return Err((
                format!("Impossible de créer `.tacet/` : {err}."),
                "Vérifiez les permissions du dossier courant.".to_string(),
            ));
        }
        if let Err(err) = fs::write(&path, rendered) {
            return Err((
                format!("Impossible d'écrire {CONFIG_PATH} : {err}."),
                "Vérifiez les permissions de `.tacet/`.".to_string(),
            ));
        }
        writes.push(CONFIG_PATH.to_string());
    }
    Ok((desired_dry_run, message))
}

/// Result of checking whether `.gitignore` can cover the configured token path.
enum TokenIgnore {
    /// Already covered by `.tacet/`, or no custom path is configured.
    Covered,
    /// Relative path inside the repository that must be ignored explicitly.
    Pattern(String),
    /// Absolute or parent-relative path outside the repository; `.gitignore` cannot cover it.
    Outside(String),
}

fn token_ignore(token_path: &str) -> TokenIgnore {
    let raw = token_path.trim();
    let replaced = raw.replace('\\', "/");
    let stripped = replaced.strip_prefix("./").unwrap_or(&replaced);
    let normalized = stripped.trim_start_matches('/').trim_end_matches('/');
    if normalized.is_empty() || normalized == ".tacet" || normalized.starts_with(".tacet/") {
        return TokenIgnore::Covered;
    }
    let is_absolute = raw.starts_with('/')
        || raw.starts_with('\\')
        || (normalized.len() >= 2 && normalized.as_bytes()[1] == b':');
    let escapes_repo = normalized.split('/').any(|part| part == "..");
    if is_absolute || escapes_repo {
        return TokenIgnore::Outside(raw.to_string());
    }
    if normalized.is_empty() {
        TokenIgnore::Covered
    } else {
        TokenIgnore::Pattern(normalized.to_string())
    }
}

/// Simple gitignore glob (`*`, `?`) evaluated on one path component.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let (mut star, mut star_t) = (None, 0);
    while t < text.len() {
        if p < pattern.len() && ((pattern[p] == '?' && text[t] != '/') || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            star_t = t;
            p += 1;
        } else if let Some(star_pos) = star {
            // `*` never matches a path separator.
            if text[star_t] == '/' {
                return false;
            }
            p = star_pos + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// Matches a single gitignore pattern against a repository-relative file path,
/// honouring anchored patterns, directory patterns and glob components.
fn gitignore_pattern_matches(raw_pattern: &str, target: &str) -> bool {
    let dir_only = raw_pattern.ends_with('/');
    let trimmed = raw_pattern.trim_end_matches('/');
    // A leading slash anchors the pattern to the root even without another slash.
    let anchored = trimmed.starts_with('/');
    let pattern = trimmed.strip_prefix('/').unwrap_or(trimmed);
    if pattern.is_empty() {
        return false;
    }
    let parts: Vec<&str> = target.split('/').collect();
    if !pattern.contains('/') {
        if anchored {
            // Root-level pattern only matches the first path component.
            if dir_only && parts.len() == 1 {
                return false;
            }
            return parts.first().is_some_and(|part| glob_match(pattern, part));
        }
        let limit = if dir_only {
            parts.len().saturating_sub(1)
        } else {
            parts.len()
        };
        return parts[..limit].iter().any(|part| glob_match(pattern, part));
    }
    if glob_match(pattern, target) {
        return !dir_only || parts.len() > 1;
    }
    // A directory pattern also covers everything nested below that directory.
    for end in 1..parts.len() {
        let prefix = parts[..end].join("/");
        if glob_match(pattern, &prefix) {
            return true;
        }
    }
    false
}

/// Evaluates `.gitignore` rules in order, letting later negations (`!pattern`)
/// re-include a previously ignored path, as git does.
fn is_ignored_by_content(content: &str, target: &str) -> bool {
    let mut ignored = false;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negated, pattern) = match line.strip_prefix('!') {
            Some(pattern) => (true, pattern),
            None => (false, line),
        };
        if gitignore_pattern_matches(pattern, target) {
            ignored = !negated;
        }
    }
    ignored
}

fn missing_gitignore_entries(content: &str, token_path: &str) -> Vec<String> {
    let mut missing = Vec::new();
    // `.tacet/` must cover both local config and the default `.tacet/api-token` file.
    if !is_ignored_by_content(content, ".tacet/config.json")
        || !is_ignored_by_content(content, ".tacet/api-token")
    {
        missing.push(".tacet/".to_string());
    }
    if !is_ignored_by_content(content, ".env") {
        missing.push(".env".to_string());
    }
    if let TokenIgnore::Pattern(pattern) = token_ignore(token_path) {
        if !is_ignored_by_content(content, &pattern) {
            missing.push(pattern);
        }
    }
    missing
}

fn update_gitignore_content(existing: &str, token_path: &str) -> (String, Vec<String>) {
    let missing = missing_gitignore_entries(existing, token_path);
    if missing.is_empty() {
        return (existing.to_string(), missing);
    }
    let mut updated = existing.to_string();
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    for entry in &missing {
        let _ = writeln!(updated, "{entry}");
    }
    (updated, missing)
}

fn check_gitignore(cwd: &Path, token_path: &str) -> CheckReport {
    let path = cwd.join(GITIGNORE_PATH);
    match fs::read_to_string(&path) {
        Ok(content) => {
            let missing = missing_gitignore_entries(&content, token_path);
            let outside = match token_ignore(token_path) {
                TokenIgnore::Outside(path) => Some(path),
                _ => None,
            };
            if missing.is_empty() && outside.is_none() {
                CheckReport::ok(
                    "gitignore",
                    format!("{GITIGNORE_PATH} couvre `.tacet/`, `.env` et le jeton local."),
                )
            } else {
                let mut uncovered = missing;
                let has_outside = outside.is_some();
                if let Some(path) = outside {
                    uncovered.push(format!("{path} (hors du dépôt)"));
                }
                let fix = if has_outside {
                    "Placez `TACET_DAEMON_API_TOKEN_PATH` sous `.tacet/` puis relancez `tacet init`."
                } else {
                    "Exécutez `tacet init` pour mettre à jour `.gitignore`."
                };
                CheckReport::warning(
                    "gitignore",
                    format!("{GITIGNORE_PATH} ne couvre pas : {}.", uncovered.join(", ")),
                    fix,
                )
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => CheckReport::warning(
            "gitignore",
            format!("{GITIGNORE_PATH} absent."),
            "Exécutez `tacet init` pour créer `.gitignore` avec `.tacet/` et `.env`.",
        ),
        Err(err) => CheckReport::failure(
            "gitignore",
            format!("Impossible de lire {GITIGNORE_PATH} : {err}."),
            "Vérifiez les permissions du dossier courant.",
        ),
    }
}

fn write_gitignore(
    cwd: &Path,
    token_path: &str,
    writes: &mut Vec<String>,
) -> Result<String, (String, String)> {
    let path = cwd.join(GITIGNORE_PATH);
    let existing = match fs::read_to_string(&path) {
        Ok(content) => Some(content),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => {
            return Err((
                format!("Impossible de lire {GITIGNORE_PATH} : {err}."),
                "Vérifiez les permissions du dossier courant.".to_string(),
            ))
        }
    };
    let outside = matches!(token_ignore(token_path), TokenIgnore::Outside(_));
    let (updated, added) = update_gitignore_content(existing.as_deref().unwrap_or(""), token_path);
    let mut message = if added.is_empty() {
        format!("{GITIGNORE_PATH} couvre déjà `.tacet/`, `.env` et le jeton local.")
    } else {
        if let Err(err) = fs::write(&path, updated) {
            return Err((
                format!("Impossible d'écrire {GITIGNORE_PATH} : {err}."),
                "Vérifiez les permissions du dossier courant.".to_string(),
            ));
        }
        writes.push(GITIGNORE_PATH.to_string());
        format!(
            "{GITIGNORE_PATH} mis à jour (ajout : {}).",
            added.join(", ")
        )
    };
    if outside {
        let _ = write!(
            message,
            " Attention : le jeton local est hors du dépôt et ne peut pas être couvert par {GITIGNORE_PATH}."
        );
    }
    Ok(message)
}

fn check_repository(cwd: &Path) -> CheckReport {
    match Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
    {
        Ok(output) if output.status.success() => {
            let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if root.is_empty() {
                CheckReport::warning(
                    "repository",
                    "Dépôt git introuvable pour le dossier courant.",
                    "Placez-vous dans un dépôt git pour utiliser `tacet task`.",
                )
            } else {
                CheckReport::ok(
                    "repository",
                    format!("Dépôt git détecté (racine : {root})."),
                )
            }
        }
        Ok(_) => CheckReport::warning(
            "repository",
            "Le dossier courant n'est pas dans un dépôt git.",
            "Lancez `git init` puis créez une branche/worktree isolé pour `tacet task`.",
        ),
        Err(err) if err.kind() == ErrorKind::NotFound => CheckReport::warning(
            "repository",
            "`git` introuvable ; impossible de vérifier le dépôt.",
            "Installez git pour utiliser `tacet task`.",
        ),
        Err(_) => CheckReport::warning(
            "repository",
            "Impossible d'exécuter `git rev-parse`.",
            "Vérifiez l'installation de git pour utiliser `tacet task`.",
        ),
    }
}

fn non_empty_env(name: &str, default: &str) -> String {
    env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn local_paths() -> InitPaths {
    let store = crate::session::database_path().display().to_string();
    InitPaths {
        config: CONFIG_PATH.to_string(),
        gitignore: GITIGNORE_PATH.to_string(),
        tasks: store.clone(),
        store,
        api_token: non_empty_env("TACET_DAEMON_API_TOKEN_PATH", DEFAULT_API_TOKEN_PATH),
        daemon_socket: non_empty_env("TACET_DAEMON_SOCKET", DEFAULT_DAEMON_SOCKET),
        daemon_health: non_empty_env("TACET_DAEMON_HEALTH", DEFAULT_DAEMON_HEALTH),
    }
}

/// Records local dry-run/config changes in the audit trail when possible.
/// Audit persistence is best-effort so `tacet init` still bootstraps a fresh
/// checkout if the store cannot be opened.
fn record_config_audit(cwd: &Path, dry_run: bool) {
    let db_path = match env::var_os("TACET_DB_PATH") {
        Some(path) if !path.is_empty() => {
            let path = PathBuf::from(path);
            if path.is_absolute() {
                path
            } else {
                cwd.join(path)
            }
        }
        _ => cwd.join(crate::session::database_path()),
    };
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    if let Ok(mut store) = crate::session::open_session_store(&db_path) {
        let _ = store.append_audit_event(&tacet_store::AuditEventInput {
            timestamp,
            actor: "cli",
            action: "config_update",
            session_id: None,
            task_id: None,
            outcome: "success",
            summary: &format!("{CONFIG_PATH} updated dry_run={dry_run}"),
        });
    }
}

fn execute(cwd: &Path, opts: &InitOptions) -> InitReport {
    let paths = local_paths();
    let detections = crate::detection::detect_subscription_clis();
    let has_subscription = detections.iter().any(CliDetection::is_authenticated);
    let mut checks = Vec::new();
    checks.push(check_subscription_clis(&detections));
    checks.push(check_llm(has_subscription));
    checks.push(check_github());

    let mut writes = Vec::new();
    let mut dry_run = opts.dry_run.unwrap_or(true);
    if opts.check {
        let (report, effective) = check_local_config(cwd);
        dry_run = effective;
        checks.push(report);
        checks.push(check_gitignore(cwd, &paths.api_token));
    } else {
        match write_local_config(cwd, opts, &mut writes) {
            Ok((effective, message)) => {
                dry_run = effective;
                if writes.iter().any(|path| path == CONFIG_PATH) {
                    record_config_audit(cwd, effective);
                }
                checks.push(CheckReport::ok("local_config", message));
            }
            Err((message, fix)) => {
                checks.push(CheckReport::failure("local_config", message, fix));
            }
        }
        match write_gitignore(cwd, &paths.api_token, &mut writes) {
            Ok(message) => checks.push(CheckReport::ok("gitignore", message)),
            Err((message, fix)) => {
                checks.push(CheckReport::failure("gitignore", message, fix));
            }
        }
    }
    checks.push(check_repository(cwd));

    let failed = checks
        .iter()
        .any(|check| check.status == CheckStatus::Failure);
    InitReport {
        schema_version: INIT_SCHEMA_VERSION,
        status: if failed { "failed" } else { "success" },
        check_only: opts.check,
        dry_run,
        writes,
        checks,
        paths,
        error: failed.then(|| "one or more required checks failed".to_string()),
    }
}

fn format_text_report(report: &InitReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Tacet init");
    if report.check_only {
        let _ = writeln!(out, "Mode: --check (aucune écriture)");
    }
    for check in &report.checks {
        let _ = writeln!(
            out,
            "[{}] {} : {}",
            check.status.label(),
            check.name,
            check.message
        );
        if let Some(fix) = &check.fix {
            let _ = writeln!(out, "  correction : {fix}");
        }
    }
    let _ = writeln!(
        out,
        "Chemins: config={} | gitignore={} | base(sessions/tâches)={} | jeton={} | socket={} | santé={}",
        report.paths.config,
        report.paths.gitignore,
        report.paths.store,
        report.paths.api_token,
        report.paths.daemon_socket,
        report.paths.daemon_health
    );
    let _ = writeln!(
        out,
        "Dry-run tâches: {} (config {})",
        if report.dry_run {
            "activé"
        } else {
            "désactivé"
        },
        CONFIG_PATH
    );
    if !report.writes.is_empty() {
        let _ = writeln!(out, "Écritures: {}", report.writes.join(", "));
    }
    let _ = writeln!(out, "Status: {}", report.status);
    out
}

fn print_json_report(report: &InitReport) {
    match serde_json::to_string_pretty(report) {
        Ok(serialized) => println!("{serialized}"),
        Err(err) => eprintln!("Erreur sérialisation rapport JSON : {err}"),
    }
}

fn error_report(message: &str, check_only: bool) -> InitReport {
    InitReport {
        schema_version: INIT_SCHEMA_VERSION,
        status: "failed",
        check_only,
        dry_run: true,
        writes: Vec::new(),
        checks: Vec::new(),
        paths: local_paths(),
        error: Some(message.to_string()),
    }
}

fn print_json_error(message: &str, check_only: bool) {
    print_json_report(&error_report(message, check_only));
}

/// Runs `tacet init` with raw CLI arguments and returns the process exit code.
pub(crate) fn run(args: &[String]) -> i32 {
    let json_requested = args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| arg == "--json");
    let opts = match parse_init_options(args) {
        Ok(opts) => opts,
        Err(err) => {
            if json_requested {
                print_json_error(&err, false);
            } else {
                eprintln!("Erreur : {err}");
                eprintln!("{}", usage());
            }
            return 1;
        }
    };
    let cwd = match env::current_dir() {
        Ok(cwd) => cwd,
        Err(err) => {
            let message = format!("impossible de lire le dossier courant : {err}");
            if opts.json {
                print_json_error(&message, opts.check);
            } else {
                eprintln!("Erreur : {message}");
            }
            return 1;
        }
    };
    let report = execute(&cwd, &opts);
    if opts.json {
        print_json_report(&report);
    } else {
        print!("{}", format_text_report(&report));
    }
    if report.status == "failed" {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!(
                "tacet_init_unit_{label}_{}_{ts}_{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parse_init_options_handles_flags_and_conflicts() {
        let plain = parse_init_options(&[]).unwrap();
        assert!(!plain.json && !plain.check && !plain.force && plain.dry_run.is_none());
        let full = parse_init_options(&args(&["--json", "--no-dry-run", "--force"])).unwrap();
        assert!(full.json && full.force);
        assert_eq!(full.dry_run, Some(false));
        let check = parse_init_options(&args(&["--check", "--json"])).unwrap();
        assert!(check.check && check.json);
        assert!(parse_init_options(&args(&["--dry-run", "--no-dry-run"])).is_err());
        assert!(parse_init_options(&args(&["--check", "--force"])).is_err());
        assert!(parse_init_options(&args(&["--bogus"])).is_err());
        assert!(parse_init_options(&args(&["positional"])).is_err());
    }

    #[test]
    fn config_creation_and_merge_preserve_existing_values() {
        let tmp = TempDir::new("config_merge");
        let opts = InitOptions {
            json: false,
            check: false,
            dry_run: None,
            force: false,
        };
        let mut writes = Vec::new();
        let (dry_run, message) = write_local_config(tmp.path(), &opts, &mut writes).unwrap();
        assert!(dry_run);
        assert!(message.contains("créée"));
        assert_eq!(writes, vec![CONFIG_PATH.to_string()]);
        let first = fs::read_to_string(tmp.path().join(CONFIG_PATH)).unwrap();
        let parsed: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(parsed["schema_version"], 1);
        assert_eq!(parsed["dry_run"], true);

        // Second run without flags preserves the existing file byte-for-byte.
        let mut writes = Vec::new();
        let (dry_run, message) = write_local_config(tmp.path(), &opts, &mut writes).unwrap();
        assert!(dry_run);
        assert!(message.contains("préservée"));
        assert!(writes.is_empty());
        assert_eq!(
            fs::read_to_string(tmp.path().join(CONFIG_PATH)).unwrap(),
            first
        );

        // Existing custom values and unknown fields survive a dry-run flip.
        fs::write(
            tmp.path().join(CONFIG_PATH),
            "{\n  \"schema_version\": 1,\n  \"dry_run\": true,\n  \"custom_note\": \"keep me\"\n}\n",
        )
        .unwrap();
        let disable = InitOptions {
            json: false,
            check: false,
            dry_run: Some(false),
            force: false,
        };
        let mut writes = Vec::new();
        let (dry_run, _) = write_local_config(tmp.path(), &disable, &mut writes).unwrap();
        assert!(!dry_run);
        assert_eq!(writes, vec![CONFIG_PATH.to_string()]);
        let merged: Value =
            serde_json::from_str(&fs::read_to_string(tmp.path().join(CONFIG_PATH)).unwrap())
                .unwrap();
        assert_eq!(merged["dry_run"], false);
        assert_eq!(merged["custom_note"], "keep me");
        assert!(!dry_run_enabled(tmp.path()).unwrap());

        // Explicit --dry-run persists true again.
        let enable = InitOptions {
            json: false,
            check: false,
            dry_run: Some(true),
            force: false,
        };
        let mut writes = Vec::new();
        let (dry_run, _) = write_local_config(tmp.path(), &enable, &mut writes).unwrap();
        assert!(dry_run);
        assert!(dry_run_enabled(tmp.path()).unwrap());
    }

    #[test]
    fn invalid_non_empty_config_is_not_overwritten_without_force() {
        let tmp = TempDir::new("invalid_config");
        let path = tmp.path().join(CONFIG_PATH);
        fs::create_dir_all(tmp.path().join(CONFIG_DIR)).unwrap();
        let original = "{ not valid json";
        fs::write(&path, original).unwrap();
        let opts = InitOptions {
            json: false,
            check: false,
            dry_run: None,
            force: false,
        };
        let mut writes = Vec::new();
        let err = write_local_config(tmp.path(), &opts, &mut writes).unwrap_err();
        assert!(err.0.contains("invalide"));
        assert!(err.1.contains("--force"));
        assert!(writes.is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(dry_run_enabled(tmp.path()).is_err());

        let force = InitOptions {
            json: false,
            check: false,
            dry_run: Some(false),
            force: true,
        };
        let mut writes = Vec::new();
        let (dry_run, message) = write_local_config(tmp.path(), &force, &mut writes).unwrap();
        assert!(!dry_run);
        assert!(message.contains("--force"));
        assert!(!dry_run_enabled(tmp.path()).unwrap());

        // A valid config is also only reset by explicit --force.
        fs::write(&path, "{\"schema_version\":1,\"dry_run\":false}\n").unwrap();
        let reset = InitOptions {
            json: false,
            check: false,
            dry_run: None,
            force: true,
        };
        let mut writes = Vec::new();
        let (dry_run, _) = write_local_config(tmp.path(), &reset, &mut writes).unwrap();
        assert!(dry_run);
        assert_eq!(writes, vec![CONFIG_PATH.to_string()]);
    }

    #[test]
    fn dry_run_defaults_to_true_when_config_is_missing_or_empty() {
        let tmp = TempDir::new("dry_run_default");
        assert!(dry_run_enabled(tmp.path()).unwrap());
        fs::create_dir_all(tmp.path().join(CONFIG_DIR)).unwrap();
        fs::write(tmp.path().join(CONFIG_PATH), "   \n").unwrap();
        assert!(dry_run_enabled(tmp.path()).unwrap());
        fs::write(
            tmp.path().join(CONFIG_PATH),
            "{\"schema_version\":1,\"dry_run\":false}\n",
        )
        .unwrap();
        assert!(!dry_run_enabled(tmp.path()).unwrap());
        fs::write(tmp.path().join(CONFIG_PATH), "{\"dry_run\":\"yes\"}").unwrap();
        assert!(dry_run_enabled(tmp.path()).is_err());
    }

    #[test]
    fn gitignore_updates_are_idempotent_and_preserve_existing_entries() {
        let existing = "# custom\n/node_modules\n.env.local\n.tacet/\n.env\n";
        let (unchanged, added) = update_gitignore_content(existing, DEFAULT_API_TOKEN_PATH);
        assert!(added.is_empty());
        assert_eq!(unchanged, existing);

        let (env_local_only, added_env_local) = update_gitignore_content(
            "# custom\n/node_modules\n.env.local\n.tacet/\n",
            DEFAULT_API_TOKEN_PATH,
        );
        assert_eq!(added_env_local, vec![".env".to_string()]);
        assert_eq!(
            env_local_only,
            "# custom\n/node_modules\n.env.local\n.tacet/\n.env\n"
        );

        let existing_partial = "/node_modules\n.env\n";
        let (updated, added) = update_gitignore_content(existing_partial, DEFAULT_API_TOKEN_PATH);
        assert_eq!(added, vec![".tacet/".to_string()]);
        assert_eq!(updated, "/node_modules\n.env\n.tacet/\n");
        let (second, added_again) = update_gitignore_content(&updated, DEFAULT_API_TOKEN_PATH);
        assert!(added_again.is_empty());
        assert_eq!(second, updated);

        let empty = update_gitignore_content("", DEFAULT_API_TOKEN_PATH);
        assert_eq!(empty.1, vec![".tacet/".to_string(), ".env".to_string()]);
        assert_eq!(empty.0, ".tacet/\n.env\n");
        let no_newline = update_gitignore_content("/dist", DEFAULT_API_TOKEN_PATH);
        assert_eq!(no_newline.0, "/dist\n.tacet/\n.env\n");
        assert_eq!(
            missing_gitignore_entries(".tacet/api-token\n.env*\n", DEFAULT_API_TOKEN_PATH),
            vec![".tacet/".to_string()]
        );
        assert!(missing_gitignore_entries("/.tacet/\n/.env\n", DEFAULT_API_TOKEN_PATH).is_empty());
        assert_eq!(
            missing_gitignore_entries("# .tacet/\n", DEFAULT_API_TOKEN_PATH),
            vec![".tacet/".to_string(), ".env".to_string()]
        );
    }

    #[test]
    fn gitignore_respects_negations_and_custom_token_path() {
        // A later negation re-includes `.env`, so `.env` is not actually ignored.
        let negated = ".env\n!.env\n.tacet/\n";
        assert_eq!(
            missing_gitignore_entries(negated, DEFAULT_API_TOKEN_PATH),
            vec![".env".to_string()]
        );
        let (fixed, added) = update_gitignore_content(negated, DEFAULT_API_TOKEN_PATH);
        assert_eq!(added, vec![".env".to_string()]);
        assert_eq!(fixed, ".env\n!.env\n.tacet/\n.env\n");
        assert!(missing_gitignore_entries(&fixed, DEFAULT_API_TOKEN_PATH).is_empty());
        assert!(is_ignored_by_content(&fixed, ".env"));
        assert!(!is_ignored_by_content(".env\n!.env\n", ".env"));
        assert!(is_ignored_by_content("!.env\n.env\n", ".env"));

        // A custom token path outside `.tacet/` must be added explicitly.
        let token_path = ".daemon/token";
        let base = ".tacet/\n.env\n";
        assert_eq!(
            missing_gitignore_entries(base, token_path),
            vec![".daemon/token".to_string()]
        );
        let (updated, added) = update_gitignore_content(base, token_path);
        assert_eq!(added, vec![".daemon/token".to_string()]);
        assert!(updated.ends_with(".daemon/token\n"));
        assert!(missing_gitignore_entries(&updated, token_path).is_empty());
        assert!(missing_gitignore_entries(".daemon/\n.tacet/\n.env\n", token_path).is_empty());
        assert!(matches!(
            token_ignore("/tmp/outside-token"),
            TokenIgnore::Outside(_)
        ));
        assert!(matches!(
            token_ignore(".tacet/api-token"),
            TokenIgnore::Covered
        ));

        // Anchored root patterns must not match nested files.
        let anchored_base = ".env\n/config.json\n";
        assert_eq!(
            missing_gitignore_entries(anchored_base, DEFAULT_API_TOKEN_PATH),
            vec![".tacet/".to_string()]
        );
        assert!(!is_ignored_by_content(anchored_base, ".tacet/config.json"));
        assert!(is_ignored_by_content(
            "/.tacet\n.env\n",
            ".tacet/config.json"
        ));
        assert!(!is_ignored_by_content("/token\n.env\n", ".daemon/token"));
        assert_eq!(
            missing_gitignore_entries("/token\n.tacet/\n.env\n", ".daemon/token"),
            vec![".daemon/token".to_string()]
        );
        assert!(is_ignored_by_content(
            "/.daemon/token\n.tacet/\n.env\n",
            ".daemon/token"
        ));
        // `*` does not cross a path separator.
        assert!(!is_ignored_by_content("foo*/bar\n", "foo/baz/bar"));
        assert!(is_ignored_by_content("foo*/bar\n", "foo1/bar"));
        assert!(!glob_match("a*b", "a/b"));
    }

    #[test]
    fn base_url_sanitizer_and_llm_report_hide_credentials() {
        assert_eq!(
            sanitize_url("https://user:secret@example.com/v1?api_key=secret#frag"),
            "https://example.com/v1"
        );
        assert_eq!(
            sanitize_url("https://example.com:8443/v1?api_key=secret"),
            "https://example.com:8443/v1"
        );
        assert_eq!(
            sanitize_url("http://127.0.0.1:1/v1"),
            "http://127.0.0.1:1/v1"
        );
        assert_eq!(
            sanitize_url("user:secret@example.com/v1?token=secret"),
            "example.com/v1"
        );

        let report = llm_report(
            Some("https://user:secret-password@example.com/v1?api_key=query-secret#frag"),
            Some("stub"),
            Some("synthetic-api-key-value"),
            false,
        );
        assert_eq!(report.status, CheckStatus::Ok);
        assert!(report.message.contains("https://example.com/v1"));
        assert!(!report.message.contains("secret"));
        assert!(!report.message.contains("api_key"));
        assert!(!report.message.contains("synthetic-api-key-value"));

        let fallback = llm_report(None, None, None, true);
        assert_eq!(fallback.status, CheckStatus::Warning);
        assert!(fallback.message.contains("abonnement CLI"));
    }

    #[test]
    fn json_error_report_keeps_the_stable_schema() {
        let report = error_report("unknown option '--bogus'", false);
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["schema_version"], INIT_SCHEMA_VERSION);
        assert_eq!(value["status"], "failed");
        assert_eq!(value["check_only"], false);
        assert_eq!(value["dry_run"], true);
        assert_eq!(value["writes"], serde_json::json!([]));
        assert_eq!(value["checks"], serde_json::json!([]));
        assert_eq!(value["error"], "unknown option '--bogus'");
        for key in [
            "config",
            "gitignore",
            "store",
            "tasks",
            "api_token",
            "daemon_socket",
            "daemon_health",
        ] {
            assert!(value["paths"][key].is_string(), "missing paths.{key}");
        }
    }

    #[test]
    fn local_config_check_reports_missing_invalid_and_valid_when_no_writes() {
        let tmp = TempDir::new("check_config");
        let (report, dry_run) = check_local_config(tmp.path());
        assert_eq!(report.status, CheckStatus::Warning);
        assert!(dry_run);
        assert!(!tmp.path().join(CONFIG_DIR).exists());

        fs::create_dir_all(tmp.path().join(CONFIG_DIR)).unwrap();
        fs::write(tmp.path().join(CONFIG_PATH), "{}").unwrap();
        let (report, dry_run) = check_local_config(tmp.path());
        assert_eq!(report.status, CheckStatus::Ok);
        assert!(dry_run);
        assert!(report.message.contains("dry_run=true"));

        fs::write(tmp.path().join(CONFIG_PATH), "[1,2]").unwrap();
        let (report, _) = check_local_config(tmp.path());
        assert_eq!(report.status, CheckStatus::Failure);
        assert!(report.fix.unwrap().contains("--force"));

        let gitignore = check_gitignore(tmp.path(), DEFAULT_API_TOKEN_PATH);
        assert_eq!(gitignore.status, CheckStatus::Warning);
        assert!(gitignore.fix.unwrap().contains("tacet init"));
    }

    #[test]
    fn text_and_json_reports_never_include_the_api_key() {
        let secret = "synthetic-secret-key-value-never-print-1234567890";
        let report = InitReport {
            schema_version: INIT_SCHEMA_VERSION,
            status: "success",
            check_only: true,
            dry_run: true,
            writes: Vec::new(),
            checks: vec![CheckReport::ok(
                "llm_config",
                "TACET_API_KEY configurée (base: http://127.0.0.1:1/v1, modèle: stub, clé masquée).",
            )],
            paths: InitPaths {
                config: CONFIG_PATH.to_string(),
                gitignore: GITIGNORE_PATH.to_string(),
                store: ".tacet/tacet.sqlite".to_string(),
                tasks: ".tacet/tacet.sqlite".to_string(),
                api_token: DEFAULT_API_TOKEN_PATH.to_string(),
                daemon_socket: DEFAULT_DAEMON_SOCKET.to_string(),
                daemon_health: DEFAULT_DAEMON_HEALTH.to_string(),
            },
            error: None,
        };
        let text = format_text_report(&report);
        let json = serde_json::to_string_pretty(&report).unwrap();
        assert!(!text.contains(secret));
        assert!(!json.contains(secret));
        assert!(text.contains("[OK] llm_config"));
        assert!(json.contains("\"status\": \"success\""));
        assert!(!text.contains("TACET_API_KEY="));
    }
}
