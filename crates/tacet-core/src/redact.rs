//! Secret redaction shared by logs, JSON reports and SSE/event payloads.
//!
//! Known environment secrets are replaced verbatim, and common credential
//! shapes (API keys, bearer tokens, private keys, session cookies) are
//! redacted with a fixed `[redacted]` marker so matched values never reach
//! logs, reports, event streams or the model-facing audit trail.

const REDACTED: &str = "[redacted]";

/// Environment variables whose values must never appear in output.
const SECRET_ENV_KEYS: &[&str] = &[
    "TACET_API_KEY",
    "TACET_DAEMON_API_TOKEN",
    "TACET_GITHUB_TOKEN",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "TACET_TELEGRAM_BOT_TOKEN",
    "TACET_DISCORD_BOT_TOKEN",
];

/// Collects non-empty secret values from the process environment.
pub fn collect_env_secrets() -> Vec<String> {
    SECRET_ENV_KEYS
        .iter()
        .filter_map(|key| std::env::var(key).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| value.len() >= 4)
        .collect()
}

/// Redacts credentials from `text` using the current process environment.
pub fn redact_secrets(text: &str) -> String {
    redact_secrets_with(text, &collect_env_secrets())
}

/// Redacts credentials from `text` using an explicit list of known secrets.
pub fn redact_secrets_with(text: &str, known_secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in known_secrets {
        let trimmed = secret.trim();
        if trimmed.len() >= 4 && out.contains(trimmed) {
            out = out.replace(trimmed, REDACTED);
        }
    }
    out = redact_prefixed(&out, "sk-", 16);
    out = redact_prefixed(&out, "sk_live_", 12);
    out = redact_prefixed(&out, "rk_live_", 12);
    out = redact_prefixed(&out, "ghp_", 20);
    out = redact_prefixed(&out, "gho_", 20);
    out = redact_prefixed(&out, "ghu_", 20);
    out = redact_prefixed(&out, "ghs_", 20);
    out = redact_prefixed(&out, "ghr_", 20);
    out = redact_prefixed(&out, "github_pat_", 20);
    out = redact_prefixed(&out, "xai-", 16);
    out = redact_prefixed(&out, "glpat-", 16);
    out = redact_prefixed(&out, "npm_", 16);
    out = redact_prefixed(&out, "pypi-", 16);
    out = redact_prefixed(&out, "hf_", 16);
    out = redact_prefixed(&out, "dop_v1_", 16);
    out = redact_prefixed(&out, "sbp_", 16);
    out = redact_prefixed(&out, "AIza", 24);
    out = redact_prefixed(&out, "AKIA", 16);
    out = redact_slack_tokens(&out);
    out = redact_jwts(&out);
    out = redact_telegram_tokens(&out);
    out = redact_private_key_headers(&out);
    out = redact_named_secret(&out, "bearer ", 8);
    out = redact_named_secret(&out, "tacet_session=", 8);
    out = redact_named_secret(&out, "api_key=", 8);
    out = redact_named_secret(&out, "access_token=", 8);
    out
}

fn is_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '~' | '+' | '/' | '=')
}

