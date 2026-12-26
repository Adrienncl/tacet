//! Shared headless CLI runner: process groups, streaming lines, quota, cancel.
use crate::sandbox::{build_driver_bwrap_command, sanitized_driver_env};
use crate::{
    configure_process_group, kill_process_tree, parse_quota_error, terminate_child, DriverConfig,
    DriverError, DriverEvent, DriverEventSender, DriverRunRequest, ProcessGroupGuard,
};
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
const MAX_STDERR_BYTES: usize = 64 * 1024;
pub(crate) type DriverFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), DriverError>> + Send + 'a>>;
pub(crate) type LineParser = fn(&str) -> Result<Vec<DriverEvent>, DriverError>;
pub(crate) fn str_at<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str)
}
pub(crate) fn u64_at(value: &Value, pointer: &str) -> Option<u64> {
    value.pointer(pointer).and_then(Value::as_u64)
}
pub(crate) fn error_from(text: &str, line: &str) -> DriverError {
    parse_quota_error(text)
        .or_else(|| parse_quota_error(line))
        .unwrap_or_else(|| DriverError::Exit {
            code: None,
            message: if text.is_empty() { line } else { text }.into(),
        })
}
#[derive(Default)]
pub(crate) struct RunState {
    pid: Mutex<Option<u32>>,
    cancelled: AtomicBool,
}
impl RunState {
    fn set_pid(&self, pid: Option<u32>) {
        *self.pid.lock().unwrap_or_else(|err| err.into_inner()) = pid;
    }
    pub(crate) fn cancel_now(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let mut pid = self.pid.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(pid) = pid.take() {
            kill_process_tree(pid);
        }
    }
    pub(crate) fn cancel(&self) -> Result<(), DriverError> {
        self.cancel_now();
        Ok(())
    }
}
struct PidClear<'a>(&'a RunState);
impl Drop for PidClear<'_> {
    fn drop(&mut self) {
        self.0.set_pid(None);
    }
}
async fn send_failed(events: &DriverEventSender, message: String) {
    let _ = events.send(DriverEvent::Failed { message }).await;
}
async fn send_completed(events: &DriverEventSender, exit_code: i32) {
    let _ = events.send(DriverEvent::Completed { exit_code }).await;
}
pub(crate) fn build_driver_command(
    config: &DriverConfig,
    args: &[String],
    request: &DriverRunRequest,
) -> Result<Command, DriverError> {
    let args_os: Vec<OsString> = args.iter().map(OsString::from).collect();
    let mut command = if let Some(sandbox) = &config.sandbox {
        let mut sandbox = sandbox.clone();
        for (key, value) in &config.env {
            sandbox
                .env
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
        build_driver_bwrap_command(&sandbox, OsStr::new(&config.executable), &args_os).map_err(
            |message| DriverError::Spawn {
                command: config.executable.clone(),
                message,
            },
        )?
    } else {
        let mut command = crate::executable::command_for(OsStr::new(&config.executable), &args_os);
        command.env_clear().envs(sanitized_driver_env(&config.env));
        command
    };
    command.current_dir(&request.workdir);
    command.stdin(Stdio::null()).stdout(Stdio::piped());
    command.stderr(Stdio::piped()).kill_on_drop(true);
    crate::process::hide_console_window(&mut command);
    configure_process_group(&mut command);
    Ok(command)
}

pub(crate) async fn run_cli(
    config: &DriverConfig,
    request: DriverRunRequest,
    args: Vec<String>,
    state: &RunState,
    events: DriverEventSender,
    parse_line: LineParser,
) -> Result<(), DriverError> {
    run_cli_with_stdin(config, request, args, None, state, events, parse_line).await
}

pub(crate) async fn run_cli_with_stdin(
    config: &DriverConfig,
    request: DriverRunRequest,
    args: Vec<String>,
    stdin_payload: Option<String>,
    state: &RunState,
    events: DriverEventSender,
    parse_line: LineParser,
) -> Result<(), DriverError> {
    state.cancelled.store(false, Ordering::SeqCst);
    let mut command = build_driver_command(config, &args, &request)?;
    if stdin_payload.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn();
    for _ in 0..5 {
        if !matches!(&child, Err(err) if err.raw_os_error() == Some(26)) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        child = command.spawn();
    }
    let mut child = child.map_err(|err| DriverError::Spawn {
        command: config.executable.clone(),
        message: err.to_string(),
    })?;
    let pid = child.id();
    state.set_pid(pid);
    let _clear = PidClear(state);
    let mut group = ProcessGroupGuard::new(pid);
    if state.cancelled.load(Ordering::SeqCst) {
        let _ = terminate_child(&mut child).await;
        return Err(DriverError::Cancelled);
    }
    let stdin_task = stdin_payload.and_then(|payload| {
        child.stdin.take().map(|mut stdin| {
            tokio::spawn(async move {
                let _ = stdin.write_all(payload.as_bytes()).await;
                let _ = stdin.flush().await;
            })
        })
    });
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let mut limited = (&mut stderr).take(MAX_STDERR_BYTES as u64);
        let _ = limited.read_to_end(&mut buf).await;
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        String::from_utf8_lossy(&buf).into_owned()
    });
    let mut lines = BufReader::new(stdout).lines();
    let read_failure = loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break Ok(()),
            Err(err) => {
                if state.cancelled.load(Ordering::SeqCst) {
                    break Err(DriverError::Cancelled);
                }
                break Err(DriverError::Io(err.to_string()));
            }
        };
        if state.cancelled.load(Ordering::SeqCst) {
            break Err(DriverError::Cancelled);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match parse_line(trimmed) {
            Ok(parsed) => {
                for event in parsed {
                    let _ = events.send(event).await;
                }
            }
            Err(err) => break Err(err),
        }
    };
    if let Err(err) = read_failure {
        if let Some(task) = stdin_task {
            task.abort();
        }
        let _ = terminate_child(&mut child).await;
        let _ = stderr_task.await;
        if !matches!(err, DriverError::Cancelled) {
            send_failed(&events, err.to_string()).await;
        }
        return Err(err);
    }
    if let Some(task) = stdin_task {
        let _ = task.await;
    }
    let waited = child.wait().await;
    group.kill();
    let status = match waited {
        Ok(status) => status,
        Err(_err) if state.cancelled.load(Ordering::SeqCst) => return Err(DriverError::Cancelled),
        Err(err) => return Err(DriverError::Io(err.to_string())),
    };
    let stderr = stderr_task.await.unwrap_or_default();
    if state.cancelled.load(Ordering::SeqCst) {
        return Err(DriverError::Cancelled);
    }
    if status.success() {
        send_completed(&events, status.code().unwrap_or(0)).await;
        return Ok(());
    }
    let message = match stderr.trim() {
        "" => format!("driver exited with status {status}"),
        text => text.to_string(),
    };
    let err = parse_quota_error(&message).unwrap_or(DriverError::Exit {
        code: status.code(),
        message,
    });
    send_failed(&events, err.to_string()).await;
    Err(err)
}
#[rustfmt::skip]
macro_rules! cli_driver {
    ($name:ident, $kind:expr, $base:expr, $session:expr, $parse:path) => {
        pub struct $name($crate::DriverConfig, $crate::cli_runner::RunState, $crate::cli_runner::LineParser);
        impl $name {
            pub fn new(mut config: $crate::DriverConfig) -> Self {
                config.kind = $kind;
                Self(config, Default::default(), $parse)
            }
            fn args(&self, request: &$crate::DriverRunRequest) -> Vec<String> {
                let mut args: Vec<String> = $base.iter().map(|arg| (*arg).into()).collect();
                if let Some(model) = request.model.as_ref().or(self.0.model.as_ref()) {
                    args.extend(["--model".into(), model.clone()]);
                }
                if let Some(session) = &request.session_id {
                    args.extend([$session.into(), session.clone()]);
                }
                args.extend(self.0.extra_args.iter().cloned());
                args.extend(["--".into(), request.prompt.clone()]);
                args
            }
        }
        impl $crate::Driver for $name {
            fn kind(&self) -> $crate::DriverKind { $kind }
            fn run<'a>(
                &'a self,
                request: $crate::DriverRunRequest,
                events: $crate::DriverEventSender,
            ) -> $crate::cli_runner::DriverFuture<'a> {
                let args = self.args(&request);
                let parse_line = self.2;
                Box::pin(async move {
                    $crate::cli_runner::run_cli(&self.0, request, args, &self.1, events, parse_line).await
                })
            }
            fn cancel<'a>(&'a self) -> $crate::cli_runner::DriverFuture<'a> {
                Box::pin(async move { self.1.cancel() })
            }
            fn request_cancel(&self) {
                self.1.cancel_now();
            }
        }
    };
}
pub(crate) use cli_driver;
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::{Driver, DriverKind};
    use tokio::sync::mpsc;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    pub(crate) async fn run_script<D: Driver>(
        name: &str,
        body: &str,
        cancel: bool,
        make: impl FnOnce(DriverConfig) -> D,
    ) -> (Result<(), DriverError>, Vec<DriverEvent>) {
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("td-{name}-{id}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let driver = make(DriverConfig {
            kind: DriverKind::Api,
            executable: path.to_string_lossy().into_owned(),
            model: None,
            extra_args: Vec::new(),
            env: Default::default(),
            sandbox: None,
        });
        let request = DriverRunRequest {
            prompt: "hi".into(),
            workdir: std::env::temp_dir(),
            model: None,
            session_id: None,
        };
        let (tx, mut rx) = mpsc::channel(64);
        let collect = async {
            let mut events = Vec::new();
            if cancel {
                events.extend(rx.recv().await);
                driver.cancel().await.unwrap();
            }
            while let Some(event) = rx.recv().await {
                events.push(event);
            }
            events
        };
        let (result, events) = tokio::join!(driver.run(request, tx), collect);
        let _ = std::fs::remove_dir_all(&dir);
        (result, events)
    }
}
