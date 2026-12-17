//! Repository instructions loader with deterministic system-budget capping.
//!
//! Automatically discovers repository-level agent instructions (`AGENTS.md`,
//! falling back to `.tacet/instructions.md`) while refusing to follow symlinks
//! and bounding the composed system prompt to the reserved system share of the
//! configured context token budget.

use std::fs;
use std::path::Path;

use crate::context::{tokens_to_chars, ContextBudget};
use crate::skills::discover_skills;

/// Primary repository instructions file name at the workspace root.
pub const AGENTS_MD_FILE: &str = "AGENTS.md";
/// Fallback repository instructions relative path.
pub const FALLBACK_INSTRUCTIONS_PATH: &str = ".tacet/instructions.md";
/// Notice appended when repository instructions are truncated to fit the budget.
pub const TRUNCATED_NOTICE: &str = "[truncated to system budget]";
/// Header prefixed to the compact on-demand skill catalog.
pub const SKILLS_CATALOG_HEADER: &str =
    "\n\nAvailable skills (.tacet/skills/*.md; use read_skill(name) for full content):\n";

/// Returns the reserved system-prompt character budget for a total context token budget.
pub fn system_prompt_char_budget(context_token_budget: usize) -> usize {
    let budget = ContextBudget::new(context_token_budget, 0);
    tokens_to_chars(budget.system_tokens)
}

/// Composes `base_prompt` with repository instructions loaded from `workspace_root`,
/// bounded to the system share of `context_token_budget`.
///
/// Lookup order:
/// 1. `<workspace_root>/AGENTS.md`
/// 2. `<workspace_root>/.tacet/instructions.md`
///
/// Symlinks (including a symlinked `.tacet` directory) are rejected. If neither
/// file exists or the loaded file is empty/whitespace-only, `base_prompt` is
/// returned unchanged.
pub fn compose_system_prompt(
    base_prompt: &str,
    workspace_root: &Path,
    context_token_budget: usize,
) -> String {
    let max_chars = system_prompt_char_budget(context_token_budget);
    compose_system_prompt_with_char_budget(base_prompt, workspace_root, max_chars)
}

/// Composes `base_prompt` with repository instructions from `workspace_root`,
/// bounded to `max_chars` Unicode scalar values.
pub fn compose_system_prompt_with_char_budget(
    base_prompt: &str,
    workspace_root: &Path,
    max_chars: usize,
) -> String {
    let Some((source_label, content)) = load_repo_instructions(workspace_root) else {
        return append_skills_catalog(base_prompt.to_string(), workspace_root, max_chars);
    };

    let header = format!("\n\nRepository instructions ({source_label}):\n");
    let prefix_chars = base_prompt.chars().count() + header.chars().count();
    let content_chars = content.chars().count();

    if prefix_chars.saturating_add(content_chars) <= max_chars {
        return append_skills_catalog(
            format!("{base_prompt}{header}{content}"),
            workspace_root,
            max_chars,
        );
    }

    let notice_suffix = format!("\n{TRUNCATED_NOTICE}");
    let notice_chars = notice_suffix.chars().count();
    let Some(available_chars) = max_chars.checked_sub(prefix_chars.saturating_add(notice_chars))
    else {
        return append_skills_catalog(base_prompt.to_string(), workspace_root, max_chars);
    };

    let truncated = truncate_chars(&content, available_chars).trim_end();
    append_skills_catalog(
        format!("{base_prompt}{header}{truncated}{notice_suffix}"),
        workspace_root,
        max_chars,
    )
}

/// Appends only compact skill names + one-line summaries that fit in budget.
fn append_skills_catalog(mut prompt: String, workspace_root: &Path, max_chars: usize) -> String {
    let skills = discover_skills(workspace_root);
    let used = prompt
        .chars()
        .count()
        .saturating_add(SKILLS_CATALOG_HEADER.chars().count());
    let Some(mut remaining) = max_chars.checked_sub(used) else {
        return prompt;
    };
    let mut added = false;
    for skill in skills {
        let line = format!("- {}: {}\n", skill.name, skill.summary);
        let line_chars = line.chars().count();
        if line_chars > remaining {
            break;
        }
        if !added {
            prompt.push_str(SKILLS_CATALOG_HEADER);
            added = true;
        }
        prompt.push_str(&line);
        remaining -= line_chars;
    }
    prompt
}

fn load_repo_instructions(workspace_root: &Path) -> Option<(&'static str, String)> {
    let primary_path = workspace_root.join(AGENTS_MD_FILE);
    if let Some(content) = read_regular_file_no_symlink(&primary_path) {
        return Some((AGENTS_MD_FILE, content));
    }

    let tacet_dir = workspace_root.join(".tacet");
    let dir_meta = fs::symlink_metadata(&tacet_dir).ok()?;
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return None;
    }

    let fallback_path = tacet_dir.join("instructions.md");
    let content = read_regular_file_no_symlink(&fallback_path)?;
    Some((FALLBACK_INSTRUCTIONS_PATH, content))
}

