//! Bounded, secret-free agent profile loading for the team activity view.
//!
//! Profiles are optional `.tacet/agents/*.json` files. Missing directories,
//! unreadable files and invalid documents are skipped so the daemon keeps
//! running and the API never exposes file paths or arbitrary profile fields.

use std::fs;
use std::path::Path;

use tacet_core::permissions::AgentPermissionRules;
use tacet_drivers::agents::{AgentProfile, AgentRole};
use tacet_drivers::DriverKind;

use crate::config::MAX_AGENT_NAME_BYTES;

pub(crate) const MAX_AGENT_MODEL_BYTES: usize = 128;
pub(crate) const MAX_AGENT_TOOL_BYTES: usize = 128;
pub(crate) const MAX_AGENT_TOOLS: usize = 32;
pub(crate) const MAX_TEAM_AGENTS: usize = 32;
const MAX_AGENT_DESCRIPTION_BYTES: usize = tacet_drivers::agents::MAX_AGENT_DESCRIPTION_BYTES;
const MAX_AGENT_FILE_BYTES: u64 = 8 * 1024;

/// Safe projection of one configured agent profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TeamProfile {
    pub name: String,
    pub role: &'static str,
    pub driver: &'static str,
    pub model: Option<String>,
    pub allowed_tools: Vec<String>,
    pub quota_budget: Option<u64>,
    pub description: Option<String>,
    pub memory_scope: Option<String>,
    pub permissions: Option<AgentPermissionRules>,
}

/// Result of scanning an agents directory, including how many files were skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LoadedTeamProfiles {
    pub profiles: Vec<TeamProfile>,
    pub skipped_files: usize,
}

/// Trims and validates an agent name used in routes or task attribution.
pub(crate) fn normalize_agent_name(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("agent name must not be empty");
    }
    if trimmed.len() > MAX_AGENT_NAME_BYTES {
        return Err("agent name is too long");
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
        || matches!(trimmed, "." | "..")
        || trimmed.starts_with('.')
    {
        return Err("agent name must be printable and must not contain path separators");
    }
    Ok(trimmed.to_string())
}

fn clean_text(raw: &str, max_bytes: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_bytes || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_string())
}

fn role_label(role: AgentRole) -> &'static str {
    role.as_str()
}

fn driver_label(driver: DriverKind) -> &'static str {
    match driver {
        DriverKind::Claude => "claude",
        DriverKind::Codex => "codex",
        DriverKind::Agy => "agy",
        DriverKind::Opencode => "opencode",
        DriverKind::Api => "api",
    }
}

/// Loads valid agent profiles from `dir`, sorted by name and skipping bad files.
pub(crate) fn load_team_profiles(dir: &Path) -> LoadedTeamProfiles {
    let mut loaded = LoadedTeamProfiles::default();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return loaded,
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        if entry.file_type().is_ok_and(|kind| kind.is_file()) {
            files.push(path);
        }
    }
    files.sort();

    let mut profiles: Vec<TeamProfile> = Vec::new();
    for path in files {
        if profiles.len() >= MAX_TEAM_AGENTS {
            loaded.skipped_files += 1;
            continue;
        }
        let too_large = fs::metadata(&path)
            .map(|meta| meta.len() > MAX_AGENT_FILE_BYTES)
            .unwrap_or(true);
        let content = if too_large {
            None
        } else {
            fs::read_to_string(&path).ok()
        };
        let Some(content) = content else {
            loaded.skipped_files += 1;
            continue;
        };
        let Ok(profile) = AgentProfile::from_json(&content) else {
            loaded.skipped_files += 1;
            continue;
        };
        let Some(profile) = project_profile(profile) else {
            loaded.skipped_files += 1;
            continue;
        };
        if profiles
            .iter()
            .any(|existing| existing.name == profile.name)
        {
            loaded.skipped_files += 1;
            continue;
        }
        profiles.push(profile);
    }
    profiles.sort_by(|left, right| left.name.cmp(&right.name));
    loaded.profiles = profiles;
    loaded
}

