//! Driver for an authenticated Claude CLI (`claude -p --output-format stream-json`).
use crate::cli_runner::{cli_driver, error_from, str_at, u64_at};
use crate::{parse_quota_error, DriverError, DriverEvent};
use serde_json::Value;
#[rustfmt::skip]
const BASE_ARGS: &[&str] = &["-p", "--output-format", "stream-json", "--verbose", "--dangerously-skip-permissions"];
#[rustfmt::skip]
cli_driver!(ClaudeDriver, crate::DriverKind::Claude, BASE_ARGS, "--resume", parse_event);
fn parse_event(line: &str) -> Result<Vec<DriverEvent>, DriverError> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return parse_quota_error(line).map_or_else(|| Ok(Vec::new()), Err);
    };
    let mut events = Vec::new();
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "assistant" => {
            let blocks = value.pointer("/message/content").and_then(Value::as_array);
            events.extend(
                blocks
                    .into_iter()
                    .flatten()
                    .filter(|block| str_at(block, "/type") == Some("text"))
                    .filter_map(|block| str_at(block, "/text").filter(|text| !text.is_empty()))
                    .map(|text| DriverEvent::Output { text: text.into() }),
            );
        }
        "result" => {
            let failed = value
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || str_at(&value, "/subtype").is_some_and(|subtype| subtype.starts_with("error"));
            let text = str_at(&value, "/result")
                .or_else(|| str_at(&value, "/error"))
                .unwrap_or("");
            if failed {
                return Err(error_from(text, line));
            }
            if let Some(usage) = value.get("usage") {
                events.push(DriverEvent::Usage {
                    input_tokens: u64_at(usage, "/input_tokens").unwrap_or(0),
                    output_tokens: u64_at(usage, "/output_tokens").unwrap_or(0),
                    cached_input_tokens: u64_at(usage, "/cache_read_input_tokens"),
                });
            }
        }
        "error" => {
            let error = value.get("error").unwrap_or(&value);
            let message = str_at(error, "/message")
                .or_else(|| str_at(error, "/type"))
                .unwrap_or(line);
            return Err(error_from(message, line));
        }
        _ => {}
    }
    Ok(events)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_runner::test_support::run_script;
    use crate::{DriverError, DriverEvent};
    const OK: &str = r#"printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"Hello "},{"type":"text","text":"world"}]}}' '{"type":"result","subtype":"success","is_error":false,"result":"Hello world","usage":{"input_tokens":12,"output_tokens":3,"cache_read_input_tokens":4}}'"#;
    #[tokio::test]
    async fn stream_quota_and_cancel() {
        let (result, events) = run_script("claude", OK, false, ClaudeDriver::new).await;
        assert_eq!(result, Ok(()));
        assert!(matches!(&events[0], DriverEvent::Output { text } if text == "Hello "));
        assert!(matches!(events.get(2), Some(DriverEvent::Usage { .. })));
        assert!(matches!(events[3], DriverEvent::Completed { exit_code: 0 }));
        let quota =
            "echo 'Error: You have hit your limit, resets at 2026-12-22T00:00:00Z' >&2\nexit 1";
        let (result, _) = run_script("claude", quota, false, ClaudeDriver::new).await;
        assert!(matches!(result, Err(DriverError::QuotaExhausted { .. })));
        let hang = "echo '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"started\"}]}}'\nsleep 30";
        let (result, _) = run_script("claude", hang, true, ClaudeDriver::new).await;
        assert_eq!(result, Err(DriverError::Cancelled));
    }
}
