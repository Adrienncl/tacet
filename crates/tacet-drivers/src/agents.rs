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

use crate::{DriverError, DriverKind};

/// Role an agent plays inside a multi-model team.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    Dev,
    Reviewer,
    Ops,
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
}

impl AgentProfile {
    /// Parses one agent profile JSON document and validates its fields.
    pub fn from_json(json: &str) -> Result<Self, DriverError> {
        let profile: Self = serde_json::from_str(json)
            .map_err(|error| DriverError::Io(format!("invalid agent profile: {error}")))?;
        profile.validate()?;
        Ok(profile)
    }

    /// Rejects blank names, model names, and tool entries.
    pub fn validate(&self) -> Result<(), DriverError> {
        if self.name.trim().is_empty() {
            return Err(DriverError::Io(
                "agent profile name must not be empty".to_string(),
            ));
        }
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
        Ok(())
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
}
