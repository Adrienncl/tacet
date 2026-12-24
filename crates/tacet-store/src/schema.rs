//! Ordered transactional schema migrations and pragma setup for the SQLite store.

use rusqlite::{params, Connection, Transaction};

use crate::error::StoreError;

/// Current production schema version stored in `PRAGMA user_version`.
pub const SCHEMA_VERSION: i64 = 13;

const SCHEMA_V1: &str = r#"
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('system', 'user', 'assistant')),
    content TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(session_id, position)
);

CREATE TABLE archived_turns (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    turn_index INTEGER NOT NULL,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(session_id, turn_index)
);

CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

const SCHEMA_V2: &str = r#"
CREATE TABLE scheduler_jobs (
    job_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    next_run_at INTEGER NOT NULL,
    last_due_at INTEGER,
    last_run_at INTEGER,
    last_outcome TEXT,
    last_tokens INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);

CREATE TABLE scheduler_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    due_at INTEGER NOT NULL,
    ran_at INTEGER NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN ('success', 'failed')),
    tokens INTEGER NOT NULL DEFAULT 0,
    error_code TEXT
);

CREATE TABLE daily_session_usage (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    day TEXT NOT NULL,
    turns INTEGER NOT NULL,
    tokens INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (session_id, day)
);
"#;

const SCHEMA_V3: &str = r#"
CREATE TABLE turn_metrics (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    turn_index INTEGER NOT NULL,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(session_id, turn_index)
);
"#;

