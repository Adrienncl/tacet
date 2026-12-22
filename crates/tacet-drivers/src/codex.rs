//! Codex subscription driver backed by `codex exec --json`.
use crate::cli::{CliDriver, DriverFuture};
use crate::{Driver, DriverConfig, DriverEventSender, DriverKind, DriverRunRequest};

/// Drives an authenticated Codex CLI through streaming JSON events.
pub struct CodexDriver(CliDriver);
impl CodexDriver {
    pub fn new(config: DriverConfig) -> Self {
        Self(CliDriver::new(config, "codex", false))
    }
}
impl Driver for CodexDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Codex
    }
    fn run<'a>(&'a self, request: DriverRunRequest, events: DriverEventSender) -> DriverFuture<'a> {
        let mut args = vec!["exec".to_string(), "--json".to_string()];
        if let Some(model) = request.model.as_deref().or(self.0.config.model.as_deref()) {
            args.extend(["--model".to_string(), model.to_string()]);
        }
        args.extend(self.0.config.extra_args.iter().cloned());
        args.push(request.prompt.clone());
        self.0.run(args, request, events)
    }
    fn cancel<'a>(&'a self) -> DriverFuture<'a> {
        self.0.cancel()
    }
    fn request_cancel(&self) {
        self.0.cancel_now();
    }
}
