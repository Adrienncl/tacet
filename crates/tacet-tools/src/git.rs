//! `git` tool: bounded git operations (worktree creation, commit, status).
//! Commands always run directly with fixed arguments under a timeout, never through a shell.

use std::fs;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tacet_core::tool::{Tool, ToolSpec};
use tokio::process::Command;
use tokio::time::timeout;

const GIT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_STATUS_LINES: usize = 40;
const MAX_OUTPUT_CHARS: usize = 600;
const ALLOWED_BRANCH_TYPES: &[&str] = &[
    "feat", "fix", "docs", "chore", "refactor", "test", "perf", "ci", "build", "style", "revert",
];

pub struct GitTool;

impl Tool for GitTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "git",
            short_description:
                "Bounded git actions: worktree_add, commit, status (never pushes or commits on main).",
            parameters_json_schema: r#"{"type":"object","properties":{"action":{"type":"string","enum":["worktree_add","commit","status"]},"path":{"type":"string"},"issue":{"type":"integer"},"slug":{"type":"string"},"branch_type":{"type":"string"},"files":{"type":"array","items":{"type":"string"}},"message":{"type":"string"}},"required":["action","path"]}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value =
                serde_json::from_str(arguments_json).map_err(|e| format!("Invalid JSON: {e}"))?;
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'action' parameter".to_string())?;
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing 'path' parameter".to_string())?;

            match action {
                "worktree_add" => worktree_add(&args, path).await,
                "commit" => commit(&args, path).await,
                "status" => status(path).await,
                other => Err(format!("Unknown git action: {other}")),
            }
        })
    }
}

async fn worktree_add(args: &Value, path: &str) -> Result<String, String> {
    let repo = canonical_repo(path)?;
    let issue = args
        .get("issue")
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0)
        .ok_or_else(|| "Parameter 'issue' must be a positive integer".to_string())?;
    let slug = args
        .get("slug")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing 'slug' parameter".to_string())?;
    validate_slug(slug)?;
    let branch_type = args
        .get("branch_type")
        .and_then(|v| v.as_str())
        .unwrap_or("feat");
    if !ALLOWED_BRANCH_TYPES.contains(&branch_type) {
        return Err(format!(
            "Invalid branch type '{branch_type}'; allowed: {}",
            ALLOWED_BRANCH_TYPES.join(", ")
        ));
    }

    let branch = format!("{branch_type}/issue-{issue}-{slug}");
    validate_branch_name(&branch)?;

    let parent = repo
        .parent()
        .ok_or_else(|| "Repository has no parent directory".to_string())?;
    let worktrees_dir = parent.join("tacet-worktrees");
    let target = worktrees_dir.join(format!("issue-{issue}-{slug}"));
    if fs::symlink_metadata(&target).is_ok() {
        return Err(format!(
            "Refusing to overwrite existing worktree path: {}",
            target.display()
        ));
    }
    fs::create_dir_all(&worktrees_dir)
        .map_err(|e| format!("Cannot create worktrees directory: {e}"))?;
    let target_str = target
        .to_str()
        .ok_or_else(|| "Worktree path is not valid UTF-8".to_string())?;

    let output = run_git(
        &repo,
        &["worktree", "add", "-b", &branch, target_str, "main"],
    )
    .await?;
    if !output.status.success() {
        return Err(format!(
            "git worktree add failed: {}",
            summarize_stderr(&output)
        ));
    }

    Ok(format!(
        "worktree added on branch {branch} at {}",
        truncate_chars(target_str, MAX_OUTPUT_CHARS)
    ))
}

