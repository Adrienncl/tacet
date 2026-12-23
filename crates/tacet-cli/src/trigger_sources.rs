//! Multi-source trigger polling (Lot L): email, calendar, local files and
//! web-source watching. Every source is strictly polling/local-event based
//! (no webhook listener, no public port).
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tacet_tools::web::NetworkPolicy;

use crate::triggers::{
    fnv1a, redact_secrets, sanitize_resource, truncate_chars, EventKind, TriggerEvent,
    MAX_EVENT_RESOURCE_CHARS,
};

pub(crate) const DEFAULT_EMAIL_SNAPSHOT_PATH: &str = ".tacet/triggers/email.json";
pub(crate) const DEFAULT_CALENDAR_SNAPSHOT_PATH: &str = ".tacet/triggers/calendar.json";
pub(crate) const DEFAULT_SOURCE_MAX_ITEMS: usize = 100;
pub(crate) const MAX_SOURCE_MAX_ITEMS: usize = 1000;
pub(crate) const DEFAULT_CALENDAR_HORIZON_SECS: u64 = 3600;
pub(crate) const MAX_CALENDAR_HORIZON_SECS: u64 = 30 * 24 * 3600;
pub(crate) const DEFAULT_LOCAL_FILES_MAX: usize = 200;
pub(crate) const MAX_LOCAL_FILES_MAX: usize = 2000;
pub(crate) const DEFAULT_WEB_TIMEOUT_SECS: u64 = 10;
pub(crate) const MAX_WEB_TIMEOUT_SECS: u64 = 60;
pub(crate) const DEFAULT_WEB_MAX_BYTES: usize = 256 * 1024;
pub(crate) const MAX_WEB_MAX_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_WEB_WATCH_URLS: usize = 32;
const MAX_SOURCE_PATH_CHARS: usize = 200;
const MAX_LOCAL_FILE_BYTES_HASH: u64 = 1024 * 1024;
const MAX_WEB_WATCH_REDIRECTS: usize = 3;
const LOCAL_OBSERVED_PREFIX: &str = "local_files:";
const WEB_OBSERVED_PREFIX: &str = "web_watch:";

fn default_email_path() -> String {
    DEFAULT_EMAIL_SNAPSHOT_PATH.to_string()
}
fn default_calendar_path() -> String {
    DEFAULT_CALENDAR_SNAPSHOT_PATH.to_string()
}
fn default_source_max_items() -> usize {
    DEFAULT_SOURCE_MAX_ITEMS
}
fn default_calendar_horizon() -> u64 {
    DEFAULT_CALENDAR_HORIZON_SECS
}
fn default_local_files_max() -> usize {
    DEFAULT_LOCAL_FILES_MAX
}
fn default_web_timeout() -> u64 {
    DEFAULT_WEB_TIMEOUT_SECS
}
fn default_web_max_bytes() -> usize {
    DEFAULT_WEB_MAX_BYTES
}

