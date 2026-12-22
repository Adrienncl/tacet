//! Readable French errors surfaced by the dashboard backend and UI.

use std::fmt;

/// Broad failure category, useful for tests and UI decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    InvalidConfig,
    Offline,
    Timeout,
    Unauthorized,
    ForbiddenHost,
    NotFound,
    MethodNotAllowed,
    BadRequest,
    TooManyRequests,
    PayloadTooLarge,
    ResponseTooLarge,
    InvalidResponse,
    ServerError,
    UnexpectedStatus,
    Transport,
    Protocol,
}

/// One dashboard error with a user-facing French message.
///
/// Messages never contain API keys, gateway tokens, raw daemon bodies or
/// arbitrary response contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardError {
    pub kind: ErrorKind,
    pub message: String,
}

impl DashboardError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn invalid_config(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidConfig, message)
    }

    pub fn invalid_response(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidResponse, message)
    }
}

impl fmt::Display for DashboardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DashboardError {}
