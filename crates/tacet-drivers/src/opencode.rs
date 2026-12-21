//! Driver for an authenticated `opencode` CLI (`opencode run --format json`).
use crate::cli_runner::{cli_driver, error_from, str_at, u64_at};
use crate::{parse_quota_error, DriverError, DriverEvent};
use serde_json::Value;
const BASE_ARGS: &[&str] = &["run", "--format", "json", "--auto"];
#[rustfmt::skip]
cli_driver!(OpencodeDriver, crate::DriverKind::Opencode, BASE_ARGS, "--session", parse_event);
fn parse_event(line: &str) -> Result<Vec<DriverEvent>, DriverError> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return parse_quota_error(line).map_or_else(|| Ok(Vec::new()), Err);
    };
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let event = match kind {
        "text" => str_at(&value, "/part/text")
            .filter(|text| !text.is_empty())
            .map(|text| DriverEvent::Output { text: text.into() }),
        "tool_use" => {
            let tool = str_at(&value, "/part/tool").unwrap_or("tool");
            let status = str_at(&value, "/part/state/status").unwrap_or("update");
            Some(DriverEvent::Progress {
                message: format!("{tool}: {status}"),
            })
        }
        "step_finish" => value
            .pointer("/part/tokens")
            .map(|tokens| DriverEvent::Usage {
                input_tokens: u64_at(tokens, "/input").unwrap_or(0),
                output_tokens: u64_at(tokens, "/output").unwrap_or(0),
                cached_input_tokens: u64_at(tokens, "/cache/read"),
            }),
        "error" => {
            let error = value.get("error").unwrap_or(&value);
            let message = str_at(error, "/data/message")
                .or_else(|| str_at(error, "/message"))
                .or_else(|| str_at(error, "/name"))
                .unwrap_or(line);
            return Err(error_from(message, line));
        }
        _ => None,
    };
    Ok(event.into_iter().collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_runner::test_support::run_script;
    use crate::{DriverError, DriverEvent};
    const OK: &str = r#"printf '%s\n' '{"type":"text","part":{"type":"text","text":"Hello"}}' '{"type":"step_finish","part":{"tokens":{"input":12,"output":3,"cache":{"read":4}}}}'"#;
    #[tokio::test]
    async fn stream_quota_and_cancel() {
        let (result, events) = run_script("opencode", OK, false, OpencodeDriver::new).await;
        assert_eq!(result, Ok(()));
        assert!(matches!(&events[0], DriverEvent::Output { text } if text == "Hello"));
        assert!(matches!(events.get(1), Some(DriverEvent::Usage { .. })));
        assert!(matches!(events[2], DriverEvent::Completed { exit_code: 0 }));
        let quota = r#"echo '{"type":"error","error":{"name":"APIError","data":{"message":"Rate limit exceeded, try again in 2 hours"}}}'"#;
        let (result, _) = run_script("opencode", quota, false, OpencodeDriver::new).await;
        assert!(matches!(result, Err(DriverError::QuotaExhausted { .. })));
        let hang = "echo '{\"type\":\"text\",\"part\":{\"type\":\"text\",\"text\":\"started\"}}'\nsleep 30";
        let (result, _) = run_script("opencode", hang, true, OpencodeDriver::new).await;
        assert_eq!(result, Err(DriverError::Cancelled));
    }
}
