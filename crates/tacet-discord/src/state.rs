//! Atomic persistence of processed Discord message ids per channel.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::DiscordError;

/// Maximum number of channels kept in the bounded state file.
pub const MAX_STATE_CHANNELS: usize = 256;
/// Maximum number of processed message ids kept per channel.
pub const MAX_STATE_MESSAGES_PER_CHANNEL: usize = 128;

/// Bounded state stored on disk: processed message ids per channel, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordState {
    #[serde(default)]
    pub channels: BTreeMap<String, Vec<String>>,
}

impl DiscordState {
    /// Loads state from disk. A missing file starts from scratch; malformed state fails closed.
    pub fn load(path: &Path) -> Result<Self, DiscordError> {
        match fs::read_to_string(path) {
            Ok(content) => {
                let mut state: Self =
                    serde_json::from_str(&content).map_err(|_| DiscordError::InvalidState)?;
                for (channel_id, message_ids) in &mut state.channels {
                    if !is_numeric_id(channel_id) {
                        return Err(DiscordError::InvalidState);
                    }
                    for message_id in message_ids.iter() {
                        if !is_numeric_id(message_id) {
                            return Err(DiscordError::InvalidState);
                        }
                    }
                    if message_ids.len() > MAX_STATE_MESSAGES_PER_CHANNEL {
                        let excess = message_ids.len() - MAX_STATE_MESSAGES_PER_CHANNEL;
                        message_ids.drain(..excess);
                    }
                }
                while state.channels.len() > MAX_STATE_CHANNELS {
                    let Some(first) = state.channels.keys().next().cloned() else {
                        break;
                    };
                    state.channels.remove(&first);
                }
                Ok(state)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(DiscordError::StateReadFailed),
        }
    }

    /// Returns whether a channel message id was already handled.
    pub fn is_processed(&self, channel_id: &str, message_id: &str) -> bool {
        self.channels
            .get(channel_id)
            .is_some_and(|ids| ids.iter().any(|id| id == message_id))
    }

    /// Persists state atomically (temporary file, fsync, rename) with owner-only permissions.
    pub fn save_atomic(&self, path: &Path) -> Result<(), DiscordError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|_| DiscordError::StateWriteFailed)?;
            }
        }
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(DiscordError::StateWriteFailed)?;
        let temp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
        let bytes = serde_json::to_vec(self).map_err(|_| DiscordError::StateWriteFailed)?;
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
            return Err(DiscordError::StateWriteFailed);
        }
        Ok(())
    }

    /// Records a processed message id and saves atomically, keeping both bounds.
    pub fn record_and_save(
        &mut self,
        path: &Path,
        channel_id: &str,
        message_id: &str,
    ) -> Result<(), DiscordError> {
        if !is_numeric_id(channel_id) || !is_numeric_id(message_id) {
            return Err(DiscordError::InvalidState);
        }
        if self.is_processed(channel_id, message_id) {
            return Ok(());
        }
        let mut next = self.clone();
        let entry = next.channels.entry(channel_id.to_string()).or_default();
        entry.push(message_id.to_string());
        if entry.len() > MAX_STATE_MESSAGES_PER_CHANNEL {
            let excess = entry.len() - MAX_STATE_MESSAGES_PER_CHANNEL;
            entry.drain(..excess);
        }
        while next.channels.len() > MAX_STATE_CHANNELS {
            let Some(first) = next.channels.keys().next().cloned() else {
                break;
            };
            next.channels.remove(&first);
        }
        next.save_atomic(path)?;
        *self = next;
        Ok(())
    }
}

fn is_numeric_id(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit()) && value.parse::<u64>().is_ok()
}
