//! `tacet-tools` — fast native Rust tools (millisecond execution, 0 filtering tokens).

pub mod git;
pub mod github;
pub mod mcp;
pub mod process;
pub mod shell;
pub mod skills;
pub mod web;

use std::fs;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;

pub use git::GitTool;
pub use github::GithubTool;
pub use mcp::{
    build_mcp_command, load_mcp_config, load_mcp_tools, load_mcp_tools_from_config, McpClient,
    McpConfig, McpNetworkPolicy, McpServerConfig, McpToolAdapter, McpToolInfo,
};
use serde_json::Value;
pub use shell::RunShellTool;
pub use skills::ReadSkillTool;
pub use tacet_core::tool::{BoundedOutput, Tool, ToolSpec};
pub use web::{HttpFetchTool, NetworkPolicy, WebSearchTool};

/// Returns Tacet's native tool pack (files, search, filtered web, guarded shell).
pub fn default_tools() -> Vec<Box<dyn Tool>> {
    default_tools_with_sandbox_masks(Vec::new())
}

/// Same as [`default_tools`], masking additional workspace-local secret paths
/// inside `run_shell` sandboxes (connector credential directories are always
/// masked).
pub fn default_tools_with_sandbox_masks(masked_paths: Vec<PathBuf>) -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(ListFilesTool),
        Box::new(ReadFileTool),
        Box::new(WriteFileTool),
        Box::new(EditFileTool),
        Box::new(SearchTextTool),
        Box::new(HttpFetchTool::default()),
        Box::new(RunShellTool::with_masked_paths(masked_paths)),
        Box::new(GitTool),
        Box::new(GithubTool::default()),
        Box::new(ReadSkillTool::default()),
        Box::new(WebSearchTool::default()),
    ]
}

/// 1. Lists the files and subdirectories of a directory (ignores `.git` and `target`).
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

/// 2. Reads a text file (with optional line pagination).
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

/// Refuses forbidden path components (`.git`, `.tacet`, `..`) and any existing
/// symlink component, including parents and a symlink at the target itself.
/// Checking every prefix before `create_dir_all` prevents writing through a
/// symlinked directory or creating nested directories inside one.
fn validate_write_path(path_str: &str, path: &Path) -> Result<(), String> {
    for component in path.components() {
        match component {
            Component::ParentDir => {
                return Err(format!(
                    "Chemin refusé '{path_str}': composant '..' interdit"
                ));
            }
            Component::Normal(part) => {
                let name = part.to_string_lossy();
                if name.eq_ignore_ascii_case(".git") {
                    return Err(format!(
                        "Chemin refusé '{path_str}': composant '.git' interdit"
                    ));
                }
                if name.eq_ignore_ascii_case(".tacet") {
                    return Err(format!(
                        "Chemin refusé '{path_str}': composant '.tacet' interdit"
                    ));
                }
            }
            _ => {}
        }
    }

    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component.as_os_str());
        match fs::symlink_metadata(&prefix) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "Chemin refusé '{path_str}': lien symbolique (symlink) interdit sur '{}'",
                    prefix.display()
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "Chemin refusé '{path_str}': impossible d'inspecter '{}': {err}",
                    prefix.display()
                ));
            }
        }
    }
    Ok(())
}

/// 3. Creates or overwrites a text file (creates parent directories as needed).
pub struct WriteFileTool;

impl Tool for WriteFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write_file",
            short_description: "Create or overwrite a text file (creates parent dirs).",
            parameters_json_schema: r#"{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]}"#,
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
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Paramètre 'content' manquant".to_string())?;

            let path = Path::new(path_str);
            validate_write_path(path_str, path)?;

            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("Impossible de créer '{}': {e}", parent.display()))?;
                }
            }

            fs::write(path, content)
                .map_err(|e| format!("Impossible d'écrire '{path_str}': {e}"))?;

            let bytes = content.len();
            let lines = content.lines().count();
            Ok(format!(
                "Écrit: {path_str} ({bytes} octets, {lines} lignes)"
            ))
        })
    }
}

