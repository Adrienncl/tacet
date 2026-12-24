//! `github` tool: bounded `gh` CLI operations (read an issue, open a linked PR, comment)
//! restricted to the repository allowlisted in `TACET_GITHUB_REPO`.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tacet_core::tool::{Tool, ToolSpec};
use tokio::process::Command;
use tokio::time::timeout;

const GH_TIMEOUT: Duration = Duration::from_secs(30);
const GH_LAUNCH_ATTEMPTS: u32 = 5;
const GH_LAUNCH_RETRY_DELAY: Duration = Duration::from_millis(10);
const MAX_READ_CHARS: usize = 1500;
const MAX_OUTPUT_CHARS: usize = 600;
const MAX_COMMENT_PREVIEW: usize = 300;
const MAX_COMMENTS_SHOWN: usize = 10;
const MAX_TITLE_CHARS: usize = 256;
const MAX_BODY_CHARS: usize = 4000;

enum RepoSource {
    Env,
    #[cfg(test)]
    Fixed(Option<String>),
}

pub struct GithubTool {
    gh_bin: PathBuf,
    repo_source: RepoSource,
}

impl Default for GithubTool {
    fn default() -> Self {
        Self {
            gh_bin: PathBuf::from("gh"),
            repo_source: RepoSource::Env,
        }
    }
}

impl GithubTool {
    #[cfg(test)]
    fn for_test(gh_bin: PathBuf, repo: Option<&str>) -> Self {
        Self {
            gh_bin,
            repo_source: RepoSource::Fixed(repo.map(str::to_string)),
        }
    }

    fn resolve_repo(&self) -> Result<String, String> {
        match &self.repo_source {
            RepoSource::Env => {
                resolve_allowlist(std::env::var("TACET_GITHUB_REPO").ok().as_deref())
            }
            #[cfg(test)]
            RepoSource::Fixed(repo) => resolve_allowlist(repo.as_deref()),
        }
    }

    async fn run_gh(&self, args: &[String]) -> Result<std::process::Output, String> {
        for attempt in 1..=GH_LAUNCH_ATTEMPTS {
            let mut cmd = Command::new(&self.gh_bin);
            cmd.args(args)
                .env("GH_PROMPT_DISABLED", "1")
                .env("NO_COLOR", "1")
                .stdin(Stdio::null())
                .kill_on_drop(true);
            crate::process::hide_console_window(&mut cmd);
            match timeout(GH_TIMEOUT, cmd.output()).await {
                Ok(Ok(output)) => return Ok(output),
                Ok(Err(err)) if is_text_file_busy(&err) && attempt < GH_LAUNCH_ATTEMPTS => {
                    // A concurrently spawned child can briefly inherit a
                    // writable descriptor to the executable between fork and
                    // exec, making launch fail with ETXTBSY. Retry the launch.
                    tokio::time::sleep(GH_LAUNCH_RETRY_DELAY).await;
                }
                Ok(Err(err)) => return Err(format!("Failed to launch gh: {err}")),
                Err(_) => {
                    return Err(format!("gh timed out after {}s", GH_TIMEOUT.as_secs()));
                }
            }
        }
        Err("Failed to launch gh: executable remained busy".to_string())
    }
}

impl Tool for GithubTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "github",
            short_description:
                "Bounded GitHub actions via gh: read_issue, create_pr (linked issue, base main), comment. Repository is allowlisted by TACET_GITHUB_REPO.",
            parameters_json_schema: r#"{"type":"object","properties":{"action":{"type":"string","enum":["read_issue","create_pr","comment"]},"number":{"type":"integer"},"title":{"type":"string"},"body":{"type":"string"},"head":{"type":"string"},"base":{"type":"string"}},"required":["action"]}"#,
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
            let repo = self.resolve_repo()?;

            match action {
                "read_issue" => self.read_issue(&args, &repo).await,
                "create_pr" => self.create_pr(&args, &repo).await,
                "comment" => self.comment(&args, &repo).await,
                other => Err(format!("Unknown github action: {other}")),
            }
        })
    }
}

