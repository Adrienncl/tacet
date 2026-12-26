//! Best-effort per-driver model discovery with a curated fallback catalog.
//!
//! Settings and agent forms need a usable model list even when a CLI does not
//! expose a model-listing command (or when that command fails or times out).
//! Detection is therefore strictly additive: a detected list replaces the
//! fallback catalog, while any failure silently keeps the fallback list.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;

use crate::process::{configure_process_group, hide_console_window, terminate_child};
use crate::sandbox::{build_driver_bwrap_command, sanitized_driver_env, DriverSandboxConfig};
use crate::{command_for, DriverKind};

/// Upper bound for one model-listing probe.
pub const MODEL_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum bytes captured from one model-listing probe.
pub const MAX_DISCOVERY_STDOUT_BYTES: usize = 64 * 1024;
/// Maximum number of models kept from one CLI listing.
pub const MAX_DISCOVERED_MODELS: usize = 128;
/// Maximum accepted length of one model identifier.
pub const MAX_MODEL_ID_BYTES: usize = 128;

/// Curated, balanced model suggestions used when live detection is unavailable.
///
/// The first entry is the suggested balanced default for that provider; it is
/// never forced automatically unless the user saves it as the provider default.
pub fn fallback_models(kind: DriverKind) -> &'static [&'static str] {
    match kind {
        DriverKind::Claude => &["claude-sonnet", "claude-opus", "claude-haiku"],
        DriverKind::Codex => &["gpt-5", "gpt-5-codex", "gpt-5-mini"],
        DriverKind::Agy => &[
            "gemini-2.5-flash",
            "gemini-2.5-pro",
            "gemini-2.5-flash-lite",
        ],
        DriverKind::Opencode => &[
            "opencode-go/deepseek-v4.1-flash",
            "opencode-go/deepseek-v4-pro",
            "opencode-go/gemini-4-argon",
        ],
        DriverKind::Api => &["deepseek-v4.1-flash"],
    }
}

/// Returns the fallback list as owned strings for JSON responses.
pub fn fallback_models_owned(kind: DriverKind) -> Vec<String> {
    fallback_models(kind)
        .iter()
        .map(|model| (*model).to_string())
        .collect()
}

/// Command arguments attempted to list models for a driver kind.
///
/// Only CLI subscription drivers are probed; the API driver has no CLI.
pub fn discovery_args(kind: DriverKind) -> Option<&'static [&'static str]> {
    match kind {
        DriverKind::Claude | DriverKind::Codex | DriverKind::Agy | DriverKind::Opencode => {
            Some(&["models"])
        }
        DriverKind::Api => None,
    }
}

