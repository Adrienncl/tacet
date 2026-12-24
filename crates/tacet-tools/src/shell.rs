//! `run_shell` tool: runs a short system command with a timeout (10 s),
//! destructive-command guard, env allowlist, and optional Linux `bwrap` sandbox.

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tacet_core::tool::{Tool, ToolSpec};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::process::{configure_process_group, ProcessGroupGuard};

const SHELL_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
#[cfg(any(target_os = "linux", test))]
const RO_MOUNTS: &str =
    "/usr /bin /lib /lib32 /lib64 /sbin /etc/alternatives /etc/ld.so.cache /etc/ssl";

/// OS sandboxing mode for `run_shell`, configured via `TACET_SHELL_SANDBOX`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SandboxMode {
    #[default]
    Auto,
    Strict,
    Off,
}

impl SandboxMode {
    /// Parses `auto`, `strict`/`required`, or `off`. Unknown values fail closed.
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("auto") => Ok(Self::Auto),
            Some("strict" | "required") => Ok(Self::Strict),
            Some("off") => Ok(Self::Off),
            Some(v) => Err(format!("Invalid TACET_SHELL_SANDBOX value '{v}'")),
        }
    }
}

/// Runtime sandbox configuration for `run_shell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxConfig {
    pub mode: SandboxMode,
    pub workspace_root: Option<PathBuf>,
    pub bwrap_path: Option<PathBuf>,
    /// Emit `bwrap --unshare-net` so sandboxed commands cannot reach the network.
    pub unshare_net: bool,
    /// Additional workspace-local directories masked with an empty tmpfs in
    /// the sandbox (connector secret directories are always masked).
    pub masked_paths: Vec<PathBuf>,
}

impl SandboxConfig {
    pub fn from_env() -> Result<Self, String> {
        let mode = SandboxMode::parse(std::env::var("TACET_SHELL_SANDBOX").ok().as_deref())?;
        Ok(Self {
            mode,
            workspace_root: std::env::current_dir().ok(),
            bwrap_path: None,
            unshare_net: true,
            masked_paths: Vec::new(),
        })
    }

    pub fn off() -> Self {
        Self {
            mode: SandboxMode::Off,
            workspace_root: None,
            bwrap_path: None,
            unshare_net: false,
            masked_paths: Vec::new(),
        }
    }
}

/// Allowlists safe env vars so API keys, tokens, and credentials never leak.
pub fn sanitized_env<I, K, V>(vars: I, sandboxed: bool) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    #[cfg(windows)]
    const ALLOW: &str = "PATH PATHEXT SYSTEMROOT COMSPEC USERPROFILE TEMP TMP LANG";
    #[cfg(not(windows))]
    const ALLOW: &str = "PATH LANG LC_ALL LC_CTYPE TERM";
    let (mut out, mut has_path) = (Vec::new(), false);
    for (k, v) in vars {
        let key = k.as_ref().to_string_lossy();
        let allowed =
            ALLOW.split_whitespace().any(|n| {
                if cfg!(windows) {
                    key.eq_ignore_ascii_case(n)
                } else {
                    key == n
                }
            }) || (!cfg!(windows) && !sandboxed && matches!(key.as_ref(), "HOME" | "TMPDIR"));
        if allowed {
            has_path |= key.eq_ignore_ascii_case("PATH");
            out.push((key.into_owned(), v.as_ref().to_string_lossy().into_owned()));
        }
    }
    if !cfg!(windows) && !has_path {
        out.push(("PATH".into(), DEFAULT_PATH.into()));
    }
    if !cfg!(windows) && sandboxed {
        out.extend([
            ("HOME".into(), "/tmp".into()),
            ("TMPDIR".into(), "/tmp".into()),
        ]);
    }
    out
}

/// Builds `bwrap` argv confining `program` and its `args` to `workspace`
/// (`.tacet` read-only, connector credentials masked).
#[cfg(any(target_os = "linux", test))]
pub fn build_bwrap_program_args(
    workspace: &Path,
    program: &str,
    args: &[OsString],
    env: &[(String, String)],
    unshare_net: bool,
) -> Result<Vec<OsString>, String> {
    build_bwrap_program_args_masking(workspace, program, args, env, unshare_net, &[])
}

