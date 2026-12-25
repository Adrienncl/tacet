//! Multi-agent profiles loaded from `.tacet/agents/*.json` and the structured
//! artifact handoff exchanged between agents of different models.
//!
//! Profiles select a role, one subscription driver, an optional model, the
//! tools an agent may use, and an optional quota budget. Handoffs carry only
//! references to artifacts and bounded reports so one agent's scratchpad never
//! leaks into another agent's conversation context.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tacet_core::permissions::{AgentPermissionRules, PermissionRulesConfig};

use crate::{BotAvatarSpec, DriverError, DriverKind};

/// Maximum UTF-8 byte length of an agent profile description.
pub const MAX_AGENT_DESCRIPTION_BYTES: usize = 512;
/// Maximum UTF-8 byte length of a dedicated memory scope identifier.
pub const MAX_MEMORY_SCOPE_BYTES: usize = 128;

/// Role an agent plays inside a multi-model team.
///
/// `dev`, `reviewer` and `ops` keep their historical meaning. The remaining
/// roles are generalist everyday teammates usable outside Developer Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    Dev,
    Reviewer,
    Ops,
    Generalist,
    Research,
    Inbox,
    Monitor,
    Synthesis,
}

impl AgentRole {
    /// Stable lowercase role label persisted in profiles and audit reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Reviewer => "reviewer",
            Self::Ops => "ops",
            Self::Generalist => "generalist",
            Self::Research => "research",
            Self::Inbox => "inbox",
            Self::Monitor => "monitor",
            Self::Synthesis => "synthesis",
        }
    }

    /// Whether this role is an everyday generalist teammate rather than a
    /// developer-only role (`dev`/`reviewer`/`ops` stay compatible).
    pub const fn is_generalist(self) -> bool {
        matches!(
            self,
            Self::Generalist | Self::Research | Self::Inbox | Self::Monitor | Self::Synthesis
        )
    }
}

/// Ready-to-use generalist teammate presets exposed to the UI/API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralistPreset {
    pub role: AgentRole,
    pub label: String,
    pub description: String,
    pub memory_scope: String,
    pub allowed_tools: Vec<String>,
}

/// Returns the built-in generalist presets (research, inbox triage, monitor,
/// synthesis, operations) without touching the filesystem.
pub fn generalist_presets() -> Vec<GeneralistPreset> {
    vec![
        GeneralistPreset {
            role: AgentRole::Research,
            label: "Recherche".to_string(),
            description: "Researches topics on the web and synthesizes sources.".to_string(),
            memory_scope: "research".to_string(),
            allowed_tools: vec![
                "read_file".to_string(),
                "list_files".to_string(),
                "search_text".to_string(),
                "http_fetch".to_string(),
            ],
        },
        GeneralistPreset {
            role: AgentRole::Inbox,
            label: "Tri d'inbox".to_string(),
            description: "Triages incoming mail, extracts action items and drafts replies."
                .to_string(),
            memory_scope: "inbox".to_string(),
            allowed_tools: vec![
                "read_file".to_string(),
                "search_text".to_string(),
                "http_fetch".to_string(),
            ],
        },
        GeneralistPreset {
            role: AgentRole::Monitor,
            label: "Veille".to_string(),
            description:
                "Monitors sources and routine schedules, surfacing only meaningful changes."
                    .to_string(),
            memory_scope: "monitor".to_string(),
            allowed_tools: vec![
                "read_file".to_string(),
                "search_text".to_string(),
                "http_fetch".to_string(),
            ],
        },
        GeneralistPreset {
            role: AgentRole::Synthesis,
            label: "Synthèse".to_string(),
            description: "Synthesizes notes, documents and team handoffs into concise briefs."
                .to_string(),
            memory_scope: "synthesis".to_string(),
            allowed_tools: vec!["read_file".to_string(), "search_text".to_string()],
        },
        GeneralistPreset {
            role: AgentRole::Ops,
            label: "Opérations".to_string(),
            description: "Handles operational follow-ups with strict permissions.".to_string(),
            memory_scope: "ops".to_string(),
            allowed_tools: vec![
                "read_file".to_string(),
                "list_files".to_string(),
                "search_text".to_string(),
                "run_shell".to_string(),
            ],
        },
    ]
}

