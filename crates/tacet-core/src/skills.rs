//! On-demand workspace skills from `.tacet/skills/*.md`.
//! Only names + one-line summaries are listed in context; `read_skill` loads
//! full markdown on demand and the engine bounds it through `OutputVault`.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Relative directory containing workspace skills.
pub const SKILLS_DIR: &str = ".tacet/skills";
const MAX_SKILL_NAME_CHARS: usize = 80;
const MAX_SKILL_SUMMARY_CHARS: usize = 160;
const NO_DESCRIPTION: &str = "(no description)";

/// Compact catalog entry exposed to the model without the full skill body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSummary {
    pub name: String,
    pub summary: String,
}

/// Discovers regular `.md` skills under `<workspace_root>/.tacet/skills`.
/// Missing directories or symlinked `.tacet`/`skills` paths yield an empty list.
pub fn discover_skills(workspace_root: &Path) -> Vec<SkillSummary> {
    discover_entries(workspace_root)
        .into_iter()
        .map(|(summary, _)| summary)
        .collect()
}

/// Loads a skill's full markdown by name. The name is validated and matched
/// against the discovered catalog, never used as a path (no traversal).
pub fn load_skill(workspace_root: &Path, name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    validate_skill_name(name)?;
    let (_, path) = discover_entries(workspace_root)
        .into_iter()
        .find(|(summary, _)| summary.name == trimmed)
        .ok_or_else(|| format!("Skill '{trimmed}' not found in '{SKILLS_DIR}/*.md'."))?;
    let meta =
        fs::symlink_metadata(&path).map_err(|e| format!("Cannot inspect skill file: {e}"))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!("Skill '{trimmed}' is not a regular file"));
    }
    fs::read_to_string(&path).map_err(|e| format!("Cannot read skill '{trimmed}': {e}"))
}

fn validate_skill_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    let invalid = trimmed.is_empty()
        || trimmed.contains(['/', '\\', '\0'])
        || trimmed.chars().any(char::is_control)
        || Path::new(trimmed)
            .components()
            .any(|component| !matches!(component, Component::Normal(_)));
    if invalid {
        return Err(format!(
            "Invalid skill name '{name}': path traversal or separators are not allowed"
        ));
    }
    Ok(())
}

fn discover_entries(workspace_root: &Path) -> Vec<(SkillSummary, PathBuf)> {
    let tacet_dir = workspace_root.join(".tacet");
    let skills_dir = tacet_dir.join("skills");
    for dir in [&tacet_dir, &skills_dir] {
        let is_dir = fs::symlink_metadata(dir)
            .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir());
        if !is_dir {
            return Vec::new();
        }
    }
    let Ok(read_dir) = fs::read_dir(&skills_dir) else {
        return Vec::new();
    };
    let mut files: Vec<(String, PathBuf)> = read_dir
        .flatten()
        .filter_map(|entry| {
            let file_name = entry.file_name().to_string_lossy().to_string();
            let stem = file_name
                .strip_suffix(".md")
                .or_else(|| file_name.strip_suffix(".MD"))?
                .to_string();
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).ok()?;
            (!stem.is_empty() && meta.file_type().is_file() && !meta.file_type().is_symlink())
                .then_some((stem, path))
        })
        .collect();
    files.sort();

    let mut seen = HashSet::new();
    let mut entries: Vec<(SkillSummary, PathBuf)> = files
        .into_iter()
        .filter_map(|(stem, path)| {
            let content = fs::read_to_string(&path).ok()?;
            let summary = parse_skill_summary(&stem, &content);
            seen.insert(summary.name.clone()).then_some((summary, path))
        })
        .collect();
    entries.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    entries
}