async fn commit(args: &Value, path: &str) -> Result<String, String> {
    let repo = canonical_repo(path)?;

    let head = run_git(&repo, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await?;
    if !head.status.success() {
        return Err("Refusing to commit on detached HEAD".to_string());
    }
    let branch = String::from_utf8_lossy(&head.stdout).trim().to_string();
    if branch == "main" {
        return Err("Refusing to commit on main".to_string());
    }

    let message = args
        .get("message")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| "Parameter 'message' must not be empty".to_string())?;
    if message.contains('\0') || message.chars().count() > 2000 {
        return Err("Commit message is invalid or too long".to_string());
    }

    let files: Vec<String> = args
        .get("files")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Parameter 'files' must be a non-empty array".to_string())?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| "Each entry in 'files' must be a string".to_string())
        })
        .collect::<Result<_, _>>()?;
    if files.is_empty() {
        return Err("Parameter 'files' must not be empty".to_string());
    }
    for file in &files {
        validate_repo_path(file)?;
        let metadata = fs::symlink_metadata(repo.join(file))
            .map_err(|e| format!("Cannot read '{file}': {e}"))?;
        if metadata.is_dir() {
            return Err(format!(
                "Refusing directory path '{file}': list explicit files"
            ));
        }
    }

    let staged_before = run_git(
        &repo,
        &[
            "--literal-pathspecs",
            "diff",
            "--cached",
            "--name-only",
            "-z",
        ],
    )
    .await?;
    if !staged_before.status.success() {
        return Err(format!(
            "git diff --cached failed: {}",
            summarize_stderr(&staged_before)
        ));
    }
    if staged_before.stdout.iter().any(|b| *b != 0) {
        return Err(
            "Refusing to commit with pre-staged changes; stage files explicitly via 'files'"
                .to_string(),
        );
    }

    let mut add_args = vec![
        "--literal-pathspecs".to_string(),
        "add".to_string(),
        "--".to_string(),
    ];
    add_args.extend(files.iter().cloned());
    let add_refs: Vec<&str> = add_args.iter().map(String::as_str).collect();
    let add = run_git(&repo, &add_refs).await?;
    if !add.status.success() {
        return Err(format!("git add failed: {}", summarize_stderr(&add)));
    }

    let staged_after = run_git(
        &repo,
        &[
            "--literal-pathspecs",
            "diff",
            "--cached",
            "--name-only",
            "-z",
        ],
    )
    .await?;
    if !staged_after.status.success() {
        return Err(format!(
            "git diff --cached failed: {}",
            summarize_stderr(&staged_after)
        ));
    }
    let staged_text = String::from_utf8_lossy(&staged_after.stdout);
    for name in staged_text.split('\0').filter(|s| !s.is_empty()) {
        validate_repo_path(name)?;
    }

    let mut commit_args = vec![
        "--literal-pathspecs".to_string(),
        "commit".to_string(),
        "--only".to_string(),
        "-m".to_string(),
        message.to_string(),
        "--".to_string(),
    ];
    commit_args.extend(files.iter().cloned());
    let commit_refs: Vec<&str> = commit_args.iter().map(String::as_str).collect();
    let commit = run_git(&repo, &commit_refs).await?;
    if !commit.status.success() {
        return Err(format!("git commit failed: {}", summarize_stderr(&commit)));
    }

    let sha = run_git(&repo, &["rev-parse", "--short", "HEAD"]).await?;
    if !sha.status.success() {
        return Err(format!("git rev-parse failed: {}", summarize_stderr(&sha)));
    }
    let sha = String::from_utf8_lossy(&sha.stdout).trim().to_string();
    let subject = message.lines().next().unwrap_or(message);
    Ok(truncate_chars(
        &format!("commit {sha}: {subject}"),
        MAX_OUTPUT_CHARS,
    ))
}

async fn status(path: &str) -> Result<String, String> {
    let repo = canonical_repo(path)?;

    let head = run_git(&repo, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await?;
    let branch = if head.status.success() {
        let name = String::from_utf8_lossy(&head.stdout).trim().to_string();
        if name.is_empty() {
            "(detached HEAD)".to_string()
        } else {
            name
        }
    } else {
        "(detached HEAD)".to_string()
    };

    let out = run_git(&repo, &["status", "--short"]).await?;
    if !out.status.success() {
        return Err(format!("git status failed: {}", summarize_stderr(&out)));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let all_lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    let shown: Vec<String> = all_lines
        .iter()
        .take(MAX_STATUS_LINES)
        .map(|l| truncate_chars(l, 120))
        .collect();
    let mut summary = if shown.is_empty() {
        "clean".to_string()
    } else {
        shown.join("\n")
    };
    if all_lines.len() > MAX_STATUS_LINES {
        summary.push_str(&format!(
            "\n... ({} more changed entries omitted)",
            all_lines.len() - MAX_STATUS_LINES
        ));
    }

    Ok(truncate_chars(
        &format!("branch: {branch}\nstatus:\n{summary}"),
        MAX_OUTPUT_CHARS,
    ))
}

fn canonical_repo(path: &str) -> Result<PathBuf, String> {
    let canonical =
        fs::canonicalize(path).map_err(|e| format!("Cannot resolve path '{path}': {e}"))?;
    if !canonical.is_dir() {
        return Err(format!("Path is not a directory: {path}"));
    }
    Ok(canonical)
}

fn validate_slug(slug: &str) -> Result<(), String> {
    if slug.is_empty() || slug.len() > 60 {
        return Err("Slug must be between 1 and 60 characters".to_string());
    }
    if slug.starts_with('-')
        || slug.ends_with('-')
        || slug.contains("--")
        || !slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(format!(
            "Invalid slug '{slug}': use lowercase letters, digits and single hyphens only"
        ));
    }
    Ok(())
}

fn validate_branch_name(branch: &str) -> Result<(), String> {
    if branch.is_empty()
        || branch.len() > 120
        || branch.starts_with('-')
        || branch.starts_with('/')
        || branch.ends_with('/')
        || branch.ends_with('.')
        || branch == "@"
        || branch.contains("..")
        || branch.contains("@{")
        || branch.contains("//")
        || branch
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "~^:?*[\\".contains(c))
    {
        return Err(format!("Invalid branch name '{branch}'"));
    }
    if branch
        .split('/')
        .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
    {
        return Err(format!("Invalid branch name '{branch}'"));
    }
    Ok(())
}

