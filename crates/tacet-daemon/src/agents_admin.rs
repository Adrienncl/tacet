//! Teammate profile CRUD, presets and `@mention` routing helpers.
//!
//! Profiles remain plain `.tacet/agents/*.json` files so existing
//! `dev`/`reviewer`/`ops` workflows keep working unchanged. Writes are
//! bounded, validated and atomic; every mutation is audited by the caller.

use std::fs;
use std::path::{Path, PathBuf};

use tacet_drivers::agents::{extract_mentions, generalist_presets, AgentProfile, GeneralistPreset};

use crate::team::{normalize_agent_name, MAX_TEAM_AGENTS};

/// Maximum profile file size matching the team loader bound.
pub(crate) const MAX_AGENT_FILE_BYTES: usize = 8 * 1024;

/// Safe CRUD failure categories mapped to HTTP status codes by the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProfileError {
    NotFound,
    Conflict,
    Limit,
    TooLarge,
    Invalid(String),
    Io,
}

fn profile_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("json") && path.is_file()
        })
        .collect();
    files.sort();
    files
}

fn read_profile_file(path: &Path) -> Option<AgentProfile> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_AGENT_FILE_BYTES as u64 {
        return None;
    }
    let content = fs::read_to_string(path).ok()?;
    AgentProfile::from_json(&content).ok()
}

/// Lists every valid, uniquely named profile in `dir`, sorted by name.
pub(crate) fn list_profiles(dir: &Path) -> Vec<AgentProfile> {
    let mut profiles = Vec::new();
    for path in profile_files(dir) {
        if profiles.len() >= MAX_TEAM_AGENTS {
            break;
        }
        let Some(profile) = read_profile_file(&path) else {
            continue;
        };
        if profiles
            .iter()
            .any(|existing: &AgentProfile| existing.name == profile.name)
        {
            continue;
        }
        profiles.push(profile);
    }
    profiles.sort_by(|left, right| left.name.cmp(&right.name));
    profiles
}

/// Loads one validated profile by normalized name.
pub(crate) fn get_profile(dir: &Path, name: &str) -> Result<Option<AgentProfile>, ProfileError> {
    let name =
        normalize_agent_name(name).map_err(|message| ProfileError::Invalid(message.into()))?;
    Ok(list_profiles(dir)
        .into_iter()
        .find(|profile| profile.name == name))
}

fn profile_path_for(dir: &Path, name: &str) -> Result<PathBuf, ProfileError> {
    let name =
        normalize_agent_name(name).map_err(|message| ProfileError::Invalid(message.into()))?;
    Ok(dir.join(format!("{name}.json")))
}

fn write_profile_atomic(path: &Path, profile: &AgentProfile) -> Result<(), ProfileError> {
    profile
        .validate()
        .map_err(|error| ProfileError::Invalid(error.to_string()))?;
    let content = profile
        .to_json_pretty()
        .map_err(|error| ProfileError::Invalid(error.to_string()))?;
    if content.len() > MAX_AGENT_FILE_BYTES {
        return Err(ProfileError::TooLarge);
    }
    let Some(parent) = path.parent() else {
        return Err(ProfileError::Io);
    };
    fs::create_dir_all(parent).map_err(|_| ProfileError::Io)?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("agent"),
        std::process::id()
    ));
    fs::write(&tmp, content.as_bytes()).map_err(|_| ProfileError::Io)?;
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(ProfileError::Io);
    }
    Ok(())
}

/// Validates and creates a new profile file, rejecting duplicate names.
pub(crate) fn create_profile(
    dir: &Path,
    profile: AgentProfile,
) -> Result<AgentProfile, ProfileError> {
    profile
        .validate()
        .map_err(|error| ProfileError::Invalid(error.to_string()))?;
    let name = normalize_agent_name(&profile.name)
        .map_err(|message| ProfileError::Invalid(message.into()))?;
    if name != profile.name {
        return Err(ProfileError::Invalid(
            "agent profile name must be trimmed".to_string(),
        ));
    }
    if list_profiles(dir)
        .iter()
        .any(|existing| existing.name == name)
    {
        return Err(ProfileError::Conflict);
    }
    if list_profiles(dir).len() >= MAX_TEAM_AGENTS {
        return Err(ProfileError::Limit);
    }
    let path = profile_path_for(dir, &name)?;
    if path.exists() {
        return Err(ProfileError::Conflict);
    }
    write_profile_atomic(&path, &profile)?;
    Ok(profile)
}