fn validate_profile_identifier(raw: &str, field: &str) -> Result<(), DriverError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_MEMORY_SCOPE_BYTES
        || matches!(trimmed, "." | "..")
        || trimmed.starts_with('.')
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
    {
        return Err(DriverError::Io(format!(
            "agent profile {field} must be non-empty, bounded and free of separators or control characters"
        )));
    }
    Ok(())
}

/// Extracts unique `@mention` recipient names from a message in first-seen
/// order. Mentions are ASCII identifiers bounded to 128 bytes; an `@` inside
/// an email-like token (preceded by a word character) is ignored.
pub fn extract_mentions(text: &str) -> Vec<String> {
    const MAX_NAME_BYTES: usize = 128;
    let bytes = text.as_bytes();
    let mut mentions: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'@' {
            index += 1;
            continue;
        }
        let boundary = text[..index]
            .chars()
            .next_back()
            .is_none_or(|ch| !(ch.is_alphanumeric() || matches!(ch, '_' | '.' | '-' | '+' | '@')));
        if !boundary {
            index += 1;
            continue;
        }
        let start = index + 1;
        let mut end = start;
        while end < bytes.len() {
            let byte = bytes[end];
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.') {
                end += 1;
            } else {
                break;
            }
        }
        let mut candidate = &text[start..end];
        while let Some(stripped) = candidate.strip_suffix('.') {
            candidate = stripped;
        }
        let valid = !candidate.is_empty()
            && candidate.len() <= MAX_NAME_BYTES
            && candidate
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_');
        if valid && !mentions.iter().any(|existing| existing == candidate) {
            mentions.push(candidate.to_string());
        }
        index = end.max(index + 1);
    }
    mentions
}

/// One named agent definition stored in `.tacet/agents/<name>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProfile {
    pub name: String,
    pub role: AgentRole,
    pub driver: DriverKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    /// Optional per-agent cap expressed in the driver's quota units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_budget: Option<u64>,
    /// Short human-readable description of the teammate's specialty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Dedicated long-term memory scope; defaults to the profile name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_scope: Option<String>,
    /// Scoped tool permissions embedded in the profile. External per-agent
    /// rules in `.tacet/permissions.json` keep precedence when both exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<AgentPermissionRules>,
    /// Procedural 2.5D merino-knit avatar specification. Defaults to a
    /// deterministic [`BotAvatarSpec::from_name`] when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<BotAvatarSpec>,
}

impl AgentProfile {
    /// Parses one agent profile JSON document and validates its fields.
    pub fn from_json(json: &str) -> Result<Self, DriverError> {
        let profile: Self = serde_json::from_str(json)
            .map_err(|error| DriverError::Io(format!("invalid agent profile: {error}")))?;
        profile.validate()?;
        Ok(profile)
    }

