//! Atomic persistence of the last handled Telegram update id.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::TelegramError;

/// Minimal state stored on disk: only the last terminal Telegram update id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramState {
    pub last_update_id: Option<i64>,
}

impl TelegramState {
    /// Loads state from disk. A missing file starts from scratch; malformed state fails closed.
    pub fn load(path: &Path) -> Result<Self, TelegramError> {
        match fs::read_to_string(path) {
            Ok(content) => {
                let state: Self =
                    serde_json::from_str(&content).map_err(|_| TelegramError::InvalidState)?;
                if state.last_update_id.is_some_and(|id| id < 0) {
                    return Err(TelegramError::InvalidState);
                }
                Ok(state)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(TelegramError::StateReadFailed),
        }
    }

    /// Persists state atomically (temporary file, fsync, rename) with owner-only permissions.
    pub fn save_atomic(&self, path: &Path) -> Result<(), TelegramError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|_| TelegramError::StateWriteFailed)?;
            }
        }
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(TelegramError::StateWriteFailed)?;
        let temp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
        let bytes = serde_json::to_vec(self).map_err(|_| TelegramError::StateWriteFailed)?;
        let write_result = (|| -> io::Result<()> {
            let mut options = OpenOptions::new();
            options.write(true).create(true).truncate(true).mode(0o600);
            let mut file = options.open(&temp_path)?;
            file.write_all(&bytes)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            fs::rename(&temp_path, path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&temp_path);
            return Err(TelegramError::StateWriteFailed);
        }
        Ok(())
    }

    /// Advances the persisted update id only if it is newer than the stored one.
    pub fn record_and_save(&mut self, path: &Path, update_id: i64) -> Result<(), TelegramError> {
        if self
            .last_update_id
            .is_some_and(|current| update_id <= current)
        {
            return Ok(());
        }
        let next = Self {
            last_update_id: Some(update_id),
        };
        next.save_atomic(path)?;
        self.last_update_id = Some(update_id);
        Ok(())
    }
}
