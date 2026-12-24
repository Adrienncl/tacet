//! OS-level sandbox and git isolation helpers for subscription CLI drivers.
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use tokio::process::Command as TokioCommand;

/// Synthetic home directory used inside the driver sandbox.
pub const SANDBOX_HOME: &str = "/sandbox/home";

const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const RO_MOUNTS: &str =
    "/usr /bin /lib /lib32 /lib64 /sbin /etc/alternatives /etc/ld.so.cache /etc/ssl";
const ALLOWED_ENV: &str = "PATH LANG LC_ALL LC_CTYPE TERM";

/// Configuration for running a driver CLI inside the Linux `bwrap` sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverSandboxConfig {
    /// Worktree mounted read-write; the only host path writable in the sandbox.
    pub worktree: PathBuf,
    /// Host subscription credential exposed read-only in the synthetic `$HOME`.
    pub credential_path: PathBuf,
    /// Credential path relative to the synthetic `$HOME`.
    pub credential_home_path: PathBuf,
    pub bwrap_path: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    /// Allow outbound network for the model API while keeping filesystem and
    /// environment isolated. The git remote remains a local bare mirror.
    pub share_network: bool,
}

impl DriverSandboxConfig {
    pub fn new(
        worktree: impl Into<PathBuf>,
        credential: impl Into<PathBuf>,
        home: impl Into<PathBuf>,
    ) -> Self {
        Self {
            worktree: worktree.into(),
            credential_path: credential.into(),
            credential_home_path: home.into(),
            bwrap_path: None,
            env: BTreeMap::new(),
            share_network: false,
        }
    }
}

fn forbidden_path(path: &Path) -> bool {
    let s = path.to_string_lossy().replace('\\', "/");
    s.split('/').any(|p| p == ".ssh") || s.contains("/.config/gh") || s.starts_with(".config/gh")
}

fn canonical(path: &Path, what: &str) -> Result<PathBuf, String> {
    std::fs::canonicalize(path)
        .map_err(|e| format!("cannot canonicalize {what} '{}': {e}", path.display()))
}

fn resolve_host_executable(executable: &OsStr) -> Option<PathBuf> {
    let raw = Path::new(executable);
    if raw.components().count() > 1 || raw.is_absolute() {
        #[cfg(windows)]
        let resolved = crate::executable::resolve_explicit_executable(raw)?;
        #[cfg(not(windows))]
        let resolved = raw.to_path_buf();
        return std::fs::canonicalize(resolved).ok();
    }
    let paths = std::env::var_os("PATH")?;
    let resolved =
        crate::executable::resolve_executable(&raw.to_string_lossy(), Some(paths.as_os_str()))?;
    std::fs::canonicalize(resolved).ok()
}

fn mounted_read_only(path: &Path) -> bool {
    RO_MOUNTS
        .split_whitespace()
        .any(|mount| path.starts_with(mount))
}

/// Builds the `bwrap` argv confining a driver command to `config.worktree`.
pub fn build_driver_bwrap_args(
    config: &DriverSandboxConfig,
    executable: &OsStr,
    args: &[OsString],
) -> Result<Vec<OsString>, String> {
    let worktree = canonical(&config.worktree, "driver worktree")?;
    if worktree == Path::new("/") {
        return Err("Refusing to sandbox with filesystem root '/' as worktree".into());
    }
    let credential = canonical(&config.credential_path, "driver credential")?;
    if forbidden_path(&config.credential_path) || forbidden_path(&credential) {
        return Err("Refusing to expose ~/.ssh or ~/.config/gh to a driver sandbox".into());
    }
    let resolved_executable = resolve_host_executable(executable);
    if let Some(path) = &resolved_executable {
        if forbidden_path(path) {
            return Err("Refusing to execute a driver from ~/.ssh or ~/.config/gh".into());
        }
    }
    let home_path = &config.credential_home_path;
    let hs = home_path.to_string_lossy();
    let valid_home =
        home_path.is_relative() && !hs.is_empty() && !hs.split('/').any(|p| p == "." || p == "..");
    if !valid_home || forbidden_path(home_path) {
        return Err("Refusing credential path outside HOME rules (~/.ssh, ~/.config/gh)".into());
    }
    if credential == worktree || worktree.starts_with(&credential) {
        return Err("Refusing to mount the worktree through the credential path".into());
    }

    let mut argv = Vec::<OsString>::new();
    for p in RO_MOUNTS.split_whitespace() {
        if std::fs::symlink_metadata(p).is_ok() {
            match std::fs::read_link(p) {
                Ok(target) => argv.extend(["--symlink".into(), target.into_os_string(), p.into()]),
                Err(_) => argv.extend(["--ro-bind".into(), p.into(), p.into()]),
            }
        }
    }
    for flag in "--proc /proc --dev /dev --tmpfs /tmp --bind".split_whitespace() {
        argv.push(flag.into());
    }
    let wt = worktree.clone().into_os_string();
    argv.extend([wt.clone(), wt.clone()]);

    let home = Path::new(SANDBOX_HOME);
    argv.extend(["--tmpfs".into(), home.into()]);
    let destination = home.join(home_path);
    let ancestors: Vec<_> = destination
        .ancestors()
        .skip(1)
        .take_while(|p| *p != home)
        .collect();
    for dir in ancestors.into_iter().rev() {
        argv.extend(["--dir".into(), dir.into()]);
    }
    argv.push("--ro-bind".into());
    argv.push(credential.clone().into_os_string());
    argv.push(destination.into_os_string());
    argv.extend(["--remount-ro".into(), home.into()]);
    if let Some(path) = &resolved_executable {
        let already_mounted =
            mounted_read_only(path) || path.starts_with(&worktree) || path.starts_with(&credential);
        if !already_mounted {
            let ancestors: Vec<_> = path
                .ancestors()
                .skip(1)
                .take_while(|p| *p != Path::new("/"))
                .collect();
            for dir in ancestors.into_iter().rev() {
                argv.extend(["--dir".into(), dir.into()]);
            }
            argv.push("--ro-bind".into());
            argv.push(path.clone().into_os_string());
            argv.push(path.clone().into_os_string());
        }
    }
    argv.extend(["--chdir".into(), wt]);
    for flag in "--unshare-all --die-with-parent --new-session --clearenv"
        .split_whitespace()
        .chain(config.share_network.then_some("--share-net"))
    {
        argv.push(flag.into());
    }
    for (key, value) in sandbox_env(config) {
        argv.extend(["--setenv".into(), key.into(), value.into()]);
    }
    argv.extend([
        "--".into(),
        resolved_executable
            .as_deref()
            .map(|p| p.as_os_str().to_os_string())
            .unwrap_or_else(|| executable.into()),
    ]);
    argv.extend(args.iter().cloned());
    Ok(argv)
}