impl GithubTool {
    async fn read_issue(&self, args: &Value, repo: &str) -> Result<String, String> {
        let number = issue_number(args)?;
        let gh_args = vec![
            "issue".to_string(),
            "view".to_string(),
            number.to_string(),
            "-R".to_string(),
            repo.to_string(),
            "--json".to_string(),
            "title,body,labels,state,comments".to_string(),
        ];
        let output = self.run_gh(&gh_args).await?;
        if !output.status.success() {
            return Err(format!(
                "gh issue view failed: {}",
                summarize_stderr(&output)
            ));
        }
        let data: Value = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("Invalid JSON returned by gh issue view: {e}"))?;
        let title = data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("(no title)");
        let state = data
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("UNKNOWN");
        let labels = data
            .get("labels")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|label| label.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "none".to_string());
        let body = data
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let comments = data
            .get("comments")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut summary =
            format!("#{number} {title}\nstate: {state}\nlabels: {labels}\nbody:\n{body}");
        if !comments.is_empty() {
            summary.push_str(&format!("\ncomments ({}):", comments.len()));
            for comment in comments.iter().take(MAX_COMMENTS_SHOWN) {
                let author = comment
                    .get("author")
                    .and_then(|a| a.get("login"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let text = comment.get("body").and_then(Value::as_str).unwrap_or("");
                summary.push_str(&format!(
                    "\n- @{author}: {}",
                    truncate_chars(text.trim(), MAX_COMMENT_PREVIEW)
                ));
            }
            if comments.len() > MAX_COMMENTS_SHOWN {
                summary.push_str(&format!(
                    "\n... ({} more comments omitted)",
                    comments.len() - MAX_COMMENTS_SHOWN
                ));
            }
        }
        Ok(truncate_chars(&summary, MAX_READ_CHARS))
    }

    async fn create_pr(&self, args: &Value, repo: &str) -> Result<String, String> {
        let title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| "Parameter 'title' must not be empty".to_string())?;
        if title.chars().count() > MAX_TITLE_CHARS || title.contains(['\0', '\n', '\r']) {
            return Err(format!(
                "PR title must be a single line of at most {MAX_TITLE_CHARS} characters"
            ));
        }
        let body = args
            .get("body")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .ok_or_else(|| "Parameter 'body' must not be empty".to_string())?;
        if body.chars().count() > MAX_BODY_CHARS {
            return Err(format!("PR body exceeds {MAX_BODY_CHARS} characters"));
        }
        if contains_secret_like(body) {
            return Err("Refusing PR body that looks like it contains a secret".to_string());
        }
        let head = args
            .get("head")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .ok_or_else(|| "Parameter 'head' must be a non-empty branch name".to_string())?;
        if head.eq_ignore_ascii_case("main") || head == "refs/heads/main" {
            return Err("Refusing to open a PR from main".to_string());
        }
        validate_branch_name(head)?;
        if let Some(base) = args.get("base").and_then(Value::as_str) {
            if base.trim() != "main" {
                return Err("PR base must be main".to_string());
            }
        }

        let linked_issues = find_linked_issues(body);
        if linked_issues.is_empty() {
            return Err("PR body must link an existing issue with 'Closes #<N>'".to_string());
        }
        for number in &linked_issues {
            let check_args = vec![
                "issue".to_string(),
                "view".to_string(),
                number.to_string(),
                "-R".to_string(),
                repo.to_string(),
                "--json".to_string(),
                "number".to_string(),
            ];
            let checked = self.run_gh(&check_args).await?;
            if !checked.status.success() {
                return Err(format!(
                    "Linked issue #{number} does not exist or is not accessible: {}",
                    summarize_stderr(&checked)
                ));
            }
        }

        let gh_args = vec![
            "pr".to_string(),
            "create".to_string(),
            "-R".to_string(),
            repo.to_string(),
            "--base".to_string(),
            "main".to_string(),
            "--head".to_string(),
            head.to_string(),
            "--title".to_string(),
            title.to_string(),
            "--body".to_string(),
            body.to_string(),
        ];
        let output = self.run_gh(&gh_args).await?;
        if !output.status.success() {
            return Err(format!(
                "gh pr create failed: {}",
                summarize_stderr(&output)
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let url = stdout
            .lines()
            .map(str::trim)
            .rev()
            .find(|line| line.starts_with("http") && line.contains("/pull/"))
            .ok_or_else(|| "gh pr create did not return a pull request URL".to_string())?;
        let pr_number = parse_pull_number(url).ok_or_else(|| {
            "gh pr create returned a URL without a pull request number".to_string()
        })?;
        Ok(truncate_chars(
            &format!("PR #{pr_number}: {url}"),
            MAX_OUTPUT_CHARS,
        ))
    }

    async fn comment(&self, args: &Value, repo: &str) -> Result<String, String> {
        let number = issue_number(args)?;
        let body = args
            .get("body")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .ok_or_else(|| "Parameter 'body' must not be empty".to_string())?;
        if body.chars().count() > MAX_BODY_CHARS {
            return Err(format!("Comment body exceeds {MAX_BODY_CHARS} characters"));
        }
        if contains_secret_like(body) {
            return Err("Refusing comment that looks like it contains a secret".to_string());
        }

        let gh_args = vec![
            "issue".to_string(),
            "comment".to_string(),
            number.to_string(),
            "-R".to_string(),
            repo.to_string(),
            "--body".to_string(),
            body.to_string(),
        ];
        let output = self.run_gh(&gh_args).await?;
        if !output.status.success() {
            return Err(format!(
                "gh issue comment failed: {}",
                summarize_stderr(&output)
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let summary = match stdout
            .lines()
            .map(str::trim)
            .rev()
            .find(|line| line.starts_with("http"))
        {
            Some(url) => format!("comment on #{number}: {url}"),
            None => format!("comment posted on #{number}"),
        };
        Ok(truncate_chars(&summary, MAX_OUTPUT_CHARS))
    }
}

fn is_text_file_busy(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(libc::ETXTBSY)
    }
    #[cfg(not(unix))]
    {
        let _ = err;
        false
    }
}

fn issue_number(args: &Value) -> Result<u64, String> {
    args.get("number")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .ok_or_else(|| "Parameter 'number' must be a positive integer".to_string())
}

/// Validates the repository allowlist (`owner/name`) and rejects anything else.
pub fn resolve_allowlist(raw: Option<&str>) -> Result<String, String> {
    let value = raw
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "Missing TACET_GITHUB_REPO allowlist (expected 'owner/name')".to_string())?;
    let mut parts = value.split('/');
    let owner = parts.next().unwrap_or("");
    let name = parts.next().unwrap_or("");
    if parts.next().is_some() {
        return Err(format!("Invalid TACET_GITHUB_REPO allowlist: '{value}'"));
    }
    let owner_ok = !owner.is_empty()
        && owner.len() <= 100
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let name_ok = !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !owner_ok || !name_ok {
        return Err(format!(
            "Invalid TACET_GITHUB_REPO allowlist '{value}': expected 'owner/name'"
        ));
    }
    Ok(format!("{owner}/{name}"))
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
        return Err(format!("Invalid head branch name '{branch}'"));
    }
    if branch
        .split('/')
        .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
    {
        return Err(format!("Invalid head branch name '{branch}'"));
    }
    Ok(())
}

fn find_linked_issues(body: &str) -> Vec<u64> {
    let lower = body.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut issues = Vec::new();
    let mut i = 0;
    while i + 6 <= bytes.len() {
        if &bytes[i..i + 6] == b"closes" {
            let boundary_ok = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'-');
            let mut j = i + 6;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if boundary_ok && j < bytes.len() && bytes[j] == b'#' {
                let start = j + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                if end > start {
                    if let Ok(number) = lower[start..end].parse::<u64>() {
                        if number > 0 {
                            issues.push(number);
                        }
                    }
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    issues.sort_unstable();
    issues.dedup();
    issues
}

fn parse_pull_number(url: &str) -> Option<u64> {
    let tail = url.split("/pull/").nth(1)?;
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn contains_secret_like(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let markers = [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xoxs-",
        "-----begin ",
        "aws_secret_access_key",
    ];
    if markers.iter().any(|marker| lower.contains(marker)) {
        return true;
    }
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .any(|token| {
            (token.starts_with("AKIA") && token.len() >= 20)
                || (token.starts_with("sk-") && token.len() >= 20)
        })
}

fn summarize_stderr(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        format!("gh exited with {}", output.status)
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
    use super::{find_linked_issues, parse_pull_number, resolve_allowlist, GithubTool};
    use serde_json::json;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tacet_core::tool::Tool;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct FakeGh {
        root: PathBuf,
        bin: PathBuf,
        log: PathBuf,
    }

    #[cfg(unix)]
    impl FakeGh {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
            let root = std::env::temp_dir().join(format!(
                "tacet-github-tool-{}-{}-{}",
                std::process::id(),
                nanos,
                unique
            ));
            fs::create_dir_all(&root).unwrap();
            let bin = root.join("gh");
            let log = root.join("gh.log");
            let script = format!(
                r#"#!/bin/sh
{{
  echo "---"
  for a in "$@"; do printf '%s\n' "$a"; done
}} >> '{}'
cmd="$1 $2"
case "$cmd" in
  "issue view")
    case "$*" in
      *" 999 "*) echo "issue not found" >&2; exit 1 ;;
      *" 500 "*) echo "gh: not logged in" >&2; exit 3 ;;
      *) echo '{{"number":12,"title":"Bounded tool","state":"OPEN","labels":[{{"name":"enhancement"}}],"body":"Issue body text","comments":[{{"author":{{"login":"alice"}},"body":"First comment"}}]}}' ;;
    esac
    ;;
  "pr create") echo "https://github.com/Adrienncl/tacet/pull/77" ;;
  "issue comment") echo "https://github.com/Adrienncl/tacet/issues/12#issuecomment-5" ;;
  *) echo "unexpected gh invocation: $*" >&2; exit 4 ;;
esac
"#,
                log.display()
            );
            fs::write(&bin, script).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
            Self { root, bin, log }
        }

        fn log_text(&self) -> String {
            fs::read_to_string(&self.log).unwrap_or_default()
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.log_text()
                .split("---\n")
                .filter(|chunk| !chunk.trim().is_empty())
                .map(|chunk| chunk.lines().map(str::to_string).collect())
                .collect()
        }
    }

    #[cfg(unix)]
    impl Drop for FakeGh {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn tool(fake: &FakeGh, repo: Option<&str>) -> GithubTool {
        GithubTool::for_test(fake.bin.clone(), repo)
    }

    async fn call(tool: &GithubTool, args: serde_json::Value) -> Result<String, String> {
        tool.execute_raw(&args.to_string()).await
    }

    #[test]
    fn allowlist_validation_accepts_owner_name_and_refuses_invalid() {
        assert_eq!(
            resolve_allowlist(Some("Adrienncl/tacet")).unwrap(),
            "Adrienncl/tacet"
        );
        assert_eq!(
            resolve_allowlist(Some("owner/repo.rs")).unwrap(),
            "owner/repo.rs"
        );
        assert!(resolve_allowlist(Some("  owner/repo.rs  ")).is_err());
        assert!(resolve_allowlist(None).is_err());
        assert!(resolve_allowlist(Some("")).is_err());
        assert!(resolve_allowlist(Some("owner")).is_err());
        assert!(resolve_allowlist(Some("owner/repo/extra")).is_err());
        assert!(resolve_allowlist(Some("../tacet")).is_err());
        assert!(resolve_allowlist(Some("owner/..")).is_err());
        assert!(resolve_allowlist(Some("own er/repo")).is_err());
        assert!(resolve_allowlist(Some("owner/repo\n")).is_err());
    }

    #[test]
    fn linked_issue_and_pull_number_parsing() {
        assert_eq!(find_linked_issues("Closes #69"), vec![69]);
        assert_eq!(
            find_linked_issues("Intro\ncloses #70\nAlso Closes #69 and #70"),
            vec![69, 70]
        );
        assert!(find_linked_issues("Related to #69").is_empty());
        assert!(find_linked_issues("Closes #0").is_empty());
        assert_eq!(
            parse_pull_number("https://github.com/owner/repo/pull/123"),
            Some(123)
        );
        assert_eq!(
            parse_pull_number("https://github.com/owner/repo/issues/1"),
            None
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn missing_allowlist_is_refused_before_calling_gh() {
        let fake = FakeGh::new();
        let tool = tool(&fake, None);
        let result = call(&tool, json!({"action": "read_issue", "number": 12})).await;
        let err = result.unwrap_err();
        assert!(err.contains("TACET_GITHUB_REPO"), "{err}");
        assert!(fake.calls().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_issue_returns_bounded_summary_with_repo_flag() {
        let fake = FakeGh::new();
        let tool = tool(&fake, Some("Adrienncl/tacet"));
        let result = call(&tool, json!({"action": "read_issue", "number": 12}))
            .await
            .unwrap();
        assert!(result.contains("#12 Bounded tool"));
        assert!(result.contains("state: OPEN"));
        assert!(result.contains("labels: enhancement"));
        assert!(result.contains("Issue body text"));
        assert!(result.contains("@alice: First comment"));
        assert!(result.chars().count() <= super::MAX_READ_CHARS);
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        let args = &calls[0];
        assert_eq!(&args[0], "issue");
        assert_eq!(&args[1], "view");
        assert_eq!(&args[2], "12");
        assert!(args.windows(2).any(|w| w == ["-R", "Adrienncl/tacet"]));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_pr_refuses_without_linked_issue() {
        let fake = FakeGh::new();
        let tool = tool(&fake, Some("Adrienncl/tacet"));
        let result = call(
            &tool,
            json!({
                "action": "create_pr",
                "title": "My PR",
                "body": "No linked issue here",
                "head": "feat/issue-70-github-tool"
            }),
        )
        .await;
        let err = result.unwrap_err();
        assert!(err.contains("Closes #"), "{err}");
        assert!(fake.calls().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_pr_refuses_main_and_missing_head() {
        let fake = FakeGh::new();
        let tool = tool(&fake, Some("Adrienncl/tacet"));
        for head in [json!("main"), json!(""), json!(null), json!("bad branch")] {
            let result = call(
                &tool,
                json!({
                    "action": "create_pr",
                    "title": "My PR",
                    "body": "Closes #12",
                    "head": head
                }),
            )
            .await;
            assert!(result.is_err(), "expected refusal for head {head}");
        }
        assert!(fake.calls().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_pr_checks_linked_issue_and_returns_summary() {
        let fake = FakeGh::new();
        let tool = tool(&fake, Some("Adrienncl/tacet"));
        let result = call(
            &tool,
            json!({
                "action": "create_pr",
                "title": "Add github tool",
                "body": "Summary\n\nCloses #12",
                "head": "feat/issue-70-github-tool"
            }),
        )
        .await
        .unwrap();
        assert!(result.contains("PR #77"), "{result}");
        assert!(result.contains("https://github.com/Adrienncl/tacet/pull/77"));
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls
            .iter()
            .all(|args| args.windows(2).any(|w| w == ["-R", "Adrienncl/tacet"])));
        let pr_args = &calls[1];
        assert_eq!(&pr_args[0], "pr");
        assert_eq!(&pr_args[1], "create");
        assert!(pr_args.windows(2).any(|w| w == ["--base", "main"]));
        assert!(pr_args
            .windows(2)
            .any(|w| w == ["--head", "feat/issue-70-github-tool"]));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_pr_refuses_unknown_linked_issue() {
        let fake = FakeGh::new();
        let tool = tool(&fake, Some("Adrienncl/tacet"));
        let result = call(
            &tool,
            json!({
                "action": "create_pr",
                "title": "Add github tool",
                "body": "Closes #999",
                "head": "feat/issue-70-github-tool"
            }),
        )
        .await;
        let err = result.unwrap_err();
        assert!(err.contains("#999"), "{err}");
        assert_eq!(fake.calls().len(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn comment_refuses_secret_like_content_and_returns_summary() {
        let fake = FakeGh::new();
        let tool = tool(&fake, Some("Adrienncl/tacet"));
        let refused = call(
            &tool,
            json!({
                "action": "comment",
                "number": 12,
                "body": concat!("leaked ghp_", "abcdefghijklmnopqrstuvwxyz0123456789")
            }),
        )
        .await;
        assert!(refused.is_err());
        assert!(fake.calls().is_empty());

        let result = call(
            &tool,
            json!({
                "action": "comment",
                "number": 12,
                "body": "Looks good to me"
            }),
        )
        .await
        .unwrap();
        assert!(result.contains("#12"), "{result}");
        assert!(result.contains("issuecomment-5"));
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        let args = &calls[0];
        assert_eq!(&args[0], "issue");
        assert_eq!(&args[1], "comment");
        assert_eq!(&args[2], "12");
        assert!(args.windows(2).any(|w| w == ["-R", "Adrienncl/tacet"]));
        assert!(args.windows(2).any(|w| w == ["--body", "Looks good to me"]));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_zero_gh_exit_returns_bounded_error() {
        let fake = FakeGh::new();
        let tool = tool(&fake, Some("Adrienncl/tacet"));
        let result = call(&tool, json!({"action": "read_issue", "number": 500})).await;
        let err = result.unwrap_err();
        assert!(err.contains("not logged in"), "{err}");

        let bad_bin = GithubTool::for_test(
            Path::new("/nonexistent/tacet-gh-binary").to_path_buf(),
            Some("Adrienncl/tacet"),
        );
        let result = call(&bad_bin, json!({"action": "read_issue", "number": 12})).await;
        assert!(result.unwrap_err().contains("Failed to launch gh"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unknown_action_is_refused() {
        let fake = FakeGh::new();
        let tool = tool(&fake, Some("Adrienncl/tacet"));
        let result = call(&tool, json!({"action": "merge", "number": 12})).await;
        assert!(result.is_err());
    }
}