/// 4. Performs a targeted exact-substring replacement in an existing text file.
pub struct EditFileTool;

impl Tool for EditFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit_file",
            short_description: "Replace an exact unique substring in an existing text file.",
            parameters_json_schema: r#"{"type":"object","properties":{"path":{"type":"string"},"old_text":{"type":"string"},"new_text":{"type":"string"}},"required":["path","old_text","new_text"]}"#,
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
            let old_text = args
                .get("old_text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Paramètre 'old_text' manquant".to_string())?;
            let new_text = args
                .get("new_text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Paramètre 'new_text' manquant".to_string())?;

            let path = Path::new(path_str);
            validate_write_path(path_str, path)?;

            if old_text.is_empty() {
                return Err("Paramètre 'old_text' vide interdit".to_string());
            }

            let content = fs::read_to_string(path)
                .map_err(|e| format!("Impossible de lire '{path_str}': {e}"))?;

            let match_count = content.matches(old_text).count();
            if match_count == 0 {
                return Err(format!(
                    "Aucune occurrence exacte de 'old_text' dans '{path_str}'"
                ));
            }
            if match_count > 1 {
                return Err(format!(
                    "{match_count} occurrences de 'old_text' trouvées dans '{path_str}'; ajoute plus de contexte autour pour rendre la correspondance unique"
                ));
            }

            let updated = content.replacen(old_text, new_text, 1);
            fs::write(path, &updated)
                .map_err(|e| format!("Impossible d'écrire '{path_str}': {e}"))?;

            let byte_delta = updated.len() as isize - content.len() as isize;
            let line_delta = updated.lines().count() as isize - content.lines().count() as isize;
            Ok(format!(
                "Modifié: {path_str} ({byte_delta:+} octets, {line_delta:+} lignes)"
            ))
        })
    }
}

/// 5. Fast native Rust keyword search in a file or directory (with context lines).
pub struct SearchTextTool;

/// Files above this size are not read by the search: scanning them costs more than the answer is
/// worth. The cap is reported to the model instead of being silently applied.
const SEARCH_FILE_CAP_BYTES: u64 = 2_000_000;

impl Tool for SearchTextTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "search_text",
            short_description:
                "Search text in file/dir (path default '.'; files >2MB are reported, not searched).",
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
            let mut skipped: Vec<String> = Vec::new();
            if root.is_file() {
                search_file(root, &query_lower, &mut matches, 25, &mut skipped);
            } else {
                search_recursive(root, &query_lower, &mut matches, 25, &mut skipped);
            }

            let skipped_note = if skipped.is_empty() {
                String::new()
            } else {
                format!(
                    "Fichiers non parcourus (> {SEARCH_FILE_CAP_BYTES} octets, recherche non effectuée, un résultat peut s'y trouver): {}. Utilise read_file (tail_lines) ou run_shell (grep).",
                    skipped.join(", ")
                )
            };

            if matches.is_empty() {
                if skipped.is_empty() {
                    Ok(format!(
                        "Aucune occurrence pour '{query}' dans '{root_str}'."
                    ))
                } else {
                    Ok(format!(
                        "Aucune occurrence dans les fichiers parcourus de '{root_str}'. {skipped_note}"
                    ))
                }
            } else if skipped.is_empty() {
                Ok(matches.join("\n"))
            } else {
                Ok(format!("{}\n{skipped_note}", matches.join("\n")))
            }
        })
    }
}