pub(crate) type ObservedUpdates = Vec<(String, Option<String>)>;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct GithubSourceConfig {
    #[serde(default)]
    pub repo: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct EmailSourceConfig {
    #[serde(default = "default_email_path")]
    pub path: String,
    #[serde(default = "default_source_max_items")]
    pub max_items: usize,
}

impl Default for EmailSourceConfig {
    fn default() -> Self {
        Self {
            path: default_email_path(),
            max_items: DEFAULT_SOURCE_MAX_ITEMS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CalendarSourceConfig {
    #[serde(default = "default_calendar_path")]
    pub path: String,
    #[serde(default = "default_calendar_horizon")]
    pub horizon_secs: u64,
    #[serde(default)]
    pub lookback_secs: u64,
    #[serde(default = "default_source_max_items")]
    pub max_items: usize,
}

impl Default for CalendarSourceConfig {
    fn default() -> Self {
        Self {
            path: default_calendar_path(),
            horizon_secs: DEFAULT_CALENDAR_HORIZON_SECS,
            lookback_secs: 0,
            max_items: DEFAULT_SOURCE_MAX_ITEMS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalFilesSourceConfig {
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default = "default_local_files_max")]
    pub max_files: usize,
}

impl Default for LocalFilesSourceConfig {
    fn default() -> Self {
        Self {
            paths: Vec::new(),
            extensions: Vec::new(),
            max_files: DEFAULT_LOCAL_FILES_MAX,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct WebWatchSourceConfig {
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    #[serde(default = "default_web_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "default_web_max_bytes")]
    pub max_bytes: usize,
}

impl Default for WebWatchSourceConfig {
    fn default() -> Self {
        Self {
            urls: Vec::new(),
            snapshot: None,
            timeout_secs: DEFAULT_WEB_TIMEOUT_SECS,
            max_bytes: DEFAULT_WEB_MAX_BYTES,
        }
    }
}

/// Generalised trigger source definitions stored in `.tacet/triggers.json`.
/// Every field is optional: a missing source is simply disabled, while the
/// built-in GitHub polling path keeps working without any source block.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct TriggerSourcesConfig {
    pub github: Option<GithubSourceConfig>,
    pub email: Option<EmailSourceConfig>,
    pub calendar: Option<CalendarSourceConfig>,
    pub local_files: Option<LocalFilesSourceConfig>,
    pub web_watch: Option<WebWatchSourceConfig>,
}

fn is_protected_env_name(name: &str) -> bool {
    name.starts_with(".env")
}

fn validate_source_path(
    field: &str,
    value: &str,
    allow_triggers_dir: bool,
    allow_current_dir: bool,
) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SOURCE_PATH_CHARS
        || trimmed.chars().any(char::is_control)
        || trimmed.starts_with('-')
    {
        return Err(format!(
            "{field} must be a non-empty relative path of at most {MAX_SOURCE_PATH_CHARS} printable characters"
        ));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(format!("{field} must be a relative path"));
    }
    if allow_current_dir && trimmed == "." {
        return Ok(".".to_string());
    }
    let normalized = normalize_relative_path(path)
        .ok_or_else(|| format!("{field} must contain at least one path component"))?;
    if normalized.starts_with(".tacet/triggers/") && allow_triggers_dir {
        let rest = normalized
            .strip_prefix(".tacet/triggers/")
            .unwrap_or_default();
        for name in rest.split('/') {
            if name == ".git" || is_protected_env_name(name) {
                return Err(format!(
                    "{field} must not point inside protected path `{name}`"
                ));
            }
        }
        return Ok(normalized);
    }
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                let name = part.to_string_lossy();
                if matches!(name.as_ref(), ".git" | ".tacet") || is_protected_env_name(&name) {
                    return Err(format!(
                        "{field} must not point inside protected path `{name}`"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "{field} must not contain `..`, root or prefix components"
                ))
            }
        }
    }
    Ok(normalized)
}

fn normalize_relative_path(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part.to_string_lossy().to_string()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

pub(crate) fn validate_watch_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return Err("web_watch url must be a printable http(s) URL of at most 2048 bytes".into());
    }
    let parsed =
        reqwest::Url::parse(trimmed).map_err(|err| format!("invalid web_watch url: {err}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("web_watch url must use http or https".into());
    }
    if parsed.host_str().is_none() {
        return Err("web_watch url must include a host".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("web_watch url must not embed credentials".into());
    }
    Ok(parsed.to_string())
}

/// Validates and normalizes source definitions before any polling or status
/// rendering. Unknown/malformed values are rejected without side effects.
pub(crate) fn validate_sources(sources: &mut TriggerSourcesConfig) -> Result<(), String> {
    if let Some(github) = &sources.github {
        if let Some(repo) = &github.repo {
            let trimmed = repo.trim();
            if trimmed != repo {
                return Err("sources.github.repo must not have surrounding whitespace".into());
            }
            crate::triggers::validate_repo(trimmed)
                .map_err(|err| format!("sources.github.repo: {err}"))?;
        }
    }
    if let Some(email) = &mut sources.email {
        email.path = validate_source_path("sources.email.path", &email.path, true, false)?;
        if email.max_items == 0 || email.max_items > MAX_SOURCE_MAX_ITEMS {
            return Err(format!(
                "sources.email.max_items must be between 1 and {MAX_SOURCE_MAX_ITEMS}"
            ));
        }
    }
    if let Some(calendar) = &mut sources.calendar {
        calendar.path = validate_source_path("sources.calendar.path", &calendar.path, true, false)?;
        if calendar.horizon_secs == 0 || calendar.horizon_secs > MAX_CALENDAR_HORIZON_SECS {
            return Err(format!(
                "sources.calendar.horizon_secs must be between 1 and {MAX_CALENDAR_HORIZON_SECS}"
            ));
        }
        if calendar.lookback_secs > MAX_CALENDAR_HORIZON_SECS {
            return Err(format!(
                "sources.calendar.lookback_secs must be at most {MAX_CALENDAR_HORIZON_SECS}"
            ));
        }
        if calendar.max_items == 0 || calendar.max_items > MAX_SOURCE_MAX_ITEMS {
            return Err(format!(
                "sources.calendar.max_items must be between 1 and {MAX_SOURCE_MAX_ITEMS}"
            ));
        }
    }
    if let Some(files) = &mut sources.local_files {
        if files.paths.is_empty() || files.paths.len() > 32 {
            return Err("sources.local_files.paths must contain between 1 and 32 paths".into());
        }
        let mut seen = BTreeSet::new();
        for path in &mut files.paths {
            *path = validate_source_path("sources.local_files.paths", path, false, true)?;
            if !seen.insert(path.clone()) {
                return Err(format!("duplicate local_files path `{path}`"));
            }
        }
        if files.extensions.len() > 32 {
            return Err("sources.local_files.extensions supports at most 32 entries".into());
        }
        let mut exts = BTreeSet::new();
        for ext in &files.extensions {
            let normalized = ext.trim().trim_start_matches('.').to_ascii_lowercase();
            if normalized.is_empty()
                || normalized.len() > 16
                || !normalized
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
            {
                return Err(format!(
                    "invalid local_files extension `{}`: expected 1..=16 alphanumeric characters",
                    truncate_chars(&redact_secrets(ext), 32)
                ));
            }
            exts.insert(normalized);
        }
        files.extensions = exts.into_iter().collect();
        if files.max_files == 0 || files.max_files > MAX_LOCAL_FILES_MAX {
            return Err(format!(
                "sources.local_files.max_files must be between 1 and {MAX_LOCAL_FILES_MAX}"
            ));
        }
    }
    if let Some(web) = &mut sources.web_watch {
        if web.urls.len() > MAX_WEB_WATCH_URLS {
            return Err(format!(
                "sources.web_watch.urls supports at most {MAX_WEB_WATCH_URLS} entries"
            ));
        }
        let mut seen = BTreeSet::new();
        for url in &mut web.urls {
            *url = validate_watch_url(url)?;
            if !seen.insert(url.clone()) {
                return Err(format!("duplicate web_watch url `{url}`"));
            }
        }
        web.urls = seen.into_iter().collect();
        if let Some(snapshot) = &web.snapshot {
            web.snapshot = Some(validate_source_path(
                "sources.web_watch.snapshot",
                snapshot,
                true,
                false,
            )?);
        }
        if web.urls.is_empty() && web.snapshot.is_none() {
            return Err("sources.web_watch requires `urls` or a local `snapshot` path".into());
        }
        if web.timeout_secs == 0 || web.timeout_secs > MAX_WEB_TIMEOUT_SECS {
            return Err(format!(
                "sources.web_watch.timeout_secs must be between 1 and {MAX_WEB_TIMEOUT_SECS}"
            ));
        }
        if web.max_bytes == 0 || web.max_bytes > MAX_WEB_MAX_BYTES {
            return Err(format!(
                "sources.web_watch.max_bytes must be between 1 and {MAX_WEB_MAX_BYTES}"
            ));
        }
    }
    Ok(())
}

fn source_event(kind: EventKind, resource: String, dedup_key: String) -> TriggerEvent {
    let target = fnv1a(resource.as_bytes()).max(1);
    TriggerEvent {
        kind,
        repo: kind.source().label().to_string(),
        target,
        resource: Some(resource),
        dedup_key,
    }
}

fn read_bounded_text(path: &Path, max_bytes: u64, label: &str) -> Result<String, String> {
    let metadata = fs::metadata(path)
        .map_err(|err| format!("read {label} snapshot `{}`: {err}", path.display()))?;
    if metadata.len() > max_bytes {
        return Err(format!(
            "{label} snapshot `{}` exceeds {max_bytes} bytes",
            path.display()
        ));
    }
    fs::read_to_string(path)
        .map_err(|err| format!("read {label} snapshot `{}`: {err}", path.display()))
}

fn read_bounded_json(path: &Path, max_bytes: u64, label: &str) -> Result<Value, String> {
    let raw = read_bounded_text(path, max_bytes, label)?;
    serde_json::from_str(&raw)
        .map_err(|err| format!("invalid {label} snapshot `{}`: {err}", path.display()))
}

fn snapshot_entries(value: Value, key: &str, label: &str) -> Result<Vec<Value>, String> {
    match value {
        Value::Array(items) => Ok(items),
        Value::Object(mut map) => match map.remove(key) {
            Some(Value::Array(items)) => Ok(items),
            Some(_) => Err(format!("{label} snapshot `{key}` must be an array")),
            None => Err(format!("{label} snapshot is missing `{key}`")),
        },
        _ => Err(format!(
            "{label} snapshot must be an array or an object with `{key}`"
        )),
    }
}

fn entry_id(entry: &Value, label: &str) -> Result<String, String> {
    let raw = match entry {
        Value::String(value) => Some(value.as_str()),
        Value::Number(number) => return Ok(number.to_string()),
        Value::Object(map) => {
            for key in ["id", "message_id", "event_id", "uid"] {
                if let Some(value) = map.get(key) {
                    match value {
                        Value::String(text) => return Ok(text.clone()),
                        Value::Number(number) => return Ok(number.to_string()),
                        _ => {
                            return Err(format!("{label} entry `{key}` must be a string or number"))
                        }
                    }
                }
            }
            None
        }
        _ => None,
    };
    raw.map(str::to_string)
        .ok_or_else(|| format!("{label} entry is missing a stable `id`"))
}

fn bounded_resource(raw: &str, label: &str) -> Result<String, String> {
    let sanitized =
        sanitize_resource(raw).map_err(|err| format!("invalid {label} identifier: {err}"))?;
    if sanitized.is_empty() || sanitized.chars().count() > MAX_EVENT_RESOURCE_CHARS + 3 {
        return Err(format!("invalid {label} identifier"));
    }
    Ok(sanitized)
}

pub(crate) fn poll_email_events(
    cwd: &Path,
    config: &EmailSourceConfig,
    snapshot: Option<&Path>,
    max_bytes: u64,
) -> Result<Vec<TriggerEvent>, String> {
    let path = snapshot
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.join(&config.path));
    let value = read_bounded_json(&path, max_bytes, "email")?;
    let entries = snapshot_entries(value, "messages", "email")?;
    if entries.len() > config.max_items {
        return Err(format!(
            "email snapshot contains {} messages (max_items {})",
            entries.len(),
            config.max_items
        ));
    }
    let mut seen = BTreeSet::new();
    let mut events = Vec::new();
    for entry in &entries {
        let id = bounded_resource(&entry_id(entry, "email")?, "email")?;
        if !seen.insert(id.clone()) {
            continue;
        }
        let dedup_key = format!("email_received:{id}");
        events.push(source_event(EventKind::EmailReceived, id, dedup_key));
    }
    events.sort_by(|left, right| left.dedup_key.cmp(&right.dedup_key));
    Ok(events)
}

fn parse_unix_secs(entry: &Value, label: &str) -> Result<i64, String> {
    let raw = match entry {
        Value::Object(map) => ["starts_at", "start_at", "start"]
            .iter()
            .find_map(|key| map.get(*key)),
        _ => None,
    }
    .ok_or_else(|| format!("{label} entry is missing `starts_at`"))?;
    let seconds = match raw {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|value| i64::try_from(value).ok())),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
    .ok_or_else(|| format!("{label} entry `starts_at` must be Unix seconds"))?;
    if seconds < 0 {
        return Err(format!("{label} entry `starts_at` must be >= 0"));
    }
    Ok(seconds)
}

pub(crate) fn poll_calendar_events(
    cwd: &Path,
    config: &CalendarSourceConfig,
    snapshot: Option<&Path>,
    now: u64,
    max_bytes: u64,
) -> Result<Vec<TriggerEvent>, String> {
    let path = snapshot
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.join(&config.path));
    let value = read_bounded_json(&path, max_bytes, "calendar")?;
    let entries = snapshot_entries(value, "events", "calendar")?;
    if entries.len() > config.max_items {
        return Err(format!(
            "calendar snapshot contains {} events (max_items {})",
            entries.len(),
            config.max_items
        ));
    }
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    let horizon = i64::try_from(config.horizon_secs).unwrap_or(i64::MAX);
    let lookback = i64::try_from(config.lookback_secs).unwrap_or(i64::MAX);
    let earliest = now.saturating_sub(lookback);
    let latest = now.saturating_add(horizon);
    let mut seen = BTreeSet::new();
    let mut events = Vec::new();
    for entry in &entries {
        let starts_at = parse_unix_secs(entry, "calendar")?;
        if starts_at < earliest || starts_at > latest {
            continue;
        }
        let id = bounded_resource(&entry_id(entry, "calendar")?, "calendar")?;
        let dedup_key = format!("calendar_upcoming:{id}:{starts_at}");
        if !seen.insert(dedup_key.clone()) {
            continue;
        }
        events.push(source_event(EventKind::CalendarUpcoming, id, dedup_key));
    }
    events.sort_by(|left, right| left.dedup_key.cmp(&right.dedup_key));
    Ok(events)
}

fn safe_relative_display(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy().replace('\\', "/");
    if raw.is_empty()
        || raw.len() > MAX_SOURCE_PATH_CHARS
        || raw.chars().any(char::is_control)
        || raw
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    Some(raw)
}

fn local_file_skipped(name: &str) -> bool {
    matches!(
        name,
        ".git" | ".tacet" | "target" | "node_modules" | ".DS_Store"
    ) || is_protected_env_name(name)
}

fn file_fingerprint(path: &Path) -> Result<Option<String>, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("inspect watched file `{}`: {err}", path.display())),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Ok(None);
    }
    let len = metadata.len();
    if len <= MAX_LOCAL_FILE_BYTES_HASH {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(format!("read watched file `{}`: {err}", path.display())),
        };
        Ok(Some(format!(
            "content:{:016x}:{}",
            fnv1a(&bytes),
            bytes.len()
        )))
    } else {
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        Ok(Some(format!("meta:{len}:{modified}")))
    }
}