/// Replaces occurrences of a literal prefix followed by at least `min_len`
/// token characters.
fn redact_prefixed(text: &str, prefix: &str, min_len: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find(prefix) {
        let boundary_ok = index == 0
            || !matches!(
                rest[..index].chars().next_back(),
                Some(ch) if ch.is_ascii_alphanumeric() || ch == '_'
            );
        if !boundary_ok {
            out.push_str(&rest[..index + 1]);
            rest = &rest[index + 1..];
            continue;
        }
        out.push_str(&rest[..index]);
        let after = &rest[index + prefix.len()..];
        let run_len: usize = after
            .chars()
            .take_while(|ch| is_token_char(*ch))
            .map(char::len_utf8)
            .sum();
        if run_len >= min_len {
            out.push_str(REDACTED);
            rest = &after[run_len..];
        } else {
            out.push_str(prefix);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let hay = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    (0..=hay.len() - needle.len())
        .find(|&start| hay[start..start + needle.len()].eq_ignore_ascii_case(needle))
}

fn redact_named_secret(text: &str, marker: &str, min_len: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = find_ascii_case_insensitive(rest, marker) {
        let boundary_ok = index == 0
            || !matches!(
                rest[..index].chars().next_back(),
                Some(ch) if ch.is_ascii_alphanumeric() || ch == '_'
            );
        let value_start = index + marker.len();
        if !boundary_ok {
            out.push_str(&rest[..index + 1]);
            rest = &rest[index + 1..];
            continue;
        }
        out.push_str(&rest[..value_start]);
        let after = &rest[value_start..];
        let run_len: usize = after
            .chars()
            .take_while(|ch| is_token_char(*ch))
            .map(char::len_utf8)
            .sum();
        if run_len >= min_len {
            out.push_str(REDACTED);
            rest = &after[run_len..];
        } else {
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn redact_slack_tokens(text: &str) -> String {
    let mut out = text.to_string();
    for prefix in ["xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-"] {
        out = redact_prefixed(&out, prefix, 10);
    }
    out
}

fn redact_jwts(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("eyJ") {
        out.push_str(&rest[..index]);
        let candidate = &rest[index..];
        let run_len: usize = candidate
            .chars()
            .take_while(|ch| is_token_char(*ch))
            .map(char::len_utf8)
            .sum();
        let token = &candidate[..run_len];
        if token.len() >= 30 && token.matches('.').count() >= 2 {
            out.push_str(REDACTED);
            rest = &candidate[run_len..];
        } else {
            out.push_str("eyJ");
            rest = &candidate[3..];
        }
    }
    out.push_str(rest);
    out
}

fn redact_telegram_tokens(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < chars.len() {
        if !chars[index].is_ascii_digit() {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        let mut digits_end = index;
        while digits_end < chars.len() && chars[digits_end].is_ascii_digit() {
            digits_end += 1;
        }
        let digit_count = digits_end - index;
        if (8..=10).contains(&digit_count) && digits_end < chars.len() && chars[digits_end] == ':' {
            let token_start = digits_end + 1;
            let mut token_end = token_start;
            while token_end < chars.len() && is_token_char(chars[token_end]) {
                token_end += 1;
            }
            let token_bytes: usize = chars[token_start..token_end]
                .iter()
                .map(|ch| ch.len_utf8())
                .sum();
            let starts_aa = token_end >= token_start + 2
                && chars[token_start] == 'A'
                && chars[token_start + 1] == 'A';
            if starts_aa && token_bytes >= 30 {
                out.push_str(REDACTED);
                index = token_end;
                continue;
            }
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn redact_private_key_headers(text: &str) -> String {
    let mut out = text.to_string();
    let begin = concat!("-----BEGIN ", "PRIVATE KEY-----");
    let markers = [
        begin.to_string(),
        format!("{}RSA {}", "-----BEGIN ", "PRIVATE KEY-----"),
        format!("{}EC {}", "-----BEGIN ", "PRIVATE KEY-----"),
        format!("{}OPENSSH {}", "-----BEGIN ", "PRIVATE KEY-----"),
    ];
    for marker in markers {
        out = out.replace(&marker, REDACTED);
    }
    if let Some(start) = out.find("-----BEGIN ") {
        let tail = &out[start..];
        if let Some(rel_end) = tail.find(concat!(" PRIVATE KEY", "-----")) {
            let end = start + rel_end + concat!(" PRIVATE KEY", "-----").len();
            out.replace_range(start..end, REDACTED);
            return out;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic(prefix: &str, suffix: &str) -> String {
        format!("{prefix}{suffix}")
    }

    #[test]
    fn redacts_env_values_and_common_token_shapes() {
        let env_secret = "synthetic-env-secret-value-1234";
        let ghp = synthetic("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
        let openai = synthetic("sk-", "abcdefghijklmnopqrstuvwxyz0123456789");
        let jwt = format!(
            "{}{}.{}.{}",
            "eyJ", "hbGciOiJIUzI1NiJ9", "eyJzdWIiOiIxMjM0NTY3ODkwIn0", "signature1234567890"
        );
        let telegram = synthetic("123456789:", "AAabcdefghijklmnopqrstuvwxyz0123456789");
        let text = format!(
            "key={env_secret} token={ghp} openai={openai} jwt={jwt} tg={telegram} Authorization: Bearer {ghp} Cookie: tacet_session={ghp} api_key={openai}"
        );
        let redacted = redact_secrets_with(&text, &[env_secret.to_string()]);
        let secrets = [
            env_secret,
            ghp.as_str(),
            openai.as_str(),
            jwt.as_str(),
            telegram.as_str(),
        ];
        assert!(
            secrets.iter().all(|secret| !redacted.contains(*secret)),
            "redaction assertion failed"
        );
        assert!(redacted.contains(REDACTED));
        assert!(redacted.contains("key="));
    }

    #[test]
    fn leaves_ordinary_text_and_placeholders_unchanged() {
        let text = "TACET_API_KEY=your_api_key_here schema_version=1 task-1797951430123-42";
        assert_eq!(redact_secrets_with(text, &[]), text);
    }
}
