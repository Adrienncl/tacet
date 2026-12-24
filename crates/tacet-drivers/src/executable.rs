//! Cross-platform executable resolution and Windows batch-script launching.
//!
//! Windows `CreateProcess` only starts PE executables. It cannot start
//! extensionless POSIX shell shims (installed by npm next to `.cmd` wrappers)
//! or `.cmd`/`.bat` scripts directly. Resolution therefore follows `PATHEXT`
//! and batch targets are launched through `cmd.exe /D /S /C` with cmd-safe
//! argument escaping.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use tokio::process::Command;

const DEFAULT_WINDOWS_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// Resolves `binary` against `path` using the current platform's rules.
///
/// On Unix this keeps the historical behavior: the first `PATH` directory
/// holding an executable file for the bare name. On Windows each `PATH`
/// directory is probed with `PATHEXT` (`.exe` first), and extensionless files
/// are accepted only when they carry a PE (`MZ`) header.
pub fn resolve_executable(binary: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let pathext = env::var_os("PATHEXT");
        resolve_executable_with(binary, path, pathext.as_deref(), true)
    }
    #[cfg(not(windows))]
    {
        resolve_executable_with(binary, path, None, false)
    }
}

/// Returns `true` when `binary` resolves on the process `PATH`.
pub fn executable_on_path(binary: &str) -> bool {
    let path = env::var_os("PATH");
    resolve_executable(binary, path.as_deref()).is_some()
}

/// Resolves an explicit path (absolute or relative, possibly extensionless).
///
/// On Windows an extensionless path is resolved to its `PATHEXT` sibling
/// (for example `<dir>/opencode` -> `<dir>/opencode.cmd`) unless the path
/// itself is a PE executable. On Unix the path is checked as-is.
pub fn resolve_explicit_executable(path: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let pathext = env::var_os("PATHEXT");
        resolve_explicit_executable_with(path, pathext.as_deref(), true)
    }
    #[cfg(not(windows))]
    {
        resolve_explicit_executable_with(path, None, false)
    }
}

/// Builds a Tokio command that can launch `program` with `args` on this
/// platform. `.cmd`/`.bat` targets on Windows are wrapped in `cmd.exe`.
pub fn command_for(program: &OsStr, args: &[OsString]) -> Command {
    #[cfg(windows)]
    {
        let target = resolve_command_program(program);
        if is_batch_file(&target) {
            let mut command = Command::new(windows_cmd_exe());
            command.raw_arg(format!(
                " /D /V:OFF /S /C {}",
                build_cmd_tail(target.as_os_str(), args)
            ));
            return command;
        }
        let mut command = Command::new(&target);
        command.args(args);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new(program);
        command.args(args);
        command
    }
}

/// Standard-library counterpart of [`command_for`] for synchronous probes.
pub fn std_command_for(program: &OsStr, args: &[OsString]) -> std::process::Command {
    #[cfg(windows)]
    {
        let target = resolve_command_program(program);
        if is_batch_file(&target) {
            use std::os::windows::process::CommandExt;
            let mut command = std::process::Command::new(windows_cmd_exe());
            command.raw_arg(format!(
                " /D /V:OFF /S /C {}",
                build_cmd_tail(target.as_os_str(), args)
            ));
            return command;
        }
        let mut command = std::process::Command::new(&target);
        command.args(args);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = std::process::Command::new(program);
        command.args(args);
        command
    }
}

fn resolve_executable_with(
    binary: &str,
    path: Option<&OsStr>,
    pathext: Option<&OsStr>,
    windows: bool,
) -> Option<PathBuf> {
    let path = path?;
    if !windows {
        return env::split_paths(path)
            .map(|dir| dir.join(binary))
            .find(|candidate| is_unix_executable(candidate));
    }
    let extensions = windows_extension_order(pathext);
    if Path::new(binary).extension().is_some() {
        return env::split_paths(path)
            .map(|dir| dir.join(binary))
            .find(|candidate| is_runnable_windows_exact(candidate, &extensions));
    }
    for dir in env::split_paths(path) {
        for extension in &extensions {
            let candidate = if extension.is_empty() {
                dir.join(binary)
            } else {
                dir.join(format!("{binary}{extension}"))
            };
            if is_windows_candidate(&candidate, extension) {
                return Some(candidate);
            }
        }
    }
    None
}

