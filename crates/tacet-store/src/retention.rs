//! Bounded FIFO retention policy for sessions and archived turns.

use rusqlite::{params, Transaction};

use crate::error::StoreError;

/// Default maximum number of sessions kept by the store (aligned with core's 32).
pub const DEFAULT_MAX_SESSIONS: usize = 32;
/// Default maximum archived turns kept per session (aligned with core's 32).
pub const DEFAULT_MAX_ARCHIVED_TURNS_PER_SESSION: usize = 32;

/// Explicit retention bounds enforced synchronously by the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub max_sessions: usize,
    pub max_archived_turns_per_session: usize,
}

impl RetentionPolicy {
    /// Builds a policy after rejecting zero limits.
    pub fn new(
        max_sessions: usize,
        max_archived_turns_per_session: usize,
    ) -> Result<Self, StoreError> {
        let policy = Self {
            max_sessions,
            max_archived_turns_per_session,
        };
        policy.validate()?;
        Ok(policy)
    }

    pub(crate) fn validate(&self) -> Result<(), StoreError> {
        if self.max_sessions == 0 {
            return Err(StoreError::InvalidRetention(
                "max_sessions must be greater than zero".to_string(),
            ));
        }
        if self.max_archived_turns_per_session == 0 {
            return Err(StoreError::InvalidRetention(
                "max_archived_turns_per_session must be greater than zero".to_string(),
            ));
        }
        Ok(())
    }
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_sessions: DEFAULT_MAX_SESSIONS,
            max_archived_turns_per_session: DEFAULT_MAX_ARCHIVED_TURNS_PER_SESSION,
        }
    }
}

fn limit_to_i64(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn count_to_usize(count: i64, label: &str) -> Result<usize, StoreError> {
    usize::try_from(count)
        .map_err(|_| StoreError::InvalidStoredValue(format!("{label} out of range: {count}")))
}

/// Evicts the oldest sessions (by `updated_at`, then `id`) while protecting the
/// freshly created session. Cascades remove their messages and archived turns.
pub(crate) fn evict_excess_sessions(
    tx: &Transaction<'_>,
    keep_session_id: &str,
    max_sessions: usize,
) -> Result<(), StoreError> {
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?;
    let excess = count_to_usize(count, "session count")?.saturating_sub(max_sessions);
    if excess == 0 {
        return Ok(());
    }
    tx.execute(
        "DELETE FROM sessions WHERE id IN (
            SELECT id FROM sessions
            WHERE id <> ?1
            ORDER BY updated_at ASC, id ASC
            LIMIT ?2
        )",
        params![keep_session_id, limit_to_i64(excess)],
    )?;
    Ok(())
}

/// Evicts the oldest archived turns of one session (by `turn_index`, then
/// insertion `id`) while always keeping the freshly appended turn.
pub(crate) fn evict_excess_archived_turns(
    tx: &Transaction<'_>,
    session_id: &str,
    keep_turn_id: i64,
    max_archived_turns_per_session: usize,
) -> Result<(), StoreError> {
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM archived_turns WHERE session_id = ?1",
        params![session_id],
        |row| row.get(0),
    )?;
    let excess = count_to_usize(count, "archived turn count")?
        .saturating_sub(max_archived_turns_per_session);
    if excess == 0 {
        return Ok(());
    }
    tx.execute(
        "DELETE FROM archived_turns WHERE id IN (
            SELECT id FROM archived_turns
            WHERE session_id = ?1 AND id <> ?2
            ORDER BY turn_index ASC, id ASC
            LIMIT ?3
        )",
        params![session_id, keep_turn_id, limit_to_i64(excess)],
    )?;
    Ok(())
}
