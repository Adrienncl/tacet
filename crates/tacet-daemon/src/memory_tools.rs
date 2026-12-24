//! Scoped long-term memory injection and daemon-wired memory tools.
//!
//! Enforces strict scope isolation: a turn running under an agent's profile may
//! read and write only that agent's `effective_memory_scope()` plus the shared
//! `"general"` scope. Another agent's private scope is never visible or
//! writable. Secrets are redacted before any write hits SQLite, and both
//! injected context and tool outputs are strictly bounded.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{json, Value};
use tacet_core::redact::redact_secrets;
use tacet_core::tool::{Tool, ToolSpec};
use tacet_drivers::agents::AgentProfile;
use tacet_store::{MemoryCategory, MemoryEntry, Store, DEFAULT_MEMORY_SCOPE};
use tokio::sync::Mutex;

/// Maximum characters copied from an agent profile's `description` into the
/// per-turn system context.
pub(crate) const MAX_INJECTED_PROFILE_DESCRIPTION_CHARS: usize = 512;
/// Maximum number of long-term memory entries injected into one turn's system
/// context (combined across the agent's private scope and `"general"`).
pub(crate) const MAX_INJECTED_MEMORY_ENTRIES: usize = 12;
/// Maximum characters rendered for a single injected memory entry.
pub(crate) const MAX_INJECTED_MEMORY_ENTRY_CHARS: usize = 240;
/// Maximum total characters for the injected long-term memory section.
pub(crate) const MAX_INJECTED_MEMORY_SECTION_CHARS: usize = 2400;

/// Maximum characters accepted for a `save_memory` tool write.
pub(crate) const MAX_MEMORY_TOOL_CONTENT_CHARS: usize = 2000;
/// Maximum characters accepted for a `recall_memory` search query.
pub(crate) const MAX_MEMORY_TOOL_QUERY_CHARS: usize = 200;
/// Default and maximum number of entries returned by `recall_memory`.
pub(crate) const DEFAULT_MEMORY_TOOL_LIMIT: usize = 8;
pub(crate) const MAX_MEMORY_TOOL_LIMIT: usize = 20;
/// Maximum characters returned by `recall_memory`.
pub(crate) const MAX_MEMORY_TOOL_OUTPUT_CHARS: usize = 4000;

const PROFILE_HEADER: &str = "## Active Agent Profile\n";
const MEMORY_HEADER: &str = "## Scoped Long-Term Memory\n";

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut last_was_space = false;
    for ch in raw.trim().chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
        } else {
            out.push(mapped);
            last_was_space = false;
        }
    }
    truncate_chars(out.trim(), max_chars)
}

fn parse_category(raw: Option<&str>) -> Result<Option<MemoryCategory>, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "fact" => Ok(Some(MemoryCategory::Fact)),
        "lesson" => Ok(Some(MemoryCategory::Lesson)),
        "rule" => Ok(Some(MemoryCategory::Rule)),
        other => Err(format!(
            "invalid category `{other}`; expected one of: fact, lesson, rule"
        )),
    }
}

fn resolve_allowed_scope(requested: Option<&str>, active_scope: &str) -> Result<String, String> {
    let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(active_scope.to_string());
    };
    if raw == active_scope || raw == DEFAULT_MEMORY_SCOPE {
        return Ok(raw.to_string());
    }
    Err(format!(
        "scope `{raw}` is not allowed for active scope `{active_scope}` (only `{active_scope}` or `{DEFAULT_MEMORY_SCOPE}`)"
    ))
}

