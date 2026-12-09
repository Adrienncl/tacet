//! `tacet-tools` — Outils natifs Rust rapides (exécution en millisecondes, 0 token de filtrage).

pub mod shell;
pub mod web;

use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use serde_json::Value;
pub use shell::RunShellTool;
pub use tacet_core::tool::{BoundedOutput, Tool, ToolSpec};
pub use web::HttpFetchTool;

/// Retourne le pack d'outils natifs de Tacet (fichiers, recherche, web filtré, shell sécurisé).
pub fn default_tools() -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(ListFilesTool),
        Box::new(ReadFileTool),
        Box::new(SearchTextTool),
        Box::new(HttpFetchTool::default()),
        Box::new(RunShellTool),
    ]
}

/// 1. Liste les fichiers et sous-dossiers d'un répertoire (ignore `.git` et `target`).
pub struct ListFilesTool;

impl Tool for ListFilesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list_files",
            short_description: "List files/dirs in path.",
            parameters_json_schema: r#"{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value =
                serde_json::from_str(arguments_json).map_err(|e| format!("JSON invalide: {e}"))?;
            let path_str = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let entries = fs::read_dir(path_str)
                .map_err(|e| format!("Impossible de lire '{path_str}': {e}"))?;

            let mut items = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name == ".git" || name == "target" {
                    continue;
                }
                let tag = if entry.path().is_dir() { "DIR" } else { "FILE" };
                items.push(format!("[{tag}] {name}"));
            }
            items.sort();

            if items.is_empty() {
                Ok("(dossier vide)".to_string())
            } else {
                Ok(items.join("\n"))
            }
        })
    }
}

/// 2. Lit un fichier texte (avec pagination par lignes optionnelle).
pub struct ReadFileTool;

impl Tool for ReadFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_file",
            short_description: "Read text file (optional start_line, max_lines, tail_lines).",
            parameters_json_schema: r#"{"type":"object","properties":{"path":{"type":"string"},"start_line":{"type":"integer"},"max_lines":{"type":"integer"},"tail_lines":{"type":"integer"}},"required":["path"]}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value =
                serde_json::from_str(arguments_json).map_err(|e| format!("JSON invalide: {e}"))?;
            let path_str = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Paramètre 'path' manquant".to_string())?;

            let content = fs::read_to_string(path_str)
                .map_err(|e| format!("Impossible de lire '{path_str}': {e}"))?;

            if let Some(tail_lines) = args.get("tail_lines").and_then(|v| v.as_u64()) {
                let all_lines: Vec<&str> = content.lines().collect();
                let total = all_lines.len();
                let take_n = tail_lines as usize;
                let start_idx = total.saturating_sub(take_n);
                let rendered: Vec<String> = all_lines[start_idx..]
                    .iter()
                    .enumerate()
                    .map(|(offset, line)| format!("{}:{line}", start_idx + offset + 1))
                    .collect();
                return Ok(format!(
                    "[lines {}..{total} / {total}]\n{}",
                    (start_idx + 1).min(total),
                    rendered.join("\n")
                ));
            }

            let start_line = args
                .get("start_line")
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .saturating_sub(1) as usize;
            let max_lines = args
                .get("max_lines")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);

            let lines: Vec<String> = content
                .lines()
                .enumerate()
                .skip(start_line)
                .take(max_lines.unwrap_or(usize::MAX))
                .map(|(idx, line)| format!("{}:{line}", idx + 1))
                .collect();

            Ok(lines.join("\n"))
        })
    }
}

/// 3. Recherche rapide en Rust natif d'un mot-clé dans un fichier ou un dossier (avec 2 lignes de contexte).
pub struct SearchTextTool;

impl Tool for SearchTextTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "search_text",
            short_description: "Search text in file/dir (path default '.').",
            parameters_json_schema: r#"{"type":"object","properties":{"query":{"type":"string"},"path":{"type":"string"}},"required":["query"]}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value =
                serde_json::from_str(arguments_json).map_err(|e| format!("JSON invalide: {e}"))?;
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Paramètre 'query' manquant".to_string())?;
            let root_str = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let root = Path::new(root_str);

            let query_lower = query.to_lowercase();
            let mut matches = Vec::new();
            if root.is_file() {
                search_file(root, &query_lower, &mut matches, 25);
            } else {
                search_recursive(root, &query_lower, &mut matches, 25);
            }

            if matches.is_empty() {
                Ok(format!(
                    "Aucune occurrence pour '{query}' dans '{root_str}'."
                ))
            } else {
                Ok(matches.join("\n"))
            }
        })
    }
}

