//! Error type for the SQLite store.

use std::fmt;

/// Errors returned by the persistence layer.
#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    Json(serde_json::Error),
    /// A stored role is not one of `system`, `user` or `assistant`.
    InvalidRole(String),
    /// A setting key looks like a credential and is refused.
    SecretSettingKey(String),
    /// A retention limit was zero or otherwise invalid.
    InvalidRetention(String),
    /// An archived turn payload exceeds the configured per-session byte cap.
    ArchivedPayloadTooLarge {
        bytes: usize,
        max_bytes: usize,
    },
    /// A persisted turn metrics payload exceeds the configured per-session byte cap.
    MetricsPayloadTooLarge {
        bytes: usize,
        max_bytes: usize,
    },
    /// The database was created by an unsupported schema version.
    UnsupportedSchemaVersion(i64),
    /// The database reports a negative or otherwise invalid schema version.
    InvalidSchemaVersion(i64),
    /// The migration plan is not a contiguous ordered list ending at the target.
    InvalidMigrationPlan(String),
    /// A schema migration failed and its transaction was rolled back.
    MigrationFailed {
        target_version: i64,
        cause: Box<StoreError>,
    },
    /// A pre-migration or safety SQLite backup could not be created or verified.
    BackupFailed(String),
    /// A database restore was refused or failed.
    RestoreFailed(String),
    /// A stored integer or payload cannot be represented by the typed model.
    InvalidStoredValue(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sqlite(err) => write!(f, "SQLite error: {err}"),
            StoreError::Io(err) => write!(f, "I/O error: {err}"),
            StoreError::Json(err) => write!(f, "JSON error: {err}"),
            StoreError::InvalidRole(role) => write!(f, "invalid stored message role: {role}"),
            StoreError::SecretSettingKey(key) => {
                write!(f, "secret-like setting keys are refused: {key}")
            }
            StoreError::InvalidRetention(reason) => {
                write!(f, "invalid retention policy: {reason}")
            }
            StoreError::ArchivedPayloadTooLarge { bytes, max_bytes } => write!(
                f,
                "archived turn payload is {bytes} bytes, exceeding the per-session limit of {max_bytes} bytes"
            ),
            StoreError::MetricsPayloadTooLarge { bytes, max_bytes } => write!(
                f,
                "turn metrics payload is {bytes} bytes, exceeding the per-session limit of {max_bytes} bytes"
            ),
            StoreError::UnsupportedSchemaVersion(version) => {
                write!(f, "unsupported store schema version: {version}")
            }
            StoreError::InvalidSchemaVersion(version) => {
                write!(f, "invalid store schema version: {version}")
            }
            StoreError::InvalidMigrationPlan(reason) => {
                write!(f, "invalid migration plan: {reason}")
            }
            StoreError::MigrationFailed {
                target_version,
                cause,
            } => write!(f, "schema migration to version {target_version} failed: {cause}"),
            StoreError::BackupFailed(reason) => write!(f, "database backup failed: {reason}"),
            StoreError::RestoreFailed(reason) => write!(f, "database restore failed: {reason}"),
            StoreError::InvalidStoredValue(value) => write!(f, "invalid stored value: {value}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Sqlite(err) => Some(err),
            StoreError::Io(err) => Some(err),
            StoreError::Json(err) => Some(err),
            StoreError::MigrationFailed { cause, .. } => Some(cause.as_ref()),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}
