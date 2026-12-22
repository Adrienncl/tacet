//! Verified SQLite pre-migration backups and guided atomic restore.
//!
//! Backups are always written to a private temporary directory, checked with
//! `PRAGMA integrity_check`, given owner-only permissions on Unix and only then
//! hard-linked into place so an existing file is never overwritten. Retention
//! keeps the newest few files for each database and backup kind.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, OpenFlags};

use crate::error::StoreError;
use crate::schema::SCHEMA_VERSION;

/// Number of newest pre-migration backups kept for one database file.
pub const PRE_MIGRATION_BACKUP_RETENTION: usize = 5;
/// Number of newest pre-restore safety backups kept for one database file.
pub const PRE_RESTORE_BACKUP_RETENTION: usize = 5;

/// Result of validating a backup before restoring it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupInfo {
    /// Schema version stored in the backup's `PRAGMA user_version`.
    pub schema_version: i64,
}

/// Outcome of a successful atomic restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// Schema version of the restored database.
    pub schema_version: i64,
    /// Verified safety backup of the previous database, when one existed.
    pub safety_backup: Option<PathBuf>,
}

enum BackupKind {
    PreMigration { old_version: i64 },
    PreRestore,
}

impl BackupKind {
    fn prefix(&self) -> &'static str {
        match self {
            BackupKind::PreMigration { .. } => "pre-migration-v",
            BackupKind::PreRestore => "pre-restore-",
        }
    }

    fn suffix(&self, stamp: u128) -> String {
        match self {
            BackupKind::PreMigration { old_version } => {
                format!(".pre-migration-v{old_version}-{stamp}.bak")
            }
            BackupKind::PreRestore => format!(".pre-restore-{stamp}.bak"),
        }
    }
}

fn bounded_reason(raw: &str) -> String {
    raw.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(200)
        .collect()
}

fn backup_failed(reason: impl AsRef<str>) -> StoreError {
    StoreError::BackupFailed(bounded_reason(reason.as_ref()))
}

fn restore_failed(reason: impl AsRef<str>) -> StoreError {
    StoreError::RestoreFailed(bounded_reason(reason.as_ref()))
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn set_owner_only(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

fn create_private_file_new(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn unique_temp_dir(parent: &Path, label: &str) -> io::Result<PathBuf> {
    let stamp = now_millis();
    for attempt in 0..100u32 {
        let candidate = parent.join(format!(".{label}-{}-{stamp}-{attempt}", std::process::id()));
        match create_private_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique temporary directory",
    ))
}

fn open_read_only(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = conn.busy_timeout(Duration::from_millis(2000));
    Ok(conn)
}

fn integrity_ok(conn: &Connection) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare("PRAGMA integrity_check")?;
    let mut rows = stmt.query([])?;
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    let status: String = row.get(0)?;
    if status != "ok" {
        return Ok(false);
    }
    Ok(rows.next()?.is_none())
}

fn read_user_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
}

fn vacuum_into(conn: &Connection, destination: &Path) -> Result<(), String> {
    let raw_path = destination
        .to_str()
        .ok_or_else(|| "invalid backup destination path".to_string())?;
    conn.execute("VACUUM INTO ?1", [raw_path])
        .map_err(|err| format!("consistent copy failed: {err}"))?;
    set_owner_only(destination).map_err(|err| format!("set backup permissions: {err}"))
}

fn verify_copy(path: &Path, expected_version: Option<i64>) -> Result<i64, String> {
    let conn = open_read_only(path).map_err(|err| format!("open backup copy: {err}"))?;
    let ok = integrity_ok(&conn).map_err(|err| format!("check backup integrity: {err}"))?;
    if !ok {
        return Err("backup integrity check failed".to_string());
    }
    let version = read_user_version(&conn).map_err(|err| format!("read backup version: {err}"))?;
    if let Some(expected) = expected_version {
        if version != expected {
            return Err("backup schema version mismatch".to_string());
        }
    }
    Ok(version)
}

fn parse_backup_timestamp(name: &str, prefix: &str) -> Option<u128> {
    let rest = name.strip_prefix(prefix)?.strip_suffix(".bak")?;
    rest.rsplit('-').next()?.parse::<u128>().ok()
}

fn max_backup_timestamp(parent: &Path, prefix: &str) -> u128 {
    let mut newest = 0u128;
    let Ok(entries) = fs::read_dir(parent) else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if let Some(stamp) = parse_backup_timestamp(name, prefix) {
            newest = newest.max(stamp);
        }
    }
    newest
}

