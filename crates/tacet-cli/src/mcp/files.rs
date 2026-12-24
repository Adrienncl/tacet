//! Built-in offline local-files stdio MCP server (`tacet mcp files`).
//!
//! Enforces strict canonical path confinement inside `--root` so traversal
//! (`..`) and symlink escapes can never read, list, write, move, or delete
//! outside the configured directory.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};

use super::{bounded_arg, output_cap, run_stdio_sync, tool_spec};

const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const DEFAULT_READ_BYTES: usize = 32 * 1024;
const MAX_READ_BYTES: usize = 128 * 1024;
const DEFAULT_LIST_ENTRIES: usize = 100;
const MAX_LIST_ENTRIES: usize = 500;
const DEFAULT_SEARCH_RESULTS: usize = 50;
const MAX_SEARCH_RESULTS: usize = 200;
const MAX_SEARCH_FILE_BYTES: u64 = 1024 * 1024;
const MAX_WRITE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
struct FilesConfig {
    root: PathBuf,
    read_only: bool,
}

fn parse_args(args: &[String]) -> Result<FilesConfig, String> {
    let mut root: Option<PathBuf> = None;
    let mut read_only = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "--root requires a directory path".to_string())?;
                if value.trim().is_empty() {
                    return Err("--root requires a non-empty directory path".to_string());
                }
                root = Some(PathBuf::from(value));
                i += 2;
            }
            "--read-only-default" => {
                read_only = true;
                i += 1;
            }
            "-h" | "--help" => {
                return Err("Usage: tacet mcp files --root <dir> [--read-only-default]".to_string());
            }
            other => {
                return Err(format!("unknown option `{}`", bounded_arg(other)));
            }
        }
    }

    let raw_root = root.unwrap_or_else(|| PathBuf::from("."));
    let canonical_root = fs::canonicalize(&raw_root)
        .map_err(|err| format!("failed to resolve --root `{}`: {err}", raw_root.display()))?;
    if !canonical_root.is_dir() {
        return Err(format!(
            "--root `{}` is not a directory",
            canonical_root.display()
        ));
    }

    Ok(FilesConfig {
        root: canonical_root,
        read_only,
    })
}

fn tool_definitions(read_only: bool) -> Vec<Value> {
    let mut tools = vec![
        tool_spec(
            "list_dir",
            "List files and subdirectories inside the configured root directory.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Relative path inside root (default: '.')" },
                    "max_entries": { "type": "integer", "description": "Maximum entries to return (1-500, default: 100)" }
                }
            }),
        ),
        tool_spec(
            "search_files",
            "Search filenames and UTF-8 text contents inside the configured root directory.",
            json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Case-insensitive substring to search for" },
                    "path": { "type": "string", "description": "Relative subdirectory inside root (default: '.')" },
                    "max_results": { "type": "integer", "description": "Maximum matches to return (1-200, default: 50)" }
                }
            }),
        ),
        tool_spec(
            "read_file",
            "Read a bounded slice of a UTF-8 file inside the configured root directory.",
            json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Relative path to a file inside root" },
                    "offset_bytes": { "type": "integer", "description": "Byte offset to start reading from (default: 0)" },
                    "max_bytes": { "type": "integer", "description": "Maximum bytes to return (1-131072, default: 32768)" }
                }
            }),
        ),
    ];

    let ro_note = if read_only {
        " (disabled in --read-only-default mode)"
    } else {
        " (requires human approval)"
    };
    tools.push(tool_spec(
        "write_file",
        &format!(
            "Write UTF-8 text content to a file inside the configured root directory{ro_note}."
        ),
        json!({
            "type": "object",
            "required": ["path", "content"],
            "properties": {
                "path": { "type": "string", "description": "Relative file path inside root" },
                "content": { "type": "string", "description": "UTF-8 file content" }
            }
        }),
    ));
    tools.push(tool_spec(
        "move_file",
        &format!("Move or rename a file within the configured root directory{ro_note}."),
        json!({
            "type": "object",
            "required": ["from", "to"],
            "properties": {
                "from": { "type": "string", "description": "Source relative path inside root" },
                "to": { "type": "string", "description": "Destination relative path inside root" }
            }
        }),
    ));
    tools.push(tool_spec(
        "delete_file",
        &format!("Delete a file inside the configured root directory{ro_note}."),
        json!({
            "type": "object",
            "required": ["path"],
            "properties": {
                "path": { "type": "string", "description": "Relative file path inside root" }
            }
        }),
    ));
    tools
}