fn allowed_extension(path: &Path, extensions: &[String]) -> bool {
    if extensions.is_empty() {
        return true;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .is_some_and(|ext| extensions.iter().any(|allowed| allowed == &ext))
}

fn collect_local_files(
    dir: &Path,
    rel_prefix: &str,
    extensions: &[String],
    out: &mut BTreeMap<String, String>,
    max_files: usize,
) -> Result<(), String> {
    let read_dir = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("read watched directory `{}`: {err}", dir.display())),
    };
    let mut entries = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|err| format!("read watched entry: {err}"))?;
        entries.push(entry);
    }
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        if local_file_skipped(&name) {
            continue;
        }
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("inspect watched entry `{}`: {err}", path.display())),
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        let rel = if rel_prefix.is_empty() {
            name
        } else {
            format!("{rel_prefix}/{name}")
        };
        if metadata.is_dir() {
            collect_local_files(&path, &rel, extensions, out, max_files)?;
            continue;
        }
        if !metadata.is_file() || !allowed_extension(&path, extensions) {
            continue;
        }
        if safe_relative_display(Path::new(&rel)).is_none() {
            continue;
        }
        let Some(fingerprint) = file_fingerprint(&path)? else {
            continue;
        };
        if out.len() >= max_files {
            return Err(format!(
                "local_files watched set exceeds max_files ({max_files})"
            ));
        }
        out.insert(rel, fingerprint);
    }
    Ok(())
}

