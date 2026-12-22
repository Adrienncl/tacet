use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use tacet_store::{
    restore_backup, verify_backup, MessageRole, Store, StoreError, PRE_MIGRATION_BACKUP_RETENTION,
    SCHEMA_VERSION,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

const V1_SCHEMA: &str = r#"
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

fn temp_dir(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tacet_store_backup_{label}_{}_{ts}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn create_v1_database(path: &Path, marker: &str) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(V1_SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO sessions (id, created_at, updated_at) VALUES ('legacy', 1, 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO messages (session_id, position, role, content, created_at) \
         VALUES ('legacy', 0, 'user', ?1, 1)",
        params![marker],
    )
    .unwrap();
    conn.execute_batch("PRAGMA user_version = 1;").unwrap();
}

fn backup_files(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (name.starts_with(prefix) && name.ends_with(".bak")).then(|| entry.path())
        })
        .collect();
    files.sort();
    files
}

fn contains_marker(path: &Path, marker: &str) -> bool {
    let conn = Connection::open(path).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE content = ?1",
            params![marker],
            |row| row.get(0),
        )
        .unwrap();
    count > 0
}

fn user_version(path: &Path) -> i64 {
    let conn = Connection::open(path).unwrap();
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap()
}

fn table_exists(path: &Path, table: &str) -> bool {
    let conn = Connection::open(path).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![table],
            |row| row.get(0),
        )
        .unwrap();
    count == 1
}