fn reject_unsafe_relative(raw: &str) -> Result<PathBuf, String> {
    if raw.contains('\0') {
        return Err("path must not contain NUL bytes".to_string());
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err("absolute paths are not permitted; use a path relative to root".to_string());
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => normalized.push(part),
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err("path traversal outside root is not permitted".to_string());
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err("absolute paths are not permitted".to_string());
            }
        }
    }
    Ok(normalized)
}

fn is_sensitive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".env" || lower.starts_with(".env.") || lower == ".git" || lower == ".tacet"
}

fn is_sensitive_rel(rel: &Path) -> bool {
    rel.components().any(|component| match component {
        Component::Normal(part) => is_sensitive_name(&part.to_string_lossy()),
        _ => false,
    })
}

fn ensure_not_sensitive(raw: &str, rel: &Path) -> Result<(), String> {
    if is_sensitive_rel(rel) {
        return Err(format!("access to sensitive path `{raw}` is not permitted"));
    }
    Ok(())
}

/// Resolves an existing path strictly inside `root`, rejecting symlinks that
/// point outside `root` and blocking sensitive files (`.env`, `.env.*`, `.git`, `.tacet`).
fn resolve_existing(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let rel = reject_unsafe_relative(raw)?;
    ensure_not_sensitive(raw, &rel)?;
    let candidate = if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(&rel)
    };
    let canon = fs::canonicalize(&candidate)
        .map_err(|err| format!("cannot resolve path `{raw}`: {err}"))?;
    if !canon.starts_with(root) {
        return Err("path escapes the configured root directory".to_string());
    }
    if let Ok(canon_rel) = canon.strip_prefix(root) {
        ensure_not_sensitive(raw, canon_rel)?;
    }
    Ok(canon)
}

/// Resolves a write/move destination strictly inside `root`, refusing
/// symlink escapes (including dangling symlinks in intermediate directories)
/// and blocking sensitive paths (`.env`, `.env.*`, `.git`, `.tacet`).
fn resolve_destination(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let rel = reject_unsafe_relative(raw)?;
    if rel.as_os_str().is_empty() {
        return Err("destination path must not be the root directory itself".to_string());
    }
    ensure_not_sensitive(raw, &rel)?;
    let candidate = root.join(&rel);

    // If the destination itself is a symlink, refuse to write through it.
    if let Ok(meta) = fs::symlink_metadata(&candidate) {
        if meta.file_type().is_symlink() {
            return Err("refusing to write through a symlink".to_string());
        }
    }

    // Walk up using `symlink_metadata` so dangling symlinks are never skipped.
    let mut existing = candidate.clone();
    let mut missing_parts = Vec::new();
    loop {
        match fs::symlink_metadata(&existing) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err("refusing to write through a symlink".to_string());
                }
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let Some(name) = existing.file_name().map(PathBuf::from) else {
                    return Err("invalid destination path".to_string());
                };
                missing_parts.push(name);
                if !existing.pop() {
                    return Err("destination escapes root".to_string());
                }
            }
            Err(err) => {
                return Err(format!(
                    "cannot inspect parent directory for `{raw}`: {err}"
                ));
            }
        }
    }
    let canon_ancestor = fs::canonicalize(&existing)
        .map_err(|err| format!("cannot resolve parent directory for `{raw}`: {err}"))?;
    if !canon_ancestor.starts_with(root) {
        return Err("destination escapes the configured root directory".to_string());
    }

    let mut result = canon_ancestor;
    for part in missing_parts.into_iter().rev() {
        result.push(part);
    }
    if !result.starts_with(root) {
        return Err("destination escapes the configured root directory".to_string());
    }
    if let Ok(result_rel) = result.strip_prefix(root) {
        ensure_not_sensitive(raw, result_rel)?;
    }
    Ok(result)
}