fn validate_repo_path(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("File path must not be empty".to_string());
    }
    if raw.contains('\0') || raw.contains('\\') {
        return Err(format!("Invalid file path '{raw}'"));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(format!("File path must be relative: '{raw}'"));
    }
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                has_normal = true;
                let name = part.to_string_lossy().to_lowercase();
                if name == ".git" {
                    return Err(format!("Forbidden path '.git': '{raw}'"));
                }
                if name == ".tacet" {
                    return Err(format!("Forbidden path '.tacet/': '{raw}'"));
                }
                if is_secret_name(&name) {
                    return Err(format!("Forbidden secret/environment path: '{raw}'"));
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("Path traversal refused: '{raw}'"));
            }
        }
    }
    if !has_normal {
        return Err(format!("Invalid file path '{raw}'"));
    }
    Ok(())
}

fn is_secret_name(name: &str) -> bool {
    name == ".env"
        || name.starts_with(".env.")
        || name == "secrets"
        || name.starts_with("secrets.")
        || name == "credentials"
        || name.starts_with("credentials.")
        || matches!(name, "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa")
        || [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore"]
            .iter()
            .any(|ext| name.ends_with(ext))
}

async fn run_git(repo: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    crate::process::hide_console_window(&mut cmd);
    timeout(GIT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("git timed out after {}s", GIT_TIMEOUT.as_secs()))?
        .map_err(|e| format!("Failed to launch git: {e}"))
}

fn summarize_stderr(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        format!("git exited with {}", output.status)
    } else {
        truncate_chars(trimmed, 300)
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::{validate_branch_name, validate_repo_path, validate_slug, GitTool};
    use serde_json::{json, Value};
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tacet_core::tool::Tool;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempRepo {
        root: PathBuf,
        repo: PathBuf,
    }

    impl TempRepo {
        fn new() -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
            let root = std::env::temp_dir().join(format!(
                "tacet-git-tool-{}-{}-{}",
                std::process::id(),
                nanos,
                unique
            ));
            let repo = root.join("repo");
            fs::create_dir_all(&repo).unwrap();
            let temp = Self { root, repo };
            temp.run_git(&["init", "-b", "main"]);
            temp.run_git(&["config", "user.name", "Tacet Test"]);
            temp.run_git(&["config", "user.email", "tacet-test@example.com"]);
            temp.run_git(&["config", "commit.gpgsign", "false"]);
            fs::write(temp.repo.join("README.md"), "init\n").unwrap();
            temp.run_git(&["add", "README.md"]);
            temp.run_git(&["commit", "-m", "init"]);
            temp
        }

        fn run_git(&self, args: &[&str]) -> std::process::Output {
            let output = Command::new("git")
                .arg("-C")
                .arg(&self.repo)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
            output
        }

        fn path(&self) -> String {
            self.repo.to_string_lossy().to_string()
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    async fn call(args: Value) -> Result<String, String> {
        GitTool.execute_raw(&args.to_string()).await
    }

    async fn add_worktree(repo: &TempRepo) -> PathBuf {
        let out = call(json!({
            "action": "worktree_add",
            "path": repo.path(),
            "issue": 69,
            "slug": "git-tool",
            "branch_type": "feat"
        }))
        .await
        .unwrap();
        assert!(out.contains("feat/issue-69-git-tool"));
        repo.root.join("tacet-worktrees").join("issue-69-git-tool")
    }

    #[tokio::test]
    async fn worktree_add_creates_isolated_worktree_and_branch() {
        let repo = TempRepo::new();
        let target = add_worktree(&repo).await;
        assert!(target.is_dir());
        let branches = repo.run_git(&["branch", "--list"]);
        assert!(String::from_utf8_lossy(&branches.stdout).contains("feat/issue-69-git-tool"));
        let status = call(json!({"action": "status", "path": target.to_string_lossy()}))
            .await
            .unwrap();
        assert!(status.contains("branch: feat/issue-69-git-tool"));
    }

    #[tokio::test]
    async fn worktree_add_refuses_existing_target_path() {
        let repo = TempRepo::new();
        let target = add_worktree(&repo).await;
        let again = call(json!({
            "action": "worktree_add",
            "path": repo.path(),
            "issue": 69,
            "slug": "git-tool",
            "branch_type": "feat"
        }))
        .await;
        assert!(again.is_err());
        assert!(target.is_dir());
    }

    #[test]
    fn branch_and_slug_validation_refuses_traversal_and_bad_names() {
        assert!(validate_slug("git-tool").is_ok());
        assert!(validate_slug("../evil").is_err());
        assert!(validate_slug("a/b").is_err());
        assert!(validate_slug("Bad_Slug").is_err());
        assert!(validate_slug("-leading").is_err());
        assert!(validate_slug("trailing-").is_err());
        assert!(validate_branch_name("feat/issue-69-git-tool").is_ok());
        assert!(validate_branch_name("feat/../main").is_err());
        assert!(validate_branch_name("feat/issue 69").is_err());
        assert!(validate_branch_name("-dash").is_err());
        assert!(validate_branch_name("feat/issue-69.lock").is_err());
    }

    #[tokio::test]
    async fn worktree_add_refuses_traversal_and_invalid_branch_type() {
        let repo = TempRepo::new();
        let traversal = call(json!({
            "action": "worktree_add",
            "path": repo.path(),
            "issue": 69,
            "slug": "../outside",
            "branch_type": "feat"
        }))
        .await;
        assert!(traversal.is_err());
        assert!(!repo.root.join("outside").exists());

        let invalid_type = call(json!({
            "action": "worktree_add",
            "path": repo.path(),
            "issue": 69,
            "slug": "git-tool",
            "branch_type": "weird/../../x"
        }))
        .await;
        assert!(invalid_type.is_err());
    }

    #[tokio::test]
    async fn commit_refuses_on_main() {
        let repo = TempRepo::new();
        fs::write(repo.repo.join("new.txt"), "hello\n").unwrap();
        let result = call(json!({
            "action": "commit",
            "path": repo.path(),
            "files": ["new.txt"],
            "message": "should not commit"
        }))
        .await;
        assert!(result.is_err());
        let log = repo.run_git(&["rev-list", "--count", "HEAD"]);
        assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "1");
    }

    #[tokio::test]
    async fn commit_refuses_detached_head() {
        let repo = TempRepo::new();
        let worktree = add_worktree(&repo).await;
        let detach = Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args(["checkout", "--detach"])
            .output()
            .unwrap();
        assert!(detach.status.success());
        fs::write(worktree.join("new.txt"), "hello\n").unwrap();
        let result = call(json!({
            "action": "commit",
            "path": worktree.to_string_lossy(),
            "files": ["new.txt"],
            "message": "should not commit"
        }))
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn commit_refuses_traversal_and_forbidden_paths() {
        let repo = TempRepo::new();
        let worktree = add_worktree(&repo).await;
        fs::write(repo.root.join("outside.txt"), "secret\n").unwrap();
        fs::write(worktree.join(".env"), "KEY=value\n").unwrap();
        fs::create_dir_all(worktree.join(".tacet")).unwrap();
        fs::write(worktree.join(".tacet").join("state.json"), "{}\n").unwrap();
        fs::write(worktree.join("secrets.pem"), "-----BEGIN-----\n").unwrap();

        let traversal = call(json!({
            "action": "commit",
            "path": worktree.to_string_lossy(),
            "files": ["../outside.txt"],
            "message": "nope"
        }))
        .await;
        assert!(traversal.is_err());

        for forbidden in [".env", ".tacet/state.json", "secrets.pem"] {
            let result = call(json!({
                "action": "commit",
                "path": worktree.to_string_lossy(),
                "files": [forbidden],
                "message": "nope"
            }))
            .await;
            assert!(result.is_err(), "expected refusal for {forbidden}");
        }
        let status = call(json!({"action": "status", "path": worktree.to_string_lossy()}))
            .await
            .unwrap();
        let status_lines: Vec<&str> = status.lines().skip(2).collect();
        assert!(
            status_lines.iter().all(|l| l.starts_with("?? ")),
            "nothing should be staged: {status}"
        );
    }

    #[test]
    fn repo_path_validation_rejects_absolute_and_parent_components() {
        assert!(validate_repo_path("src/lib.rs").is_ok());
        assert!(validate_repo_path("../outside.txt").is_err());
        assert!(validate_repo_path("/etc/passwd").is_err());
        assert!(validate_repo_path(".git/config").is_err());
        assert!(validate_repo_path(".env").is_err());
        assert!(validate_repo_path(".env.local").is_err());
        assert!(validate_repo_path("certs/server.key").is_err());
        assert!(validate_repo_path("nested/.tacet/state.json").is_err());
    }

    #[tokio::test]
    async fn commit_returns_bounded_summary_and_status_lists_changes() {
        let repo = TempRepo::new();
        let worktree = add_worktree(&repo).await;
        fs::write(worktree.join("hello.txt"), "hello world\n").unwrap();
        fs::write(worktree.join("untracked.txt"), "later\n").unwrap();

        let before = call(json!({"action": "status", "path": worktree.to_string_lossy()}))
            .await
            .unwrap();
        assert!(before.contains("branch: feat/issue-69-git-tool"));
        assert!(before.contains("?? hello.txt"));
        assert!(before.contains("?? untracked.txt"));

        let summary = call(json!({
            "action": "commit",
            "path": worktree.to_string_lossy(),
            "files": ["hello.txt"],
            "message": "feat: add hello"
        }))
        .await
        .unwrap();
        assert!(
            summary.starts_with("commit "),
            "unexpected summary: {summary}"
        );
        assert!(summary.contains(": feat: add hello"));
        assert!(!summary.contains("hello world"));

        let head = Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args(["rev-parse", "--short", "HEAD"])
            .output()
            .unwrap();
        let sha = String::from_utf8_lossy(&head.stdout).trim().to_string();
        assert!(summary.contains(&sha));

        let subject = Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args(["log", "-1", "--format=%s"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&subject.stdout).trim(),
            "feat: add hello"
        );

        let after = call(json!({"action": "status", "path": worktree.to_string_lossy()}))
            .await
            .unwrap();
        assert!(after.contains("?? untracked.txt"));
        assert!(!after.contains("hello.txt"));
    }

    #[tokio::test]
    async fn commit_refuses_directory_paths_and_skips_nested_forbidden_files() {
        let repo = TempRepo::new();
        let worktree = add_worktree(&repo).await;
        fs::create_dir_all(worktree.join("config")).unwrap();
        fs::write(worktree.join("config").join(".env"), "SECRET=1\n").unwrap();
        let result = call(json!({
            "action": "commit",
            "path": worktree.to_string_lossy(),
            "files": ["config"],
            "message": "nope"
        }))
        .await;
        assert!(result.is_err());
        let staged = Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args(["diff", "--cached", "--name-only"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&staged.stdout).trim().is_empty());
    }

    #[tokio::test]
    async fn commit_refuses_pre_staged_changes() {
        let repo = TempRepo::new();
        let worktree = add_worktree(&repo).await;
        fs::write(worktree.join("other.txt"), "other\n").unwrap();
        let staged = Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args(["add", "other.txt"])
            .output()
            .unwrap();
        assert!(staged.status.success());
        fs::write(worktree.join("hello.txt"), "hello\n").unwrap();
        let result = call(json!({
            "action": "commit",
            "path": worktree.to_string_lossy(),
            "files": ["hello.txt"],
            "message": "should not commit"
        }))
        .await;
        assert!(result.is_err());
        let log = Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args(["rev-list", "--count", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "1");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commit_ignores_git_hooks() {
        use std::os::unix::fs::PermissionsExt;
        let repo = TempRepo::new();
        let hook = repo.repo.join(".git").join("hooks").join("pre-commit");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\necho blocked >&2\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let worktree = add_worktree(&repo).await;
        fs::write(worktree.join("hello.txt"), "hello\n").unwrap();
        let result = call(json!({
            "action": "commit",
            "path": worktree.to_string_lossy(),
            "files": ["hello.txt"],
            "message": "feat: add hello"
        }))
        .await;
        assert!(result.is_ok(), "hook should be ignored: {result:?}");
        assert!(result.unwrap().starts_with("commit "));
    }

    #[tokio::test]
    async fn unknown_action_is_refused() {
        let repo = TempRepo::new();
        let result = call(json!({
            "action": "push",
            "path": repo.path()
        }))
        .await;
        assert!(result.is_err());
    }
}