/// Probes `binary models` with a short timeout and parses one model per line.
///
/// On Linux the probe runs through the same `bwrap` sandbox as driver runs so
/// the CLI never inherits daemon secrets or the real `$HOME`. On platforms
/// without `bwrap`, it falls back to the sanitized driver environment.
///
/// Returns `None` when the driver has no probe, the executable is missing, the
/// sandbox cannot be built, the command fails/times out, or no valid model
/// identifier is printed.
pub async fn discover_models(
    kind: DriverKind,
    binary: &str,
    sandbox: Option<&DriverSandboxConfig>,
) -> Option<Vec<String>> {
    let args = discovery_args(kind)?;
    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let mut command = match sandbox {
        Some(sandbox) => {
            let mut command =
                build_driver_bwrap_command(sandbox, OsStr::new(binary), &os_args).ok()?;
            command.current_dir(&sandbox.worktree);
            command
        }
        None => {
            let mut command = command_for(binary.as_ref(), &os_args);
            command
                .env_clear()
                .envs(sanitized_driver_env(&BTreeMap::new()));
            command
        }
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    hide_console_window(&mut command);
    configure_process_group(&mut command);
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let mut reader = tokio::io::BufReader::new(stdout);
    let mut bytes = Vec::new();
    let probe = async {
        (&mut reader)
            .take((MAX_DISCOVERY_STDOUT_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        child.wait().await.ok()
    };
    let status = match tokio::time::timeout(MODEL_DISCOVERY_TIMEOUT, probe).await {
        Ok(Some(status)) => status,
        _ => {
            let _ = terminate_child(&mut child).await;
            return None;
        }
    };
    if !status.success() || bytes.len() > MAX_DISCOVERY_STDOUT_BYTES {
        return None;
    }
    let stdout = String::from_utf8_lossy(&bytes);
    let models = parse_model_lines(&stdout);
    if models.is_empty() {
        None
    } else {
        Some(models)
    }
}

/// Parses newline-separated model identifiers, discarding banners, usage text
/// and duplicates while preserving order.
pub fn parse_model_lines(raw: &str) -> Vec<String> {
    let mut models = Vec::new();
    for line in raw.lines() {
        let candidate = line.trim();
        if !is_valid_model_id(candidate) {
            continue;
        }
        if !models.iter().any(|existing| existing == candidate) {
            models.push(candidate.to_string());
        }
        if models.len() >= MAX_DISCOVERED_MODELS {
            break;
        }
    }
    models
}

fn is_valid_model_id(candidate: &str) -> bool {
    if candidate.is_empty() || candidate.len() > MAX_MODEL_ID_BYTES {
        return false;
    }
    if candidate.ends_with(':') || candidate.eq_ignore_ascii_case("usage") {
        return false;
    }
    candidate.bytes().any(|byte| byte.is_ascii_alphanumeric())
        && candidate.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/' | b'@')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_catalog_covers_every_driver_with_a_balanced_first_entry() {
        for kind in [
            DriverKind::Claude,
            DriverKind::Codex,
            DriverKind::Agy,
            DriverKind::Opencode,
            DriverKind::Api,
        ] {
            let models = fallback_models(kind);
            assert!(!models.is_empty(), "missing fallback models for {kind:?}");
            assert!(models.iter().all(|model| is_valid_model_id(model)));
        }
        assert_eq!(fallback_models(DriverKind::Claude)[0], "claude-sonnet");
        assert_eq!(
            fallback_models(DriverKind::Opencode)[0],
            "opencode-go/deepseek-v4.1-flash"
        );
    }

    #[test]
    fn parses_more_than_32_models_without_truncating_early() {
        let lines = (1..=45)
            .map(|i| format!("opencode-go/model-{i:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = parse_model_lines(&lines);
        assert_eq!(parsed.len(), 45);
        assert_eq!(
            parsed.first().map(String::as_str),
            Some("opencode-go/model-01")
        );
        assert_eq!(
            parsed.last().map(String::as_str),
            Some("opencode-go/model-45")
        );
    }

    #[test]
    fn parses_clean_model_lines_and_ignores_usage_or_invalid_output() {
        let parsed = parse_model_lines(
            "Usage:\n  opencode models\n-----\n...\n///\n\nopencode/deepseek-v4\nopencode/deepseek-v4.1-flash\nopencode/deepseek-v4\nbad model with spaces\n",
        );
        assert_eq!(
            parsed,
            vec![
                "opencode/deepseek-v4".to_string(),
                "opencode/deepseek-v4.1-flash".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn discovery_falls_back_when_binary_is_missing() {
        let discovered = discover_models(
            DriverKind::Claude,
            "tacet-missing-cli-binary-for-tests",
            None,
        )
        .await;
        assert!(discovered.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn discovery_reads_model_lines_from_an_installed_cli() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "tacet-model-discovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("tacet-fake-opencode");
        std::fs::write(
            &binary,
            "#!/bin/sh\nif [ \"$1\" = \"models\" ]; then\n  printf 'opencode/deepseek-v4\\nopencode/deepseek-v4.1-flash\\n'\n  exit 0\nfi\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        let discovered =
            discover_models(DriverKind::Opencode, binary.to_str().unwrap(), None).await;
        assert_eq!(
            discovered,
            Some(vec![
                "opencode/deepseek-v4".to_string(),
                "opencode/deepseek-v4.1-flash".to_string(),
            ])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn discovery_falls_back_on_invalid_output_or_failed_probe() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "tacet-model-discovery-invalid-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("tacet-fake-claude-invalid");
        std::fs::write(
            &binary,
            "#!/bin/sh\nprintf 'Usage:\\n  claude models\\n'\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        let discovered = discover_models(DriverKind::Claude, binary.to_str().unwrap(), None).await;
        assert_eq!(discovered, None);

        std::fs::write(&binary, "#!/bin/sh\nprintf 'valid-model\\n'\nexit 1\n").unwrap();
        let discovered = discover_models(DriverKind::Claude, binary.to_str().unwrap(), None).await;
        assert_eq!(discovered, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn discovery_times_out_and_returns_none() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "tacet-model-discovery-timeout-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("tacet-fake-claude-timeout");
        std::fs::write(&binary, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        let started = std::time::Instant::now();
        let discovered = discover_models(DriverKind::Claude, binary.to_str().unwrap(), None).await;
        assert_eq!(discovered, None);
        assert!(started.elapsed() >= MODEL_DISCOVERY_TIMEOUT);
        assert!(started.elapsed() < MODEL_DISCOVERY_TIMEOUT + std::time::Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn discovery_refuses_sandbox_exposing_ssh_credentials() {
        let dir = std::env::temp_dir().join(format!(
            "tacet-model-discovery-sandbox-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let worktree = dir.join("worktree");
        let ssh_dir = dir.join(".ssh");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&ssh_dir).unwrap();
        let credential = ssh_dir.join("id_rsa");
        std::fs::write(&credential, "synthetic-key-material").unwrap();
        let sandbox = crate::sandbox::DriverSandboxConfig::new(
            &worktree,
            &credential,
            std::path::PathBuf::from(".ssh/id_rsa"),
        );

        let discovered = discover_models(DriverKind::Claude, "claude", Some(&sandbox)).await;
        assert_eq!(discovered, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn discovery_never_inherits_host_secret_environment() {
        use std::os::unix::fs::PermissionsExt;

        struct EnvRestore(Vec<(&'static str, Option<OsString>)>);
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                for (key, value) in &self.0 {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }

        let previous = vec![
            ("TACET_API_KEY", std::env::var_os("TACET_API_KEY")),
            ("GITHUB_TOKEN", std::env::var_os("GITHUB_TOKEN")),
        ];
        let _restore = EnvRestore(previous);
        std::env::set_var("TACET_API_KEY", "synthetic-api-key");
        std::env::set_var("GITHUB_TOKEN", "synthetic-github-token");

        let dir = std::env::temp_dir().join(format!(
            "tacet-model-discovery-env-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("tacet-fake-claude");
        std::fs::write(
            &binary,
            "#!/bin/sh\nif [ -n \"${TACET_API_KEY:-}\" ] || [ -n \"${GITHUB_TOKEN:-}\" ]; then\n  printf 'leaked-secret-model\\n'\nelse\n  printf 'safe-model\\n'\nfi\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        let discovered = discover_models(DriverKind::Claude, binary.to_str().unwrap(), None).await;
        assert_eq!(discovered, Some(vec!["safe-model".to_string()]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