fn prune_backups(parent: &Path, prefix: &str, keep: usize) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let mut backups: Vec<(u128, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(stamp) = parse_backup_timestamp(name, prefix) else {
            continue;
        };
        if entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            backups.push((stamp, entry.path()));
        }
    }
    backups.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.as_os_str().cmp(right.1.as_os_str()))
    });
    let excess = backups.len().saturating_sub(keep);
    for (_, path) in backups.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
}

fn publish_backup(
    temp_db: &Path,
    db_path: &Path,
    kind: BackupKind,
    keep: usize,
) -> Result<PathBuf, String> {
    let parent = parent_dir(db_path);
    let file_name = db_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "database path has no file name".to_string())?;
    let retention_prefix = format!("{file_name}.{}", kind.prefix());
    let mut stamp = max_backup_timestamp(parent, &retention_prefix)
        .saturating_add(1)
        .max(now_millis());
    for _ in 0..1000 {
        let destination = append_suffix(db_path, &kind.suffix(stamp));
        match fs::hard_link(temp_db, &destination) {
            Ok(()) => {
                prune_backups(parent, &retention_prefix, keep);
                return Ok(destination);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                stamp = stamp.saturating_add(1);
            }
            Err(err) => return Err(format!("publish backup: {err}")),
        }
    }
    Err("publish backup: no free backup name".to_string())
}

fn create_temp_verified_copy(
    source: &Connection,
    db_path: &Path,
    expected_version: Option<i64>,
    label: &str,
) -> Result<(PathBuf, PathBuf), StoreError> {
    let parent = parent_dir(db_path);
    let temp_dir = unique_temp_dir(parent, label)
        .map_err(|err| backup_failed(format!("create backup directory: {err}")))?;
    let temp_db = temp_dir.join("backup.sqlite");
    let result = (|| -> Result<PathBuf, StoreError> {
        vacuum_into(source, &temp_db).map_err(backup_failed)?;
        verify_copy(&temp_db, expected_version).map_err(backup_failed)?;
        Ok(temp_db)
    })();
    match result {
        Ok(temp_db) => Ok((temp_dir, temp_db)),
        Err(err) => {
            let _ = fs::remove_dir_all(&temp_dir);
            Err(err)
        }
    }
}

pub(crate) fn backup_before_migration(
    conn: &Connection,
    db_path: &Path,
    old_version: i64,
) -> Result<PathBuf, StoreError> {
    let (temp_dir, temp_db) =
        create_temp_verified_copy(conn, db_path, Some(old_version), "tacet-pre-migration")?;
    let result = publish_backup(
        &temp_db,
        db_path,
        BackupKind::PreMigration { old_version },
        PRE_MIGRATION_BACKUP_RETENTION,
    )
    .map_err(backup_failed);
    let _ = fs::remove_dir_all(&temp_dir);
    result
}

/// Validates that `path` is a readable SQLite database with a supported schema
/// version and a passing `PRAGMA integrity_check`.
pub fn verify_backup(path: &Path) -> Result<BackupInfo, StoreError> {
    let metadata = fs::metadata(path).map_err(|_| restore_failed("backup file is not readable"))?;
    if !metadata.is_file() {
        return Err(restore_failed("backup path is not a regular file"));
    }
    let conn = open_read_only(path)
        .map_err(|err| restore_failed(format!("backup cannot be opened: {err}")))?;
    let ok = integrity_ok(&conn)
        .map_err(|err| restore_failed(format!("backup integrity check failed: {err}")))?;
    if !ok {
        return Err(restore_failed("backup integrity check failed"));
    }
    let version = read_user_version(&conn)
        .map_err(|err| restore_failed(format!("read backup schema version: {err}")))?;
    if version < 0 {
        return Err(StoreError::InvalidSchemaVersion(version));
    }
    if version == 0 || version > SCHEMA_VERSION {
        return Err(StoreError::UnsupportedSchemaVersion(version));
    }
    Ok(BackupInfo {
        schema_version: version,
    })
}

fn database_in_use(path: &Path) -> bool {
    for suffix in ["-journal", "-wal", "-shm"] {
        if append_suffix(path, suffix).exists() {
            return true;
        }
    }
    let Ok(conn) = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::from_millis(0));
    match conn.execute_batch("BEGIN IMMEDIATE;") {
        Ok(()) => {
            let _ = conn.execute_batch("ROLLBACK;");
            false
        }
        Err(err) => matches!(
            err.sqlite_error_code(),
            Some(ErrorCode::DatabaseBusy) | Some(ErrorCode::DatabaseLocked)
        ),
    }
}