const SCHEMA_V4: &str = r#"
CREATE TABLE task_runs (
    task_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    status TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
"#;

pub(crate) enum MigrationStep {
    Sql(&'static str),
    #[cfg_attr(not(test), allow(dead_code))]
    Rust(fn(&Transaction<'_>) -> Result<(), StoreError>),
}

/// One ordered schema migration, identified by the version it produces.
pub(crate) struct Migration {
    target_version: i64,
    step: MigrationStep,
}

impl Migration {
    pub(crate) const fn sql(target_version: i64, sql: &'static str) -> Self {
        Self {
            target_version,
            step: MigrationStep::Sql(sql),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn rust(
        target_version: i64,
        step: fn(&Transaction<'_>) -> Result<(), StoreError>,
    ) -> Self {
        Self {
            target_version,
            step: MigrationStep::Rust(step),
        }
    }
}

const SCHEMA_V5: &str = r#"
CREATE TABLE audit_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    session_id TEXT,
    task_id TEXT,
    outcome TEXT NOT NULL,
    summary TEXT NOT NULL
);

CREATE INDEX idx_audit_events_recent ON audit_events(timestamp DESC, id DESC);

CREATE TABLE daily_task_usage (
    day TEXT PRIMARY KEY,
    runs INTEGER NOT NULL,
    tokens INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
"#;

const SCHEMA_V6: &str = r#"
CREATE TABLE long_term_memory (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    category TEXT NOT NULL CHECK (category IN ('fact', 'lesson', 'rule')),
    content TEXT NOT NULL,
    source TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX idx_long_term_memory_created ON long_term_memory(created_at DESC, id DESC);

CREATE TABLE mission_checkpoints (
    task_id TEXT PRIMARY KEY,
    stage TEXT NOT NULL,
    diff_summary TEXT NOT NULL,
    interrupted_turn INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
"#;

const SCHEMA_V8: &str = r#"
CREATE TABLE daily_agent_usage (
    agent TEXT NOT NULL,
    day TEXT NOT NULL,
    turns INTEGER NOT NULL DEFAULT 0,
    tasks INTEGER NOT NULL DEFAULT 0,
    tokens INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (agent, day)
);

CREATE INDEX idx_daily_agent_usage_day ON daily_agent_usage(day);
"#;

const SCHEMA_V9: &str = r#"
ALTER TABLE long_term_memory ADD COLUMN scope TEXT NOT NULL DEFAULT 'general';

CREATE INDEX idx_long_term_memory_scope ON long_term_memory(scope, created_at DESC, id DESC);

ALTER TABLE messages ADD COLUMN agent TEXT;

CREATE TABLE handoffs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    from_agent TEXT NOT NULL,
    to_agent TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX idx_handoffs_session ON handoffs(session_id, id DESC);
"#;

const SCHEMA_V10: &str = r#"
CREATE TABLE connector_bindings (
    id TEXT PRIMARY KEY,
    template TEXT NOT NULL,
    name TEXT NOT NULL,
    agent TEXT NOT NULL,
    network TEXT NOT NULL,
    config_json TEXT NOT NULL,
    credential_fields_json TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(agent, name)
);

CREATE INDEX idx_connector_bindings_agent ON connector_bindings(agent);
"#;

const SCHEMA_V11: &str = r#"
CREATE TABLE routines (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    steps TEXT NOT NULL,
    trigger_mode TEXT NOT NULL CHECK (trigger_mode IN ('manual', 'schedule', 'event')),
    trigger_config TEXT NOT NULL,
    agent TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE routine_runs (
    id TEXT PRIMARY KEY,
    routine_id TEXT NOT NULL REFERENCES routines(id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (
        status IN ('running', 'awaiting_approval', 'success', 'failed', 'denied')
    ),
    trigger TEXT NOT NULL CHECK (trigger IN ('manual', 'schedule', 'event')),
    current_step INTEGER NOT NULL DEFAULT 0,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_routine_runs_routine_created
    ON routine_runs(routine_id, created_at DESC, id DESC);
"#;

const SCHEMA_V12: &str = r#"
CREATE TABLE auth_sessions (
    id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);

CREATE INDEX idx_auth_sessions_expires_at
    ON auth_sessions(expires_at);
"#;

const SCHEMA_V13: &str = r#"
CREATE TABLE routine_schedules (
    routine_id TEXT PRIMARY KEY REFERENCES routines(id) ON DELETE CASCADE,
    expression TEXT NOT NULL,
    next_run_at INTEGER NOT NULL,
    last_due_at INTEGER,
    last_run_at INTEGER,
    updated_at INTEGER NOT NULL
);

CREATE INDEX idx_routine_schedules_next_run
    ON routine_schedules(next_run_at);
"#;

fn migrate_v7_audit_chain(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute_batch(
        "ALTER TABLE audit_events ADD COLUMN prev_hash TEXT NOT NULL DEFAULT '';
         ALTER TABLE audit_events ADD COLUMN entry_hash TEXT NOT NULL DEFAULT '';",
    )?;
    type LegacyAuditRow = (
        i64,
        i64,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        String,
    );
    let rows: Vec<LegacyAuditRow> = {
        let mut stmt = tx.prepare(
            "SELECT id, timestamp, actor, action, session_id, task_id, outcome, summary \
             FROM audit_events ORDER BY id ASC",
        )?;
        let mapped = stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
            ))
        })?;
        let mut collected = Vec::new();
        for row in mapped {
            collected.push(row?);
        }
        collected
    };
    let mut prev_hash = crate::AUDIT_GENESIS_HASH.to_string();
    let mut update =
        tx.prepare("UPDATE audit_events SET prev_hash = ?1, entry_hash = ?2 WHERE id = ?3")?;
    for (id, timestamp, actor, action, session_id, task_id, outcome, summary) in rows {
        let mut event = crate::AuditEvent {
            id,
            timestamp,
            actor,
            action,
            session_id,
            task_id,
            outcome,
            summary,
            prev_hash,
            entry_hash: String::new(),
        };
        event.entry_hash = crate::compute_audit_hash(&event);
        update.execute(params![event.prev_hash, event.entry_hash, event.id])?;
        prev_hash = event.entry_hash;
    }
    Ok(())
}

const MIGRATIONS: &[Migration] = &[
    Migration::sql(1, SCHEMA_V1),
    Migration::sql(2, SCHEMA_V2),
    Migration::sql(3, SCHEMA_V3),
    Migration::sql(4, SCHEMA_V4),
    Migration::sql(5, SCHEMA_V5),
    Migration::sql(6, SCHEMA_V6),
    Migration::rust(7, migrate_v7_audit_chain),
    Migration::sql(8, SCHEMA_V8),
    Migration::sql(9, SCHEMA_V9),
    Migration::sql(10, SCHEMA_V10),
    Migration::sql(11, SCHEMA_V11),
    Migration::sql(12, SCHEMA_V12),
    Migration::sql(13, SCHEMA_V13),
];

/// Enables foreign keys on this connection and applies pending production
/// migrations up to [`SCHEMA_VERSION`]. File-backed non-empty databases with a
/// lower schema version are backed up and verified before any migration runs.
pub(crate) fn configure_and_initialize(conn: &mut Connection) -> Result<(), StoreError> {
    configure_with_migrations(conn, MIGRATIONS, SCHEMA_VERSION)
}

/// Enables foreign keys and applies an explicit migration plan up to
/// `target_version`. Internal so tests can exercise multi-step plans without
/// shipping fake production migrations.
pub(crate) fn configure_with_migrations(
    conn: &mut Connection,
    migrations: &[Migration],
    target_version: i64,
) -> Result<(), StoreError> {
    // Foreign keys are connection-local in SQLite and must be enabled on every open.
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    run_migrations(conn, migrations, target_version)
}

/// Validates the schema version on an already read-only connection without
/// writing pragmas or running migrations.
pub(crate) fn configure_read_only(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < 0 {
        return Err(StoreError::InvalidSchemaVersion(version));
    }
    if version != SCHEMA_VERSION {
        return Err(StoreError::UnsupportedSchemaVersion(version));
    }
    Ok(())
}

fn run_migrations(
    conn: &mut Connection,
    migrations: &[Migration],
    target_version: i64,
) -> Result<(), StoreError> {
    validate_migration_plan(migrations, target_version)?;
    let mut current_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if current_version < 0 {
        return Err(StoreError::InvalidSchemaVersion(current_version));
    }
    if current_version > target_version {
        return Err(StoreError::UnsupportedSchemaVersion(current_version));
    }

    if current_version < target_version {
        let user_objects: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )?;
        if current_version > 0 || user_objects > 0 {
            if let Some(path) = database_file_path(conn)? {
                crate::backup::backup_before_migration(conn, &path, current_version)?;
            }
        }
    }

    for migration in migrations {
        if migration.target_version <= current_version {
            continue;
        }
        apply_migration(conn, migration)?;
        current_version = migration.target_version;
    }

    if current_version != target_version {
        return Err(StoreError::InvalidMigrationPlan(format!(
            "migrations ended at version {current_version}, expected {target_version}"
        )));
    }
    Ok(())
}

fn database_file_path(conn: &Connection) -> Result<Option<std::path::PathBuf>, StoreError> {
    let mut stmt = conn.prepare("PRAGMA database_list")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name != "main" {
            continue;
        }
        let file: String = row.get(2)?;
        if file.is_empty() || file == ":memory:" {
            return Ok(None);
        }
        return Ok(Some(std::path::PathBuf::from(file)));
    }
    Ok(None)
}

fn validate_migration_plan(
    migrations: &[Migration],
    target_version: i64,
) -> Result<(), StoreError> {
    if target_version < 1 {
        return Err(StoreError::InvalidMigrationPlan(format!(
            "target schema version must be at least 1, got {target_version}"
        )));
    }
    for (index, migration) in migrations.iter().enumerate() {
        let expected = i64::try_from(index + 1)
            .map_err(|_| StoreError::InvalidMigrationPlan("too many migrations".to_string()))?;
        if migration.target_version != expected {
            return Err(StoreError::InvalidMigrationPlan(format!(
                "expected migration target version {expected}, found {}",
                migration.target_version
            )));
        }
    }
    let last_version = migrations
        .last()
        .map_or(0, |migration| migration.target_version);
    if last_version != target_version {
        return Err(StoreError::InvalidMigrationPlan(format!(
            "migration list ends at version {last_version}, expected {target_version}"
        )));
    }
    Ok(())
}

fn apply_migration(conn: &mut Connection, migration: &Migration) -> Result<(), StoreError> {
    let target_version = migration.target_version;
    let tx = conn
        .transaction()
        .map_err(|err| migration_failed(target_version, StoreError::Sqlite(err)))?;

    let step_result = (|| -> Result<(), StoreError> {
        match migration.step {
            MigrationStep::Sql(sql) => tx.execute_batch(sql)?,
            MigrationStep::Rust(step) => step(&tx)?,
        }
        tx.pragma_update(None, "user_version", target_version)?;
        Ok(())
    })();

    if let Err(cause) = step_result {
        // Dropping `tx` without committing rolls back schema, data and version.
        return Err(migration_failed(target_version, cause));
    }
    tx.commit()
        .map_err(|err| migration_failed(target_version, StoreError::Sqlite(err)))
}

fn migration_failed(target_version: i64, cause: StoreError) -> StoreError {
    StoreError::MigrationFailed {
        target_version,
        cause: Box::new(cause),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_connection() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        configure_and_initialize(&mut conn).unwrap();
        conn
    }

    fn fresh_v1_connection() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        configure_with_migrations(&mut conn, &[Migration::sql(1, SCHEMA_V1)], 1).unwrap();
        conn
    }

    fn pragma_i64(conn: &Connection, pragma: &str) -> i64 {
        conn.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))
            .unwrap()
    }

    fn table_exists(conn: &Connection, name: &str) -> bool {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [name],
                |row| row.get(0),
            )
            .unwrap();
        count == 1
    }

    #[test]
    fn schema_v4_database_upgrades_to_v5_without_losing_data() {
        let mut conn = Connection::open_in_memory().unwrap();
        configure_with_migrations(
            &mut conn,
            &[
                Migration::sql(1, SCHEMA_V1),
                Migration::sql(2, SCHEMA_V2),
                Migration::sql(3, SCHEMA_V3),
                Migration::sql(4, SCHEMA_V4),
            ],
            4,
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES ('old', 1, 2);
             INSERT INTO task_runs (task_id, session_id, status, payload, created_at, updated_at)
             VALUES ('task-old', 'old', 'success', '{}', 1, 2);",
        )
        .unwrap();
        configure_and_initialize(&mut conn).unwrap();
        assert_eq!(pragma_i64(&conn, "user_version"), SCHEMA_VERSION);
        assert!(table_exists(&conn, "audit_events"));
        assert!(table_exists(&conn, "daily_task_usage"));
        assert!(table_exists(&conn, "daily_agent_usage"));
        assert!(table_exists(&conn, "routines"));
        assert!(table_exists(&conn, "routine_runs"));
        assert!(table_exists(&conn, "auth_sessions"));
        assert!(table_exists(&conn, "routine_schedules"));
        let sessions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE id = 'old'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let tasks: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM task_runs WHERE task_id = 'task-old'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((sessions, tasks), (1, 1));
    }

    #[test]
    fn production_migrations_are_contiguous_and_match_schema_version() {
        assert_eq!(SCHEMA_VERSION, 13);
        assert_eq!(MIGRATIONS.len(), 13);
        assert_eq!(MIGRATIONS[0].target_version, 1);
        assert_eq!(MIGRATIONS[1].target_version, 2);
        assert_eq!(MIGRATIONS[2].target_version, 3);
        assert_eq!(MIGRATIONS[3].target_version, 4);
        assert_eq!(MIGRATIONS[4].target_version, 5);
        assert_eq!(MIGRATIONS[5].target_version, 6);
        assert_eq!(MIGRATIONS[6].target_version, 7);
        assert_eq!(MIGRATIONS[7].target_version, 8);
        assert_eq!(MIGRATIONS[8].target_version, 9);
        assert_eq!(MIGRATIONS[9].target_version, 10);
        assert_eq!(MIGRATIONS[10].target_version, 11);
        assert_eq!(MIGRATIONS[11].target_version, 12);
        assert_eq!(MIGRATIONS[12].target_version, 13);
        validate_migration_plan(MIGRATIONS, SCHEMA_VERSION).unwrap();
        let conn = fresh_connection();
        assert!(table_exists(&conn, "audit_events"));
        assert!(table_exists(&conn, "daily_task_usage"));
        assert!(table_exists(&conn, "daily_agent_usage"));
        assert!(table_exists(&conn, "routines"));
        assert!(table_exists(&conn, "routine_runs"));
        assert!(table_exists(&conn, "routine_schedules"));
        assert!(table_exists(&conn, "auth_sessions"));
        assert!(table_exists(&conn, "connector_bindings"));
        assert!(table_exists(&conn, "handoffs"));
        let usage_index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_daily_agent_usage_day'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(usage_index, 1);
        let index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_audit_events_recent'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index, 1);
    }

    #[test]
    fn migration_v7_backfills_audit_hash_chain_without_losing_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        configure_with_migrations(
            &mut conn,
            &[
                Migration::sql(1, SCHEMA_V1),
                Migration::sql(2, SCHEMA_V2),
                Migration::sql(3, SCHEMA_V3),
                Migration::sql(4, SCHEMA_V4),
                Migration::sql(5, SCHEMA_V5),
                Migration::sql(6, SCHEMA_V6),
            ],
            6,
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO audit_events (timestamp, actor, action, session_id, task_id, outcome, summary)
             VALUES (10, 'api', 'turn_submit', 's1', NULL, 'success', 'first'),
                    (20, 'cli', 'task_launch', NULL, 'task-1', 'success', 'second');",
        )
        .unwrap();
        configure_and_initialize(&mut conn).unwrap();
        assert_eq!(pragma_i64(&conn, "user_version"), SCHEMA_VERSION);
        let rows: Vec<(i64, String, String, String, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT id, actor, summary, prev_hash, entry_hash \
                     FROM audit_events ORDER BY id ASC",
                )
                .unwrap();
            let mapped = stmt
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                })
                .unwrap();
            mapped.map(|row| row.unwrap()).collect()
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].2, "first");
        assert_eq!(rows[1].2, "second");
        assert_eq!(rows[0].3, crate::AUDIT_GENESIS_HASH);
        assert_eq!(rows[1].3, rows[0].4);
        assert_eq!(
            rows[0].4,
            crate::compute_audit_hash(&crate::AuditEvent {
                id: 1,
                timestamp: 10,
                actor: "api".to_string(),
                action: "turn_submit".to_string(),
                session_id: Some("s1".to_string()),
                task_id: None,
                outcome: "success".to_string(),
                summary: "first".to_string(),
                prev_hash: crate::AUDIT_GENESIS_HASH.to_string(),
                entry_hash: String::new(),
            })
        );
    }

    #[test]
    fn fresh_database_applies_migrations_to_current_version() {
        let conn = fresh_connection();
        assert_eq!(pragma_i64(&conn, "user_version"), SCHEMA_VERSION);
        assert_eq!(pragma_i64(&conn, "foreign_keys"), 1);
        for table in [
            "sessions",
            "messages",
            "archived_turns",
            "settings",
            "scheduler_jobs",
            "scheduler_runs",
            "daily_session_usage",
            "daily_agent_usage",
            "turn_metrics",
            "task_runs",
            "long_term_memory",
            "mission_checkpoints",
            "routines",
            "routine_runs",
            "routine_schedules",
            "handoffs",
            "connector_bindings",
        ] {
            assert!(table_exists(&conn, table), "missing table {table}");
        }
    }

    #[test]
    fn migration_v2_upgrades_existing_v1_database_without_losing_data() {
        let mut conn = fresh_v1_connection();
        conn.execute_batch(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES ('s1', 1, 1);
             INSERT INTO messages (session_id, position, role, content, created_at)
             VALUES ('s1', 0, 'system', 'sys', 1), ('s1', 1, 'user', 'hello', 1);
             INSERT INTO archived_turns (session_id, turn_index, payload, created_at)
             VALUES ('s1', 0, '{\"ok\":true}', 1);
             INSERT INTO settings (key, value) VALUES ('model', 'v1-model');",
        )
        .unwrap();
        let schema_version_before = pragma_i64(&conn, "schema_version");

        run_migrations(&mut conn, MIGRATIONS, SCHEMA_VERSION).unwrap();

        assert_eq!(pragma_i64(&conn, "user_version"), SCHEMA_VERSION);
        assert_eq!(pragma_i64(&conn, "foreign_keys"), 1);
        assert!(pragma_i64(&conn, "schema_version") > schema_version_before);
        for table in [
            "scheduler_jobs",
            "scheduler_runs",
            "daily_session_usage",
            "turn_metrics",
            "task_runs",
        ] {
            assert!(table_exists(&conn, table), "missing table {table}");
        }
        let messages: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE session_id = 's1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(messages, 2);
        let model: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'model'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(model, "v1-model");

        // Re-running the production plan on a current database is a no-op.
        let schema_version_current = pragma_i64(&conn, "schema_version");
        run_migrations(&mut conn, MIGRATIONS, SCHEMA_VERSION).unwrap();
        assert_eq!(pragma_i64(&conn, "user_version"), SCHEMA_VERSION);
        assert_eq!(pragma_i64(&conn, "schema_version"), schema_version_current);
    }

    #[test]
    fn migration_v3_upgrades_existing_v2_database_without_losing_data() {
        let mut conn = Connection::open_in_memory().unwrap();
        configure_with_migrations(
            &mut conn,
            &[Migration::sql(1, SCHEMA_V1), Migration::sql(2, SCHEMA_V2)],
            2,
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES ('s1', 1, 1);
             INSERT INTO messages (session_id, position, role, content, created_at)
             VALUES ('s1', 0, 'user', 'kept', 1);
             INSERT INTO archived_turns (session_id, turn_index, payload, created_at)
             VALUES ('s1', 0, '{\"ok\":true}', 1);
             INSERT INTO daily_session_usage (session_id, day, turns, tokens, updated_at)
             VALUES ('s1', '2026-01-01', 1, 12, 1);",
        )
        .unwrap();

        run_migrations(&mut conn, MIGRATIONS, SCHEMA_VERSION).unwrap();

        assert_eq!(pragma_i64(&conn, "user_version"), SCHEMA_VERSION);
        assert_eq!(pragma_i64(&conn, "foreign_keys"), 1);
        assert!(table_exists(&conn, "turn_metrics"));
        assert!(table_exists(&conn, "task_runs"));
        let content: String = conn
            .query_row(
                "SELECT content FROM messages WHERE session_id = 's1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(content, "kept");
        let turns: i64 = conn
            .query_row(
                "SELECT turns FROM daily_session_usage WHERE session_id = 's1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(turns, 1);
    }

    fn migrate_v3_step(tx: &Transaction<'_>) -> Result<(), StoreError> {
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        assert_eq!(
            version, 2,
            "the previous migration must have committed its version"
        );
        let foreign_keys: i64 = tx.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
        assert_eq!(foreign_keys, 1, "migrations must run with foreign keys on");
        tx.execute_batch(
            "ALTER TABLE migration_probe ADD COLUMN extra TEXT;
             INSERT INTO migration_probe (id, note, extra) VALUES (1, 'v3', 'ok');",
        )?;
        Ok(())
    }

    #[test]
    fn test_migration_list_upgrades_v1_through_v2_to_v3_in_order() {
        let mut conn = fresh_v1_connection();
        conn.execute_batch(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES ('s1', 1, 1);
             INSERT INTO messages (session_id, position, role, content, created_at)
             VALUES ('s1', 0, 'user', 'preserved', 1);
             INSERT INTO settings (key, value) VALUES ('model', 'v1-model');",
        )
        .unwrap();
        let migrations = [
            Migration::sql(1, SCHEMA_V1),
            Migration::sql(
                2,
                "CREATE TABLE migration_probe (
                    id INTEGER PRIMARY KEY,
                    note TEXT NOT NULL
                );",
            ),
            Migration::rust(3, migrate_v3_step),
        ];

        configure_with_migrations(&mut conn, &migrations, 3).unwrap();

        assert_eq!(pragma_i64(&conn, "user_version"), 3);
        assert_eq!(pragma_i64(&conn, "foreign_keys"), 1);
        let probe: String = conn
            .query_row(
                "SELECT note || ':' || extra FROM migration_probe WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(probe, "v3:ok");
        let content: String = conn
            .query_row(
                "SELECT content FROM messages WHERE session_id = 's1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(content, "preserved");
    }

    #[test]
    fn failing_migration_rolls_back_schema_data_and_version() {
        let mut conn = fresh_v1_connection();
        conn.execute_batch(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES ('s1', 1, 1);
             INSERT INTO settings (key, value) VALUES ('model', 'original');",
        )
        .unwrap();
        let schema_version_before = pragma_i64(&conn, "schema_version");
        let migrations = [
            Migration::sql(1, SCHEMA_V1),
            Migration::sql(
                2,
                "CREATE TABLE rollback_probe (id INTEGER PRIMARY KEY);
                 INSERT INTO rollback_probe (id) VALUES (1);
                 UPDATE settings SET value = 'mutated' WHERE key = 'model';
                 SELECT * FROM missing_table;",
            ),
        ];

        let err = run_migrations(&mut conn, &migrations, 2).unwrap_err();
        match err {
            StoreError::MigrationFailed {
                target_version,
                cause,
            } => {
                assert_eq!(target_version, 2);
                assert!(matches!(*cause, StoreError::Sqlite(_)));
            }
            other => panic!("expected MigrationFailed, got {other:?}"),
        }

        assert_eq!(pragma_i64(&conn, "user_version"), 1);
        assert_eq!(pragma_i64(&conn, "schema_version"), schema_version_before);
        assert_eq!(pragma_i64(&conn, "foreign_keys"), 1);
        assert!(!table_exists(&conn, "rollback_probe"));
        let model: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'model'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(model, "original");
        let sessions: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sessions, 1);
    }

    #[test]
    fn failing_later_migration_keeps_previously_committed_version_and_schema() {
        let mut conn = fresh_v1_connection();
        conn.execute_batch("INSERT INTO settings (key, value) VALUES ('model', 'original');")
            .unwrap();
        let migrations = [
            Migration::sql(1, SCHEMA_V1),
            Migration::sql(
                2,
                "CREATE TABLE v2_probe (id INTEGER PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO v2_probe (id, value) VALUES (1, 'kept');",
            ),
            Migration::sql(
                3,
                "CREATE TABLE v3_probe (id INTEGER PRIMARY KEY);
                 INSERT INTO v3_probe (id) VALUES (1);
                 UPDATE settings SET value = 'mutated' WHERE key = 'model';
                 SELECT * FROM missing_table;",
            ),
        ];

        let err = run_migrations(&mut conn, &migrations, 3).unwrap_err();
        match err {
            StoreError::MigrationFailed { target_version, .. } => assert_eq!(target_version, 3),
            other => panic!("expected MigrationFailed, got {other:?}"),
        }

        assert_eq!(pragma_i64(&conn, "user_version"), 2);
        assert!(table_exists(&conn, "v2_probe"));
        assert!(!table_exists(&conn, "v3_probe"));
        let value: String = conn
            .query_row("SELECT value FROM v2_probe WHERE id = 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(value, "kept");
        let model: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'model'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(model, "original");
    }

    #[test]
    fn migration_v8_adds_daily_agent_usage_without_losing_existing_data() {
        let mut conn = Connection::open_in_memory().unwrap();
        configure_with_migrations(
            &mut conn,
            &[
                Migration::sql(1, SCHEMA_V1),
                Migration::sql(2, SCHEMA_V2),
                Migration::sql(3, SCHEMA_V3),
                Migration::sql(4, SCHEMA_V4),
                Migration::sql(5, SCHEMA_V5),
                Migration::sql(6, SCHEMA_V6),
                Migration::rust(7, migrate_v7_audit_chain),
            ],
            7,
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES ('s1', 1, 2);
             INSERT INTO settings (key, value) VALUES ('model', 'kept');
             INSERT INTO daily_task_usage (day, runs, tokens, updated_at)
             VALUES ('2026-01-01', 3, 99, 1);",
        )
        .unwrap();
        configure_and_initialize(&mut conn).unwrap();
        assert_eq!(pragma_i64(&conn, "user_version"), SCHEMA_VERSION);
        assert!(table_exists(&conn, "daily_agent_usage"));
        assert!(table_exists(&conn, "connector_bindings"));
        assert!(table_exists(&conn, "handoffs"));
        let usage_index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_daily_agent_usage_day'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(usage_index, 1);
        let model: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'model'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(model, "kept");
        let runs: i64 = conn
            .query_row(
                "SELECT runs FROM daily_task_usage WHERE day = '2026-01-01'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(runs, 3);
    }

    #[test]
    fn migration_v11_adds_routines_without_losing_existing_data() {
        let mut conn = Connection::open_in_memory().unwrap();
        configure_with_migrations(
            &mut conn,
            &[
                Migration::sql(1, SCHEMA_V1),
                Migration::sql(2, SCHEMA_V2),
                Migration::sql(3, SCHEMA_V3),
                Migration::sql(4, SCHEMA_V4),
                Migration::sql(5, SCHEMA_V5),
                Migration::sql(6, SCHEMA_V6),
                Migration::rust(7, migrate_v7_audit_chain),
                Migration::sql(8, SCHEMA_V8),
            ],
            8,
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, created_at, updated_at) VALUES ('s1', 1, 2);
             INSERT INTO settings (key, value) VALUES ('model', 'kept');
             INSERT INTO long_term_memory (category, content, source, created_at)
             VALUES ('rule', 'kept memory', 'user', 1);",
        )
        .unwrap();
        configure_and_initialize(&mut conn).unwrap();
        assert_eq!(pragma_i64(&conn, "user_version"), SCHEMA_VERSION);
        assert!(table_exists(&conn, "routines"));
        assert!(table_exists(&conn, "routine_runs"));
        assert!(table_exists(&conn, "auth_sessions"));
        let routine_index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_routine_runs_routine_created'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(routine_index, 1);
        let model: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'model'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(model, "kept");
        let memory: String = conn
            .query_row("SELECT content FROM long_term_memory", [], |row| row.get(0))
            .unwrap();
        assert_eq!(memory, "kept memory");
    }
}