/// Returns `true` for environment variables carrying tokens, API keys, or
/// credentials that must never reach a driver process.
fn is_secret_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "TACET_API_KEY"
            | "TACET_DAEMON_API_TOKEN"
            | "GITHUB_TOKEN"
            | "GH_TOKEN"
            | "GIT_ASKPASS"
            | "SSH_AUTH_SOCK"
            | "SSH_AGENT_PID"
            | "AWS_ACCESS_KEY_ID"
            | "AWS_SECRET_ACCESS_KEY"
            | "AWS_SESSION_TOKEN"
            | "OPENAI_API_KEY"
            | "ANTHROPIC_API_KEY"
            | "GEMINI_API_KEY"
    ) || upper.ends_with("_TOKEN")
        || upper.ends_with("_SECRET")
        || upper.ends_with("_API_KEY")
        || upper.ends_with("_PASSWORD")
        || upper.ends_with("_PASSWD")
}

/// Builds the environment for an unsandboxed driver process.
///
/// The daemon path always uses the bwrap sandbox (`sandbox_env`), which clears
/// the whole environment. For other callers, strip host secret variables while
/// keeping locale, PATH, HOME, and explicit profile configuration.
pub fn sanitized_driver_env(extra: &BTreeMap<String, String>) -> Vec<(String, String)> {
    sanitized_driver_env_from(std::env::vars(), extra)
}

fn sanitized_driver_env_from<I, K, V>(
    vars: I,
    extra: &BTreeMap<String, String>,
) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<String>,
{
    let mut env = BTreeMap::new();
    for (key, value) in vars {
        let key = key.into();
        if !is_secret_env_key(&key) {
            env.insert(key, value.into());
        }
    }
    for (key, value) in extra {
        if !is_secret_env_key(key) {
            env.insert(key.clone(), value.clone());
        }
    }
    if !env.contains_key("PATH") {
        env.insert("PATH".into(), DEFAULT_PATH.into());
    }
    env.into_iter().collect()
}

/// Builds the allowlisted environment for a sandboxed driver run.
pub fn sandbox_env(config: &DriverSandboxConfig) -> Vec<(String, String)> {
    let mut env: BTreeMap<String, String> = BTreeMap::from([
        ("HOME".into(), SANDBOX_HOME.into()),
        ("TMPDIR".into(), "/tmp".into()),
        ("PATH".into(), DEFAULT_PATH.into()),
    ]);
    for (key, value) in &config.env {
        if ALLOWED_ENV.split_whitespace().any(|a| a == key) {
            env.insert(key.clone(), value.clone());
        }
    }
    env.into_iter().collect()
}

fn resolve_bwrap(config: &DriverSandboxConfig) -> Result<PathBuf, String> {
    let path = config.bwrap_path.clone().or_else(|| {
        let paths = std::env::var_os("PATH")?;
        std::env::split_paths(&paths)
            .map(|d| d.join("bwrap"))
            .find(|c| c.is_file())
    });
    path.ok_or_else(|| "bwrap not found in PATH; refusing unsandboxed driver".into())
}