fn backup_existing_database(path: &Path) -> Result<PathBuf, StoreError> {
    let conn = open_read_only(path)
        .map_err(|err| restore_failed(format!("current database cannot be opened: {err}")))?;
    let ok = integrity_ok(&conn)
        .map_err(|err| restore_failed(format!("current database integrity check failed: {err}")))?;
    if !ok {
        return Err(restore_failed("current database integrity check failed"));
    }
    let parent = parent_dir(path);
    let temp_dir = unique_temp_dir(parent, "tacet-pre-restore")
        .map_err(|err| restore_failed(format!("create safety backup directory: {err}")))?;
    let temp_db = temp_dir.join("backup.sqlite");
    let result = (|| -> Result<PathBuf, StoreError> {
        vacuum_into(&conn, &temp_db).map_err(|reason| restore_failed(&reason))?;
        verify_copy(&temp_db, None).map_err(|reason| restore_failed(&reason))?;
        publish_backup(
            &temp_db,
            path,
            BackupKind::PreRestore,
            PRE_RESTORE_BACKUP_RETENTION,
        )
        .map_err(|reason| restore_failed(&reason))
    })();
    let _ = fs::remove_dir_all(&temp_dir);
    result
}

fn same_file(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// Restores a validated backup into `database` atomically.
///
/// The target must not be held by an active SQLite transaction or journal. An
/// existing non-empty current database is first saved as an owner-only,
/// verified sibling `<database>.pre-restore-<timestamp>.bak`.
pub fn restore_backup(backup: &Path, database: &Path) -> Result<RestoreReport, StoreError> {
    let info = verify_backup(backup)?;
    if same_file(backup, database) {
        return Err(restore_failed(
            "backup and target database must be different files",
        ));
    }
    if database.exists() {
        if !database.is_file() {
            return Err(restore_failed("target database path is not a regular file"));
        }
        if database_in_use(database) {
            return Err(restore_failed(
                "target database is in use; stop the daemon before restoring",
            ));
        }
    }
    let safety_backup = if database.exists() {
        let metadata = fs::metadata(database)
            .map_err(|err| restore_failed(format!("inspect target database: {err}")))?;
        if metadata.len() > 0 {
            Some(backup_existing_database(database)?)
        } else {
            None
        }
    } else {
        None
    };

    let parent = parent_dir(database);
    fs::create_dir_all(parent)
        .map_err(|err| restore_failed(format!("create database directory: {err}")))?;
    let file_name = database
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| restore_failed("target database path has no file name"))?;
    let mut temp_path = None;
    let mut temp_file = None;
    for attempt in 0..100u32 {
        let candidate = parent.join(format!(
            ".{file_name}.restore-{}-{}-{attempt}.tmp",
            std::process::id(),
            now_millis()
        ));
        match create_private_file_new(&candidate) {
            Ok(file) => {
                temp_path = Some(candidate);
                temp_file = Some(file);
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(restore_failed(format!(
                    "create temporary restore file: {err}"
                )))
            }
        }
    }
    let temp_path =
        temp_path.ok_or_else(|| restore_failed("could not allocate temporary restore file"))?;
    let mut temp_file =
        temp_file.ok_or_else(|| restore_failed("could not allocate temporary restore file"))?;

    let copy_result = (|| -> Result<(), StoreError> {
        let mut source =
            File::open(backup).map_err(|_| restore_failed("backup file is not readable"))?;
        io::copy(&mut source, &mut temp_file)
            .map_err(|err| restore_failed(format!("copy backup: {err}")))?;
        temp_file
            .sync_all()
            .map_err(|err| restore_failed(format!("sync restored database: {err}")))?;
        Ok(())
    })();
    drop(temp_file);
    if let Err(err) = copy_result {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }

    let verify_result = (|| -> Result<(), StoreError> {
        set_owner_only(&temp_path)
            .map_err(|err| restore_failed(format!("set restored database permissions: {err}")))?;
        let copied = verify_backup(&temp_path)?;
        if copied.schema_version != info.schema_version {
            return Err(restore_failed("backup changed while restoring"));
        }
        Ok(())
    })();
    if let Err(err) = verify_result {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&temp_path, database) {
        let _ = fs::remove_file(&temp_path);
        return Err(restore_failed(format!(
            "replace database atomically: {err}"
        )));
    }
    #[cfg(unix)]
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    for suffix in ["-journal", "-wal", "-shm"] {
        let sidecar = append_suffix(database, suffix);
        match fs::remove_file(&sidecar) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(restore_failed(format!(
                    "remove stale SQLite sidecar: {err}"
                )))
            }
        }
    }
    Ok(RestoreReport {
        schema_version: info.schema_version,
        safety_backup,
    })
}