/// Loads bounded memory entries for the active scope plus `"general"`.
/// Never queries across all scopes (`scope = None`).
pub(crate) fn load_scoped_memory_for_turn(
    store: &Store,
    active_scope: &str,
) -> (Vec<MemoryEntry>, Vec<MemoryEntry>) {
    let scoped = if active_scope != DEFAULT_MEMORY_SCOPE {
        store
            .search_memory_scoped("", None, Some(active_scope), MAX_INJECTED_MEMORY_ENTRIES)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let general = store
        .search_memory_scoped(
            "",
            None,
            Some(DEFAULT_MEMORY_SCOPE),
            MAX_INJECTED_MEMORY_ENTRIES,
        )
        .unwrap_or_default();
    (scoped, general)
}

/// Builds the bounded per-turn system context addendum containing the active
/// agent's profile instructions and its scoped + `"general"` memory entries.
/// Returns `None` when there is nothing to inject so default turns stay byte-identical.
pub(crate) fn format_agent_context_block(
    profile: Option<&AgentProfile>,
    scoped_entries: &[MemoryEntry],
    general_entries: &[MemoryEntry],
) -> Option<String> {
    let mut sections = Vec::new();

    if let Some(profile) = profile {
        let description = profile
            .description
            .as_deref()
            .map(|raw| sanitize_single_line(raw, MAX_INJECTED_PROFILE_DESCRIPTION_CHARS))
            .filter(|s| !s.is_empty());
        if let Some(description) = description {
            let mut block = String::from(PROFILE_HEADER);
            block.push_str(&format!(
                "- Agent: {} (role: {}, memory_scope: {})\n",
                profile.name,
                profile.role.as_str(),
                profile.effective_memory_scope()
            ));
            block.push_str(&format!("- Instructions: {description}"));
            sections.push(block);
        }
    }

    let mut seen_ids = HashSet::new();
    let mut lines = Vec::new();
    let mut used_chars = MEMORY_HEADER.chars().count();
    for entry in scoped_entries.iter().chain(general_entries.iter()) {
        if lines.len() >= MAX_INJECTED_MEMORY_ENTRIES {
            break;
        }
        if !seen_ids.insert(entry.id) {
            continue;
        }
        let body = sanitize_single_line(&entry.content, MAX_INJECTED_MEMORY_ENTRY_CHARS);
        if body.is_empty() {
            continue;
        }
        let line = format!("- [{}|{}] {body}\n", entry.category.as_str(), entry.scope);
        let line_chars = line.chars().count();
        if used_chars + line_chars > MAX_INJECTED_MEMORY_SECTION_CHARS {
            break;
        }
        lines.push(line);
        used_chars += line_chars;
    }

    if !lines.is_empty() {
        let mut block = String::from(MEMORY_HEADER);
        for line in lines {
            block.push_str(&line);
        }
        sections.push(block.trim_end().to_string());
    }

    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n\n"))
    }
}

/// Appends `addendum` to the first `System` message of a turn-local message
/// slice without modifying persisted SQLite history.
pub(crate) fn apply_system_context_addendum(
    base_system_prompt: &str,
    addendum: Option<&str>,
) -> String {
    let Some(addendum) = addendum.map(str::trim).filter(|s| !s.is_empty()) else {
        return base_system_prompt.to_string();
    };
    if base_system_prompt.trim().is_empty() {
        addendum.to_string()
    } else {
        format!("{}\n\n{addendum}", base_system_prompt.trim_end())
    }
}

/// Daemon-wired tool that stores a fact, lesson, or rule in SQLite long-term
/// memory under the active agent's scope or `"general"`, redacting secrets first.
pub(crate) struct SaveMemoryTool {
    store: Arc<Mutex<Store>>,
    active_scope: String,
    source: String,
}

impl SaveMemoryTool {
    pub(crate) fn new(store: Arc<Mutex<Store>>, active_scope: String, source: String) -> Self {
        Self {
            store,
            active_scope,
            source,
        }
    }
}

impl Tool for SaveMemoryTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "save_memory",
            short_description: "Save a durable fact, lesson, or rule into long-term memory scoped to the active agent (or 'general'). Secrets are automatically redacted.",
            parameters_json_schema: r#"{"type":"object","properties":{"content":{"type":"string","description":"Concise fact, lesson, or rule to remember."},"category":{"type":"string","enum":["fact","lesson","rule"],"description":"Memory category (defaults to 'fact')."},"scope":{"type":"string","description":"Optional target scope: active agent scope or 'general'. Defaults to the active agent scope."}},"required":["content"]}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value =
                serde_json::from_str(arguments_json).map_err(|e| format!("Invalid JSON: {e}"))?;
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing or empty 'content' parameter".to_string())?;
            if content.chars().count() > MAX_MEMORY_TOOL_CONTENT_CHARS {
                return Err(format!(
                    "'content' exceeds {MAX_MEMORY_TOOL_CONTENT_CHARS} characters"
                ));
            }
            let category = parse_category(args.get("category").and_then(Value::as_str))?
                .unwrap_or(MemoryCategory::Fact);
            let target_scope = resolve_allowed_scope(
                args.get("scope").and_then(Value::as_str),
                &self.active_scope,
            )?;
            let redacted = redact_secrets(content);
            let was_redacted = redacted != content;

            let mut store = self.store.lock().await;
            let entry = store
                .insert_memory_scoped(category, &redacted, &self.source, &target_scope)
                .map_err(|e| format!("failed to save memory: {e}"))?;

            Ok(json!({
                "id": entry.id,
                "category": entry.category.as_str(),
                "scope": entry.scope,
                "saved": true,
                "redacted": was_redacted,
            })
            .to_string())
        })
    }
}

