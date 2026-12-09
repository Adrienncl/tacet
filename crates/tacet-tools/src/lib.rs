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
            short_description: "Liste les fichiers et dossiers d'un chemin.",
            parameters_json_schema: r#"{"type":"object","properties":{"path":{"type":"string","description":"Chemin du dossier (ex: '.')"}},"required":["path"]}"#,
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
            short_description: "Lit un fichier texte (optionnel: start_line, max_lines).",
            parameters_json_schema: r#"{"type":"object","properties":{"path":{"type":"string"},"start_line":{"type":"integer"},"max_lines":{"type":"integer"}},"required":["path"]}"#,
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
                .map(|(idx, line)| format!("{:>4} | {line}", idx + 1))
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
            short_description: "Cherche un texte dans un fichier ou dossier (retourne fichier:ligne + 2 lignes de contexte).",
            parameters_json_schema: r#"{"type":"object","properties":{"query":{"type":"string"},"path":{"type":"string","description":"Fichier ou dossier (défaut: '.')"}},"required":["query"]}"#,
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

        let mut file_hits = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            if line.to_lowercase().contains(query_lower) {
                let end = (idx + 3).min(lines.len());
                let block: Vec<String> = lines[idx..end]
                    .iter()
                    .enumerate()
                    .map(|(offset, l)| format!("  {:>4} | {}", idx + offset + 1, l.trim()))
                    .collect();
                file_hits.push(block.join("\n"));
                if matches.len() + file_hits.len() >= limit {
                    break;
                }
            }
        }

        if !file_hits.is_empty() {
            matches.push(format!(
                "=== {clean_path} ===\n{}",
                file_hits.join("\n---\n")
            ));
        }
    }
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