fn scan_local_files(
    cwd: &Path,
    config: &LocalFilesSourceConfig,
) -> Result<BTreeMap<String, String>, String> {
    let mut files = BTreeMap::new();
    for configured in &config.paths {
        let path = cwd.join(configured);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("inspect watched path `{configured}`: {err}")),
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_file() {
            if !allowed_extension(&path, &config.extensions) {
                continue;
            }
            let Some(fingerprint) = file_fingerprint(&path)? else {
                continue;
            };
            if files.len() >= config.max_files {
                return Err(format!(
                    "local_files watched set exceeds max_files ({})",
                    config.max_files
                ));
            }
            files.insert(configured.clone(), fingerprint);
        } else if metadata.is_dir() {
            let prefix = if configured == "." {
                ""
            } else {
                configured.as_str()
            };
            collect_local_files(
                &path,
                prefix,
                &config.extensions,
                &mut files,
                config.max_files,
            )?;
        }
    }
    Ok(files)
}

pub(crate) fn poll_local_file_events(
    cwd: &Path,
    config: &LocalFilesSourceConfig,
    previous: &BTreeMap<String, String>,
) -> Result<(Vec<TriggerEvent>, ObservedUpdates), String> {
    let current = scan_local_files(cwd, config)?;
    let mut events = Vec::new();
    let mut updates = Vec::new();
    for (path, fingerprint) in &current {
        let resource = bounded_resource(path, "local_files path")?;
        let key = format!("{LOCAL_OBSERVED_PREFIX}{resource}");
        if previous.get(&key) != Some(fingerprint) {
            let dedup_key = format!("local_file_changed:{resource}:{fingerprint}");
            events.push(source_event(
                EventKind::LocalFileChanged,
                resource,
                dedup_key,
            ));
        }
        updates.push((key, Some(fingerprint.clone())));
    }
    for (key, old_fingerprint) in previous {
        let Some(resource) = key.strip_prefix(LOCAL_OBSERVED_PREFIX) else {
            continue;
        };
        if current.contains_key(resource) {
            continue;
        }
        let dedup_key = format!("local_file_changed:{resource}:removed:{old_fingerprint}");
        events.push(source_event(
            EventKind::LocalFileChanged,
            resource.to_string(),
            dedup_key,
        ));
        updates.push((key.clone(), None));
    }
    events.sort_by(|left, right| left.dedup_key.cmp(&right.dedup_key));
    Ok((events, updates))
}

