//! Minimal `.env` loading with deterministic precedence.
//!
//! Lookup order (highest precedence first):
//! 1. Explicit process environment variables (never overwritten).
//! 2. `./.env` in the current working directory.
//! 3. `../../.env` (legacy repository fallback).
//! 4. User-home `.env` (`%USERPROFILE%\.env` on Windows, `$HOME/.env` on Unix).
//!
//! Every present candidate file is read in that order and the first definition
//! of each key wins. The parser accepts plain `KEY=VALUE` lines, ignores blank
//! lines and lines starting with `#`, and strips matching surrounding quotes.
//! It does not expand variables or accept `export KEY=VALUE`. Only key names
//! are returned to callers, never values.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Returns candidate `.env` paths in decreasing precedence order.
pub fn dotenv_candidates(cwd: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = vec![cwd.join(".env"), cwd.join("..").join("..").join(".env")];
    if let Some(home) = home {
        let home_env = home.join(".env");
        if !candidates.iter().any(|candidate| candidate == &home_env) {
            candidates.push(home_env);
        }
    }
    candidates
}

/// Resolves the user's home directory from the platform environment.
///
/// Windows uses `USERPROFILE` first and Unix uses `HOME` first, with the other
/// variable as a fallback for shells that normalize one of them.
pub fn user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    const KEYS: [&str; 2] = ["USERPROFILE", "HOME"];
    #[cfg(not(windows))]
    const KEYS: [&str; 2] = ["HOME", "USERPROFILE"];

    KEYS.iter()
        .filter_map(env::var_os)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .find(|path| path.is_dir())
}

/// Parses `KEY=VALUE` assignments from `.env` content.
pub fn parse_dotenv(content: &str) -> Vec<(String, String)> {
    let mut assignments = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            let value = value.trim().trim_matches('"').trim_matches('\'');
            assignments.push((key.to_string(), value.to_string()));
        }
    }
    assignments
}

/// Resolves assignments from candidate files without mutating the process
/// environment. Process-set keys are skipped; the first file defining a key
/// wins over later files.
pub fn resolve_dotenv<F, R>(
    candidates: &[PathBuf],
    mut is_process_env_set: F,
    mut read_file: R,
) -> Vec<(String, String)>
where
    F: FnMut(&str) -> bool,
    R: FnMut(&Path) -> Option<String>,
{
    let mut seen = HashSet::new();
    let mut resolved = Vec::new();
    for path in candidates {
        let Some(content) = read_file(path) else {
            continue;
        };
        for (key, value) in parse_dotenv(&content) {
            if is_process_env_set(&key) || !seen.insert(key.clone()) {
                continue;
            }
            resolved.push((key, value));
        }
    }
    resolved
}

/// Loads candidate `.env` files for `cwd` and `home` into the process
/// environment and returns the variable names that were set (never values).
pub fn load_dotenv(cwd: &Path, home: Option<&Path>) -> Vec<String> {
    let candidates = dotenv_candidates(cwd, home);
    let assignments = resolve_dotenv(
        &candidates,
        |key| env::var(key).is_ok(),
        |path| fs::read_to_string(path).ok(),
    );
    let mut loaded = Vec::with_capacity(assignments.len());
    for (key, value) in assignments {
        env::set_var(&key, value);
        loaded.push(key);
    }
    loaded
}

/// Loads `.env` files for the process working directory and platform home.
pub fn load_dotenv_from_env() -> Vec<String> {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = user_home_dir();
    load_dotenv(&cwd, home.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "tacet_daemon_dotenv_{label}_{}_{ts}_{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn resolved_map(
        candidates: &[PathBuf],
        process_env: &[(&str, &str)],
    ) -> BTreeMap<String, String> {
        resolve_dotenv(
            candidates,
            |key| process_env.iter().any(|(name, _)| *name == key),
            |path| fs::read_to_string(path).ok(),
        )
        .into_iter()
        .collect()
    }

    #[test]
    fn candidates_prefer_cwd_then_parent_then_user_home() {
        let tmp = TempDir::new("order");
        let home = tmp.path().join("home");
        let cwd = tmp.path().join("repo").join("crates").join("demo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cwd).unwrap();

        let candidates = dotenv_candidates(&cwd, Some(&home));
        assert_eq!(
            candidates,
            vec![
                cwd.join(".env"),
                cwd.join("..").join("..").join(".env"),
                home.join(".env"),
            ]
        );
    }

    #[test]
    fn precedence_is_process_then_cwd_then_parent_then_home_and_first_key_wins() {
        let tmp = TempDir::new("precedence");
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        let cwd = repo.join("crates").join("demo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cwd).unwrap();

        fs::write(
            cwd.join(".env"),
            "SHARED=cwd-model\nCWD_ONLY=cwd-only\nQUOTED=\"quoted-value\"\n",
        )
        .unwrap();
        fs::write(
            repo.join(".env"),
            "SHARED=parent-model\nCWD_ONLY=parent-should-not-win\nPARENT_ONLY=parent-only\n",
        )
        .unwrap();
        fs::write(
            home.join(".env"),
            "SHARED=home-model\nPARENT_ONLY=home-should-not-win\nHOME_ONLY=api\n",
        )
        .unwrap();

        let candidates = dotenv_candidates(&cwd, Some(&home));
        let resolved = resolved_map(&candidates, &[("SHARED", "process-value")]);

        assert_eq!(resolved.get("SHARED"), None);
        assert_eq!(
            resolved.get("CWD_ONLY").map(String::as_str),
            Some("cwd-only")
        );
        assert_eq!(
            resolved.get("QUOTED").map(String::as_str),
            Some("quoted-value")
        );
        assert_eq!(
            resolved.get("PARENT_ONLY").map(String::as_str),
            Some("parent-only")
        );
        assert_eq!(resolved.get("HOME_ONLY").map(String::as_str), Some("api"));
        assert_eq!(resolved.len(), 4);
    }

    #[test]
    fn home_dotenv_is_used_when_cwd_and_parent_files_are_absent() {
        let tmp = TempDir::new("home_fallback");
        let home = tmp.path().join("home");
        let cwd = tmp.path().join("workspace").join("nested").join("cwd");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cwd).unwrap();

        fs::write(
            home.join(".env"),
            "# user config\nTACET_DRIVER=api\nTACET_API_KEY='synthetic-value'\nTACET_MODEL=home-model\n",
        )
        .unwrap();

        let candidates = dotenv_candidates(&cwd, Some(&home));
        let resolved = resolved_map(&candidates, &[]);

        assert_eq!(
            resolved.get("TACET_DRIVER").map(String::as_str),
            Some("api")
        );
        assert_eq!(
            resolved.get("TACET_MODEL").map(String::as_str),
            Some("home-model")
        );
        assert_eq!(
            resolved.get("TACET_API_KEY").map(String::as_str),
            Some("synthetic-value")
        );
        assert_eq!(resolved.len(), 3);
    }

    #[test]
    fn candidates_deduplicate_home_dotenv_when_cwd_is_home() {
        let tmp = TempDir::new("dedupe");
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();

        let candidates = dotenv_candidates(&home, Some(&home));
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0], home.join(".env"));
        assert_eq!(candidates[1], home.join("..").join("..").join(".env"));
    }
}