/// Same as [`build_bwrap_program_args`], also masking explicit workspace-local
/// connector directories with an empty read-only tmpfs.
#[cfg(any(target_os = "linux", test))]
pub fn build_bwrap_program_args_masking(
    workspace: &Path,
    program: &str,
    args: &[OsString],
    env: &[(String, String)],
    unshare_net: bool,
    extra_masked_paths: &[PathBuf],
) -> Result<Vec<OsString>, String> {
    if workspace == Path::new("/") {
        return Err("Refusing to sandbox with filesystem root '/' as workspace".into());
    }
    let mut a = Vec::<OsString>::new();
    for p in RO_MOUNTS.split_whitespace() {
        if let Ok(m) = std::fs::symlink_metadata(p) {
            let pair = if m.file_type().is_symlink() {
                std::fs::read_link(p)
                    .ok()
                    .map(|t| ["--symlink".into(), t.into_os_string(), p.into()])
            } else {
                Some(["--ro-bind".into(), p.into(), p.into()])
            };
            if let Some(items) = pair {
                a.extend(items);
            }
        }
    }
    let ws = workspace.as_os_str().to_os_string();
    // Bind workspace after `--tmpfs /tmp` so workspaces under `/tmp` stay visible.
    for s in [
        "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--bind",
    ] {
        a.push(s.into());
    }
    a.extend([ws.clone(), ws.clone()]);
    let tacet = workspace.join(".tacet");
    if std::fs::symlink_metadata(&tacet).is_ok_and(|m| !m.file_type().is_symlink()) {
        let t = tacet.clone().into_os_string();
        a.extend(["--ro-bind".into(), t.clone(), t]);
    }
    let ws_canon = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let mut candidates: Vec<PathBuf> = vec![workspace.join(".tacet").join("connectors")];
    for path in extra_masked_paths {
        let candidate = if path.is_absolute() {
            path.clone()
        } else {
            workspace.join(path)
        };
        candidates.push(candidate);
    }
    let mut masked: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        if masked.iter().any(|existing| existing == &candidate) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        let Ok(canon) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if canon == ws_canon || !canon.starts_with(&ws_canon) {
            continue;
        }
        masked.push(candidate.clone());
        a.extend(["--tmpfs".into(), candidate.into_os_string()]);
    }
    a.extend(["--chdir".into(), ws]);
    for s in [
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
    ] {
        a.push(s.into());
    }
    if unshare_net {
        a.push("--unshare-net".into());
    }
    for (k, v) in env {
        a.extend(["--setenv".into(), k.into(), v.into()]);
    }
    a.push("--".into());
    a.push(program.into());
    a.extend(args.iter().cloned());
    Ok(a)
}

/// Builds `bwrap` argv confining `command` to `workspace` (`.tacet` read-only,
/// connector credentials masked).
#[cfg(any(target_os = "linux", test))]
pub fn build_bwrap_args(
    workspace: &Path,
    command: &str,
    env: &[(String, String)],
    unshare_net: bool,
) -> Result<Vec<OsString>, String> {
    build_bwrap_args_masking(workspace, command, env, unshare_net, &[])
}

/// Same as [`build_bwrap_args`], also masking explicit workspace-local paths.
#[cfg(any(target_os = "linux", test))]
pub fn build_bwrap_args_masking(
    workspace: &Path,
    command: &str,
    env: &[(String, String)],
    unshare_net: bool,
    extra_masked_paths: &[PathBuf],
) -> Result<Vec<OsString>, String> {
    let shell_args = [OsString::from("-c"), OsString::from(command)];
    build_bwrap_program_args_masking(
        workspace,
        "/bin/sh",
        &shell_args,
        env,
        unshare_net,
        extra_masked_paths,
    )
}

/// Returns a `bwrap` command for an arbitrary program confined to the current
/// workspace. Fails closed when `bwrap` is missing or cannot create namespaces.
pub fn sandboxed_program_command(
    program: &str,
    args: &[String],
    unshare_net: bool,
) -> Result<Command, String> {
    sandboxed_program_command_with_env(program, args, unshare_net, &[])
}

/// Same as [`sandboxed_program_command`], additionally injecting explicit
/// connector environment variables into the already-sanitized environment.
pub fn sandboxed_program_command_with_env(
    program: &str,
    args: &[String],
    unshare_net: bool,
    extra_env: &[(String, String)],
) -> Result<Command, String> {
    sandboxed_program_command_with_env_and_masks(program, args, unshare_net, extra_env, &[])
}