fn resolve_explicit_executable_with(
    path: &Path,
    pathext: Option<&OsStr>,
    windows: bool,
) -> Option<PathBuf> {
    if !windows {
        return is_unix_executable(path).then(|| path.to_path_buf());
    }
    let extensions = windows_extension_order(pathext);
    if path.extension().is_some() {
        return is_runnable_windows_exact(path, &extensions).then(|| path.to_path_buf());
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = path.file_name()?.to_string_lossy();
    for extension in &extensions {
        let candidate = if extension.is_empty() {
            parent.join(stem.as_ref())
        } else {
            parent.join(format!("{stem}{extension}"))
        };
        if is_windows_candidate(&candidate, extension) {
            return Some(candidate);
        }
    }
    None
}

fn windows_extension_order(pathext: Option<&OsStr>) -> Vec<String> {
    let raw = pathext
        .and_then(OsStr::to_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_WINDOWS_PATHEXT);
    let mut parsed = Vec::new();
    for entry in raw.split(';') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = if trimmed.starts_with('.') {
            trimmed.to_ascii_lowercase()
        } else {
            format!(".{}", trimmed.to_ascii_lowercase())
        };
        if !parsed.contains(&normalized) {
            parsed.push(normalized);
        }
    }
    if parsed.is_empty() {
        for entry in DEFAULT_WINDOWS_PATHEXT.split(';') {
            parsed.push(entry.to_ascii_lowercase());
        }
    }
    let mut ordered = vec![".exe".to_string()];
    for extension in parsed {
        if !ordered.contains(&extension) {
            ordered.push(extension);
        }
    }
    // Extensionless entries are last and only accepted when they are PE files.
    ordered.push(String::new());
    ordered
}

fn is_windows_candidate(path: &Path, extension: &str) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    if extension.is_empty() {
        has_pe_header(path)
    } else {
        true
    }
}

fn is_runnable_windows_exact(path: &Path, extensions: &[String]) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    let extension = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_ascii_lowercase()))
        .unwrap_or_default();
    extensions
        .iter()
        .any(|allowed| !allowed.is_empty() && *allowed == extension)
        || has_pe_header(path)
}

fn has_pe_header(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0_u8; 2];
    file.read_exact(&mut magic).is_ok() && &magic == b"MZ"
}

fn is_unix_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(windows)]
fn resolve_command_program(program: &OsStr) -> PathBuf {
    let raw = Path::new(program);
    if raw.is_absolute() || raw.components().count() > 1 {
        resolve_explicit_executable(raw).unwrap_or_else(|| raw.to_path_buf())
    } else {
        resolve_executable(&program.to_string_lossy(), env::var_os("PATH").as_deref())
            .unwrap_or_else(|| raw.to_path_buf())
    }
}

#[cfg(windows)]
fn windows_cmd_exe() -> OsString {
    if let Some(comspec) = env::var_os("COMSPEC") {
        if Path::new(&comspec).is_file() {
            return comspec;
        }
    }
    if let Some(root) = env::var_os("SystemRoot") {
        let cmd = PathBuf::from(root).join("System32").join("cmd.exe");
        if cmd.is_file() {
            return cmd.into_os_string();
        }
    }
    OsString::from("cmd.exe")
}

#[cfg(windows)]
fn is_batch_file(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

#[cfg(any(windows, test))]
fn build_cmd_tail(program: &OsStr, args: &[OsString]) -> String {
    let mut command = escape_cmd_arg(&program.to_string_lossy());
    for arg in args {
        command.push(' ');
        command.push_str(&escape_cmd_arg(&arg.to_string_lossy()));
    }
    // `cmd /S` strips the first and last quote of the command string, so wrap
    // the whole command once more; the inner quoted program/args remain intact.
    format!("\"{command}\"")
}

#[cfg(any(windows, test))]
fn escape_cmd_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    let mut out = String::new();
    for (index, segment) in arg.split('%').enumerate() {
        if index > 0 {
            // `cmd` expands `%VAR%` even inside quotes; a caret outside the
            // quoted segment keeps the literal percent sign without leaking it.
            out.push_str("^%");
        }
        if segment.is_empty() {
            continue;
        }
        encode_cmd_segment(segment, &mut out);
    }
    out
}