#[derive(Debug)]
struct WebPage {
    url: String,
    content: String,
}

fn parse_web_snapshot(
    path: &Path,
    config: &WebWatchSourceConfig,
    max_bytes: u64,
) -> Result<Vec<WebPage>, String> {
    let value = read_bounded_json(path, max_bytes, "web_watch")?;
    let entries = snapshot_entries(value, "pages", "web_watch")?;
    if entries.len() > MAX_WEB_WATCH_URLS * 4 {
        return Err("web_watch snapshot contains too many pages".into());
    }
    let configured: BTreeSet<String> = config.urls.iter().cloned().collect();
    let mut pages = BTreeMap::new();
    for entry in entries {
        let Some(map) = entry.as_object() else {
            return Err("web_watch snapshot page must be an object".into());
        };
        let raw_url = map
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| "web_watch snapshot page is missing `url`".to_string())?;
        let url = validate_watch_url(raw_url)?;
        if !configured.is_empty() && !configured.contains(&url) {
            continue;
        }
        let content = ["content", "body", "text"]
            .iter()
            .find_map(|key| map.get(*key).and_then(Value::as_str))
            .ok_or_else(|| format!("web_watch snapshot page `{url}` is missing `content`"))?;
        if content.len() > config.max_bytes {
            return Err(format!(
                "web_watch page `{url}` exceeds max_bytes ({})",
                config.max_bytes
            ));
        }
        pages.insert(url, content.to_string());
    }
    Ok(pages
        .into_iter()
        .map(|(url, content)| WebPage { url, content })
        .collect())
}