fn search_file(path: &Path, query_lower: &str, matches: &mut Vec<String>, limit: usize) {
    if matches.len() >= limit {
        return;
    }
    if path.metadata().map(|m| m.len() > 2_000_000).unwrap_or(true) {
        return;
    }
    if let Ok(content) = fs::read_to_string(path) {
        let lines: Vec<&str> = content.lines().collect();
        let clean_path = path.to_string_lossy().replace('\\', "/");
        let clean_path = clean_path.trim_start_matches("./");

        let is_ascii_query = query_lower.is_ascii();
        let query_bytes = query_lower.as_bytes();
        let mut merged_ranges: Vec<(usize, usize)> = Vec::new();
        let mut hit_count = 0usize;
        for (idx, line) in lines.iter().enumerate() {
            let matched = if is_ascii_query {
                contains_ascii_case_insensitive(line.as_bytes(), query_bytes)
            } else {
                line.to_lowercase().contains(query_lower)
            };
            if matched {
                let end = (idx + 3).min(lines.len());
                if let Some(last) = merged_ranges.last_mut() {
                    if idx <= last.1 {
                        last.1 = last.1.max(end);
                    } else {
                        merged_ranges.push((idx, end));
                    }
                } else {
                    merged_ranges.push((idx, end));
                }
                hit_count += 1;
                if matches.len() + hit_count >= limit {
                    break;
                }
            }
        }

        if !merged_ranges.is_empty() {
            let file_hits: Vec<String> = merged_ranges
                .into_iter()
                .map(|(start, end)| {
                    lines[start..end]
                        .iter()
                        .enumerate()
                        .map(|(offset, l)| format!("{}:{}", start + offset + 1, l.trim()))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .collect();
            matches.push(format!(
                "=== {clean_path} ===\n{}",
                file_hits.join("\n---\n")
            ));
        }
    }
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.len() > haystack.len() {
        return false;
    }
    let first = needle_lower[0];
    let limit = haystack.len() - needle_lower.len();
    for i in 0..=limit {
        if haystack[i].to_ascii_lowercase() == first
            && haystack[i..i + needle_lower.len()].eq_ignore_ascii_case(needle_lower)
        {
            return true;
        }
    }
    false
}

fn search_recursive(dir: &Path, query_lower: &str, matches: &mut Vec<String>, limit: usize) {
    if matches.len() >= limit {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        if matches.len() >= limit {
            break;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" || name == "target" || name == "node_modules" {
            continue;
        }

        if path.is_dir() {
            search_recursive(&path, query_lower, matches, limit);
        } else if path.is_file() {
            search_file(&path, query_lower, matches, limit);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{search_file, ReadFileTool, Tool};

    #[tokio::test]
    async fn read_file_uses_compact_line_prefixes() {
        let path = std::env::temp_dir().join("tacet_test_read_file_compact.txt");
        fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();

        let args = serde_json::json!({ "path": path.to_string_lossy() }).to_string();
        let out = ReadFileTool.execute_raw(&args).await.unwrap();
        let _ = fs::remove_file(&path);

        assert_eq!(out, "1:alpha\n2:beta\n3:gamma");
    }

    #[tokio::test]
    async fn read_file_supports_tail_lines() {
        let path = std::env::temp_dir().join("tacet_test_read_file_tail.txt");
        fs::write(&path, "l1\nl2\nl3\nl4\nl5\n").unwrap();

        let args = serde_json::json!({
            "path": path.to_string_lossy(),
            "tail_lines": 2
        })
        .to_string();
        let out = ReadFileTool.execute_raw(&args).await.unwrap();
        let _ = fs::remove_file(&path);

        assert_eq!(out, "[lines 4..5 / 5]\n4:l4\n5:l5");
    }

    #[test]
    fn search_file_merges_overlapping_context_ranges() {
        let path = std::env::temp_dir().join("tacet_test_search_merge.txt");
        fs::write(
            &path,
            "match_one\nmatch_two\nline_three\nline_four\nline_five\nline_six\nmatch_far\nline_eight\n",
        )
        .unwrap();

        let mut matches = Vec::new();
        search_file(&path, "match", &mut matches, 25);
        let _ = fs::remove_file(&path);

        assert_eq!(matches.len(), 1);
        let output = &matches[0];
        // Lines 1..=4 merged into one contiguous block (no duplicate line 2 or 3)
        assert_eq!(output.matches("2:match_two").count(), 1);
        assert_eq!(output.matches("3:line_three").count(), 1);
        assert!(output.contains("4:line_four"));
        // Separate non-overlapping match separated by ---
        assert!(output.contains("---\n7:match_far\n8:line_eight"));
    }
}