#[cfg(any(windows, test))]
fn encode_cmd_segment(segment: &str, out: &mut String) {
    out.push('"');
    let mut backslashes = 0_usize;
    for ch in segment.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        if ch == '"' {
            // Double backslashes so the C runtime does not escape the quote,
            // then double the quote itself so `cmd` keeps its quote parity
            // while the target's argv parser still sees a literal quote.
            for _ in 0..backslashes * 2 {
                out.push('\\');
            }
            out.push_str("\"\"");
            backslashes = 0;
            continue;
        }
        for _ in 0..backslashes {
            out.push('\\');
        }
        out.push(ch);
        backslashes = 0;
    }
    // Double trailing backslashes so they do not escape the closing quote.
    for _ in 0..backslashes * 2 {
        out.push('\\');
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
            let path = env::temp_dir().join(format!(
                "tacet-executable-{label}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, name: &str, content: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

    #[test]
    fn windows_resolution_uses_pathext_and_ignores_extensionless_shell() {
        let dir = TempDir::new("pathext");
        let shell = dir.write("opencode", b"#!/bin/sh\nexit 0\n");
        let cmd = dir.write("opencode.cmd", b"@echo off\r\nexit /b 0\r\n");
        let _ps1 = dir.write("opencode.ps1", b"Write-Output 0\n");
        let path = env::join_paths([&dir.0]).unwrap();
        let resolved = resolve_executable_with(
            "opencode",
            Some(path.as_os_str()),
            Some(OsStr::new(PATHEXT)),
            true,
        );
        assert_eq!(resolved.as_deref(), Some(cmd.as_path()));
        assert_ne!(resolved.as_deref(), Some(shell.as_path()));

        fs::remove_file(&cmd).unwrap();
        fs::remove_file(dir.0.join("opencode.ps1")).unwrap();
        assert_eq!(
            resolve_executable_with(
                "opencode",
                Some(path.as_os_str()),
                Some(OsStr::new(PATHEXT)),
                true
            ),
            None,
            "extensionless non-PE files must never be selected"
        );
    }

    #[test]
    fn windows_resolution_prefers_exe_over_cmd_and_bat() {
        let dir = TempDir::new("preference");
        let bat = dir.write("opencode.bat", b"@echo off\r\n");
        let _cmd = dir.write("opencode.cmd", b"@echo off\r\n");
        let exe = dir.write("opencode.exe", b"MZ synthetic fixture");
        let path = env::join_paths([&dir.0]).unwrap();

        // Even if PATHEXT lists .CMD first, .EXE wins when both exist.
        let pathext = OsStr::new(".CMD;.EXE");
        assert_eq!(
            resolve_executable_with("opencode", Some(path.as_os_str()), Some(pathext), true),
            Some(exe.clone())
        );

        fs::remove_file(&exe).unwrap();
        fs::remove_file(dir.0.join("opencode.cmd")).unwrap();
        assert_eq!(
            resolve_executable_with(
                "opencode",
                Some(path.as_os_str()),
                Some(OsStr::new(PATHEXT)),
                true
            ),
            Some(bat)
        );
    }

    #[test]
    fn windows_resolution_accepts_extensionless_pe_and_explicit_sibling() {
        let dir = TempDir::new("pe");
        let pe = dir.write("opencode", b"MZ synthetic PE fixture");
        let path = env::join_paths([&dir.0]).unwrap();
        assert_eq!(
            resolve_executable_with(
                "opencode",
                Some(path.as_os_str()),
                Some(OsStr::new(PATHEXT)),
                true
            ),
            Some(pe.clone())
        );

        let explicit_dir = TempDir::new("explicit");
        explicit_dir.write("opencode", b"#!/bin/sh\nexit 0\n");
        let explicit_cmd = explicit_dir.write("opencode.cmd", b"@echo off\r\n");
        assert_eq!(
            resolve_explicit_executable_with(
                &explicit_dir.0.join("opencode"),
                Some(OsStr::new(PATHEXT)),
                true
            ),
            Some(explicit_cmd)
        );
        assert_eq!(
            resolve_explicit_executable_with(
                &explicit_dir.0.join("missing"),
                Some(OsStr::new(PATHEXT)),
                true
            ),
            None
        );
    }

    #[test]
    fn windows_resolution_honors_path_order_and_extension_fallback() {
        let first = TempDir::new("path-first");
        let second = TempDir::new("path-second");
        let first_bat = first.write("opencode.bat", b"@echo off\r\n");
        let second_exe = second.write("opencode.exe", b"MZ synthetic fixture");
        let path = env::join_paths([&first.0, &second.0]).unwrap();
        assert_eq!(
            resolve_executable_with(
                "opencode",
                Some(path.as_os_str()),
                Some(OsStr::new(PATHEXT)),
                true
            ),
            Some(first_bat)
        );
        fs::remove_file(first.0.join("opencode.bat")).unwrap();
        assert_eq!(
            resolve_executable_with(
                "opencode",
                Some(path.as_os_str()),
                Some(OsStr::new(PATHEXT)),
                true
            ),
            Some(second_exe)
        );
    }

    #[test]
    fn cmd_escaping_handles_spaces_quotes_metacharacters_and_percent() {
        let program = OsStr::new(r"C:\Program Files\npm\opencode.cmd");
        let args = vec![
            OsString::from("acp"),
            OsString::from("hello world & keep | safe < > ( ) ^"),
            OsString::from("quote\"inside"),
            OsString::from("path\\"),
            OsString::from("a\\\"b"),
            OsString::from("percent%PATH%value"),
            OsString::from(""),
        ];
        let tail = build_cmd_tail(program, &args);
        assert_eq!(
            tail,
            "\"\"C:\\Program Files\\npm\\opencode.cmd\" \"acp\" \"hello world & keep | safe < > ( ) ^\" \"quote\"\"inside\" \"path\\\\\" \"a\\\\\"\"b\" \"percent\"^%\"PATH\"^%\"value\" \"\"\""
        );
        assert_eq!(
            escape_cmd_arg("x\"& echo INJECTED&\""),
            "\"x\"\"& echo INJECTED&\"\"\""
        );
        assert_eq!(escape_cmd_arg("%"), "^%");
        assert_eq!(escape_cmd_arg(""), "\"\"");
        assert_eq!(
            build_cmd_tail(OsStr::new("opencode.cmd"), &[]),
            "\"\"opencode.cmd\"\""
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_batch_command_runs_and_does_not_inject_metacharacters() {
        let dir = TempDir::new("spawn");
        let script = dir.write("ok.cmd", b"@echo off\r\necho SAFE-MARKER\r\nexit /b 0\r\n");
        let mut command = command_for(
            script.as_os_str(),
            &[OsString::from("hello world & echo INJECTED")],
        );
        command.stdin(std::process::Stdio::null());
        let output = command.output().await.expect("batch fixture should spawn");
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stdout.contains("SAFE-MARKER"), "stdout: {stdout}");
        assert!(!stdout.contains("INJECTED"), "argument injected: {stdout}");
        assert!(!stderr.contains("INJECTED"), "argument injected: {stderr}");

        let check = dir.write(
            "check.cmd",
            b"@echo off\r\nif \"%~1\"==\"hello world\" exit /b 0\r\nexit /b 1\r\n",
        );
        let mut command = command_for(check.as_os_str(), &[OsString::from("hello world")]);
        command.stdin(std::process::Stdio::null());
        let output = command.output().await.expect("batch fixture should spawn");
        assert!(output.status.success(), "spaced argument was altered");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_driver_command_delivers_escaped_arguments_to_real_cmd_shim() {
        use crate::cli_runner::build_driver_command;
        use crate::{DriverConfig, DriverKind, DriverRunRequest};
        use std::collections::BTreeMap;

        let dir = TempDir::new("argv");
        let helper_src = dir.write(
            "args_dump.rs",
            br#"use std::env;
use std::fs;

fn main() {
    let out = env::var("TACET_ARGS_OUT").expect("output path");
    let args: Vec<String> = env::args().skip(1).collect();
    fs::write(out, args.join("\0")).expect("write argv");
}
"#,
        );
        let helper_exe = dir.0.join("args_dump.exe");
        let rustc = env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
        let compiled = std::process::Command::new(&rustc)
            .arg("--edition=2021")
            .arg("-o")
            .arg(&helper_exe)
            .arg(&helper_src)
            .output()
            .expect("rustc should be available for the helper fixture");
        assert!(
            compiled.status.success(),
            "helper compile failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );

        let script = dir.write(
            "dump.cmd",
            b"@echo off\r\n\"%TACET_ARGS_HELPER%\" %*\r\nexit /b %ERRORLEVEL%\r\n",
        );
        let expected: Vec<String> = [
            "hello world",
            "quote\"inside",
            "a & b",
            "percent%PATH%value",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let args = expected.clone();
        let args_out = dir.0.join("args.bin");
        let config = DriverConfig {
            kind: DriverKind::Opencode,
            executable: script.to_string_lossy().into_owned(),
            model: None,
            extra_args: Vec::new(),
            env: BTreeMap::from([
                (
                    "TACET_ARGS_HELPER".to_string(),
                    helper_exe.to_string_lossy().into_owned(),
                ),
                (
                    "TACET_ARGS_OUT".to_string(),
                    args_out.to_string_lossy().into_owned(),
                ),
            ]),
            sandbox: None,
        };
        let request = DriverRunRequest {
            prompt: "unused".to_string(),
            workdir: dir.0.clone(),
            model: None,
            session_id: None,
        };
        let command =
            build_driver_command(&config, &args, &request).expect("driver command should be built");
        let output = command
            .output()
            .await
            .expect("real .cmd shim should spawn via driver command");
        assert!(
            output.status.success(),
            "shim failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let raw = fs::read(&args_out).expect("helper should write received argv");
        let actual: Vec<String> = String::from_utf8(raw)
            .expect("argv must be UTF-8")
            .split('\0')
            .map(str::to_string)
            .collect();
        assert_eq!(actual, expected, "escaped argv was altered");
    }
}
