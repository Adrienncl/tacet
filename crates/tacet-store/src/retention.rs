//! Bounded FIFO retention policy for sessions, archived turns and turn metrics.

use rusqlite::{params, Transaction};

use crate::error::StoreError;

/// Default maximum number of sessions kept by the store (aligned with core's 32).
pub const DEFAULT_MAX_SESSIONS: usize = 32;
/// Default maximum archived turns kept per session (aligned with core's 32).
pub const DEFAULT_MAX_ARCHIVED_TURNS_PER_SESSION: usize = 32;
/// Default maximum serialized archived-turn JSON bytes kept per session
/// (aligned with core's 8 MiB archive budget).
pub const DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION: usize = 8 * 1024 * 1024;
/// Default maximum persisted turn metrics entries kept per session.
pub const DEFAULT_MAX_TURN_METRICS_PER_SESSION: usize = 200;
/// Default maximum serialized turn metrics bytes kept per session (1 MiB).
pub const DEFAULT_MAX_TURN_METRICS_BYTES_PER_SESSION: usize = 1024 * 1024;
/// Default maximum scheduler run history entries kept across all jobs.
pub const DEFAULT_MAX_SCHEDULER_RUNS: usize = 256;
/// Default maximum total serialized bytes kept in scheduler run history.
pub const DEFAULT_MAX_SCHEDULER_RUN_BYTES: usize = 64 * 1024;

/// Explicit retention bounds enforced synchronously by the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub max_sessions: usize,
    pub max_archived_turns_per_session: usize,
    pub max_archived_bytes_per_session: usize,
    pub max_turn_metrics_per_session: usize,
    pub max_turn_metrics_bytes_per_session: usize,
}

impl RetentionPolicy {
    /// Builds a policy after rejecting zero limits, with default turn metrics caps.
    pub fn new(
        max_sessions: usize,
        max_archived_turns_per_session: usize,
        max_archived_bytes_per_session: usize,
    ) -> Result<Self, StoreError> {
        Self::new_with_turn_metrics(
            max_sessions,
            max_archived_turns_per_session,
            max_archived_bytes_per_session,
            DEFAULT_MAX_TURN_METRICS_PER_SESSION,
            DEFAULT_MAX_TURN_METRICS_BYTES_PER_SESSION,
        )
    }