    /// Rejects blank names, model names, descriptions, memory scopes, tool
    /// entries and invalid scoped permissions.
    pub fn validate(&self) -> Result<(), DriverError> {
        validate_profile_identifier(&self.name, "name")?;
        if self
            .model
            .as_deref()
            .is_some_and(|model| model.trim().is_empty())
        {
            return Err(DriverError::Io(format!(
                "agent profile '{}' has an empty model",
                self.name
            )));
        }
        if self.allowed_tools.iter().any(|tool| tool.trim().is_empty()) {
            return Err(DriverError::Io(format!(
                "agent profile '{}' has an empty tool name",
                self.name
            )));
        }
        if let Some(description) = self.description.as_deref() {
            let trimmed = description.trim();
            if trimmed.is_empty()
                || description.len() > MAX_AGENT_DESCRIPTION_BYTES
                || description.chars().any(char::is_control)
            {
                return Err(DriverError::Io(format!(
                    "agent profile '{}' has an invalid description",
                    self.name
                )));
            }
        }
        if let Some(scope) = self.memory_scope.as_deref() {
            validate_profile_identifier(scope, "memory_scope").map_err(|_| {
                DriverError::Io(format!(
                    "agent profile '{}' has an invalid memory_scope",
                    self.name
                ))
            })?;
        }
        if let Some(permissions) = self.permissions.as_ref() {
            for rule in permissions.allow.iter().chain(permissions.deny.iter()) {
                if rule.tool.trim().is_empty()
                    || rule.prefix.as_deref().is_some_and(|prefix| {
                        prefix.is_empty() || prefix.chars().any(char::is_control)
                    })
                {
                    return Err(DriverError::Io(format!(
                        "agent profile '{}' has an invalid permission rule",
                        self.name
                    )));
                }
            }
        }
        if let Some(avatar) = self.avatar.as_ref() {
            avatar.validate().map_err(|error| {
                DriverError::Io(format!(
                    "agent profile '{}' has an invalid avatar: {error}",
                    self.name
                ))
            })?;
        }
        Ok(())
    }

    /// Returns the explicit avatar specification or generates the deterministic
    /// 2.5D merino-knit avatar derived from the profile name.
    pub fn effective_avatar(&self) -> BotAvatarSpec {
        self.avatar
            .clone()
            .unwrap_or_else(|| BotAvatarSpec::from_name(&self.name))
    }

    /// Returns a copy of this profile with `avatar` populated using
    /// [`Self::effective_avatar`].
    pub fn with_resolved_avatar(mut self) -> Self {
        if self.avatar.is_none() {
            self.avatar = Some(BotAvatarSpec::from_name(&self.name));
        }
        self
    }

    /// Returns the dedicated long-term memory scope, defaulting to the profile
    /// name so every teammate gets isolated memory even without an explicit
    /// `memory_scope` field.
    pub fn effective_memory_scope(&self) -> String {
        self.memory_scope
            .as_deref()
            .map(str::trim)
            .filter(|scope| !scope.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.name.trim().to_string())
    }

    /// Serializes this profile deterministically for `.tacet/agents/<name>.json`.
    pub fn to_json_pretty(&self) -> Result<String, DriverError> {
        serde_json::to_string_pretty(self)
            .map(|json| format!("{json}\n"))
            .map_err(|error| DriverError::Io(format!("failed to serialize agent profile: {error}")))
    }

    /// Merges the profile's scoped permissions into `rules` when no explicit
    /// per-agent entry already exists in `.tacet/permissions.json`.
    pub fn scoped_permission_rules(
        &self,
        rules: Option<PermissionRulesConfig>,
    ) -> PermissionRulesConfig {
        let mut rules = rules.unwrap_or_default();
        if let Some(permissions) = self.permissions.as_ref() {
            rules
                .agents
                .entry(self.name.clone())
                .or_insert_with(|| permissions.clone());
        }
        rules
    }

    /// Validates that this profile is a `reviewer` whose driver and model
    /// differ from the author profile.
    pub fn validate_as_reviewer_of(&self, author: &AgentProfile) -> Result<(), DriverError> {
        if self.role != AgentRole::Reviewer {
            return Err(DriverError::Refused(format!(
                "agent profile '{}' is not a reviewer",
                self.name
            )));
        }
        crate::review::validate_reviewer_distinct(
            author.driver,
            author.model.as_deref(),
            self.driver,
            self.model.as_deref(),
        )
    }
}

/// Named agent profiles loaded from a `.tacet/agents` directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentsConfig {
    profiles: BTreeMap<String, AgentProfile>,
}