async fn fetch_web_page(
    client: &reqwest::Client,
    policy: &NetworkPolicy,
    raw_url: &str,
    max_bytes: usize,
) -> Result<WebPage, String> {
    let initial_text = validate_watch_url(raw_url)
        .map_err(|err| format!("web_watch `{}`: {err}", redact_secrets(raw_url)))?;
    let initial = reqwest::Url::parse(&initial_text)
        .map_err(|err| format!("invalid web_watch url `{}`: {err}", redact_secrets(raw_url)))?;
    let page_url = initial.to_string();
    let mut current = initial;
    let mut redirects = 0usize;
    loop {
        policy.authorize_url(&current).await.map_err(|err| {
            if redirects == 0 {
                format!("web_watch `{}`: {err}", redact_secrets(raw_url))
            } else {
                format!(
                    "web_watch redirect from `{}` rejected: {err}",
                    redact_secrets(raw_url)
                )
            }
        })?;
        let mut response = client.get(current.clone()).send().await.map_err(|err| {
            if redirects == 0 {
                format!(
                    "web_watch fetch `{}` failed: {}",
                    redact_secrets(raw_url),
                    err.without_url()
                )
            } else {
                format!(
                    "web_watch redirect from `{}` failed: {}",
                    redact_secrets(raw_url),
                    err.without_url()
                )
            }
        })?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    format!(
                        "web_watch fetch `{}` returned HTTP {} without Location",
                        redact_secrets(raw_url),
                        status.as_u16()
                    )
                })?;
            if redirects >= MAX_WEB_WATCH_REDIRECTS {
                return Err(format!(
                    "web_watch `{}` exceeded {} redirects",
                    redact_secrets(raw_url),
                    MAX_WEB_WATCH_REDIRECTS
                ));
            }
            let next = current.join(location).map_err(|_| {
                format!(
                    "web_watch `{}` returned an invalid redirect target",
                    redact_secrets(raw_url)
                )
            })?;
            let next_text = validate_watch_url(next.as_str()).map_err(|err| {
                format!(
                    "web_watch `{}` redirect target rejected: {err}",
                    redact_secrets(raw_url)
                )
            })?;
            current = reqwest::Url::parse(&next_text).map_err(|err| {
                format!(
                    "web_watch `{}` redirect target invalid: {err}",
                    redact_secrets(raw_url)
                )
            })?;
            redirects += 1;
            continue;
        }
        if !status.is_success() {
            return Err(format!(
                "web_watch fetch `{}` returned HTTP {}",
                redact_secrets(raw_url),
                status.as_u16()
            ));
        }
        if response
            .content_length()
            .is_some_and(|len| len > max_bytes as u64)
        {
            return Err(format!(
                "web_watch page `{}` exceeds max_bytes ({max_bytes})",
                redact_secrets(raw_url)
            ));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|err| {
            format!(
                "web_watch read `{}` failed: {}",
                redact_secrets(raw_url),
                err.without_url()
            )
        })? {
            if body.len().saturating_add(chunk.len()) > max_bytes {
                return Err(format!(
                    "web_watch page `{}` exceeds max_bytes ({max_bytes})",
                    redact_secrets(raw_url)
                ));
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(WebPage {
            url: page_url,
            content: String::from_utf8_lossy(&body).into_owned(),
        });
    }
}