fn parse_skill_summary(stem: &str, content: &str) -> SkillSummary {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let lines: Vec<&str> = content.lines().collect();
    let mut body_start = 0;
    let mut frontmatter: &[&str] = &[];
    if lines.first().map(|line| line.trim()) == Some("---") {
        if let Some(end) = lines.iter().skip(1).position(|line| line.trim() == "---") {
            frontmatter = &lines[1..=end];
            body_start = end + 2;
        }
    }

    let mut fm_name = None;
    let mut fm_summary = None;
    for line in frontmatter {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "name" if fm_name.is_none() => {
                fm_name = Some(clean_inline(unquote(value), MAX_SKILL_NAME_CHARS));
            }
            "description" | "summary" if fm_summary.is_none() => {
                fm_summary = Some(clean_inline(unquote(value), MAX_SKILL_SUMMARY_CHARS));
            }
            _ => {}
        }
    }
    fm_name = fm_name.filter(|value| !value.is_empty());
    fm_summary = fm_summary.filter(|value| !value.is_empty());

    let body = lines.get(body_start..).unwrap_or(&[]);
    let heading = body
        .iter()
        .find_map(|line| heading_text(line))
        .map(|text| clean_inline(text, MAX_SKILL_NAME_CHARS))
        .filter(|text| !text.is_empty());
    let first_line = body
        .iter()
        .map(|line| line.trim())
        .find(|line| !line.is_empty() && !line.starts_with(['#', '`', '~']))
        .map(|line| clean_inline(line, MAX_SKILL_SUMMARY_CHARS));

    let name_from_frontmatter = fm_name.is_some();
    let name = fm_name
        .or_else(|| heading.clone())
        .unwrap_or_else(|| clean_inline(stem, MAX_SKILL_NAME_CHARS));
    let summary = fm_summary
        .or(first_line)
        .or(if name_from_frontmatter { heading } else { None })
        .unwrap_or_else(|| NO_DESCRIPTION.to_string());
    SkillSummary { name, summary }
}

fn heading_text(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let text = trimmed.strip_prefix('#')?.trim_start_matches('#').trim();
    (!text.is_empty()).then_some(text)
}

fn unquote(value: &str) -> &str {
    let value = value.trim();
    let bytes = value.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'"' | b'\'') && bytes[bytes.len() - 1] == bytes[0] {
        return &value[1..value.len() - 1];
    }
    value
}

fn clean_inline(text: &str, max_chars: usize) -> String {
    text.split(|ch: char| ch.is_whitespace() || ch.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tacet-skills-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(SKILLS_DIR)).unwrap();
        dir
    }

    #[test]
    fn discovers_frontmatter_and_fallback_summaries_and_handles_missing_dir() {
        let missing = temp_dir("empty");
        fs::remove_dir_all(missing.join(".tacet")).unwrap();
        assert!(discover_skills(&missing).is_empty());
        let err = load_skill(&missing, "deploy").unwrap_err();
        assert!(err.contains("not found"));
        let _ = fs::remove_dir_all(&missing);

        let dir = temp_dir("discover");
        let skills = dir.join(SKILLS_DIR);
        let deploy = "---\nname: deploy\ndescription: \"Ship safe\"\n---\n# Deploy\nSECRET_BODY\n";
        fs::write(skills.join("deploy.md"), deploy).unwrap();
        let notes = "# Notes\n\nSummarize changes first.\n";
        fs::write(skills.join("notes.md"), notes).unwrap();
        fs::write(skills.join("ignored.txt"), "not a skill").unwrap();

        let found = discover_skills(&dir);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, "Notes");
        assert_eq!(found[0].summary, "Summarize changes first.");
        assert_eq!(found[1].name, "deploy");
        assert_eq!(found[1].summary, "Ship safe");
        assert!(found
            .iter()
            .all(|skill| !skill.summary.contains("SECRET_BODY")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_skill_returns_full_markdown_and_rejects_traversal() {
        let dir = temp_dir("load");
        let content = "---\nname: review\n---\n# Review\n\nRead every diff twice.\n";
        fs::write(dir.join(SKILLS_DIR).join("review.md"), content).unwrap();
        assert_eq!(load_skill(&dir, "review").unwrap(), content);
        for bad in ["../review", "nested/x", "..", "/etc/passwd"] {
            let err = load_skill(&dir, bad).unwrap_err();
            assert!(err.contains("Invalid skill name"), "name={bad}, err={err}");
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
