//! Shared headless CLI process runner for subscription drivers.
use crate::cli_runner::build_driver_command;
use crate::process::{kill_process_tree, terminate_child, ProcessGroupGuard};
use crate::{
    parse_quota_error, DriverConfig, DriverError, DriverEvent, DriverEventSender, DriverRunRequest,
};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
pub(crate) type DriverFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>>;
pub(crate) struct CliDriver {
    pub(crate) config: DriverConfig,
    label: &'static str,
    plain_text: bool,
    pid: AtomicU32,
    cancelled: AtomicBool,
}
impl CliDriver {
    pub(crate) fn new(config: DriverConfig, label: &'static str, plain_text: bool) -> Self {
        Self {
            config,
            label,
            plain_text,
            pid: AtomicU32::new(0),
            cancelled: AtomicBool::new(false),
        }
    }
    pub(crate) fn cancel_now(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let pid = self.pid.swap(0, Ordering::SeqCst);
        if pid != 0 {
            kill_process_tree(pid);
        }
    }
    pub(crate) fn cancel<'a>(&'a self) -> DriverFuture<'a> {
        Box::pin(async move {
            self.cancel_now();
            Ok(())
        })
    }
    pub(crate) fn run<'a>(
        &'a self,
        args: Vec<String>,
        request: DriverRunRequest,
        events: DriverEventSender,
    ) -> DriverFuture<'a> {
        Box::pin(async move {
            self.pid.store(0, Ordering::SeqCst);
            self.cancelled.store(false, Ordering::SeqCst);
            let exe = &self.config.executable;
            let mut command = build_driver_command(&self.config, &args, &request)?;
            let mut child = command.spawn().map_err(|error| DriverError::Spawn {
                command: exe.clone(),
                message: error.to_string(),
            })?;
            let pid = child.id().unwrap_or(0);
            let mut guard = ProcessGroupGuard::new((pid != 0).then_some(pid));
            self.pid.store(pid, Ordering::SeqCst);
            if self.cancelled.load(Ordering::SeqCst) {
                let _ = terminate_child(&mut child).await;
                guard.kill();
                self.pid.store(0, Ordering::SeqCst);
                return Err(DriverError::Cancelled);
            }
            let mut stderr_pipe = child.stderr.take().expect("stderr piped");
            let stderr_task = tokio::spawn(async move {
                let mut text = String::new();
                let _ = stderr_pipe.read_to_string(&mut text).await;
                text
            });
            let stdout = child.stdout.take().expect("stdout piped");
            let mut lines = BufReader::new(stdout).lines();
            loop {
                let line = match lines.next_line().await {
                    Ok(Some(line)) => line,
                    Ok(None) => break,
                    Err(error) => {
                        let _ = terminate_child(&mut child).await;
                        let _ = stderr_task.await;
                        guard.kill();
                        self.pid.store(0, Ordering::SeqCst);
                        let error = if self.cancelled.load(Ordering::SeqCst) {
                            DriverError::Cancelled
                        } else {
                            io_error(error)
                        };
                        if !matches!(error, DriverError::Cancelled) {
                            fail(&events, error.to_string()).await;
                        }
                        return Err(error);
                    }
                };
                match parse_line(self.plain_text, &line) {
                    Ok(parsed) => {
                        for event in parsed {
                            let _ = events.send(event).await;
                        }
                    }
                    Err(error) => {
                        let _ = terminate_child(&mut child).await;
                        let _ = stderr_task.await;
                        guard.kill();
                        self.pid.store(0, Ordering::SeqCst);
                        fail(&events, error.to_string()).await;
                        return Err(error);
                    }
                }
                if self.cancelled.load(Ordering::SeqCst) {
                    let _ = terminate_child(&mut child).await;
                    let _ = stderr_task.await;
                    guard.kill();
                    self.pid.store(0, Ordering::SeqCst);
                    return Err(DriverError::Cancelled);
                }
            }
            let status = match child.wait().await {
                Ok(status) => status,
                Err(_error) if self.cancelled.load(Ordering::SeqCst) => {
                    guard.kill();
                    self.pid.store(0, Ordering::SeqCst);
                    return Err(DriverError::Cancelled);
                }
                Err(error) => {
                    guard.kill();
                    self.pid.store(0, Ordering::SeqCst);
                    return Err(io_error(error));
                }
            };
            guard.kill();
            self.pid.store(0, Ordering::SeqCst);
            let stderr = stderr_task.await.unwrap_or_default();
            if self.cancelled.load(Ordering::SeqCst) {
                return Err(DriverError::Cancelled);
            }
            if let Some(error) = parse_quota_error(&stderr) {
                fail(&events, error.to_string()).await;
                return Err(error);
            }
            if !status.success() {
                let message = if stderr.trim().is_empty() {
                    format!("{} exited with status {status}", self.label)
                } else {
                    stderr.trim().to_string()
                };
                fail(&events, message.clone()).await;
                return Err(DriverError::Exit {
                    code: status.code(),
                    message,
                });
            }
            let exit_code = status.code().unwrap_or(0);
            let _ = events.send(DriverEvent::Completed { exit_code }).await;
            Ok(())
        })
    }
}
fn io_error(error: std::io::Error) -> DriverError {
    DriverError::Io(error.to_string())
}
async fn fail(events: &DriverEventSender, message: String) {
    let _ = events.send(DriverEvent::Failed { message }).await;
}
fn progress(message: String) -> DriverEvent {
    DriverEvent::Progress { message }
}
fn output(text: String) -> DriverEvent {
    DriverEvent::Output { text }
}
fn line_error(value: &Value, fallback: &str) -> DriverError {
    let message = ["/error/message", "/message", "/error"]
        .iter()
        .find_map(|path| value.pointer(path).and_then(Value::as_str))
        .unwrap_or(fallback);
    let message = message.to_string();
    parse_quota_error(&message).unwrap_or(DriverError::Exit {
        code: None,
        message,
    })
}
fn usage_event(usage: &Value) -> DriverEvent {
    let field = |names: &[&str]| names.iter().find_map(|name| usage[*name].as_u64());
    DriverEvent::Usage {
        input_tokens: field(&["input_tokens", "input"]).unwrap_or(0),
        output_tokens: field(&["output_tokens", "output"]).unwrap_or(0),
        cached_input_tokens: field(&["cached_input_tokens", "cached_input"]),
    }
}
fn is_progress_kind(kind: &str) -> bool {
    matches!(
        kind,
        "progress" | "status" | "thinking" | "reasoning" | "log"
    ) || kind.starts_with("turn.")
        || kind.starts_with("thread.")
}
fn parse_line(plain_text: bool, line: &str) -> Result<Vec<DriverEvent>, DriverError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        let event = if plain_text {
            output(format!("{line}\n"))
        } else {
            progress(trimmed.to_string())
        };
        return Ok(vec![event]);
    };
    let kind = value["type"].as_str().unwrap_or("");
    if matches!(kind, "error" | "failed" | "turn.failed")
        || kind.ends_with(".failed")
        || value.get("error").is_some()
    {
        return Err(line_error(&value, trimmed));
    }
    let mut events = Vec::new();
    let has_usage = value.get("input_tokens").is_some() || value.get("output_tokens").is_some();
    if let Some(usage) = value.get("usage").or(has_usage.then_some(&value)) {
        events.push(usage_event(usage));
    }
    if kind == "item.completed" {
        if let Some(item) = value.get("item") {
            let item_type = item["type"].as_str().unwrap_or("");
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .or_else(|| item.get("content").and_then(Value::as_str))
                .unwrap_or("");
            if !text.is_empty() {
                let is_message =
                    matches!(item_type, "agent_message" | "assistant_message" | "message");
                events.push(if is_message {
                    output(text.to_string())
                } else {
                    progress(format!("{item_type}: {text}"))
                });
            }
        }
    } else if let Some(text) = ["text", "delta", "content", "result"]
        .iter()
        .find_map(|key| value[*key].as_str())
    {
        if !text.is_empty() {
            let event = if is_progress_kind(kind) {
                progress(text.to_string())
            } else {
                output(text.to_string())
            };
            events.push(event);
        }
    } else if let Some(message) = value.get("message").and_then(Value::as_str) {
        let event = if is_progress_kind(kind) {
            progress(message.to_string())
        } else {
            output(message.to_string())
        };
        events.push(event);
    } else if is_progress_kind(kind) {
        events.push(progress(kind.to_string()));
    }
    Ok(events)
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{agy::AgyDriver, codex::CodexDriver, Driver, DriverKind};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::sync::mpsc;
    use tokio::time::{timeout, Duration};
    struct Fake(PathBuf, DriverConfig);
    impl Fake {
        fn new(kind: DriverKind, name: &str, script: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("td-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let exe = dir.join("fake-cli");
            std::fs::write(&exe, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
            let config = DriverConfig {
                kind,
                executable: exe.to_string_lossy().into_owned(),
                model: None,
                extra_args: Vec::new(),
                env: Default::default(),
                sandbox: None,
            };
            Self(dir, config)
        }
        fn request(&self) -> DriverRunRequest {
            DriverRunRequest {
                prompt: "go".into(),
                workdir: self.0.clone(),
                model: None,
                session_id: None,
            }
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    async fn collect(
        driver: &dyn Driver,
        request: DriverRunRequest,
    ) -> (Result<(), DriverError>, Vec<DriverEvent>) {
        let (sender, mut receiver) = mpsc::channel(64);
        let result = driver.run(request, sender).await;
        let mut events = Vec::new();
        while let Some(event) = receiver.recv().await {
            events.push(event);
        }
        (result, events)
    }
    async fn cancel(driver: Arc<dyn Driver>, request: DriverRunRequest) {
        let (sender, mut receiver) = mpsc::channel(8);
        let runner = Arc::clone(&driver);
        let task = tokio::spawn(async move { runner.run(request, sender).await });
        let wait = Duration::from_secs(5);
        timeout(wait, receiver.recv()).await.unwrap().unwrap();
        driver.cancel().await.unwrap();
        let result = timeout(wait, task).await.unwrap().unwrap();
        assert_eq!(result, Err(DriverError::Cancelled));
    }
    fn usage(input: u64, output_tokens: u64, cached: Option<u64>) -> DriverEvent {
        DriverEvent::Usage {
            input_tokens: input,
            output_tokens,
            cached_input_tokens: cached,
        }
    }
    #[tokio::test]
    async fn codex_streams_quota_and_cancels() {
        let script = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"hello"}}' '{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":2,"output_tokens":4}}'"#;
        let fake = Fake::new(DriverKind::Codex, "codex-stream", script);
        let (result, events) = collect(&CodexDriver::new(fake.1.clone()), fake.request()).await;
        assert!(result.is_ok());
        assert!(events.contains(&output("hello".into())));
        assert!(events.contains(&usage(10, 4, Some(2))));
        let script = r#"printf '%s\n' '{"type":"error","message":"rate limit"}'"#;
        let quota = Fake::new(DriverKind::Codex, "codex-quota", script);
        let (result, events) = collect(&CodexDriver::new(quota.1.clone()), quota.request()).await;
        assert!(
            matches!(result, Err(DriverError::QuotaExhausted { .. })),
            "expected QuotaExhausted, got {result:?} (events: {events:?})"
        );
        assert!(matches!(events.last(), Some(DriverEvent::Failed { .. })));
        let script = r#"printf '%s\n' '{"type":"turn.started"}'; sleep 30"#;
        let running = Fake::new(DriverKind::Codex, "codex-cancel", script);
        let driver = Arc::new(CodexDriver::new(running.1.clone()));
        cancel(driver, running.request()).await;
    }
    #[tokio::test]
    async fn agy_streams_quota_and_cancels() {
        let script = r#"printf '%s\n' '{"type":"content","text":"hello"}' 'plain text' '{"usage":{"input_tokens":5,"output_tokens":3}}'"#;
        let fake = Fake::new(DriverKind::Agy, "agy-stream", script);
        let (result, events) = collect(&AgyDriver::new(fake.1.clone()), fake.request()).await;
        assert!(result.is_ok());
        assert!(events.contains(&output("hello".into())));
        assert!(events.contains(&output("plain text\n".into())));
        assert!(events.contains(&usage(5, 3, None)));
        let script = r#"echo 'usage limit. Resets at 2026-12-22T00:00:00Z' >&2; exit 1"#;
        let quota = Fake::new(DriverKind::Agy, "agy-quota", script);
        let (result, events) = collect(&AgyDriver::new(quota.1.clone()), quota.request()).await;
        assert!(matches!(result, Err(DriverError::QuotaExhausted { .. })));
        assert!(matches!(events.last(), Some(DriverEvent::Failed { .. })));
        let script = r#"printf '%s\n' '{"type":"status","message":"working"}'; sleep 30"#;
        let running = Fake::new(DriverKind::Agy, "agy-cancel", script);
        let driver = Arc::new(AgyDriver::new(running.1.clone()));
        cancel(driver, running.request()).await;
    }
}