#[test]
fn old_version_fixture_creates_verified_pre_migration_backup_then_migrates() {
    let dir = temp_dir("old-fixture");
    let db = dir.join("store.sqlite");
    create_v1_database(&db, "pre-migration-marker");

    let store = Store::open(&db).unwrap();
    drop(store);

    let backups = backup_files(&dir, "store.sqlite.pre-migration-v1-");
    assert_eq!(backups.len(), 1, "expected one pre-migration backup");
    assert_eq!(user_version(&backups[0]), 1);
    assert!(contains_marker(&backups[0], "pre-migration-marker"));
    assert!(!table_exists(&backups[0], "task_runs"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&backups[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "backup must be owner-only");
    }

    assert_eq!(user_version(&db), SCHEMA_VERSION);
    assert!(contains_marker(&db, "pre-migration-marker"));
    assert!(table_exists(&db, "task_runs"));
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn pre_migration_backup_failure_aborts_before_migrating() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("fail-abort");
    let db = dir.join("store.sqlite");
    create_v1_database(&db, "original-content");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();

    let err = Store::open(&db).unwrap_err();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(err, StoreError::BackupFailed(_)), "got {err:?}");
    assert_eq!(user_version(&db), 1);
    assert!(contains_marker(&db, "original-content"));
    assert!(!table_exists(&db, "task_runs"));
    assert!(backup_files(&dir, "store.sqlite.pre-migration-v1-").is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pre_migration_backup_retention_keeps_newest_files() {
    let dir = temp_dir("retention");
    let db = dir.join("store.sqlite");
    let total = PRE_MIGRATION_BACKUP_RETENTION + 3;
    for index in 0..total {
        let _ = fs::remove_file(&db);
        create_v1_database(&db, &format!("marker-{index}"));
        drop(Store::open(&db).unwrap());
    }
    let backups = backup_files(&dir, "store.sqlite.pre-migration-v1-");
    assert_eq!(backups.len(), PRE_MIGRATION_BACKUP_RETENTION);
    let markers: Vec<String> = backups
        .iter()
        .map(|path| {
            let conn = Connection::open(path).unwrap();
            conn.query_row("SELECT content FROM messages", [], |row| row.get(0))
                .unwrap()
        })
        .collect();
    let newest = format!("marker-{}", total - 1);
    assert!(markers.contains(&newest));
    assert!(!markers.contains(&"marker-0".to_string()));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn current_version_and_in_memory_opens_create_no_backup() {
    let dir = temp_dir("no-backup");
    let db = dir.join("store.sqlite");
    {
        let mut store = Store::open(&db).unwrap();
        store.create_session("fresh").unwrap();
    }
    drop(Store::open(&db).unwrap());
    Store::open_in_memory().unwrap();
    assert!(backup_files(&dir, "store.sqlite.pre-migration-").is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_roundtrip_replaces_target_and_saves_safety_backup() {
    let dir = temp_dir("restore-roundtrip");
    let source = dir.join("source.sqlite");
    let backup = dir.join("backup.sqlite");
    let target = dir.join("target.sqlite");
    {
        let mut store = Store::open(&source).unwrap();
        store.create_session("source-session").unwrap();
        store
            .append_message("source-session", MessageRole::User, "source-marker")
            .unwrap();
    }
    {
        let conn = Connection::open(&source).unwrap();
        conn.execute("VACUUM INTO ?1", params![backup.to_str().unwrap()])
            .unwrap();
    }
    {
        let mut store = Store::open(&target).unwrap();
        store.create_session("target-session").unwrap();
        store
            .append_message("target-session", MessageRole::User, "target-marker")
            .unwrap();
    }

    let info = verify_backup(&backup).unwrap();
    assert_eq!(info.schema_version, SCHEMA_VERSION);
    let report = restore_backup(&backup, &target).unwrap();
    assert_eq!(report.schema_version, SCHEMA_VERSION);
    let safety = report
        .safety_backup
        .expect("existing target must get a safety backup");
    assert!(safety.exists());
    assert!(contains_marker(&safety, "target-marker"));
    assert!(!contains_marker(&safety, "source-marker"));
    assert!(contains_marker(&target, "source-marker"));
    assert!(!contains_marker(&target, "target-marker"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&target, &safety] {
            let mode = fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
    assert_eq!(
        backup_files(&dir, "target.sqlite.pre-restore-").len(),
        1,
        "existing target must leave exactly one safety backup"
    );
    assert!(contains_marker(&safety, "target-marker"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_to_missing_target_has_no_safety_backup() {
    let dir = temp_dir("restore-new");
    let source = dir.join("source.sqlite");
    let backup = dir.join("backup.sqlite");
    let target = dir.join("nested").join("target.sqlite");
    {
        let mut store = Store::open(&source).unwrap();
        store.create_session("source-session").unwrap();
        store
            .append_message("source-session", MessageRole::User, "new-marker")
            .unwrap();
    }
    let conn = Connection::open(&source).unwrap();
    conn.execute("VACUUM INTO ?1", params![backup.to_str().unwrap()])
        .unwrap();
    drop(conn);

    let report = restore_backup(&backup, &target).unwrap();
    assert!(report.safety_backup.is_none());
    assert!(contains_marker(&target, "new-marker"));
    assert!(backup_files(&dir.join("nested"), "target.sqlite.pre-restore-").is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_accepts_older_supported_backup_including_subsequent_migration() {
    let dir = temp_dir("restore-old");
    let backup = dir.join("legacy-v1.sqlite");
    let target = dir.join("target.sqlite");
    create_v1_database(&backup, "legacy-restored-marker");

    let report = restore_backup(&backup, &target).unwrap();
    assert_eq!(report.schema_version, 1);
    assert!(report.safety_backup.is_none());
    assert_eq!(user_version(&target), 1);
    assert!(contains_marker(&target, "legacy-restored-marker"));

    drop(Store::open(&target).unwrap());
    assert_eq!(user_version(&target), SCHEMA_VERSION);
    assert_eq!(
        backup_files(&dir, "target.sqlite.pre-migration-v1-").len(),
        1
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_rejects_corrupt_and_newer_backups_without_touching_target() {
    let dir = temp_dir("restore-reject");
    let target = dir.join("target.sqlite");
    {
        let mut store = Store::open(&target).unwrap();
        store.create_session("target-session").unwrap();
        store
            .append_message("target-session", MessageRole::User, "target-keep")
            .unwrap();
    }

    let corrupt = dir.join("corrupt.sqlite");
    fs::write(&corrupt, b"not a sqlite database at all").unwrap();
    assert!(verify_backup(&corrupt).is_err());
    assert!(restore_backup(&corrupt, &target).is_err());
    assert!(contains_marker(&target, "target-keep"));

    let newer_source = dir.join("newer-source.sqlite");
    let newer = dir.join("newer.sqlite");
    drop(Store::open(&newer_source).unwrap());
    {
        let conn = Connection::open(&newer_source).unwrap();
        conn.execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
            .unwrap();
    }
    fs::copy(&newer_source, &newer).unwrap();
    match verify_backup(&newer) {
        Err(StoreError::UnsupportedSchemaVersion(version)) => {
            assert_eq!(version, SCHEMA_VERSION + 1)
        }
        other => panic!("expected UnsupportedSchemaVersion, got {other:?}"),
    }
    assert!(restore_backup(&newer, &target).is_err());
    assert!(contains_marker(&target, "target-keep"));
    assert!(backup_files(&dir, "target.sqlite.pre-restore-").is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_refuses_target_database_in_use() {
    let dir = temp_dir("restore-in-use");
    let source = dir.join("source.sqlite");
    let backup = dir.join("backup.sqlite");
    let target = dir.join("target.sqlite");
    {
        let mut store = Store::open(&source).unwrap();
        store.create_session("source-session").unwrap();
        store
            .append_message("source-session", MessageRole::User, "source-in-use")
            .unwrap();
    }
    {
        let conn = Connection::open(&source).unwrap();
        conn.execute("VACUUM INTO ?1", params![backup.to_str().unwrap()])
            .unwrap();
    }
    {
        let mut store = Store::open(&target).unwrap();
        store.create_session("target-session").unwrap();
        store
            .append_message("target-session", MessageRole::User, "target-keep")
            .unwrap();
    }
    let holder = Connection::open(&target).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let err = restore_backup(&backup, &target).unwrap_err();
    assert!(
        matches!(&err, StoreError::RestoreFailed(reason) if reason.contains("in use")),
        "got {err:?}"
    );
    let _ = holder.execute_batch("ROLLBACK;");
    drop(holder);
    assert!(contains_marker(&target, "target-keep"));
    assert!(backup_files(&dir, "target.sqlite.pre-restore-").is_empty());
    let _ = fs::remove_dir_all(&dir);
}