/// Replaces the file of an existing profile after validation.
pub(crate) fn update_profile(
    dir: &Path,
    name: &str,
    profile: AgentProfile,
) -> Result<AgentProfile, ProfileError> {
    let name =
        normalize_agent_name(name).map_err(|message| ProfileError::Invalid(message.into()))?;
    if profile.name != name {
        return Err(ProfileError::Invalid(
            "profile name must match the route name".to_string(),
        ));
    }
    profile
        .validate()
        .map_err(|error| ProfileError::Invalid(error.to_string()))?;
    let mut target = None;
    for path in profile_files(dir) {
        if read_profile_file(&path).is_some_and(|existing| existing.name == name) {
            target = Some(path);
            break;
        }
    }
    let Some(path) = target else {
        return Err(ProfileError::NotFound);
    };
    write_profile_atomic(&path, &profile)?;
    Ok(profile)
}

/// Deletes the file backing an existing profile.
pub(crate) fn delete_profile(dir: &Path, name: &str) -> Result<(), ProfileError> {
    let name =
        normalize_agent_name(name).map_err(|message| ProfileError::Invalid(message.into()))?;
    let mut target = None;
    for path in profile_files(dir) {
        if read_profile_file(&path).is_some_and(|existing| existing.name == name) {
            target = Some(path);
            break;
        }
    }
    let Some(path) = target else {
        return Err(ProfileError::NotFound);
    };
    fs::remove_file(path).map_err(|_| ProfileError::Io)
}

/// Built-in generalist teammate presets exposed by `GET /v1/agents/presets`.
pub(crate) fn presets() -> Vec<GeneralistPreset> {
    generalist_presets()
}

/// Structured routing result for one prompt containing optional `@mentions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MentionRouting {
    /// Every valid mentioned profile name in first-seen order.
    pub mentions: Vec<String>,
    /// Effective responder profile (`mentions[0]` when present, else the
    /// explicit `agent` attribution).
    pub effective_agent: Option<String>,
    /// Structured handoff sender label (`user` or the explicit sender agent).
    pub from_agent: String,
}