/// Daemon-wired tool that searches long-term memory strictly within the active
/// agent's scope and `"general"`.
pub(crate) struct RecallMemoryTool {
    store: Arc<Mutex<Store>>,
    active_scope: String,
}

impl RecallMemoryTool {
    pub(crate) fn new(store: Arc<Mutex<Store>>, active_scope: String) -> Self {
        Self {
            store,
            active_scope,
        }
    }
}

impl Tool for RecallMemoryTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "recall_memory",
            short_description: "Search long-term memory entries visible to the active agent (its own memory_scope plus 'general').",
            parameters_json_schema: r#"{"type":"object","properties":{"query":{"type":"string","description":"Optional substring filter (empty returns newest entries)."},"category":{"type":"string","enum":["fact","lesson","rule"],"description":"Optional category filter."},"scope":{"type":"string","description":"Optional scope filter: active agent scope or 'general'."},"limit":{"type":"integer","minimum":1,"maximum":20,"description":"Maximum number of entries to return (default 8)."}}}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value = if arguments_json.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(arguments_json).map_err(|e| format!("Invalid JSON: {e}"))?
            };
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if query.chars().count() > MAX_MEMORY_TOOL_QUERY_CHARS {
                return Err(format!(
                    "'query' exceeds {MAX_MEMORY_TOOL_QUERY_CHARS} characters"
                ));
            }
            let category = parse_category(args.get("category").and_then(Value::as_str))?;
            let explicit_scope = match args.get("scope").and_then(Value::as_str) {
                Some(raw) if !raw.trim().is_empty() => {
                    Some(resolve_allowed_scope(Some(raw), &self.active_scope)?)
                }
                _ => None,
            };
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| usize::try_from(n).unwrap_or(MAX_MEMORY_TOOL_LIMIT))
                .unwrap_or(DEFAULT_MEMORY_TOOL_LIMIT)
                .clamp(1, MAX_MEMORY_TOOL_LIMIT);

            let entries = {
                let store = self.store.lock().await;
                match explicit_scope.as_deref() {
                    Some(scope) => store
                        .search_memory_scoped(query, category, Some(scope), limit)
                        .map_err(|e| format!("failed to recall memory: {e}"))?,
                    None => {
                        let mut combined = if self.active_scope != DEFAULT_MEMORY_SCOPE {
                            store
                                .search_memory_scoped(
                                    query,
                                    category,
                                    Some(&self.active_scope),
                                    limit,
                                )
                                .map_err(|e| format!("failed to recall memory: {e}"))?
                        } else {
                            Vec::new()
                        };
                        let general = store
                            .search_memory_scoped(
                                query,
                                category,
                                Some(DEFAULT_MEMORY_SCOPE),
                                limit,
                            )
                            .map_err(|e| format!("failed to recall memory: {e}"))?;
                        let mut seen: HashSet<i64> = combined.iter().map(|e| e.id).collect();
                        for entry in general {
                            if seen.insert(entry.id) {
                                combined.push(entry);
                            }
                        }
                        combined.sort_by(|a, b| {
                            b.created_at
                                .cmp(&a.created_at)
                                .then_with(|| b.id.cmp(&a.id))
                        });
                        combined.truncate(limit);
                        combined
                    }
                }
            };

            if entries.is_empty() {
                return Ok("No matching memory entries.".to_string());
            }

            let mut out = String::new();
            for entry in entries {
                let body = sanitize_single_line(&entry.content, MAX_INJECTED_MEMORY_ENTRY_CHARS);
                let line = format!(
                    "- #{} [{}|{}] {}\n",
                    entry.id,
                    entry.category.as_str(),
                    entry.scope,
                    body
                );
                if out.chars().count() + line.chars().count() > MAX_MEMORY_TOOL_OUTPUT_CHARS {
                    out.push_str("...(truncated)\n");
                    break;
                }
                out.push_str(&line);
            }
            Ok(out.trim_end().to_string())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tacet_drivers::agents::AgentRole;
    use tacet_drivers::DriverKind;

    fn open_test_store(label: &str) -> Arc<Mutex<Store>> {
        let path = std::env::temp_dir().join(format!(
            "tacet-memory-tools-{label}-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let store = Store::open(&path).expect("open store");
        Arc::new(Mutex::new(store))
    }

    #[test]
    fn format_agent_context_block_bounds_and_dedups() {
        let profile = AgentProfile {
            name: "researcher".to_string(),
            role: AgentRole::Reviewer,
            driver: DriverKind::Opencode,
            model: None,
            allowed_tools: Vec::new(),
            quota_budget: None,
            description: Some("Focus on verified facts.".to_string()),
            memory_scope: Some("research".to_string()),
            permissions: None,
        };
        let scoped = vec![MemoryEntry {
            id: 1,
            category: MemoryCategory::Rule,
            content: "Always cite sources.\nSecond line.".to_string(),
            source: "agent:researcher".to_string(),
            scope: "research".to_string(),
            created_at: 100,
        }];
        let general = vec![
            MemoryEntry {
                id: 1,
                category: MemoryCategory::Rule,
                content: "Duplicate should be skipped.".to_string(),
                source: "user".to_string(),
                scope: "general".to_string(),
                created_at: 99,
            },
            MemoryEntry {
                id: 2,
                category: MemoryCategory::Fact,
                content: "User prefers concise replies.".to_string(),
                source: "user".to_string(),
                scope: "general".to_string(),
                created_at: 98,
            },
        ];

        let block = format_agent_context_block(Some(&profile), &scoped, &general).unwrap();
        assert!(block.contains("## Active Agent Profile"));
        assert!(block.contains("Focus on verified facts."));
        assert!(block.contains("Always cite sources. Second line."));
        assert!(!block.contains("Duplicate should be skipped."));
        assert!(block.contains("User prefers concise replies."));
    }

    #[tokio::test]
    async fn save_memory_redacts_secrets_and_enforces_scope_isolation() {
        let store = open_test_store("redact-scope");
        let tool = SaveMemoryTool::new(
            Arc::clone(&store),
            "alpha".to_string(),
            "agent:alpha".to_string(),
        );

        let err = tool
            .execute_raw(r#"{"content":"x","scope":"beta"}"#)
            .await
            .expect_err("must reject another agent's scope");
        assert!(err.contains("not allowed"));

        let fake_token = ["sk-", "1234567890", "abcdefghijklmnop"].concat();
        let payload = serde_json::json!({
            "content": format!("API token is {fake_token}"),
            "category": "fact"
        })
        .to_string();
        let res = tool
            .execute_raw(&payload)
            .await
            .expect("save should succeed");
        let parsed: Value = serde_json::from_str(&res).unwrap();
        assert_eq!(parsed["scope"], "alpha");
        assert_eq!(parsed["redacted"], true);

        let recall_alpha = RecallMemoryTool::new(Arc::clone(&store), "alpha".to_string());
        let alpha_out = recall_alpha.execute_raw("{}").await.unwrap();
        assert!(!alpha_out.contains(&fake_token));
        assert!(alpha_out.contains("[fact|alpha]"));

        let recall_beta = RecallMemoryTool::new(Arc::clone(&store), "beta".to_string());
        let beta_out = recall_beta.execute_raw("{}").await.unwrap();
        assert_eq!(beta_out, "No matching memory entries.");
        let scope_err = recall_beta
            .execute_raw(r#"{"scope":"alpha"}"#)
            .await
            .expect_err("beta must not read alpha scope");
        assert!(scope_err.contains("not allowed"));
    }
}
