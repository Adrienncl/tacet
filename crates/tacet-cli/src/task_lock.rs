//! Exclusive per-branch lock for `tacet task` runs.
//!
//! Locks live under `.tacet/locks/` with a stable SHA-256 branch key so branch
//! names (which may contain slashes or sensitive words) never become paths.
//! The OS file lock is authoritative and released automatically when the
//! process exits; the recorded PID is informational so conflict errors can
//! name the holder (stale metadata never blocks a free OS lock).

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const LOCKS_DIR: &str = ".tacet/locks";

/// RAII guard for a task branch lock. Releasing happens on drop, including
/// error returns and panics.
#[derive(Debug)]
pub(crate) struct TaskLock {
    file: File,
}

/// Returns the sanitized, hashed filename key for a branch.
pub(crate) fn branch_lock_key(branch: &str) -> String {
    let digest = Sha256::digest(branch.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub(crate) fn lock_path_for_branch(root: &Path, branch: &str) -> PathBuf {
    root.join(LOCKS_DIR)
        .join(format!("{}.lock", branch_lock_key(branch)))
}

fn parse_lock_pid(content: &str) -> Option<u32> {
    content
        .lines()
        .find_map(|line| {
            let value = line.trim().strip_prefix("pid=")?;
            value.trim().parse::<u32>().ok()
        })
        .or_else(|| content.trim().parse::<u32>().ok())
}

fn lock_conflict_error(branch: &str, holder: Option<u32>) -> String {
    let holder = holder
        .map(|pid| format!("pid {pid}"))
        .unwrap_or_else(|| "unknown pid".to_string());
    format!(
        "branch '{branch}' is already locked by another live tacet task ({holder}); refusing concurrent task run on the same branch"
    )
}

impl TaskLock {
    pub(crate) fn acquire(root: &Path, branch: &str) -> Result<Self, String> {
        let key = branch_lock_key(branch);
        let dir = root.join(LOCKS_DIR);
        fs::create_dir_all(&dir)
            .map_err(|err| format!("cannot create task lock directory: {err}"))?;
        let path = lock_path_for_branch(root, branch);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|err| format!("cannot open branch lock file: {err}"))?;

        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                let mut content = String::new();
                let _ = file.read_to_string(&mut content);
                return Err(lock_conflict_error(branch, parse_lock_pid(&content)));
            }
            Err(fs::TryLockError::Error(err)) => {
                return Err(format!("cannot lock branch '{branch}': {err}"));
            }
        }

        // Fresh lock or stale lock left by a killed process: the OS lock is
        // free, so overwrite any old metadata.
        file.set_len(0)
            .map_err(|err| format!("cannot reset branch lock file: {err}"))?;
        file.seek(SeekFrom::Start(0))
            .map_err(|err| format!("cannot seek branch lock file: {err}"))?;
        write!(file, "pid={}\nkey={key}\n", std::process::id())
            .map_err(|err| format!("cannot write branch lock file: {err}"))?;
        file.flush()
            .map_err(|err| format!("cannot flush branch lock file: {err}"))?;

        Ok(Self { file })
    }
}

impl Drop for TaskLock {
    fn drop(&mut self) {
        // Cleared metadata marks the lock as free. Explicitly release the OS
        // lock before the descriptor closes so a concurrently forked child
        // that briefly inherited a duplicate descriptor cannot keep the
        // branch locked after this guard is dropped. The file itself is kept
        // so concurrent openers never race on unlink/recreate of the same
        // path.
        let _ = self.file.set_len(0);
        let _ = self.file.seek(SeekFrom::Start(0));
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static LOCK_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_root(label: &str) -> PathBuf {
        let seq = LOCK_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "tacet_task_lock_unit_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn branch_key_is_hashed_and_sanitized() {
        let key = branch_lock_key("feat/private-branch-name");
        assert_eq!(key.len(), 64);
        assert!(key.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!key.contains('/'));
        assert!(!key.contains("private"));
        assert_ne!(key, branch_lock_key("feat/other-branch"));
        let path = lock_path_for_branch(Path::new("repo"), "feat/private-branch-name");
        assert_eq!(
            path,
            Path::new("repo")
                .join(".tacet/locks")
                .join(format!("{key}.lock"))
        );
    }

    #[test]
    fn second_lock_on_same_live_branch_is_refused_but_other_branch_succeeds() {
        let root = temp_root("conflict");
        let _first = TaskLock::acquire(&root, "feat/task-a").unwrap();
        let err = TaskLock::acquire(&root, "feat/task-a")
            .expect_err("live lock must refuse a concurrent acquisition");
        assert!(err.contains("already locked"), "error: {err}");
        assert!(err.contains("feat/task-a"), "error: {err}");
        let _other = TaskLock::acquire(&root, "feat/task-b").unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_lock_from_dead_process_is_recovered() {
        let root = temp_root("stale");
        let path = lock_path_for_branch(&root, "feat/stale");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "pid=4294967295\n").unwrap();

        let lock = TaskLock::acquire(&root, "feat/stale").unwrap();
        let content = fs::read_to_string(&path).unwrap();
        assert!(
            content.contains(&format!("pid={}", std::process::id())),
            "stale lock must be overwritten with the live owner: {content}"
        );
        drop(lock);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn malformed_lock_file_is_recovered() {
        let root = temp_root("malformed");
        let path = lock_path_for_branch(&root, "feat/malformed");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "not a pid\n").unwrap();
        let _lock = TaskLock::acquire(&root, "feat/malformed").unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lock_is_released_after_error_and_panic() {
        let root = temp_root("release");
        let failed = (|| -> Result<(), String> {
            let _lock = TaskLock::acquire(&root, "feat/failure")?;
            Err("simulated failure".to_string())
        })();
        assert!(failed.is_err());
        let _reacquired = TaskLock::acquire(&root, "feat/failure").unwrap();

        let panicked = std::panic::catch_unwind(|| {
            let _lock = TaskLock::acquire(&root, "feat/panic").unwrap();
            panic!("simulated panic while holding the task lock");
        });
        assert!(panicked.is_err());
        let _after_panic = TaskLock::acquire(&root, "feat/panic").unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn drop_releases_lock_even_when_a_duplicate_descriptor_survives() {
        let root = temp_root("dup");
        let lock = TaskLock::acquire(&root, "feat/dup").unwrap();
        // Mimic a forked child that briefly inherits the lock descriptor
        // before exec closes it.
        let inherited = lock.file.try_clone().unwrap();
        drop(lock);

        let _reacquired = TaskLock::acquire(&root, "feat/dup").unwrap();
        drop(inherited);
        let _ = fs::remove_dir_all(&root);
    }
}