/// Resolves `@mention` routing against the configured roster. Mentions are
/// validated against existing profiles and fail explicitly when unknown.
pub(crate) fn resolve_mention_routing(
    dir: &Path,
    prompt: &str,
    explicit_agent: Option<&str>,
) -> Result<MentionRouting, String> {
    let explicit = match explicit_agent
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        None => None,
        Some(raw) => Some(normalize_agent_name(raw)?),
    };
    let mentions = extract_mentions(prompt);
    if mentions.is_empty() {
        return Ok(MentionRouting {
            mentions,
            effective_agent: explicit,
            from_agent: "user".to_string(),
        });
    }
    let profiles = list_profiles(dir);
    if profiles.is_empty() {
        return Err(format!(
            "unknown_agent: mention `{}` is not configured in the team roster",
            mentions[0]
        ));
    }
    let mut resolved = Vec::with_capacity(mentions.len());
    for mention in mentions {
        let normalized = normalize_agent_name(&mention)
            .map_err(|message| format!("invalid_agent: {message}"))?;
        if !profiles.iter().any(|profile| profile.name == normalized) {
            return Err(format!(
                "unknown_agent: mention `{normalized}` is not configured in the team roster"
            ));
        }
        resolved.push(normalized);
    }
    let effective = resolved[0].clone();
    let from_agent = match explicit {
        Some(explicit) if explicit != effective => explicit,
        _ => "user".to_string(),
    };
    Ok(MentionRouting {
        mentions: resolved,
        effective_agent: Some(effective),
        from_agent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tacet_drivers::agents::AgentRole;
    use tacet_drivers::DriverKind;

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "tacet-agents-admin-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample(name: &str, role: AgentRole) -> AgentProfile {
        AgentProfile {
            name: name.to_string(),
            role,
            driver: DriverKind::Opencode,
            model: Some("deepseek-v4".to_string()),
            allowed_tools: vec!["read_file".to_string()],
            quota_budget: Some(4),
            description: Some("Everyday teammate".to_string()),
            memory_scope: Some(format!("scope-{name}")),
            permissions: None,
            avatar: None,
        }
    }

    #[test]
    fn crud_creates_updates_lists_and_deletes_profiles() {
        let dir = temp_dir("crud");
        let created = create_profile(&dir, sample("research", AgentRole::Research)).unwrap();
        assert_eq!(created.role, AgentRole::Research);
        assert_eq!(list_profiles(&dir).len(), 1);

        let mut updated = created.clone();
        updated.description = Some("Updated description".to_string());
        update_profile(&dir, "research", updated.clone()).unwrap();
        assert_eq!(
            get_profile(&dir, "research").unwrap().unwrap().description,
            Some("Updated description".to_string())
        );
        assert!(matches!(
            create_profile(&dir, sample("research", AgentRole::Research)),
            Err(ProfileError::Conflict)
        ));
        delete_profile(&dir, "research").unwrap();
        assert!(get_profile(&dir, "research").unwrap().is_none());
        assert!(matches!(
            delete_profile(&dir, "research"),
            Err(ProfileError::NotFound)
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mention_routing_resolves_known_profiles_and_rejects_unknown() {
        let dir = temp_dir("mentions");
        create_profile(&dir, sample("research", AgentRole::Research)).unwrap();
        create_profile(&dir, sample("inbox", AgentRole::Inbox)).unwrap();

        let route =
            resolve_mention_routing(&dir, "Bonjour @research et @inbox, synthétisez svp", None)
                .unwrap();
        assert_eq!(route.mentions, vec!["research", "inbox"]);
        assert_eq!(route.effective_agent.as_deref(), Some("research"));
        assert_eq!(route.from_agent, "user");

        let relay = resolve_mention_routing(
            &dir,
            "@inbox prépare un brouillon pour @research",
            Some("research"),
        )
        .unwrap();
        assert_eq!(relay.mentions, vec!["inbox", "research"]);
        assert_eq!(relay.effective_agent.as_deref(), Some("inbox"));
        assert_eq!(relay.from_agent, "research");

        let unknown = resolve_mention_routing(&dir, "ping @ghost", None).unwrap_err();
        assert!(unknown.contains("unknown_agent"));
        let email = resolve_mention_routing(&dir, "contact user@example.com", None).unwrap();
        assert!(email.mentions.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn presets_cover_generalist_roles_and_generalist_flag() {
        let presets = presets();
        assert!(presets
            .iter()
            .any(|preset| preset.role == AgentRole::Research));
        assert!(presets.iter().any(|preset| preset.role == AgentRole::Inbox));
        assert!(presets
            .iter()
            .any(|preset| preset.role == AgentRole::Monitor));
        assert!(presets
            .iter()
            .any(|preset| preset.role == AgentRole::Synthesis));
        assert!(AgentRole::Research.is_generalist());
        assert!(!AgentRole::Dev.is_generalist());
        for role in [
            AgentRole::Dev,
            AgentRole::Reviewer,
            AgentRole::Ops,
            AgentRole::Generalist,
            AgentRole::Research,
            AgentRole::Inbox,
            AgentRole::Monitor,
            AgentRole::Synthesis,
        ] {
            assert_eq!(
                role.as_str(),
                match role {
                    AgentRole::Dev => "dev",
                    AgentRole::Reviewer => "reviewer",
                    AgentRole::Ops => "ops",
                    AgentRole::Generalist => "generalist",
                    AgentRole::Research => "research",
                    AgentRole::Inbox => "inbox",
                    AgentRole::Monitor => "monitor",
                    AgentRole::Synthesis => "synthesis",
                }
            );
        }
    }
}
