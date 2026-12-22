//! Cross-model review runner.
//!
//! A PR authored by one driver/model must be reviewed by a different
//! driver/model once CI checks are green. The runner sends a fixed structured
//! prompt to the reviewer driver and parses its JSON verdict.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::{Driver, DriverError, DriverEvent, DriverKind, DriverRunRequest};

/// Review input for one changeset produced by an author driver/model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRequest {
    pub author_driver: DriverKind,
    pub author_model: Option<String>,
    pub diff: String,
    pub checks_passed: bool,
}

/// Structured review verdict returned by the reviewer driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approved { summary: String },
    ChangesRequested { findings: Vec<String> },
}

const REVIEW_PROMPT_HEADER: &str = "\
You are a code reviewer. Review the unified diff below and return ONLY one JSON object, without markdown fences or extra prose.
Allowed shapes:
{\"verdict\":\"approved\",\"summary\":\"<short summary>\"}
{\"verdict\":\"changes_requested\",\"findings\":[\"<finding>\"]}
Approve only when the diff is correct, tested, and safe. Request changes with concrete findings otherwise.";

fn build_review_prompt(req: &ReviewRequest, reviewer_driver: DriverKind) -> String {
    let author_model = req.author_model.as_deref().unwrap_or("unspecified");
    format!(
        "{REVIEW_PROMPT_HEADER}\nAuthor driver: {:?}\nAuthor model: {author_model}\nReviewer driver: {:?}\n\nDiff:\n{}",
        req.author_driver, reviewer_driver, req.diff
    )
}

fn normalized_model(model: Option<&str>) -> Option<String> {
    model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
}

/// Refuses a reviewer that shares the author's driver or model.
///
/// A reviewer must run on both a different driver and a different model; an
/// empty/unspecified model is only comparable when both sides provide one, but
/// using the same driver is always refused.
pub fn validate_reviewer_distinct(
    author_driver: DriverKind,
    author_model: Option<&str>,
    reviewer_driver: DriverKind,
    reviewer_model: Option<&str>,
) -> Result<(), DriverError> {
    let same_driver = reviewer_driver == author_driver;
    let same_model = matches!(
        (
            normalized_model(author_model),
            normalized_model(reviewer_model)
        ),
        (Some(author), Some(reviewer)) if author == reviewer
    );
    if same_driver || same_model {
        return Err(DriverError::Refused(
            "review refused: reviewer must differ from author driver and model".to_string(),
        ));
    }
    Ok(())
}

fn is_self_review(
    reviewer: &dyn Driver,
    reviewer_model: Option<&str>,
    req: &ReviewRequest,
) -> bool {
    validate_reviewer_distinct(
        req.author_driver,
        req.author_model.as_deref(),
        reviewer.kind(),
        reviewer_model,
    )
    .is_err()
}

/// Parses the first JSON review verdict object found in reviewer output.
pub fn parse_review_verdict(output: &str) -> Result<ReviewVerdict, DriverError> {
    for (idx, _) in output.match_indices('{') {
        let mut stream =
            serde_json::Deserializer::from_str(&output[idx..]).into_iter::<serde_json::Value>();
        if let Some(Ok(value)) = stream.next() {
            if let Ok(verdict) = serde_json::from_value::<ReviewVerdict>(value) {
                return Ok(verdict);
            }
        }
    }
    Err(DriverError::Io(format!(
        "reviewer output did not contain a valid JSON verdict: {}",
        output.trim()
    )))
}

/// Runs a cross-model review of `req` using `reviewer`.
///
/// Refuses before invoking the CLI when checks have not passed, or when the
/// reviewer matches the author driver and model. The reviewer's model is the
/// passed `reviewer_model` override, if any (callers should pass the driver's
/// configured model when it has one).
pub async fn run_cross_model_review(
    reviewer: &dyn Driver,
    reviewer_model: Option<&str>,
    req: &ReviewRequest,
) -> Result<ReviewVerdict, DriverError> {
    if !req.checks_passed {
        return Err(DriverError::Refused(
            "review refused: required CI checks have not passed".to_string(),
        ));
    }
    if is_self_review(reviewer, reviewer_model, req) {
        validate_reviewer_distinct(
            req.author_driver,
            req.author_model.as_deref(),
            reviewer.kind(),
            reviewer_model,
        )?;
    }

    let prompt = build_review_prompt(req, reviewer.kind());
    let request = DriverRunRequest {
        prompt,
        workdir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        model: reviewer_model.map(str::to_string),
        session_id: None,
    };
    let (sender, mut receiver) = mpsc::channel(64);
    let run = reviewer.run(request, sender);
    let collect = async {
        let mut output = String::new();
        while let Some(event) = receiver.recv().await {
            if let DriverEvent::Output { text } = event {
                output.push_str(&text);
            }
        }
        output
    };
    let (result, output) = tokio::join!(run, collect);
    result?;
    parse_review_verdict(&output)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{ClaudeDriver, DriverConfig, DriverKind};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn write_script(name: &str, body: &str) -> (PathBuf, String) {
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("tacet-review-{name}-{id}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, path.to_string_lossy().into_owned())
    }

    fn claude_reviewer(executable: String) -> ClaudeDriver {
        ClaudeDriver::new(DriverConfig {
            kind: DriverKind::Claude,
            executable,
            model: None,
            extra_args: Vec::new(),
            env: Default::default(),
            sandbox: None,
        })
    }

    fn request(author_driver: DriverKind, author_model: Option<&str>) -> ReviewRequest {
        ReviewRequest {
            author_driver,
            author_model: author_model.map(str::to_string),
            diff: "diff --git a/src/lib.rs b/src/lib.rs\n+pub fn added() {}".to_string(),
            checks_passed: true,
        }
    }

    #[tokio::test]
    async fn parses_approved_verdict_from_fake_cli() {
        let body = r#"cat <<'EOF'
{"type":"assistant","message":{"content":[{"type":"text","text":"{\"verdict\":\"approved\",\"summary\":\"looks good\"}"}]}}
{"type":"result","subtype":"success","is_error":false,"result":"done"}
EOF"#;
        let (dir, executable) = write_script("approve", body);
        let reviewer = claude_reviewer(executable);
        let verdict = run_cross_model_review(
            &reviewer,
            Some("claude-reviewer"),
            &request(DriverKind::Codex, Some("codex-author")),
        )
        .await
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            verdict,
            ReviewVerdict::Approved {
                summary: "looks good".to_string()
            }
        );
    }

    #[tokio::test]
    async fn parses_changes_requested_verdict_from_fake_cli() {
        let body = r#"cat <<'EOF'
{"type":"assistant","message":{"content":[{"type":"text","text":"{\"verdict\":\"changes_requested\",\"findings\":[\"missing test\",\"unsafe path\"]}"}]}}
{"type":"result","subtype":"success","is_error":false,"result":"done"}
EOF"#;
        let (dir, executable) = write_script("changes", body);
        let reviewer = claude_reviewer(executable);
        let verdict = run_cross_model_review(
            &reviewer,
            Some("claude-reviewer"),
            &request(DriverKind::Agy, Some("gemini-author")),
        )
        .await
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            verdict,
            ReviewVerdict::ChangesRequested {
                findings: vec!["missing test".to_string(), "unsafe path".to_string()]
            }
        );
    }

    #[tokio::test]
    async fn refuses_when_checks_failed_without_running_cli() {
        let marker = std::env::temp_dir().join(format!(
            "tacet-review-ran-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let body = format!(
            "touch '{}'\necho '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'",
            marker.display()
        );
        let (dir, executable) = write_script("failed-check", &body);
        let reviewer = claude_reviewer(executable);
        let mut req = request(DriverKind::Codex, Some("codex-author"));
        req.checks_passed = false;
        let result = run_cross_model_review(&reviewer, Some("claude-reviewer"), &req).await;
        assert!(matches!(result, Err(DriverError::Refused(_))));
        assert!(!marker.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refuses_same_driver_and_model_without_running_cli() {
        let marker = std::env::temp_dir().join(format!(
            "tacet-review-ran-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let body = format!(
            "touch '{}'\necho '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'",
            marker.display()
        );
        let (dir, executable) = write_script("self-review", &body);
        let reviewer = claude_reviewer(executable);
        let result = run_cross_model_review(
            &reviewer,
            Some("claude-sonnet"),
            &request(DriverKind::Claude, Some("claude-sonnet")),
        )
        .await;
        assert!(matches!(result, Err(DriverError::Refused(_))));
        assert!(!marker.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refuses_same_model_with_different_driver_without_running_cli() {
        let marker = std::env::temp_dir().join(format!(
            "tacet-review-ran-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let body = format!(
            "touch '{}'\necho '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'",
            marker.display()
        );
        let (dir, executable) = write_script("same-model", &body);
        let reviewer = claude_reviewer(executable);
        let result = run_cross_model_review(
            &reviewer,
            Some("deepseek-v4"),
            &request(DriverKind::Opencode, Some("deepseek-v4")),
        )
        .await;
        assert!(matches!(result, Err(DriverError::Refused(_))));
        assert!(!marker.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn refuses_same_driver_with_different_model_without_running_cli() {
        let marker = std::env::temp_dir().join(format!(
            "tacet-review-ran-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let body = format!(
            "touch '{}'\necho '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"done\"}}'",
            marker.display()
        );
        let (dir, executable) = write_script("same-driver", &body);
        let reviewer = claude_reviewer(executable);
        let result = run_cross_model_review(
            &reviewer,
            Some("claude-opus"),
            &request(DriverKind::Claude, Some("claude-sonnet")),
        )
        .await;
        assert!(matches!(result, Err(DriverError::Refused(_))));
        assert!(!marker.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
