//! Driver for an authenticated `opencode` CLI (`opencode run --format json`).
use crate::cli_runner::{error_from, run_cli_with_stdin, str_at, u64_at, DriverFuture, RunState};
use crate::{
    parse_quota_error, Driver, DriverConfig, DriverError, DriverEvent, DriverEventSender,
    DriverKind, DriverRunRequest,
};
use serde_json::Value;
const BASE_ARGS: &[&str] = &["run", "--format", "json", "--auto"];

/// Drives an authenticated `opencode` CLI, sending prompts via stdin so
/// multi-line prompts are never truncated by Windows `cmd.exe` shims and never
/// exposed in process arguments.
pub struct OpencodeDriver(DriverConfig, RunState);

impl OpencodeDriver {
    pub fn new(mut config: DriverConfig) -> Self {
        config.kind = DriverKind::Opencode;
        Self(config, Default::default())
    }

    fn args(&self, request: &DriverRunRequest) -> Vec<String> {
        let mut args: Vec<String> = BASE_ARGS.iter().map(|arg| (*arg).into()).collect();
        if let Some(model) = request.model.as_ref().or(self.0.model.as_ref()) {
            args.extend(["--model".into(), model.clone()]);
        }
        if let Some(session) = &request.session_id {
            args.extend(["--session".into(), session.clone()]);
        }
        args.extend(self.0.extra_args.iter().cloned());
        args
    }
}

impl Driver for OpencodeDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Opencode
    }

    fn run<'a>(&'a self, request: DriverRunRequest, events: DriverEventSender) -> DriverFuture<'a> {
        let args = self.args(&request);
        let prompt = request.prompt.clone();
        Box::pin(async move {
            run_cli_with_stdin(
                &self.0,
                request,
                args,
                Some(prompt),
                &self.1,
                events,
                parse_event,
            )
            .await
        })
    }

    fn cancel<'a>(&'a self) -> DriverFuture<'a> {
        Box::pin(async move { self.1.cancel() })
    }

    fn request_cancel(&self) {
        self.1.cancel_now();
    }
}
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

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_cmd_shim_receives_multiline_prompt_via_stdin() {
        use tokio::sync::mpsc;

        let dir = std::env::temp_dir().join(format!("tacet-opencode-stdin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let helper_src = dir.join("stdin_dump.rs");
        std::fs::write(
            &helper_src,
            br#"use std::io::Read;
fn main() {
    let out = std::env::var("TACET_STDIN_OUT").expect("out path");
    let mut buf = String::new();
    std::io::stdin().read_to_string(&mut buf).expect("read stdin");
    std::fs::write(out, buf).expect("write out");
}
"#,
        )
        .unwrap();
        let helper_exe = dir.join("stdin_dump.exe");
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| std::ffi::OsString::from("rustc"));
        let compiled = std::process::Command::new(&rustc)
            .arg("--edition=2021")
            .arg("-o")
            .arg(&helper_exe)
            .arg(&helper_src)
            .output()
            .expect("rustc should compile helper");
        assert!(
            compiled.status.success(),
            "helper compile failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );

        let shim = dir.join("opencode.cmd");
        std::fs::write(
            &shim,
            b"@echo off\r\n\"%TACET_STDIN_HELPER%\"\r\nexit /b %ERRORLEVEL%\r\n",
        )
        .unwrap();

        let out_path = dir.join("captured.txt");
        let driver = OpencodeDriver::new(DriverConfig {
            kind: DriverKind::Opencode,
            executable: shim.to_string_lossy().into_owned(),
            model: Some("opencode-go/deepseek-v4.1-flash".into()),
            extra_args: Vec::new(),
            env: std::collections::BTreeMap::from([
                (
                    "TACET_STDIN_HELPER".to_string(),
                    helper_exe.to_string_lossy().into_owned(),
                ),
                (
                    "TACET_STDIN_OUT".to_string(),
                    out_path.to_string_lossy().into_owned(),
                ),
            ]),
            sandbox: None,
        });

        let expected = "System instructions:\nReply concisely.\n\nUser:\nHello from Windows!";
        let request = DriverRunRequest {
            prompt: expected.to_string(),
            workdir: dir.clone(),
            model: None,
            session_id: None,
        };
        let (tx, mut rx) = mpsc::channel(16);
        let result = driver.run(request, tx).await;
        while rx.try_recv().is_ok() {}
        assert_eq!(result, Ok(()));
        let captured = std::fs::read_to_string(&out_path).expect("captured stdin");
        assert_eq!(captured, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