fn read_regular_file_no_symlink(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_string())
}

fn truncate_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &text[..byte_idx],
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "tacet-instructions-{label}-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn loads_agents_md_when_present() {
        let dir = TempDir::new("agents-md");
        fs::write(dir.path.join("AGENTS.md"), "Always run cargo test.").unwrap();

        let composed = compose_system_prompt("Base prompt.", &dir.path, 8_192);
        assert!(composed.starts_with("Base prompt."));
        assert!(composed.contains("Repository instructions (AGENTS.md):"));
        assert!(composed.contains("Always run cargo test."));
        assert!(!composed.contains(TRUNCATED_NOTICE));
    }

    #[test]
    fn falls_back_to_tacet_instructions_when_agents_md_absent() {
        let dir = TempDir::new("fallback");
        fs::create_dir_all(dir.path.join(".tacet")).unwrap();
        fs::write(
            dir.path.join(".tacet/instructions.md"),
            "Keep changes small.",
        )
        .unwrap();

        let composed = compose_system_prompt("Base prompt.", &dir.path, 8_192);
        assert!(composed.contains("Repository instructions (.tacet/instructions.md):"));
        assert!(composed.contains("Keep changes small."));
    }

    #[test]
    fn agents_md_takes_precedence_over_fallback() {
        let dir = TempDir::new("precedence");
        fs::write(dir.path.join("AGENTS.md"), "Primary rules.").unwrap();
        fs::create_dir_all(dir.path.join(".tacet")).unwrap();
        fs::write(dir.path.join(".tacet/instructions.md"), "Fallback rules.").unwrap();

        let composed = compose_system_prompt("Base prompt.", &dir.path, 8_192);
        assert!(composed.contains("Primary rules."));
        assert!(!composed.contains("Fallback rules."));
    }

    #[test]
    fn returns_base_prompt_unchanged_when_neither_file_present() {
        let dir = TempDir::new("missing");
        let composed = compose_system_prompt("Base prompt.", &dir.path, 8_192);
        assert_eq!(composed, "Base prompt.");
    }

    #[test]
    fn appends_only_compact_skill_catalog_within_budget() {
        let dir = TempDir::new("skills-catalog");
        let skills_dir = dir.path.join(".tacet/skills");
        fs::create_dir_all(&skills_dir).unwrap();
        fs::write(
            skills_dir.join("deploy.md"),
            "---\nname: deploy\ndescription: Ship the release safely\n---\n# Deploy Playbook\nSECRET_FULL_BODY\n",
        )
        .unwrap();

        let composed = compose_system_prompt("Base prompt.", &dir.path, 8_192);
        assert!(composed.contains(SKILLS_CATALOG_HEADER));
        assert!(composed.contains("- deploy: Ship the release safely"));
        assert!(!composed.contains("SECRET_FULL_BODY"));

        let tiny = compose_system_prompt_with_char_budget("Base.", &dir.path, 30);
        assert_eq!(tiny, "Base.");
    }

    #[test]
    fn returns_base_prompt_unchanged_when_file_is_empty() {
        let dir = TempDir::new("empty");
        fs::write(dir.path.join("AGENTS.md"), "   \n\t  ").unwrap();

        let composed = compose_system_prompt("Base prompt.", &dir.path, 8_192);
        assert_eq!(composed, "Base prompt.");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_agents_md_and_fallback() {
        use std::os::unix::fs::symlink;

        let outside = TempDir::new("outside");
        let secret_file = outside.path.join("secret.md");
        fs::write(&secret_file, "Do not leak this.").unwrap();

        let dir = TempDir::new("symlink");
        symlink(&secret_file, dir.path.join("AGENTS.md")).unwrap();
        fs::create_dir_all(dir.path.join(".tacet")).unwrap();
        symlink(&secret_file, dir.path.join(".tacet/instructions.md")).unwrap();

        let composed = compose_system_prompt("Base prompt.", &dir.path, 8_192);
        assert_eq!(composed, "Base prompt.");
    }

    #[test]
    fn truncates_deterministically_at_utf8_char_boundary() {
        let dir = TempDir::new("truncate");
        let content = "Règle importante : éàü 🚀 ".repeat(30);
        fs::write(dir.path.join("AGENTS.md"), &content).unwrap();

        let max_chars = 140;
        let first = compose_system_prompt_with_char_budget("Base.", &dir.path, max_chars);
        let second = compose_system_prompt_with_char_budget("Base.", &dir.path, max_chars);

        assert_eq!(first, second);
        assert!(first.chars().count() <= max_chars);
        assert!(first.ends_with(TRUNCATED_NOTICE));
        assert!(first.contains("Règle importante"));
    }

    #[test]
    fn keeps_base_prompt_intact_when_budget_is_too_small_for_instructions() {
        let dir = TempDir::new("tiny-budget");
        fs::write(dir.path.join("AGENTS.md"), "Some instructions.").unwrap();

        let composed = compose_system_prompt_with_char_budget("Base prompt.", &dir.path, 20);
        assert_eq!(composed, "Base prompt.");
    }
}