fn search_file(
    path: &Path,
    query_lower: &str,
    matches: &mut Vec<String>,
    limit: usize,
    skipped: &mut Vec<String>,
) {
    if matches.len() >= limit {
        return;
    }
    match path.metadata() {
        Ok(meta) if meta.len() > SEARCH_FILE_CAP_BYTES => {
            skipped.push(format!(
                "{} ({} octets)",
                path.to_string_lossy().replace('\\', "/"),
                meta.len()
            ));
            return;
        }
        Ok(_) => {}
        Err(_) => return,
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

fn search_recursive(
    dir: &Path,
    query_lower: &str,
    matches: &mut Vec<String>,
    limit: usize,
    skipped: &mut Vec<String>,
) {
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
            search_recursive(&path, query_lower, matches, limit, skipped);
        } else if path.is_file() {
            search_file(&path, query_lower, matches, limit, skipped);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{search_file, EditFileTool, ReadFileTool, SearchTextTool, Tool, WriteFileTool};

    /// Builds a text file just above the search size cap, with a marker at the end.
    fn write_oversize_log(path: &std::path::Path) -> u64 {
        let mut content = String::with_capacity(2_100_000);
        while content.len() < 2_000_050 {
            content.push_str(
                "2026-01-01T00:00:00Z INFO padding line for the oversize search fixture\n",
            );
        }
        content.push_str("NEEDLE_OVERSIZE_MARKER\n");
        fs::write(path, content).unwrap();
        std::fs::metadata(path).unwrap().len()
    }

    /// A file the tool refuses to read must be reported as such: "no occurrence" is a lie the
    /// model then acts on (it re-searches, or falls back to the shell, and burns its budget).
    #[tokio::test]
    async fn search_text_reports_an_oversize_file_instead_of_claiming_absence() {
        let dir = std::env::temp_dir().join("tacet_test_search_oversize_single");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let big = dir.join("oversize_incident.log");
        let size = write_oversize_log(&big);

        let args = serde_json::json!({
            "query": "NEEDLE_OVERSIZE_MARKER",
            "path": big.to_string_lossy()
        })
        .to_string();
        let out = SearchTextTool.execute_raw(&args).await.unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert!(
            !out.contains("Aucune occurrence pour"),
            "search must not claim the string is absent from a file it never read: {out}"
        );
        assert!(
            out.contains("oversize_incident.log") && out.contains(&size.to_string()),
            "the report must name the skipped file and its size: {out}"
        );
    }

    #[tokio::test]
    async fn search_text_reports_skipped_files_when_scanning_a_directory() {
        let dir = std::env::temp_dir().join("tacet_test_search_oversize_dir");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("small.log"), "unrelated line\n").unwrap();
        write_oversize_log(&dir.join("oversize_incident.log"));

        let args = serde_json::json!({
            "query": "NEEDLE_OVERSIZE_MARKER",
            "path": dir.to_string_lossy()
        })
        .to_string();
        let out = SearchTextTool.execute_raw(&args).await.unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert!(
            !out.contains("Aucune occurrence pour"),
            "a directory scan that skipped a file must not report absence: {out}"
        );
        assert!(
            out.contains("oversize_incident.log"),
            "the skipped file must be named: {out}"
        );
    }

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

    #[tokio::test]
    async fn write_file_writes_content_and_returns_bounded_summary() {
        let path = std::env::temp_dir().join("tacet_test_write_summary.txt");
        let _ = fs::remove_file(&path);

        let args = serde_json::json!({
            "path": path.to_string_lossy(),
            "content": "hello\nworld\n"
        })
        .to_string();
        let out = WriteFileTool.execute_raw(&args).await.unwrap();

        assert_eq!(
            out,
            format!("Écrit: {} (12 octets, 2 lignes)", path.to_string_lossy())
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello\nworld\n");
        let _ = fs::remove_file(&path);
    }

    #[tokio::test]
    async fn write_file_overwrites_existing_content() {
        let path = std::env::temp_dir().join("tacet_test_write_overwrite.txt");
        fs::write(&path, "old content that is longer\n").unwrap();

        let args = serde_json::json!({
            "path": path.to_string_lossy(),
            "content": "new"
        })
        .to_string();
        let out = WriteFileTool.execute_raw(&args).await.unwrap();

        assert_eq!(
            out,
            format!("Écrit: {} (3 octets, 1 lignes)", path.to_string_lossy())
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        let _ = fs::remove_file(&path);
    }

    #[tokio::test]
    async fn write_file_creates_parent_directories() {
        let dir = std::env::temp_dir().join("tacet_test_write_parents");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("nested").join("deep").join("file.txt");

        let args = serde_json::json!({
            "path": path.to_string_lossy(),
            "content": "created\n"
        })
        .to_string();
        let out = WriteFileTool.execute_raw(&args).await.unwrap();

        assert!(out.starts_with("Écrit: "));
        assert_eq!(fs::read_to_string(&path).unwrap(), "created\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_file_refuses_parent_dir_component() {
        let path = std::env::temp_dir()
            .join("tacet_test_write_refuse")
            .join("..")
            .join("escape.txt");
        let args = serde_json::json!({
            "path": path.to_string_lossy(),
            "content": "nope"
        })
        .to_string();
        let err = WriteFileTool.execute_raw(&args).await.unwrap_err();

        assert!(err.contains("'..'"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn write_file_refuses_git_component() {
        let path = std::env::temp_dir()
            .join("tacet_test_write_refuse")
            .join(".git")
            .join("config");
        let args = serde_json::json!({
            "path": path.to_string_lossy(),
            "content": "nope"
        })
        .to_string();
        let err = WriteFileTool.execute_raw(&args).await.unwrap_err();

        assert!(err.contains(".git"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn write_file_refuses_tacet_component_and_descendants() {
        let dir = std::env::temp_dir().join("tacet_test_write_refuse_tacet");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        for relative in [
            ".tacet",
            ".tacet/config.json",
            "nested/.tacet/state.json",
            ".TACET/config.json",
        ] {
            let path = dir.join(relative);
            let args = serde_json::json!({
                "path": path.to_string_lossy(),
                "content": "nope"
            })
            .to_string();
            let err = WriteFileTool.execute_raw(&args).await.unwrap_err();
            assert!(err.contains(".tacet"), "unexpected error: {err}");
            assert!(
                !path.exists(),
                "refused path must not be created: {relative}"
            );
        }
        assert!(
            !dir.join(".tacet").exists() && !dir.join("nested").join(".tacet").exists(),
            "no .tacet directory may be created"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_file_refuses_symlink_target() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join("tacet_test_write_refuse_symlink_target");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        let link = dir.join("link.txt");
        fs::write(&victim, "original").unwrap();
        symlink(&victim, &link).unwrap();

        let args = serde_json::json!({
            "path": link.to_string_lossy(),
            "content": "overwritten"
        })
        .to_string();
        let err = WriteFileTool.execute_raw(&args).await.unwrap_err();
        assert!(
            err.contains("symlink") || err.contains("symbolique"),
            "unexpected error: {err}"
        );
        assert_eq!(fs::read_to_string(&victim).unwrap(), "original");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_file_refuses_symlink_parent_without_creating_directories() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join("tacet_test_write_refuse_symlink_parent");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real");
        fs::create_dir_all(&real).unwrap();
        let link = dir.join("link");
        symlink(&real, &link).unwrap();

        let path = link.join("new").join("nested").join("file.txt");
        let args = serde_json::json!({
            "path": path.to_string_lossy(),
            "content": "nope"
        })
        .to_string();
        let err = WriteFileTool.execute_raw(&args).await.unwrap_err();
        assert!(
            err.contains("symlink") || err.contains("symbolique"),
            "unexpected error: {err}"
        );
        assert!(
            !real.join("new").exists(),
            "no directory may be created through a symlinked parent"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_file_refuses_dangling_symlink_target() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join("tacet_test_write_refuse_dangling_symlink");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.txt");
        let link = dir.join("link.txt");
        symlink(&missing, &link).unwrap();

        let args = serde_json::json!({
            "path": link.to_string_lossy(),
            "content": "nope"
        })
        .to_string();
        let err = WriteFileTool.execute_raw(&args).await.unwrap_err();
        assert!(
            err.contains("symlink") || err.contains("symbolique"),
            "unexpected error: {err}"
        );
        assert!(
            !missing.exists(),
            "dangling symlink target must not be created"
        );
        let _ = fs::remove_dir_all(&dir);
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
        let mut skipped = Vec::new();
        search_file(&path, "match", &mut matches, 25, &mut skipped);
        assert!(skipped.is_empty());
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

    #[tokio::test]
    async fn edit_file_replaces_unique_match_and_reports_delta() {
        let dir = std::env::temp_dir().join("tacet_test_edit_unique");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.txt");
        fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();

        let args = serde_json::json!({
            "path": file.to_string_lossy(),
            "old_text": "beta",
            "new_text": "beta_one\nbeta_two"
        })
        .to_string();
        let out = EditFileTool.execute_raw(&args).await.unwrap();
        assert!(
            out.contains(&file.to_string_lossy().to_string()),
            "out: {out}"
        );
        assert!(out.contains("+13 octets"), "out: {out}");
        assert!(out.contains("+1 lignes"), "out: {out}");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "alpha\nbeta_one\nbeta_two\ngamma\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn edit_file_errors_when_old_text_not_found() {
        let dir = std::env::temp_dir().join("tacet_test_edit_zero");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.txt");
        fs::write(&file, "alpha\nbeta\n").unwrap();

        let args = serde_json::json!({
            "path": file.to_string_lossy(),
            "old_text": "missing",
            "new_text": "replacement"
        })
        .to_string();
        let err = EditFileTool.execute_raw(&args).await.unwrap_err();
        assert!(err.contains("Aucune occurrence"), "err: {err}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "alpha\nbeta\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn edit_file_errors_when_old_text_matches_multiple_times() {
        let dir = std::env::temp_dir().join("tacet_test_edit_multi");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.txt");
        fs::write(&file, "dup\nmiddle\ndup\n").unwrap();

        let args = serde_json::json!({
            "path": file.to_string_lossy(),
            "old_text": "dup",
            "new_text": "unique"
        })
        .to_string();
        let err = EditFileTool.execute_raw(&args).await.unwrap_err();
        assert!(err.contains("2 occurrences"), "err: {err}");
        assert!(err.contains("contexte"), "err: {err}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "dup\nmiddle\ndup\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn edit_file_rejects_empty_old_text() {
        let dir = std::env::temp_dir().join("tacet_test_edit_empty");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.txt");
        fs::write(&file, "alpha\n").unwrap();

        let args = serde_json::json!({
            "path": file.to_string_lossy(),
            "old_text": "",
            "new_text": "beta"
        })
        .to_string();
        let err = EditFileTool.execute_raw(&args).await.unwrap_err();
        assert!(err.contains("old_text"), "err: {err}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "alpha\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn edit_file_refuses_forbidden_paths_and_symlinks() {
        for forbidden in ["../escape.txt", ".git/config", ".tacet/state.db"] {
            let args = serde_json::json!({
                "path": forbidden,
                "old_text": "a",
                "new_text": "b"
            })
            .to_string();
            let err = EditFileTool.execute_raw(&args).await.unwrap_err();
            assert!(err.contains("Chemin refusé"), "path={forbidden}, err={err}");
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let dir = std::env::temp_dir().join("tacet_test_edit_symlink");
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let real = dir.join("real.txt");
            fs::write(&real, "original\n").unwrap();
            let link = dir.join("link.txt");
            symlink(&real, &link).unwrap();

            let args = serde_json::json!({
                "path": link.to_string_lossy(),
                "old_text": "original",
                "new_text": "edited"
            })
            .to_string();
            let err = EditFileTool.execute_raw(&args).await.unwrap_err();
            assert!(
                err.contains("symlink") || err.contains("symbolique"),
                "err: {err}"
            );
            assert_eq!(fs::read_to_string(&real).unwrap(), "original\n");
            let _ = fs::remove_dir_all(&dir);
        }
    }
}
