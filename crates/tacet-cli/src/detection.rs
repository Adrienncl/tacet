//! Detection of already-authenticated subscription CLIs for `tacet init`.
//!
//! Each CLI is located on `PATH`, then probed with its non-interactive auth
//! status command. Output is discarded and stdin is closed: only the exit code
//! is used, so credentials, config paths and prompts never leak into reports.
//! The probe never reads SSH or GitHub credential files.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CliStatus {
    Authenticated,
    Unauthenticated,
    Missing,
}

impl CliStatus {
    fn rank(self) -> u8 {
        match self {
            CliStatus::Authenticated => 0,
            CliStatus::Unauthenticated => 1,
            CliStatus::Missing => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CliDetection {
    pub binary: &'static str,
    pub label: &'static str,
    pub status: CliStatus,
}

impl CliDetection {
    pub(crate) fn is_authenticated(&self) -> bool {
        self.status == CliStatus::Authenticated
    }
}

struct CliSpec {
    binary: &'static str,
    label: &'static str,
    auth_args: &'static [&'static str],
}

const CLI_SPECS: [CliSpec; 4] = [
    CliSpec {
        binary: "claude",
        label: "Claude Max",
        auth_args: &["auth", "status"],
    },
    CliSpec {
        binary: "codex",
        label: "ChatGPT (Codex)",
        auth_args: &["login", "status"],
    },
    CliSpec {
        binary: "agy",
        label: "Gemini (agy)",
        auth_args: &["usage"],
    },
    CliSpec {
        binary: "opencode",
        label: "opencode Go",
        auth_args: &["auth", "list"],
    },
];

/// Detects subscription CLIs using the process `PATH`.
pub(crate) fn detect_subscription_clis() -> Vec<CliDetection> {
    let path = env::var_os("PATH");
    detect_subscription_clis_in(path.as_deref())
}

/// Detects subscription CLIs against an explicit `PATH` value, ordered with
/// authenticated CLIs first, then installed-but-unauthenticated, then missing.
pub(crate) fn detect_subscription_clis_in(path: Option<&OsStr>) -> Vec<CliDetection> {
    let mut detections: Vec<(usize, CliDetection)> = CLI_SPECS
        .iter()
        .enumerate()
        .map(|(index, spec)| {
            let status = match find_executable(spec.binary, path) {
                Some(binary) if probe_auth(&binary, spec.auth_args) => CliStatus::Authenticated,
                Some(_) => CliStatus::Unauthenticated,
                None => CliStatus::Missing,
            };
            (
                index,
                CliDetection {
                    binary: spec.binary,
                    label: spec.label,
                    status,
                },
            )
        })
        .collect();
    detections.sort_by_key(|(index, detection)| (detection.status.rank(), *index));
    detections
        .into_iter()
        .map(|(_, detection)| detection)
        .collect()
}

fn find_executable(binary: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let path = path?;
    env::split_paths(path)
        .map(|dir| dir.join(binary))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn probe_auth(binary: &Path, args: &[&str]) -> bool {
    Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .env_remove("TACET_API_KEY")
        .env_remove("TACET_DAEMON_API_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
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
            let path = env::temp_dir().join(format!(
                "tacet_cli_detect_{label}_{}_{ts}_{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fake_bin(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn statuses(detections: &[CliDetection]) -> Vec<(&'static str, CliStatus)> {
        detections
            .iter()
            .map(|detection| (detection.binary, detection.status))
            .collect()
    }

    #[test]
    fn detects_fake_binaries_and_orders_authenticated_first() {
        let tmp = TempDir::new("order");
        fake_bin(&tmp.0, "claude", "exit 1");
        fake_bin(&tmp.0, "codex", "exit 0");
        fake_bin(&tmp.0, "opencode", "exit 0");
        // `agy` is intentionally absent from the temporary PATH.
        let path = env::join_paths([&tmp.0]).unwrap();
        let detections = detect_subscription_clis_in(Some(path.as_os_str()));
        assert_eq!(
            statuses(&detections),
            vec![
                ("codex", CliStatus::Authenticated),
                ("opencode", CliStatus::Authenticated),
                ("claude", CliStatus::Unauthenticated),
                ("agy", CliStatus::Missing),
            ]
        );
        assert!(detections[0].is_authenticated());
        assert_eq!(detections[0].label, "ChatGPT (Codex)");
        assert!(!detections[2].is_authenticated());
    }

    #[test]
    fn missing_path_or_empty_path_reports_every_cli_as_missing() {
        let tmp = TempDir::new("empty");
        let path = env::join_paths([&tmp.0]).unwrap();
        let detections = detect_subscription_clis_in(Some(path.as_os_str()));
        assert_eq!(detections.len(), 4);
        assert!(detections
            .iter()
            .all(|detection| detection.status == CliStatus::Missing));
        assert!(detect_subscription_clis_in(None)
            .iter()
            .all(|detection| detection.status == CliStatus::Missing));
    }

    #[test]
    fn auth_probe_discards_output_and_failure_is_unauthenticated() {
        let tmp = TempDir::new("probe");
        fake_bin(
            &tmp.0,
            "claude",
            "printf 'synthetic-secret-output\\n'\nexit 0",
        );
        fake_bin(&tmp.0, "codex", "printf 'noise\\n' >&2\nexit 7");
        let path = env::join_paths([&tmp.0]).unwrap();
        let detections = detect_subscription_clis_in(Some(path.as_os_str()));
        let by_binary = |name: &str| {
            detections
                .iter()
                .find(|detection| detection.binary == name)
                .unwrap()
        };
        assert_eq!(by_binary("claude").status, CliStatus::Authenticated);
        assert_eq!(by_binary("codex").status, CliStatus::Unauthenticated);
        // Detection exposes only labels and statuses, never command output.
        let debug = format!("{detections:?}");
        assert!(!debug.contains("synthetic-secret-output"));
        assert!(!debug.contains("noise"));
    }
}
