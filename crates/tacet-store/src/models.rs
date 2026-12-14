//! Typed storage models owned by `tacet-store`.
//!
//! They are intentionally independent from `tacet-core`: the store defines its
//! own conversation role with only the three permanent history variants.

use std::fmt;

use crate::error::StoreError;

/// Role stored in the permanent `messages` table.
///
/// There is deliberately no `Tool` variant: tool calls and outputs belong to the
/// separate `archived_turns` table and are never returned as conversation messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    System,
    User,
    Assistant,
}

impl MessageRole {
    /// Canonical text stored in SQLite and accepted by the table `CHECK`.
    pub const fn as_str(self) -> &'static str {
        match self {
            MessageRole::System => "system",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
        }
    }

    /// Parses a stored role strictly; unknown values are rejected, never coerced.
    pub fn from_db(value: &str) -> Result<Self, StoreError> {
        match value {
            "system" => Ok(Self::System),
            "user" => Ok(Self::User),
            "assistant" => Ok(Self::Assistant),
            other => Err(StoreError::InvalidRole(other.to_string())),
        }
    }
}

impl fmt::Display for MessageRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A persisted conversation session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// One permanent history message, in session insertion order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub id: i64,
    pub session_id: String,
    pub position: u32,
    pub role: MessageRole,
    pub content: String,
    pub created_at: i64,
}

/// One out-of-context archived turn, kept as JSON and separate from messages.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchivedTurn {
    pub id: i64,
    pub session_id: String,
    pub turn_index: u32,
    pub payload: serde_json::Value,
    pub created_at: i64,
}