fn project_profile(profile: AgentProfile) -> Option<TeamProfile> {
    let name = normalize_agent_name(&profile.name).ok()?;
    let model = match profile.model.as_deref() {
        None => None,
        Some(model) => Some(clean_text(model, MAX_AGENT_MODEL_BYTES)?),
    };
    if profile.allowed_tools.len() > MAX_AGENT_TOOLS {
        return None;
    }
    let mut allowed_tools = Vec::with_capacity(profile.allowed_tools.len());
    for tool in &profile.allowed_tools {
        allowed_tools.push(clean_text(tool, MAX_AGENT_TOOL_BYTES)?);
    }
    let description = match profile.description.as_deref() {
        None => None,
        Some(description) => Some(clean_text(description, MAX_AGENT_DESCRIPTION_BYTES)?),
    };
    let memory_scope = Some(profile.effective_memory_scope());
    Some(TeamProfile {
        name,
        role: role_label(profile.role),
        driver: driver_label(profile.driver),
        model,
        allowed_tools,
        quota_budget: profile.quota_budget,
        description,
        memory_scope,
        permissions: profile.permissions,
    })
}

/// Returns the configured role label for an agent profile name, if present.
pub(crate) fn load_agent_role(dir: &Path, name: &str) -> Option<String> {
    load_agent_profile(dir, name).map(|profile| profile.role.as_str().to_string())
}

/// Loads one raw validated profile from `dir`, if present.
pub(crate) fn load_agent_profile(dir: &Path, name: &str) -> Option<AgentProfile> {
    let Ok(entries) = fs::read_dir(dir) else {
        return None;
    };
    let mut files: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("json") && path.is_file()
        })
        .collect();
    files.sort();
    for path in files {
        if fs::metadata(&path).map_or(true, |meta| meta.len() > MAX_AGENT_FILE_BYTES) {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(profile) = AgentProfile::from_json(&content) else {
            continue;
        };
        if normalize_agent_name(&profile.name).ok().as_deref() == Some(name) {
            return Some(profile);
        }
    }
    None
}

/// Keeps identifiers returned by the team view printable and bounded.
pub(crate) fn bound_label(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw.chars().filter(|ch| !ch.is_control()).collect();
    if cleaned.len() <= max_bytes {
        return cleaned;
    }
    let mut end = max_bytes;
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    cleaned[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_agents_dir(tag: &str) -> PathBuf {
        let seq = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("tacet-team-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_empty_and_invalid_profiles_are_handled_safely() {
        let seq = NEXT.fetch_add(1, Ordering::SeqCst);
        let missing =
            std::env::temp_dir().join(format!("tacet-team-missing-{}-{seq}", std::process::id()));
        let loaded = load_team_profiles(&missing);
        assert!(loaded.profiles.is_empty());
        assert_eq!(loaded.skipped_files, 0);

        let dir = temp_agents_dir("invalid");
        fs::write(dir.join("bad.json"), "{not json").unwrap();
        fs::write(
            dir.join("bad-name.json"),
            r#"{"name":"../escape","role":"dev","driver":"opencode"}"#,
        )
        .unwrap();
        fs::write(
            dir.join("valid.json"),
            r#"{"name":" reviewer ","role":"reviewer","driver":"agy","model":"m","allowed_tools":["read_file"],"quota_budget":3,"token":"synthetic-secret"}"#,
        )
        .unwrap();
        let loaded = load_team_profiles(&dir);
        let raw = load_agent_profile(&dir, "reviewer");
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(loaded.profiles.len(), 1);
        assert_eq!(loaded.skipped_files, 2);
        let profile = &loaded.profiles[0];
        assert_eq!(profile.name, "reviewer");
        assert_eq!(profile.role, "reviewer");
        assert_eq!(profile.driver, "agy");
        assert_eq!(profile.model.as_deref(), Some("m"));
        assert_eq!(profile.allowed_tools, vec!["read_file".to_string()]);
        assert_eq!(profile.quota_budget, Some(3));
        assert_eq!(profile.memory_scope.as_deref(), Some("reviewer"));
        assert_eq!(raw.map(|profile| profile.role), Some(AgentRole::Reviewer));
    }

    #[test]
    fn attribution_names_are_trimmed_bounded_and_control_free() {
        assert_eq!(normalize_agent_name("  dev-agent \n").unwrap(), "dev-agent");
        assert!(normalize_agent_name("").is_err());
        assert!(normalize_agent_name("bad\nname").is_err());
        assert!(normalize_agent_name("../escape").is_err());
        assert!(normalize_agent_name(&"a".repeat(MAX_AGENT_NAME_BYTES + 1)).is_err());
    }
}