    /// Builds a policy with explicit archived-turn and turn-metrics caps.
    pub fn new_with_turn_metrics(
        max_sessions: usize,
        max_archived_turns_per_session: usize,
        max_archived_bytes_per_session: usize,
        max_turn_metrics_per_session: usize,
        max_turn_metrics_bytes_per_session: usize,
    ) -> Result<Self, StoreError> {
        let policy = Self {
            max_sessions,
            max_archived_turns_per_session,
            max_archived_bytes_per_session,
            max_turn_metrics_per_session,
            max_turn_metrics_bytes_per_session,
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
        if self.max_archived_bytes_per_session == 0 {
            return Err(StoreError::InvalidRetention(
                "max_archived_bytes_per_session must be greater than zero".to_string(),
            ));
        }
        if self.max_turn_metrics_per_session == 0 {
            return Err(StoreError::InvalidRetention(
                "max_turn_metrics_per_session must be greater than zero".to_string(),
            ));
        }
        if self.max_turn_metrics_bytes_per_session == 0 {
            return Err(StoreError::InvalidRetention(
                "max_turn_metrics_bytes_per_session must be greater than zero".to_string(),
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
            max_archived_bytes_per_session: DEFAULT_MAX_ARCHIVED_BYTES_PER_SESSION,
            max_turn_metrics_per_session: DEFAULT_MAX_TURN_METRICS_PER_SESSION,
            max_turn_metrics_bytes_per_session: DEFAULT_MAX_TURN_METRICS_BYTES_PER_SESSION,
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
/// freshly created session. Cascades remove their messages, archived turns,
/// daily usage and persisted turn metrics.
pub(crate) fn evict_excess_sessions(
    tx: &Transaction<'_>,
    keep_session_id: &str,
    max_sessions: usize,
) -> Result<(), StoreError> {
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?;
    let excess = count_to_usize(count, "session count")?.saturating_sub(max_sessions);
    if excess > 0 {
        tx.execute(
            "DELETE FROM sessions WHERE id IN (
                SELECT id FROM sessions
                WHERE id <> ?1
                ORDER BY updated_at ASC, id ASC
                LIMIT ?2
            )",
            params![keep_session_id, limit_to_i64(excess)],
        )?;
    }
    // Titles live in `settings` under `session.title.<session-id>`; drop any
    // whose session no longer exists so eviction does not leak them forever.
    tx.execute(
        "DELETE FROM settings
         WHERE key LIKE 'session.title.%'
           AND substr(key, length('session.title.') + 1) NOT IN (SELECT id FROM sessions)",
        [],
    )?;
    Ok(())
}

/// Evicts the oldest archived turns of one session (by `turn_index`, then
/// insertion `id`) until both the entry and serialized-byte caps are met,
/// while always keeping the freshly appended turn.
pub(crate) fn evict_excess_archived_turns(
    tx: &Transaction<'_>,
    session_id: &str,
    keep_turn_id: i64,
    max_archived_turns_per_session: usize,
    max_archived_bytes_per_session: usize,
) -> Result<(), StoreError> {
    let (count, total_bytes): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(payload AS BLOB))), 0) \
         FROM archived_turns WHERE session_id = ?1",
        params![session_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut excess = count_to_usize(count, "archived turn count")?
        .saturating_sub(max_archived_turns_per_session);
    let mut total_bytes = count_to_usize(total_bytes, "archived byte size")?;
    if excess == 0 && total_bytes <= max_archived_bytes_per_session {
        return Ok(());
    }

    let candidates: Vec<(i64, usize)> = {
        let mut stmt = tx.prepare(
            "SELECT id, LENGTH(CAST(payload AS BLOB)) FROM archived_turns \
             WHERE session_id = ?1 AND id <> ?2 ORDER BY turn_index ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![session_id, keep_turn_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut candidates = Vec::new();
        for row in rows {
            let (id, size) = row?;
            candidates.push((id, count_to_usize(size, "archived payload size")?));
        }
        candidates
    };

    let mut delete_stmt = tx.prepare("DELETE FROM archived_turns WHERE id = ?1")?;
    for (id, size) in candidates {
        if excess == 0 && total_bytes <= max_archived_bytes_per_session {
            break;
        }
        delete_stmt.execute(params![id])?;
        excess = excess.saturating_sub(1);
        total_bytes = total_bytes.saturating_sub(size);
    }
    Ok(())
}

/// Evicts the oldest turn metrics of one session (by `turn_index`, then
/// insertion `id`) until both the entry and serialized-byte caps are met,
/// while always keeping the freshly appended row.
pub(crate) fn evict_excess_turn_metrics(
    tx: &Transaction<'_>,
    session_id: &str,
    keep_metric_id: i64,
    max_metrics_per_session: usize,
    max_metrics_bytes_per_session: usize,
) -> Result<(), StoreError> {
    let (count, total_bytes): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(payload AS BLOB))), 0) \
         FROM turn_metrics WHERE session_id = ?1",
        params![session_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut excess =
        count_to_usize(count, "turn metrics count")?.saturating_sub(max_metrics_per_session);
    let mut total_bytes = count_to_usize(total_bytes, "turn metrics byte size")?;
    if excess == 0 && total_bytes <= max_metrics_bytes_per_session {
        return Ok(());
    }

    let candidates: Vec<(i64, usize)> = {
        let mut stmt = tx.prepare(
            "SELECT id, LENGTH(CAST(payload AS BLOB)) FROM turn_metrics \
             WHERE session_id = ?1 AND id <> ?2 ORDER BY turn_index ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![session_id, keep_metric_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut candidates = Vec::new();
        for row in rows {
            let (id, size) = row?;
            candidates.push((id, count_to_usize(size, "turn metrics payload size")?));
        }
        candidates
    };

    let mut delete_stmt = tx.prepare("DELETE FROM turn_metrics WHERE id = ?1")?;
    for (id, size) in candidates {
        if excess == 0 && total_bytes <= max_metrics_bytes_per_session {
            break;
        }
        delete_stmt.execute(params![id])?;
        excess = excess.saturating_sub(1);
        total_bytes = total_bytes.saturating_sub(size);
    }
    Ok(())
}

/// Evicts the oldest scheduler runs (by insertion `id`) until both the entry
/// and serialized-byte caps are met, always keeping the fresh run.
pub(crate) fn evict_excess_scheduler_runs(
    tx: &Transaction<'_>,
    keep_run_id: i64,
    max_runs: usize,
    max_bytes: usize,
) -> Result<(), StoreError> {
    let (count, total_bytes): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(
            LENGTH(CAST(job_id AS BLOB)) + LENGTH(CAST(session_id AS BLOB))
            + LENGTH(CAST(outcome AS BLOB)) + LENGTH(CAST(COALESCE(error_code, '') AS BLOB))
        ), 0) FROM scheduler_runs",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut excess = count_to_usize(count, "scheduler run count")?.saturating_sub(max_runs);
    let mut total_bytes = count_to_usize(total_bytes, "scheduler run byte size")?;
    if excess == 0 && total_bytes <= max_bytes {
        return Ok(());
    }

    let candidates: Vec<(i64, usize)> = {
        let mut stmt = tx.prepare(
            "SELECT id, LENGTH(CAST(job_id AS BLOB)) + LENGTH(CAST(session_id AS BLOB))
                + LENGTH(CAST(outcome AS BLOB)) + LENGTH(CAST(COALESCE(error_code, '') AS BLOB))
             FROM scheduler_runs WHERE id <> ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![keep_run_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut candidates = Vec::new();
        for row in rows {
            let (id, size) = row?;
            candidates.push((id, count_to_usize(size, "scheduler run size")?));
        }
        candidates
    };

    let mut delete_stmt = tx.prepare("DELETE FROM scheduler_runs WHERE id = ?1")?;
    for (id, size) in candidates {
        if excess == 0 && total_bytes <= max_bytes {
            break;
        }
        delete_stmt.execute(params![id])?;
        excess = excess.saturating_sub(1);
        total_bytes = total_bytes.saturating_sub(size);
    }
    Ok(())
}