async fn fetch_web_pages(config: &WebWatchSourceConfig) -> Result<Vec<WebPage>, String> {
    if config.urls.is_empty() {
        return Err("web_watch live polling requires at least one configured url".into());
    }
    let policy = NetworkPolicy::load_default()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(config.timeout_secs))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| format!("build web_watch HTTP client: {err}"))?;
    let mut pages = Vec::with_capacity(config.urls.len());
    for raw in &config.urls {
        pages.push(fetch_web_page(&client, &policy, raw, config.max_bytes).await?);
    }
    Ok(pages)
}

pub(crate) async fn poll_web_watch_events(
    cwd: &Path,
    config: &WebWatchSourceConfig,
    snapshot: Option<&Path>,
    previous: &BTreeMap<String, String>,
    max_bytes: u64,
) -> Result<(Vec<TriggerEvent>, ObservedUpdates), String> {
    let pages = if let Some(path) = snapshot {
        parse_web_snapshot(path, config, max_bytes)?
    } else if let Some(path) = &config.snapshot {
        parse_web_snapshot(&cwd.join(path), config, max_bytes)?
    } else {
        fetch_web_pages(config).await?
    };
    let mut events = Vec::new();
    let mut updates = Vec::new();
    let mut current_keys = BTreeSet::new();
    for page in pages {
        let resource = bounded_resource(&page.url, "web_watch url")?;
        let key = format!("{WEB_OBSERVED_PREFIX}{resource}");
        current_keys.insert(key.clone());
        let hash = format!("{:016x}", fnv1a(page.content.as_bytes()));
        match previous.get(&key) {
            Some(old) if old != &hash => {
                let dedup_key = format!("web_page_changed:{resource}:{hash}");
                events.push(source_event(EventKind::WebPageChanged, resource, dedup_key));
                updates.push((key, Some(hash)));
            }
            Some(_) => {}
            None => updates.push((key, Some(hash))),
        }
    }
    // Drop stale web observations only when a snapshot is authoritative.
    if snapshot.is_some() || config.snapshot.is_some() {
        for key in previous.keys() {
            if key.starts_with(WEB_OBSERVED_PREFIX) && !current_keys.contains(key) {
                updates.push((key.clone(), None));
            }
        }
    }
    events.sort_by(|left, right| left.dedup_key.cmp(&right.dedup_key));
    Ok((events, updates))
}

pub(crate) fn apply_observed(observed: &mut BTreeMap<String, String>, updates: ObservedUpdates) {
    for (key, value) in updates {
        match value {
            Some(value) => {
                observed.insert(key, value);
            }
            None => {
                observed.remove(&key);
            }
        }
    }
}