/// Builds a ready-to-spawn `bwrap` command for one driver invocation.
pub fn build_driver_bwrap_command(
    config: &DriverSandboxConfig,
    executable: &OsStr,
    args: &[OsString],
) -> Result<TokioCommand, String> {
    let argv = build_driver_bwrap_args(config, executable, args)?;
    let mut command = TokioCommand::new(resolve_bwrap(config)?);
    command.args(argv).env_clear().envs(sandbox_env(config));
    Ok(command)
}

fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    let out = cmd.output().map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {} failed: {}", args.join(" "), err.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Creates or refreshes a local bare mirror and points the worktree `origin` at it.
pub fn setup_bare_mirror(worktree: &Path, mirror_path: &Path) -> Result<PathBuf, String> {
    let worktree = canonical(worktree, "worktree")?;
    if std::fs::symlink_metadata(mirror_path).is_err() {
        if let Some(parent) = mirror_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mirror dir: {e}"))?;
        }
        let path = mirror_path.to_string_lossy();
        run_git(&worktree, &["init", "--bare", &path])?;
    }
    let mirror = canonical(mirror_path, "mirror")?;
    if run_git(&mirror, &["rev-parse", "--is-bare-repository"])? != "true" {
        return Err(format!("mirror '{}' is not bare", mirror.display()));
    }
    let url = mirror.to_string_lossy().into_owned();
    if !run_git(&worktree, &["for-each-ref", "--count=1"])?.is_empty() {
        run_git(&worktree, &["push", "--all", &url])?;
        run_git(&worktree, &["push", "--tags", &url])?;
    }
    let existing = run_git(&worktree, &["remote", "get-url", "origin"]).is_ok();
    let action = if existing { "set-url" } else { "add" };
    run_git(&worktree, &["remote", action, "origin", &url])?;
    run_git(&worktree, &["remote", "set-url", "--push", "origin", &url])?;
    Ok(mirror)
}

/// Returns `true` when `bwrap` can create the namespaces required by the sandbox.
pub fn bwrap_namespaces_available(config: &DriverSandboxConfig) -> bool {
    let Ok(bwrap) = resolve_bwrap(config) else {
        return false;
    };
    Command::new(bwrap)
        .args(["--unshare-all", "--ro-bind", "/", "/", "--", "/bin/true"])
        .output()
        .is_ok_and(|out| out.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_driver_env_strips_host_secrets_and_keeps_home_path() {
        let env = sanitized_driver_env_from(
            [
                ("PATH", "/usr/bin:/bin"),
                ("HOME", "/tmp/synthetic-home"),
                ("TACET_API_KEY", "synthetic-api-key"),
                ("GITHUB_TOKEN", "synthetic-github-token"),
                ("GH_TOKEN", "synthetic-gh-token"),
                ("SSH_AUTH_SOCK", "/tmp/agent.sock"),
            ],
            &BTreeMap::from([
                ("LANG".to_string(), "C.UTF-8".to_string()),
                ("TACET_PROFILE".to_string(), "ignored".to_string()),
            ]),
        );
        let map: BTreeMap<_, _> = env.into_iter().collect();
        assert_eq!(map.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
        assert_eq!(
            map.get("HOME").map(String::as_str),
            Some("/tmp/synthetic-home")
        );
        assert_eq!(map.get("LANG").map(String::as_str), Some("C.UTF-8"));
        assert_eq!(
            map.get("TACET_PROFILE").map(String::as_str),
            Some("ignored")
        );
        for forbidden in ["TACET_API_KEY", "GITHUB_TOKEN", "GH_TOKEN", "SSH_AUTH_SOCK"] {
            assert!(!map.contains_key(forbidden), "{forbidden} must be stripped");
        }
    }

    #[test]
    fn bwrap_mounts_extra_executable_and_honors_network_flag() {
        let root = std::env::temp_dir().join(format!("tacet_sandbox_exec_{}", std::process::id()));
        let worktree = root.join("worktree");
        let credential = root.join("credential");
        #[cfg(windows)]
        let executable = root.join("bin/fake-driver.cmd");
        #[cfg(not(windows))]
        let executable = root.join("bin/fake-driver");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::write(&credential, "synthetic-credential").unwrap();
        #[cfg(windows)]
        std::fs::write(&executable, "@echo off\r\nexit /b 0\r\n").unwrap();
        #[cfg(not(windows))]
        std::fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
        let mut config = DriverSandboxConfig::new(
            &worktree,
            &credential,
            PathBuf::from(".claude/credentials.json"),
        );
        config.share_network = true;
        let args =
            build_driver_bwrap_args(&config, executable.as_os_str(), &[OsString::from("arg")])
                .unwrap();
        let strings: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(strings.iter().any(|arg| arg == "--share-net"));
        assert!(strings.iter().any(|arg| arg == "--unshare-all"));
        let canonical = std::fs::canonicalize(&executable).unwrap();
        assert!(strings
            .iter()
            .any(|arg| arg == &canonical.to_string_lossy().into_owned()));
        let _ = std::fs::remove_dir_all(&root);
    }
}