/// Same as [`sandboxed_program_command_with_env`], also masking explicit
/// workspace-local credential paths inside the sandbox.
pub fn sandboxed_program_command_with_env_and_masks(
    program: &str,
    args: &[String],
    unshare_net: bool,
    extra_env: &[(String, String)],
    extra_masked_paths: &[PathBuf],
) -> Result<Command, String> {
    #[cfg(target_os = "linux")]
    {
        let is_exec = |p: &Path| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        let bwrap = std::env::var_os("PATH")
            .and_then(|p| {
                std::env::split_paths(&p)
                    .map(|d| d.join("bwrap"))
                    .find(|c| is_exec(c))
            })
            .ok_or_else(|| "bwrap is not available for network isolation".to_string())?;
        let ws = std::env::current_dir()
            .ok()
            .and_then(|p| std::fs::canonicalize(p).ok())
            .ok_or_else(|| "cannot canonicalize workspace directory".to_string())?;
        if !bwrap_usable(&bwrap, &ws) {
            return Err("bwrap cannot create namespaces for network isolation".to_string());
        }
        let mut env = sanitized_env(std::env::vars_os(), true);
        for (key, value) in extra_env {
            env.retain(|(existing, _)| existing != key);
            env.push((key.clone(), value.clone()));
        }
        let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let argv = build_bwrap_program_args_masking(
            &ws,
            program,
            &os_args,
            &env,
            unshare_net,
            extra_masked_paths,
        )?;
        let mut cmd = Command::new(bwrap);
        cmd.args(argv).env_clear().envs(env);
        Ok(cmd)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (program, args, unshare_net, extra_env, extra_masked_paths);
        Err("Linux bwrap sandboxing is unavailable on this platform".to_string())
    }
}

#[cfg(target_os = "linux")]
fn bwrap_usable(bwrap: &Path, ws: &Path) -> bool {
    static USABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *USABLE.get_or_init(|| {
        let env = sanitized_env(std::env::vars_os(), true);
        build_bwrap_args(ws, "true", &env, true).is_ok_and(|a| {
            std::process::Command::new(bwrap)
                .args(a)
                .env_clear()
                .envs(env)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    })
}

fn fallback_cmd(command: &str, warn: Option<&str>) -> (Command, bool) {
    if let Some(msg) = warn {
        static WARNED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        WARNED.get_or_init(|| eprintln!("[tacet] run_shell sandbox fallback (auto): {msg}"));
    }
    let (prog, args): (&str, &[&str]) = if cfg!(windows) {
        ("powershell", &["-NoProfile", "-Command", command])
    } else {
        ("sh", &["-c", command])
    };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .env_clear()
        .envs(sanitized_env(std::env::vars_os(), false));
    crate::process::hide_console_window(&mut cmd);
    (cmd, false)
}

/// Resolves `command` under `config`; returns `(cmd, is_sandboxed)` or refuses in strict mode.
pub fn resolve_shell_command(
    command: &str,
    config: &SandboxConfig,
) -> Result<(Command, bool), String> {
    if config.mode == SandboxMode::Off {
        return Ok(fallback_cmd(command, None));
    }
    let deny_or_fallback = |msg: &str| {
        if config.mode == SandboxMode::Strict {
            Err(format!("Sandbox strict mode refused execution: {msg}"))
        } else {
            Ok(fallback_cmd(command, Some(msg)))
        }
    };
    #[cfg(target_os = "linux")]
    {
        let is_exec = |p: &Path| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        let bwrap = match &config.bwrap_path {
            Some(p) => is_exec(p).then(|| p.clone()),
            None => std::env::var_os("PATH").and_then(|p| {
                std::env::split_paths(&p)
                    .map(|d| d.join("bwrap"))
                    .find(|c| is_exec(c))
            }),
        };
        let Some(bwrap) = bwrap else {
            return deny_or_fallback("bwrap is not available");
        };
        let raw_ws = config
            .workspace_root
            .clone()
            .or_else(|| std::env::current_dir().ok());
        let Some(ws) = raw_ws.and_then(|p| std::fs::canonicalize(p).ok()) else {
            return deny_or_fallback("cannot canonicalize workspace directory");
        };
        if config.mode == SandboxMode::Auto && !bwrap_usable(&bwrap, &ws) {
            return Ok(fallback_cmd(
                command,
                Some("bwrap cannot create namespaces"),
            ));
        }
        let env = sanitized_env(std::env::vars_os(), true);
        let args = match build_bwrap_args_masking(
            &ws,
            command,
            &env,
            config.unshare_net,
            &config.masked_paths,
        ) {
            Ok(args) => args,
            Err(e) => return deny_or_fallback(&e),
        };
        let mut cmd = Command::new(bwrap);
        cmd.args(args).env_clear().envs(env);
        Ok((cmd, true))
    }
    #[cfg(not(target_os = "linux"))]
    deny_or_fallback("Linux bwrap sandboxing is unavailable on this platform")
}

#[derive(Default)]
pub struct RunShellTool {
    masked_paths: Vec<PathBuf>,
}

impl RunShellTool {
    /// Builds a shell tool that masks additional workspace-local secret paths.
    pub fn with_masked_paths(masked_paths: Vec<PathBuf>) -> Self {
        Self { masked_paths }
    }
}

impl Tool for RunShellTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "run_shell",
            short_description:
                "Run shell command (10s timeout; only if file/search/http tools cannot).",
            parameters_json_schema: r#"{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}"#,
        }
    }

    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            let args: Value =
                serde_json::from_str(arguments_json).map_err(|e| format!("JSON invalide: {e}"))?;
            let command = args
                .get("command")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Paramètre 'command' manquant".to_string())?;

            if let Some(reason) = check_safety(command) {
                return Err(format!(
                    "Commande bloquée par le garde-fou Tacet : {reason}"
                ));
            }

            let mut config = SandboxConfig::from_env()?;
            config.masked_paths = self.masked_paths.clone();
            run_shell_command_with_config(command, SHELL_TIMEOUT, &config).await
        })
    }
}