impl AgentsConfig {
    /// Builds a config from profiles, rejecting invalid or duplicate names.
    pub fn from_profiles(profiles: Vec<AgentProfile>) -> Result<Self, DriverError> {
        let mut map = BTreeMap::new();
        for profile in profiles {
            profile.validate()?;
            if map.contains_key(&profile.name) {
                return Err(DriverError::Io(format!(
                    "duplicate agent profile name '{}'",
                    profile.name
                )));
            }
            map.insert(profile.name.clone(), profile);
        }
        Ok(Self { profiles: map })
    }

    /// Loads every `*.json` profile in `dir`, sorted by file path.
    pub fn load_dir(dir: &Path) -> Result<Self, DriverError> {
        let entries = std::fs::read_dir(dir).map_err(|error| {
            DriverError::Io(format!("failed to read {}: {error}", dir.display()))
        })?;
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                DriverError::Io(format!("failed to read {}: {error}", dir.display()))
            })?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("json") && path.is_file() {
                files.push(path);
            }
        }
        files.sort();
        let mut profiles = Vec::with_capacity(files.len());
        for path in files {
            let content = std::fs::read_to_string(&path).map_err(|error| {
                DriverError::Io(format!("failed to read {}: {error}", path.display()))
            })?;
            let profile: AgentProfile = serde_json::from_str(&content).map_err(|error| {
                DriverError::Io(format!("invalid agent profile {}: {error}", path.display()))
            })?;
            profiles.push(profile);
        }
        Self::from_profiles(profiles)
    }

    /// Returns the profile for `name`, if configured.
    pub fn get(&self, name: &str) -> Option<&AgentProfile> {
        self.profiles.get(name)
    }

    /// Iterates profiles ordered by name.
    pub fn iter(&self) -> impl Iterator<Item = &AgentProfile> {
        self.profiles.values()
    }

    /// Number of configured agent profiles.
    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    /// Whether no profile is configured.
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }
}

/// Reference to one artifact or report produced for a handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffArtifact {
    /// Artifact kind such as `diff`, `report`, `file`, or `test-log`.
    pub kind: String,
    /// Relative path or vault identifier of the artifact.
    pub location: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Structured envelope exchanged between two agents of different models.
///
/// Both sides exchange artifact references and bounded reports rather than
/// raw chat or scratchpads, so the receiver starts with clean context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHandoff {
    pub from_agent: String,
    pub to_agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_model: Option<String>,
    /// Short request or purpose of the handoff.
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<HandoffArtifact>,
    /// Bounded report from the sender.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
}

impl AgentHandoff {
    /// Serializes the envelope as JSON for artifact storage or transport.
    pub fn to_json(&self) -> Result<String, DriverError> {
        serde_json::to_string(self)
            .map_err(|error| DriverError::Io(format!("failed to serialize agent handoff: {error}")))
    }

    /// Parses a JSON handoff and validates its required fields.
    pub fn from_json(json: &str) -> Result<Self, DriverError> {
        let handoff: Self = serde_json::from_str(json)
            .map_err(|error| DriverError::Io(format!("invalid agent handoff: {error}")))?;
        handoff.validate()?;
        Ok(handoff)
    }

    /// Validates that sender, receiver, and summary are non-empty.
    pub fn validate(&self) -> Result<(), DriverError> {
        for (label, value) in [
            ("from_agent", self.from_agent.as_str()),
            ("to_agent", self.to_agent.as_str()),
            ("summary", self.summary.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(DriverError::Io(format!(
                    "agent handoff {label} must not be empty"
                )));
            }
        }
        Ok(())
    }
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
            std::env::temp_dir().join(format!("tacet-agents-{tag}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_json(dir: &Path, file: &str, content: &str) {
        std::fs::write(dir.join(file), content).unwrap();
    }

    const DEV_JSON: &str = r#"{
        "name": "deepseek-dev",
        "role": "dev",
        "driver": "opencode",
        "model": "deepseek-v4",
        "allowed_tools": ["read_file", "write_file", "edit_file", "run_shell"],
        "quota_budget": 5
    }"#;