fn rel_display(root: &Path, full: &Path) -> String {
    full.strip_prefix(root)
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| ".".to_string())
}

fn handle_list_dir(cfg: &FilesConfig, args: &Value) -> Result<String, String> {
    let raw_path = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let max_entries = args
        .get("max_entries")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(1, MAX_LIST_ENTRIES))
        .unwrap_or(DEFAULT_LIST_ENTRIES);

    let dir = resolve_existing(&cfg.root, raw_path)?;
    if !dir.is_dir() {
        return Err(format!("`{raw_path}` is not a directory"));
    }

    let mut entries = Vec::new();
    let rd = fs::read_dir(&dir).map_err(|err| format!("failed to read directory: {err}"))?;
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().to_string();
        if is_sensitive_name(&name) {
            continue;
        }
        let path = item.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        let kind = if meta.file_type().is_symlink() {
            "symlink"
        } else if meta.is_dir() {
            "dir"
        } else {
            "file"
        };
        entries.push(json!({
            "name": name,
            "path": rel_display(&cfg.root, &path),
            "type": kind,
            "size": meta.len(),
        }));
    }
    entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let total = entries.len();
    entries.truncate(max_entries);

    serde_json::to_string_pretty(&json!({
        "root": rel_display(&cfg.root, &dir),
        "total": total,
        "truncated": total > max_entries,
        "entries": entries,
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

fn search_recursive(
    root: &Path,
    dir: &Path,
    needle: &str,
    max_results: usize,
    results: &mut Vec<Value>,
) {
    if results.len() >= max_results {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<_> = rd.flatten().collect();
    items.sort_by_key(|e| e.file_name());

    for item in items {
        if results.len() >= max_results {
            break;
        }
        let entry_name = item.file_name().to_string_lossy().to_string();
        if is_sensitive_name(&entry_name) {
            continue;
        }
        let path = item.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            // Never traverse symlinks during recursive search.
            continue;
        }
        let rel = rel_display(root, &path);
        if meta.is_dir() {
            search_recursive(root, &path, needle, max_results, results);
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        if rel.to_lowercase().contains(needle) {
            results.push(json!({
                "path": rel,
                "match": "filename",
            }));
            continue;
        }
        if meta.len() > MAX_SEARCH_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if results.len() >= max_results {
                break;
            }
            if line.to_lowercase().contains(needle) {
                let snippet: String = line.chars().take(200).collect();
                results.push(json!({
                    "path": rel,
                    "match": "content",
                    "line": idx + 1,
                    "snippet": snippet,
                }));
            }
        }
    }
}

fn handle_search_files(cfg: &FilesConfig, args: &Value) -> Result<String, String> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .ok_or_else(|| "search_files requires a non-empty 'query'".to_string())?;
    let raw_path = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let max_results = args
        .get("max_results")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(1, MAX_SEARCH_RESULTS))
        .unwrap_or(DEFAULT_SEARCH_RESULTS);

    let start = resolve_existing(&cfg.root, raw_path)?;
    if !start.is_dir() {
        return Err(format!("`{raw_path}` is not a directory"));
    }

    let needle = query.to_lowercase();
    let mut results = Vec::new();
    search_recursive(&cfg.root, &start, &needle, max_results, &mut results);

    serde_json::to_string_pretty(&json!({
        "query": query,
        "count": results.len(),
        "results": results,
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

fn handle_read_file(cfg: &FilesConfig, args: &Value) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "read_file requires 'path'".to_string())?;
    let offset = args
        .get("offset_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let max_bytes = args
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(1, MAX_READ_BYTES))
        .unwrap_or(DEFAULT_READ_BYTES);

    let target = resolve_existing(&cfg.root, raw_path)?;
    if !target.is_file() {
        return Err(format!("`{raw_path}` is not a regular file"));
    }
    let mut file = File::open(&target).map_err(|err| format!("failed to open file: {err}"))?;
    let total_bytes = file
        .metadata()
        .map_err(|err| format!("failed to inspect file: {err}"))?
        .len();
    if offset >= total_bytes && total_bytes > 0 {
        return Err(format!(
            "offset_bytes ({offset}) exceeds file size ({total_bytes})"
        ));
    }
    if offset > 0 {
        file.seek(SeekFrom::Start(offset))
            .map_err(|err| format!("failed to seek file: {err}"))?;
    }
    let mut buf = Vec::with_capacity(max_bytes.min(total_bytes as usize));
    file.take(max_bytes as u64)
        .read_to_end(&mut buf)
        .map_err(|err| format!("failed to read file: {err}"))?;
    let truncated = offset.saturating_add(buf.len() as u64) < total_bytes;
    let text = String::from_utf8_lossy(&buf);

    serde_json::to_string_pretty(&json!({
        "path": rel_display(&cfg.root, &target),
        "total_bytes": total_bytes,
        "offset_bytes": offset,
        "returned_bytes": buf.len(),
        "truncated": truncated,
        "content": text,
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

fn handle_write_file(cfg: &FilesConfig, args: &Value) -> Result<String, String> {
    if cfg.read_only {
        return Err(
            "write_file refused: server is running in --read-only-default mode".to_string(),
        );
    }
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "write_file requires 'path'".to_string())?;
    let content = args
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| "write_file requires string 'content'".to_string())?;
    if content.len() > MAX_WRITE_BYTES {
        return Err(format!(
            "write_file content exceeds {MAX_WRITE_BYTES} bytes limit"
        ));
    }

    let dest = resolve_destination(&cfg.root, raw_path)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("failed to create parent dir: {err}"))?;
    }
    fs::write(&dest, content.as_bytes()).map_err(|err| format!("failed to write file: {err}"))?;

    serde_json::to_string_pretty(&json!({
        "status": "written",
        "path": rel_display(&cfg.root, &dest),
        "bytes": content.len(),
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

fn handle_move_file(cfg: &FilesConfig, args: &Value) -> Result<String, String> {
    if cfg.read_only {
        return Err("move_file refused: server is running in --read-only-default mode".to_string());
    }
    let raw_from = args
        .get("from")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "move_file requires 'from'".to_string())?;
    let raw_to = args
        .get("to")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "move_file requires 'to'".to_string())?;

    let from = resolve_existing(&cfg.root, raw_from)?;
    if from == cfg.root {
        return Err("refusing to move the root directory itself".to_string());
    }
    let to = resolve_destination(&cfg.root, raw_to)?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("failed to create parent dir: {err}"))?;
    }
    fs::rename(&from, &to).map_err(|err| format!("failed to move file: {err}"))?;

    serde_json::to_string_pretty(&json!({
        "status": "moved",
        "from": rel_display(&cfg.root, &from),
        "to": rel_display(&cfg.root, &to),
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

fn handle_delete_file(cfg: &FilesConfig, args: &Value) -> Result<String, String> {
    if cfg.read_only {
        return Err(
            "delete_file refused: server is running in --read-only-default mode".to_string(),
        );
    }
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "delete_file requires 'path'".to_string())?;

    let target = resolve_existing(&cfg.root, raw_path)?;
    if target == cfg.root {
        return Err("refusing to delete the root directory itself".to_string());
    }
    if target.is_dir() {
        return Err("delete_file only removes files, not directories".to_string());
    }
    fs::remove_file(&target).map_err(|err| format!("failed to delete file: {err}"))?;

    serde_json::to_string_pretty(&json!({
        "status": "deleted",
        "path": rel_display(&cfg.root, &target),
    }))
    .map_err(|err| format!("serialization error: {err}"))
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let cfg = parse_args(args)?;
    let tools = tool_definitions(cfg.read_only);
    run_stdio_sync(
        "tacet-mcp-files",
        output_cap(MAX_RESPONSE_BYTES),
        tools,
        |name, call_args| match name {
            "list_dir" => handle_list_dir(&cfg, call_args),
            "search_files" => handle_search_files(&cfg, call_args),
            "read_file" => handle_read_file(&cfg, call_args),
            "write_file" => handle_write_file(&cfg, call_args),
            "move_file" => handle_move_file(&cfg, call_args),
            "delete_file" => handle_delete_file(&cfg, call_args),
            other => Err(format!("unknown tool `{}`", bounded_arg(other))),
        },
    )
}