pub(crate) fn source_detail(
    source: crate::triggers::TriggerSource,
    sources: &TriggerSourcesConfig,
) -> String {
    use crate::triggers::TriggerSource;
    match source {
        TriggerSource::Github => {
            if let Some(repo) = sources.github.as_ref().and_then(|cfg| cfg.repo.as_ref()) {
                format!("repo={repo} polling via gh")
            } else {
                "polling via gh or --snapshot".to_string()
            }
        }
        TriggerSource::Email => sources
            .email
            .as_ref()
            .map(|cfg| format!("snapshot={} max_items={}", cfg.path, cfg.max_items))
            .unwrap_or_else(|| "not configured".to_string()),
        TriggerSource::Calendar => sources
            .calendar
            .as_ref()
            .map(|cfg| {
                format!(
                    "snapshot={} horizon_secs={} lookback_secs={}",
                    cfg.path, cfg.horizon_secs, cfg.lookback_secs
                )
            })
            .unwrap_or_else(|| "not configured".to_string()),
        TriggerSource::LocalFiles => sources
            .local_files
            .as_ref()
            .map(|cfg| {
                let extensions = if cfg.extensions.is_empty() {
                    "any".to_string()
                } else {
                    cfg.extensions.join(",")
                };
                format!(
                    "paths={} extensions={} max_files={}",
                    cfg.paths.len(),
                    extensions,
                    cfg.max_files
                )
            })
            .unwrap_or_else(|| "not configured".to_string()),
        TriggerSource::WebWatch => sources
            .web_watch
            .as_ref()
            .map(|cfg| {
                let snapshot = cfg
                    .snapshot
                    .as_ref()
                    .map(|path| format!(" snapshot={path}"))
                    .unwrap_or_default();
                format!("urls={}{snapshot}", cfg.urls.len())
            })
            .unwrap_or_else(|| "not configured".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_validation_rejects_paths_traversal_and_bad_urls() {
        let mut sources = TriggerSourcesConfig {
            email: Some(EmailSourceConfig {
                path: "../escape.json".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(validate_sources(&mut sources).is_err());

        let mut sources = TriggerSourcesConfig {
            local_files: Some(LocalFilesSourceConfig {
                paths: vec!["notes".into()],
                extensions: vec!["..".into()],
                max_files: 10,
            }),
            ..Default::default()
        };
        assert!(validate_sources(&mut sources).is_err());

        let mut sources = TriggerSourcesConfig {
            web_watch: Some(WebWatchSourceConfig {
                urls: vec!["file:///etc/passwd".into()],
                snapshot: None,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(validate_sources(&mut sources).is_err());

        let mut valid = TriggerSourcesConfig {
            email: Some(EmailSourceConfig::default()),
            local_files: Some(LocalFilesSourceConfig {
                paths: vec!["notes".into()],
                extensions: vec![".MD".into()],
                max_files: 10,
            }),
            web_watch: Some(WebWatchSourceConfig {
                urls: vec!["https://example.com/feed".into()],
                snapshot: None,
                ..Default::default()
            }),
            ..Default::default()
        };
        validate_sources(&mut valid).unwrap();
        assert_eq!(
            valid.local_files.unwrap().extensions,
            vec!["md".to_string()]
        );

        assert!(local_file_skipped(".env"));
        assert!(local_file_skipped(".env.local"));
        assert!(local_file_skipped(".envrc"));
        assert!(!local_file_skipped("notes.md"));
        let mut env_sensitive = TriggerSourcesConfig {
            email: Some(EmailSourceConfig {
                path: ".tacet/triggers/.env".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(validate_sources(&mut env_sensitive).is_err());
    }

    fn loopback_policy() -> NetworkPolicy {
        NetworkPolicy {
            allow_cidrs: vec!["127.0.0.0/8".to_string()],
            ..Default::default()
        }
    }

    fn redirect_client() -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn web_watch_follows_bounded_allowed_redirects_manually() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for index in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0u8; 1024];
                let _ = socket.read(&mut buffer).await.unwrap();
                if index == 0 {
                    socket
                        .write_all(
                            b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await
                        .unwrap();
                } else {
                    socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                        )
                        .await
                        .unwrap();
                }
            }
        });
        let url = format!("http://127.0.0.1:{}/start", addr.port());
        let page = fetch_web_page(&redirect_client(), &loopback_policy(), &url, 4096)
            .await
            .unwrap();
        assert_eq!(page.url, url);
        assert_eq!(page.content, "hello");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn web_watch_rejects_redirect_to_disallowed_address_before_following() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            let _ = socket.read(&mut buffer).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let url = format!("http://127.0.0.1:{}/start", addr.port());
        let error = fetch_web_page(&redirect_client(), &loopback_policy(), &url, 4096)
            .await
            .unwrap_err();
        assert!(
            error.contains("redirect") && error.contains("Accès réseau bloqué"),
            "unexpected redirect error: {error}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn web_watch_rejects_credentialed_redirect_target() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            let _ = socket.read(&mut buffer).await.unwrap();
            let location = format!(
                "Location: http://user:pass@127.0.0.1:{}/secret\r\n",
                addr.port()
            );
            let response = format!(
                "HTTP/1.1 302 Found\r\n{location}Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let url = format!("http://127.0.0.1:{}/start", addr.port());
        let error = fetch_web_page(&redirect_client(), &loopback_policy(), &url, 4096)
            .await
            .unwrap_err();
        assert!(
            error.contains("redirect target rejected") && error.contains("credentials"),
            "unexpected redirect error: {error}"
        );
        server.await.unwrap();
    }
}
