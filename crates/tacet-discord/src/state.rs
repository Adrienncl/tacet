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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_state_path(label: &str) -> std::path::PathBuf {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir()
            .join(format!(
                "tacet_discord_state_{label}_{}_{ts}",
                std::process::id()
            ))
            .join("state.json")
    }

    #[test]
    fn state_bounds_evict_oldest_channels_and_messages_on_record_and_load() {
        let path = temp_state_path("record");
        let mut state = DiscordState::default();
        let first_channel = "1000";
        let original_ids: Vec<String> = (0..MAX_STATE_MESSAGES_PER_CHANNEL)
            .map(|index| format!("{}", 500_000 + index))
            .collect();
        state
            .channels
            .insert(first_channel.to_string(), original_ids);
        for index in 0..(MAX_STATE_CHANNELS - 1) {
            state
                .channels
                .insert(format!("{}", 2_000 + index), vec!["900000".to_string()]);
        }
        assert_eq!(state.channels.len(), MAX_STATE_CHANNELS);

        state
            .record_and_save(&path, first_channel, "999999")
            .unwrap();
        let entry = &state.channels[first_channel];
        assert_eq!(entry.len(), MAX_STATE_MESSAGES_PER_CHANNEL);
        assert_eq!(entry.first().unwrap(), "500001");
        assert_eq!(entry.last().unwrap(), "999999");
        assert_eq!(state.channels.len(), MAX_STATE_CHANNELS);

        state.record_and_save(&path, "3000", "777777").unwrap();
        assert_eq!(state.channels.len(), MAX_STATE_CHANNELS);
        assert!(!state.channels.contains_key(first_channel));
        assert!(state.channels.contains_key("3000"));
        assert_eq!(DiscordState::load(&path).unwrap(), state);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());

        let oversized_path = temp_state_path("load");
        let mut oversized = DiscordState::default();
        for channel_index in 0..(MAX_STATE_CHANNELS + 2) {
            let ids: Vec<String> = (0..(MAX_STATE_MESSAGES_PER_CHANNEL + 2))
                .map(|message_index| format!("{}", 800_000 + message_index))
                .collect();
            oversized
                .channels
                .insert(format!("{}", 10_000 + channel_index), ids);
        }
        oversized.save_atomic(&oversized_path).unwrap();
        let loaded = DiscordState::load(&oversized_path).unwrap();
        assert_eq!(loaded.channels.len(), MAX_STATE_CHANNELS);
        assert!(!loaded.channels.contains_key("10000"));
        assert!(!loaded.channels.contains_key("10001"));
        assert!(loaded.channels.contains_key("10002"));
        let entry = loaded.channels.values().next().unwrap();
        assert_eq!(entry.len(), MAX_STATE_MESSAGES_PER_CHANNEL);
        assert_eq!(entry.first().unwrap(), "800002");
        assert_eq!(entry.last().unwrap(), "800129");
        let _ = std::fs::remove_dir_all(oversized_path.parent().unwrap());
    }
}
