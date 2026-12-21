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
    let wt = worktree.into_os_string();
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
    argv.push(credential.into_os_string());
    argv.push(destination.into_os_string());
    argv.extend(["--remount-ro".into(), home.into()]);
    argv.extend(["--chdir".into(), wt]);
    for flag in "--unshare-all --die-with-parent --new-session --clearenv".split_whitespace() {
        argv.push(flag.into());
    }
    for (key, value) in sandbox_env(config) {
        argv.extend(["--setenv".into(), key.into(), value.into()]);
    }
    argv.extend(["--".into(), executable.into()]);
    argv.extend(args.iter().cloned());
    Ok(argv)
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