/// Executes `command` under `config` with a hard timeout and process-group cleanup.
pub async fn run_shell_command_with_config(
    command: &str,
    limit: Duration,
    config: &SandboxConfig,
) -> Result<String, String> {
    let (mut cmd, _sandboxed) = resolve_shell_command(command, config)?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure_process_group(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Impossible de lancer le shell: {e}"))?;
    let mut group = ProcessGroupGuard::new(child.id());
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut stdout_task = tokio::spawn(read_all(stdout));
    let mut stderr_task = tokio::spawn(read_all(stderr));

    let status = match timeout(limit, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => {
            group.kill();
            let _ = child.start_kill();
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(format!("Impossible d'attendre le shell: {err}"));
        }
        Err(_) => {
            // Kill the whole group so descendants do not outlive the timeout
            // or keep the output pipes open.
            group.kill();
            let _ = child.start_kill();
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err("Timeout dépassé (10s)".to_string());
        }
    };

    // Clean up any lingering descendant even after a normal shell exit.
    group.kill();
    let stdout = collect_output(&mut stdout_task).await;
    let stderr = collect_output(&mut stderr_task).await;
    let stdout = String::from_utf8_lossy(&stdout);
    let stderr = String::from_utf8_lossy(&stderr);
    let code = status.code().unwrap_or(-1);

    let mut combined = format!("[exit={code}]\n");
    if !stdout.trim().is_empty() {
        combined.push_str(stdout.trim());
    }
    if !stderr.trim().is_empty() {
        if !stdout.trim().is_empty() {
            combined.push('\n');
        }
        combined.push_str("[stderr] ");
        combined.push_str(stderr.trim());
    }
    Ok(combined)
}

async fn read_all<R: AsyncRead + Unpin>(reader: Option<R>) -> Vec<u8> {
    let Some(mut reader) = reader else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    let _ = reader.read_to_end(&mut bytes).await;
    bytes
}

async fn collect_output(handle: &mut JoinHandle<Vec<u8>>) -> Vec<u8> {
    match timeout(Duration::from_secs(2), &mut *handle).await {
        Ok(Ok(bytes)) => bytes,
        _ => {
            handle.abort();
            Vec::new()
        }
    }
}

/// Simple guard against obviously destructive commands.
pub fn check_safety(command: &str) -> Option<&'static str> {
    let low = command.to_lowercase();
    let blocked = [
        ("rm -rf /", "suppression racine interdite"),
        ("format ", "formatage disque interdit"),
        ("shutdown", "extinction système interdite"),
        ("restart-computer", "redémarrage système interdit"),
        ("stop-computer", "extinction système interdite"),
        (
            "remove-item -recurse -force c:\\",
            "suppression récursive C:\\ interdite",
        ),
        ("del /f /s /q c:\\", "suppression récursive C:\\ interdite"),
    ];
    for (pattern, reason) in blocked {
        if low.contains(pattern) {
            return Some(reason);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        build_bwrap_args, build_bwrap_args_masking, check_safety, resolve_shell_command,
        run_shell_command_with_config, sanitized_env, SandboxConfig, SandboxMode,
    };
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    #[test]
    fn safety_guard_blocks_destructive_commands() {
        assert!(check_safety("rm -rf /").is_some());
        assert!(check_safety("Stop-Computer -Force").is_some());
        assert!(check_safety("git status").is_none());
    }

    #[test]
    fn sandbox_mode_env_args_and_fallback() {
        assert_eq!(SandboxMode::parse(None).unwrap(), SandboxMode::Auto);
        assert_eq!(
            SandboxMode::parse(Some("STRICT")).unwrap(),
            SandboxMode::Strict
        );
        assert_eq!(SandboxMode::parse(Some("off")).unwrap(), SandboxMode::Off);
        assert!(SandboxMode::parse(Some("invalid")).is_err());
        let env = sanitized_env([("PATH", "/usr/bin"), ("TACET_API_KEY", "x")], true);
        let has_env = |k: &str| env.iter().any(|(ek, _)| ek == k);
        assert!(
            has_env("PATH") && has_env("HOME") && has_env("TMPDIR") && !has_env("TACET_API_KEY")
        );
        let ws = std::env::temp_dir().join(format!("tacet_bwrap_args_{}", std::process::id()));
        let t_path = ws.join(".tacet");
        std::fs::create_dir_all(&t_path).unwrap();
        let (ws_s, t_s) = (ws.to_string_lossy(), t_path.to_string_lossy());
        let args = build_bwrap_args(&ws, "echo hi", &env, true).unwrap();
        let s: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
        let pos = |pat: &[&str]| s.windows(pat.len()).position(|w| w == pat);
        assert!(pos(&["--tmpfs", "/tmp"]).unwrap() < pos(&["--bind", &ws_s, &ws_s]).unwrap());
        assert!(pos(&["--ro-bind", &t_s, &t_s]).is_some() && pos(&["--unshare-all"]).is_some());
        assert!(pos(&["--unshare-net"]).is_some());
        assert!(
            pos(&["--clearenv"]).is_some() && pos(&["--", "/bin/sh", "-c", "echo hi"]).is_some()
        );
        let args_no_net = build_bwrap_args(&ws, "echo hi", &env, false).unwrap();
        assert!(!args_no_net.iter().any(|a| a == "--unshare-net"));
        assert!(build_bwrap_args(Path::new("/"), "echo hi", &env, true).is_err());
        let _ = std::fs::remove_dir_all(&ws);
        let bwrap_path = Some(PathBuf::from("/nonexistent/tacet-missing-bwrap"));
        assert!(resolve_shell_command(
            "true",
            &SandboxConfig {
                mode: SandboxMode::Strict,
                workspace_root: None,
                bwrap_path: bwrap_path.clone(),
                unshare_net: true,
                masked_paths: Vec::new(),
            }
        )
        .is_err());
        assert!(
            !resolve_shell_command(
                "true",
                &SandboxConfig {
                    mode: SandboxMode::Auto,
                    workspace_root: None,
                    bwrap_path,
                    unshare_net: true,
                    masked_paths: Vec::new(),
                }
            )
            .unwrap()
            .1
        );
    }

    #[test]
    fn bwrap_masks_connector_credentials_directory_in_args() {
        let ws = std::env::temp_dir().join(format!(
            "tacet_bwrap_mask_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let tacet = ws.join(".tacet");
        let connectors = tacet.join("connectors");
        let custom = ws.join("custom-connectors");
        std::fs::create_dir_all(connectors.join("agents/agent-b")).unwrap();
        std::fs::create_dir_all(custom.join("agents/agent-b")).unwrap();
        std::fs::write(
            connectors.join("agents/agent-b/email.json"),
            r#"{"secret":"synthetic"}"#,
        )
        .unwrap();
        let env = sanitized_env([("PATH", "/usr/bin")], true);
        let args = build_bwrap_args(&ws, "echo hi", &env, true).unwrap();
        let rendered: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let tacet_s = tacet.to_string_lossy().into_owned();
        let connectors_s = connectors.to_string_lossy().into_owned();
        let pos = |pat: &[&str]| rendered.windows(pat.len()).position(|w| w == pat);
        let ro_bind = pos(&["--ro-bind", &tacet_s, &tacet_s])
            .expect("tacet directory must be mounted read-only");
        let mask = pos(&["--tmpfs", &connectors_s])
            .expect("connector credential directory must be masked with tmpfs");
        assert!(
            ro_bind < mask,
            "connector tmpfs mask must be applied after the read-only .tacet bind: {rendered:?}"
        );

        let custom_args = build_bwrap_args_masking(
            &ws,
            "echo hi",
            &env,
            true,
            &[PathBuf::from("custom-connectors")],
        )
        .unwrap();
        let custom_rendered: Vec<String> = custom_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let custom_s = custom.to_string_lossy().into_owned();
        assert!(
            custom_rendered
                .windows(2)
                .any(|w| w == ["--tmpfs", &custom_s]),
            "custom connectors directory must also be masked: {custom_rendered:?}"
        );
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[cfg(target_os = "linux")]
    fn process_running(pid: u32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let state = stat
            .rsplit_once(')')
            .map(|(_, rest)| rest.trim_start().chars().next())
            .unwrap_or(None);
        !matches!(state, Some('Z') | Some('X') | None)
    }

    #[cfg(target_os = "linux")]
    async fn wait_until_gone(pid: u32) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while process_running(pid) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "descendant process {pid} is still running"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(target_os = "linux")]
    fn test_pid_path(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tacet_shell_{label}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("child.pid")
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn bwrap_confines_filesystem_tacet_and_env() {
        let pid_file = test_pid_path("sbx");
        let base = pid_file.parent().unwrap();
        let (ws, tacet, out_f) = (base.join("ws"), base.join("ws/.tacet"), base.join("out"));
        let host_tmp = std::env::temp_dir().join(format!("tacet_sbx_t_{}", std::process::id()));
        std::fs::create_dir_all(tacet.join("connectors/agents/agent-b")).unwrap();
        let _ = (
            std::fs::write(tacet.join("p"), "{}"),
            std::fs::write(
                tacet.join("connectors/agents/agent-b/email.json"),
                "synthetic-connector-secret",
            ),
            std::fs::write(&out_f, "x"),
            std::fs::write(&host_tmp, "y"),
        );
        let cfg = SandboxConfig {
            mode: SandboxMode::Auto,
            workspace_root: Some(ws.clone()),
            bwrap_path: None,
            unshare_net: true,
            masked_paths: Vec::new(),
        };
        if resolve_shell_command("true", &cfg).unwrap().1 {
            let cmd = format!(
                "echo ok > o && cat .tacet/p && (! cat .tacet/connectors/agents/agent-b/email.json) && (! cat '{}') && (! cat '{}') && (! echo x > .tacet/p)",
                out_f.display(),
                host_tmp.display()
            );
            let r = run_shell_command_with_config(&cmd, Duration::from_secs(5), &cfg)
                .await
                .unwrap();
            assert!(r.starts_with("[exit=0]\n{}") && r.contains("Read-only file system"));
            assert_eq!(std::fs::read_to_string(ws.join("o")).unwrap().trim(), "ok");
            let env_out = run_shell_command_with_config("env", Duration::from_secs(5), &cfg)
                .await
                .unwrap();
            let ok = [
                "PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "PWD", "SHLVL", "_",
            ];
            assert!(env_out
                .lines()
                .skip(1)
                .filter_map(|l| l.split_once('=').map(|p| p.0))
                .all(|k| ok.contains(&k)));
        }
        let _ = (
            std::fs::remove_dir_all(base),
            std::fs::remove_file(&host_tmp),
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn timeout_kills_shell_descendants() {
        let pid_path = test_pid_path("timeout");
        let command = format!("sleep 30 & echo $! > '{}'; wait", pid_path.display());
        let result = run_shell_command_with_config(
            &command,
            Duration::from_millis(200),
            &SandboxConfig::off(),
        )
        .await;
        assert!(result.unwrap_err().contains("Timeout"));
        let pid: u32 = std::fs::read_to_string(&pid_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        wait_until_gone(pid).await;
        let _ = std::fs::remove_dir_all(pid_path.parent().unwrap());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn normal_exit_kills_lingering_descendants() {
        let pid_path = test_pid_path("exit");
        let command = format!(
            "sleep 30 >/dev/null 2>&1 & echo $! > '{}'; echo done",
            pid_path.display()
        );
        let result =
            run_shell_command_with_config(&command, Duration::from_secs(2), &SandboxConfig::off())
                .await
                .unwrap();
        assert!(result.contains("done"));
        let pid: u32 = std::fs::read_to_string(&pid_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        wait_until_gone(pid).await;
        let _ = std::fs::remove_dir_all(pid_path.parent().unwrap());
    }
}
