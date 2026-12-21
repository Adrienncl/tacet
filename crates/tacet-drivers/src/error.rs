//! Driver error model and quota-limit message parsing.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverError {
    Spawn {
        command: String,
        message: String,
    },
    Io(String),
    /// Guardrail refusal (for example, an invalid cross-model review setup).
    Refused(String),
    Cancelled,
    /// Subscription quota or rate limit hit: stop cleanly and resume after reset.
    QuotaExhausted {
        reset_at: Option<String>,
        message: String,
    },
    Exit {
        code: Option<i32>,
        message: String,
    },
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { command, message } => write!(f, "failed to spawn '{command}': {message}"),
            Self::Io(message) => write!(f, "driver I/O error: {message}"),
            Self::Refused(message) => write!(f, "{message}"),
            Self::Cancelled => write!(f, "driver run cancelled"),
            Self::QuotaExhausted { reset_at, message } => {
                write!(f, "quota exhausted: {message}")?;
                if let Some(at) = reset_at {
                    write!(f, " (reset at: {at})")?;
                }
                Ok(())
            }
            Self::Exit { code, message } => match code {
                Some(code) => write!(f, "driver exited with code {code}: {message}"),
                None => write!(f, "driver exited: {message}"),
            },
        }
    }
}

impl std::error::Error for DriverError {}

const QUOTA_MARKERS: &str = "rate limit|rate_limit|rate-limit|usage limit|usage_limit|quota exceeded|quota exhausted|exceeded your quota|too many requests|hit your limit|reached your limit|out of extra usage|limit reached";
const RESET_MARKERS: &str = "\"resets_at\"|\"reset_at\"|\"retry_after\"|resets at|reset at|resets in|reset in|try again in|try again at|retry-after|retry after";

/// Returns `true` when the text looks like a CLI quota or rate-limit message.
pub fn is_quota_limit_message(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if QUOTA_MARKERS
        .split('|')
        .any(|marker| lower.contains(marker))
    {
        return true;
    }
    let has_429 = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token == "429");
    has_429
        && ["error", "status", "http", "rate"]
            .iter()
            .any(|hint| lower.contains(hint))
}

/// Parses a quota-limit message into [`DriverError::QuotaExhausted`], returning
/// `None` for ordinary stderr so unrelated failures are never misclassified.
pub fn parse_quota_error(text: &str) -> Option<DriverError> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !is_quota_limit_message(trimmed) {
        return None;
    }
    Some(DriverError::QuotaExhausted {
        reset_at: extract_reset_at(trimmed),
        message: trimmed.to_string(),
    })
}

fn extract_reset_at(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    for marker in RESET_MARKERS.split('|') {
        let Some(pos) = lower.find(marker) else {
            continue;
        };
        let rest = text[pos + marker.len()..]
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '"' | '='));
        if rest.is_empty() {
            continue;
        }
        let end = rest
            .find(['\n', '\r', ';', ',', '}', '"'])
            .unwrap_or(rest.len());
        let candidate = rest[..end].trim().trim_end_matches('.');
        if !candidate.is_empty() {
            return Some(candidate.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quota_parts(text: &str) -> Option<(Option<String>, String)> {
        match parse_quota_error(text)? {
            DriverError::QuotaExhausted { reset_at, message } => Some((reset_at, message)),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn detects_and_parses_quota_limits() {
        let absolute = "Error: rate limit reached. Resets at 2026-12-21T18:00:00Z";
        assert_eq!(
            quota_parts(absolute),
            Some((Some("2026-12-21T18:00:00Z".into()), absolute.into()))
        );
        let relative = "You've hit your limit. Try again in 2 hours.";
        assert_eq!(
            quota_parts(relative),
            Some((Some("2 hours".into()), relative.into()))
        );
        let json = r#"{"error":"usage_limit_reached","resets_at":"2026-12-22T00:00:00Z"}"#;
        assert_eq!(
            quota_parts(json),
            Some((Some("2026-12-22T00:00:00Z".into()), json.into()))
        );
        let retry = r#"{"error":"rate_limit_exceeded","retry_after":45}"#;
        assert_eq!(quota_parts(retry), Some((Some("45".into()), retry.into())));
        assert!(parse_quota_error("request failed with status 429").is_some());
    }

    #[test]
    fn ignores_non_quota_errors() {
        assert_eq!(
            parse_quota_error("error: expected type, found string"),
            None
        );
        assert_eq!(parse_quota_error("processed 429 tokens in 10ms"), None);
        assert!(!is_quota_limit_message("compilation failed"));
    }
}
