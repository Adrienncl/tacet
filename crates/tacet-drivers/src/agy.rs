//! Agy subscription driver backed by `agy -p`.
use crate::cli::{CliDriver, DriverFuture};
use crate::{Driver, DriverConfig, DriverEventSender, DriverKind, DriverRunRequest};

/// Drives an authenticated Agy CLI through streaming JSON or plain-text events.
pub struct AgyDriver(CliDriver);
impl AgyDriver {
    pub fn new(config: DriverConfig) -> Self {
        Self(CliDriver::new(config, "agy", true))
    }
}
impl Driver for AgyDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Agy
    }
    fn run<'a>(&'a self, request: DriverRunRequest, events: DriverEventSender) -> DriverFuture<'a> {
        let mut args = vec!["-p".to_string(), request.prompt.clone()];
        if let Some(model) = request.model.as_deref().or(self.0.config.model.as_deref()) {
            args.extend(["--model".to_string(), model.to_string()]);
        }
        args.extend(self.0.config.extra_args.iter().cloned());
        self.0.run(args, request, events)
    }
    fn cancel<'a>(&'a self) -> DriverFuture<'a> {
        self.0.cancel()
    }
    fn request_cancel(&self) {
        self.0.cancel_now();
    }
}