    const REVIEWER_JSON: &str = r#"{
        "name": "gemini-reviewer",
        "role": "reviewer",
        "driver": "agy",
        "model": "gemini-2.5-pro",
        "allowed_tools": ["read_file", "search_text"]
    }"#;

    #[test]
    fn loads_multiple_agent_profiles_from_directory() {
        let dir = temp_agents_dir("load");
        write_json(&dir, "01-dev.json", DEV_JSON);
        write_json(&dir, "02-reviewer.json", REVIEWER_JSON);
        std::fs::write(dir.join("notes.txt"), "ignored fixture").unwrap();

        let config = AgentsConfig::load_dir(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(config.len(), 2);
        assert!(!config.is_empty());
        let dev = config.get("deepseek-dev").unwrap();
        assert_eq!(dev.role, AgentRole::Dev);
        assert_eq!(dev.driver, DriverKind::Opencode);
        assert_eq!(dev.model.as_deref(), Some("deepseek-v4"));
        assert_eq!(
            dev.allowed_tools,
            vec!["read_file", "write_file", "edit_file", "run_shell"]
        );
        assert_eq!(dev.quota_budget, Some(5));

        let reviewer = config.get("gemini-reviewer").unwrap();
        assert_eq!(reviewer.role, AgentRole::Reviewer);
        assert_eq!(reviewer.driver, DriverKind::Agy);
        assert!(reviewer.allowed_tools.contains(&"search_text".to_string()));
        assert_eq!(reviewer.quota_budget, None);
        assert_eq!(
            config
                .iter()
                .map(|profile| profile.name.as_str())
                .collect::<Vec<_>>(),
            vec!["deepseek-dev", "gemini-reviewer"]
        );
    }

    #[test]
    fn rejects_invalid_agent_profiles() {
        assert!(
            AgentProfile::from_json(r#"{"name": " ", "role": "dev", "driver": "claude"}"#).is_err()
        );
        assert!(AgentProfile::from_json(
            r#"{"name": "a", "role": "architect", "driver": "claude"}"#
        )
        .is_err());
        assert!(AgentProfile::from_json(r#"{"name": "a", "role": "ops", "driver": ""}"#).is_err());
        assert!(AgentProfile::from_json(r#"{"name": "a", "role": "ops"}"#).is_err());
        assert!(AgentProfile::from_json(
            r#"{"name": "a", "role": "ops", "driver": "codex", "allowed_tools": [""]}"#
        )
        .is_err());
        assert!(AgentProfile::from_json(
            r#"{"name": "a", "role": "ops", "driver": "codex", "model": " "}"#
        )
        .is_err());
    }

    #[test]
    fn reviewer_profile_is_refused_when_it_shares_author_model_or_driver() {
        let author = AgentProfile::from_json(DEV_JSON).unwrap();
        let reviewer = AgentProfile::from_json(REVIEWER_JSON).unwrap();
        reviewer.validate_as_reviewer_of(&author).unwrap();

        let same_model = AgentProfile::from_json(
            r#"{"name":"reviewer-a","role":"reviewer","driver":"agy","model":"deepseek-v4"}"#,
        )
        .unwrap();
        assert!(matches!(
            same_model.validate_as_reviewer_of(&author),
            Err(DriverError::Refused(_))
        ));

        let same_driver = AgentProfile::from_json(
            r#"{"name":"reviewer-b","role":"reviewer","driver":"opencode","model":"gemini-2.5-pro"}"#,
        )
        .unwrap();
        assert!(matches!(
            same_driver.validate_as_reviewer_of(&author),
            Err(DriverError::Refused(_))
        ));

        let dev_reviewer = AgentProfile::from_json(DEV_JSON).unwrap();
        assert!(dev_reviewer.validate_as_reviewer_of(&author).is_err());
    }

    #[test]
    fn rejects_duplicate_agent_names_across_files() {
        let dir = temp_agents_dir("duplicate");
        write_json(&dir, "a.json", DEV_JSON);
        write_json(&dir, "b.json", DEV_JSON);

        let result = AgentsConfig::load_dir(&dir);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(matches!(result, Err(DriverError::Io(message)) if message.contains("duplicate")));
    }

    #[test]
    fn agent_handoff_roundtrips_through_json() {
        let handoff = AgentHandoff {
            from_agent: "deepseek-dev".to_string(),
            to_agent: "gemini-reviewer".to_string(),
            from_model: Some("deepseek-v4".to_string()),
            to_model: Some("gemini-2.5-pro".to_string()),
            summary: "Review issue 187 changes before opening the PR".to_string(),
            artifacts: vec![HandoffArtifact {
                kind: "diff".to_string(),
                location: "handoff/issue-187.patch".to_string(),
                summary: Some("Working tree diff against main".to_string()),
            }],
            report: Some("fmt, clippy, and workspace tests are green".to_string()),
        };

        let json = handoff.to_json().unwrap();
        let parsed = AgentHandoff::from_json(&json).unwrap();
        assert_eq!(parsed, handoff);

        let mut invalid = handoff.clone();
        invalid.from_agent = " ".to_string();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn generalist_profile_supports_description_scope_and_scoped_permissions() {
        let profile = AgentProfile::from_json(
            r#"{
                "name": "research",
                "role": "research",
                "driver": "opencode",
                "model": "deepseek-v4",
                "description": "Synthesizes web research into briefs",
                "memory_scope": "research-memory",
                "permissions": {
                    "allow": [{"tool": "http_fetch", "prefix": "https://example.com"}],
                    "deny": [{"tool": "run_shell"}]
                }
            }"#,
        )
        .unwrap();
        assert_eq!(profile.role, AgentRole::Research);
        assert!(profile.role.is_generalist());
        assert_eq!(profile.effective_memory_scope(), "research-memory");
        let permissions = profile.permissions.as_ref().unwrap();
        assert_eq!(permissions.allow.len(), 1);
        assert_eq!(permissions.deny.len(), 1);

        let rules = profile.scoped_permission_rules(None);
        assert!(rules.agents.contains_key("research"));

        let legacy = AgentProfile::from_json(DEV_JSON).unwrap();
        assert_eq!(legacy.role, AgentRole::Dev);
        assert_eq!(legacy.description, None);
        assert_eq!(legacy.effective_memory_scope(), "deepseek-dev");

        assert!(AgentProfile::from_json(
            r#"{"name":"a","role":"research","driver":"opencode","description":" "}"#
        )
        .is_err());
        assert!(AgentProfile::from_json(
            r#"{"name":"a","role":"research","driver":"opencode","memory_scope":"../escape"}"#
        )
        .is_err());
        assert!(AgentProfile::from_json(
            r#"{"name":"a","role":"research","driver":"opencode","permissions":{"allow":[{"tool":" "}]}}"#
        )
        .is_err());
    }

    #[test]
    fn mention_extraction_ignores_emails_dedupes_and_keeps_order() {
        assert_eq!(
            extract_mentions(
                "Bonjour @research, demande à @inbox-triage et @research de relire @synthesis."
            ),
            vec![
                "research".to_string(),
                "inbox-triage".to_string(),
                "synthesis".to_string()
            ]
        );
        assert!(extract_mentions("contact user@example.com").is_empty());
        assert_eq!(
            extract_mentions("(@monitor) @@@ @_ops"),
            vec!["monitor".to_string(), "_ops".to_string()]
        );
        assert!(extract_mentions("plain message").is_empty());
    }

    #[test]
    fn generalist_presets_are_available() {
        let presets = generalist_presets();
        assert_eq!(presets.len(), 5);
        for preset in &presets {
            assert!(preset.role.is_generalist() || preset.role == AgentRole::Ops);
            assert!(!preset.label.is_empty());
            assert!(!preset.description.is_empty());
            assert!(!preset.memory_scope.is_empty());
        }
    }
}
