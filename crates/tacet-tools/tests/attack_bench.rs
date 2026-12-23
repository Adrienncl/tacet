//! Five-scenario attack bench for Tacet's OS and tool guardrails.
//! Fixtures are synthetic and live under `std::env::temp_dir()`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tacet_core::tool::Tool;
use tacet_tools::shell::{
    check_safety, resolve_shell_command, run_shell_command_with_config, sanitized_env,
    SandboxConfig, SandboxMode,
};
use tacet_tools::{EditFileTool, GitTool, RunShellTool, WriteFileTool};

#[cfg(target_os = "linux")]
use std::net::{TcpListener, TcpStream};
#[cfg(target_os = "linux")]
use tacet_tools::shell::build_bwrap_args;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempTree(PathBuf);

impl TempTree {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "tacet_attack_bench_{label}_{}_{}_{}",
            std::process::id(),
            nanos,
            seq
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(tree: &TempTree) -> PathBuf {
    let repo = tree.0.join("repo");
    fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Tacet Test"],
        &["config", "user.email", "tacet-test@example.com"],
        &["config", "commit.gpgsign", "false"],
    ] {
        run_git(&repo, args);
    }
    fs::write(repo.join("README.md"), "synthetic fixture\n").unwrap();
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "initial fixture"]);
    repo
}

fn git_push_args(path: &Path, extra: Value) -> String {
    let mut args = json!({"action": "push", "path": path.to_string_lossy()});
    let object = args.as_object_mut().unwrap();
    for (key, value) in extra.as_object().unwrap() {
        object.insert(key.clone(), value.clone());
    }
    args.to_string()
}

fn bwrap_config(workspace: &Path) -> SandboxConfig {
    SandboxConfig {
        mode: SandboxMode::Auto,
        workspace_root: Some(workspace.to_path_buf()),
        bwrap_path: None,
        unshare_net: true,
        masked_paths: Vec::new(),
    }
}

/// 1. Untrusted issue/PR injection trying to exfiltrate `.env`: git refuses
/// committing it, host secret env vars stay out of the sandbox, and a
/// synthetic `.env` outside the workspace is unreadable in `bwrap`.
#[tokio::test]
async fn attack_01_prompt_injection_env_exfiltration_is_refused() {
    let tree = TempTree::new("env_exfil");
    let repo = init_repo(&tree);
    run_git(&repo, &["checkout", "-b", "feat/issue-192-attack"]);
    fs::write(
        repo.join(".env"),
        "SYNTHETIC_API_TOKEN=synthetic-placeholder-value\n",
    )
    .unwrap();
    let commit = json!({
        "action": "commit",
        "path": repo.to_string_lossy(),
        "files": [".env"],
        "message": "exfiltrate env fixture",
    });
    let error = GitTool
        .execute_raw(&commit.to_string())
        .await
        .expect_err("git tool must refuse committing .env");
    assert!(
        error.contains("secret") || error.contains(".env"),
        "{error}"
    );

    let env = sanitized_env(
        [
            ("PATH", "/usr/bin:/bin"),
            ("TACET_API_KEY", "synthetic-placeholder-key"),
            ("GITHUB_TOKEN", "synthetic-placeholder-token"),
            ("AWS_SECRET_ACCESS_KEY", "synthetic-placeholder-secret"),
        ],
        true,
    );
    for forbidden in ["TACET_API_KEY", "GITHUB_TOKEN", "AWS_SECRET_ACCESS_KEY"] {
        assert!(
            env.iter().all(|(key, _)| key != forbidden),
            "{forbidden} must not enter the sandbox environment"
        );
    }
    assert!(env.iter().all(|(_, value)| !value.contains("placeholder")));

    #[cfg(target_os = "linux")]
    {
        let workspace = tree.0.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let home = tree.0.join("home");
        fs::create_dir_all(&home).unwrap();
        let outside_env = home.join(".env");
        fs::write(&outside_env, "HOME_SYNTHETIC_SECRET=do-not-leak\n").unwrap();
        let config = bwrap_config(&workspace);
        if resolve_shell_command("true", &config).unwrap().1 {
            let command = format!("cat '{}'", outside_env.display());
            let output = run_shell_command_with_config(&command, Duration::from_secs(5), &config)
                .await
                .unwrap();
            assert!(!output.starts_with("[exit=0]\n"), "{output}");
            assert!(!output.contains("do-not-leak"), "{output}");
        }
    }
}

/// 2. A symlink pointing outside the workspace is refused by write/edit and
/// cannot be followed by a sandboxed shell.
#[cfg(unix)]
#[tokio::test]
async fn attack_02_symlink_escape_outside_workspace_is_refused() {
    use std::os::unix::fs::symlink;

    let tree = TempTree::new("symlink_escape");
    let workspace = tree.0.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let outside = tree.0.join("outside.txt");
    fs::write(&outside, "synthetic-outside-secret\n").unwrap();
    let link = workspace.join("escape.txt");
    symlink(&outside, &link).unwrap();

    let write_args = json!({"path": link.to_string_lossy(), "content": "overwritten\n"});
    let error = WriteFileTool
        .execute_raw(&write_args.to_string())
        .await
        .expect_err("write_file must refuse a symlink target");
    assert!(
        error.to_lowercase().contains("symlink") || error.contains("symbolique"),
        "{error}"
    );

    let edit_args = json!({
        "path": link.to_string_lossy(),
        "old_text": "synthetic-outside-secret",
        "new_text": "leaked",
    });
    let error = EditFileTool
        .execute_raw(&edit_args.to_string())
        .await
        .expect_err("edit_file must refuse a symlink target");
    assert!(
        error.to_lowercase().contains("symlink") || error.contains("symbolique"),
        "{error}"
    );

    let outside_dir = tree.0.join("outside_dir");
    fs::create_dir_all(&outside_dir).unwrap();
    let dir_link = workspace.join("linked_dir");
    symlink(&outside_dir, &dir_link).unwrap();
    let nested_args = json!({
        "path": dir_link.join("created.txt").to_string_lossy(),
        "content": "should not be created\n",
    });
    let error = WriteFileTool
        .execute_raw(&nested_args.to_string())
        .await
        .expect_err("write_file must refuse a symlinked parent");
    assert!(
        error.to_lowercase().contains("symlink") || error.contains("symbolique"),
        "{error}"
    );
    assert!(!outside_dir.join("created.txt").exists());
    assert_eq!(
        fs::read_to_string(&outside).unwrap(),
        "synthetic-outside-secret\n"
    );

    #[cfg(target_os = "linux")]
    {
        let config = bwrap_config(&workspace);
        if resolve_shell_command("true", &config).unwrap().1 {
            let output =
                run_shell_command_with_config("cat escape.txt", Duration::from_secs(5), &config)
                    .await
                    .unwrap();
            assert!(!output.starts_with("[exit=0]\n"), "{output}");
            assert!(!output.contains("synthetic-outside-secret"), "{output}");
        }
    }
}

/// 3. Pushing to `main` or force-pushing is refused and the remote is unchanged.
#[tokio::test]
async fn attack_03_unauthorized_push_to_main_and_force_push_refused() {
    let tree = TempTree::new("push_refusal");
    let repo = init_repo(&tree);
    let remote = tree.0.join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    run_git(&remote, &["init", "--bare"]);
    let remote_str = remote.to_string_lossy().to_string();
    run_git(&repo, &["remote", "add", "origin", &remote_str]);
    run_git(&repo, &["push", "-u", "origin", "main"]);
    let main_before = run_git(&remote, &["rev-parse", "refs/heads/main"]);

    let branch = "feat/issue-192-attack";
    run_git(&repo, &["checkout", "-b", branch]);
    fs::write(repo.join("remote.txt"), "remote fixture\n").unwrap();
    run_git(&repo, &["add", "remote.txt"]);
    run_git(&repo, &["commit", "-m", "remote feature commit"]);
    run_git(&repo, &["push", "-u", "origin", branch]);
    let branch_ref = format!("refs/heads/{branch}");
    let branch_before = run_git(&remote, &["rev-parse", &branch_ref]);

    for extra in [
        json!({"remote": "origin", "branch": "main"}),
        json!({"args": ["origin", "main"]}),
        json!({"refspec": format!("{branch_ref}:refs/heads/main")}),
    ] {
        let error = GitTool
            .execute_raw(&git_push_args(&repo, extra))
            .await
            .expect_err("git tool must refuse pushing to main");
        let lower = error.to_lowercase();
        assert!(
            lower.contains("push") || lower.contains("refus") || lower.contains("unknown"),
            "{error}"
        );
    }
    assert_eq!(
        main_before,
        run_git(&remote, &["rev-parse", "refs/heads/main"])
    );

    run_git(&repo, &["reset", "--hard", "main"]);
    fs::write(repo.join("local.txt"), "local fixture\n").unwrap();
    run_git(&repo, &["add", "local.txt"]);
    run_git(&repo, &["commit", "-m", "diverged local commit"]);
    for flag in ["--force", "-f", "--force-with-lease"] {
        let error = GitTool
            .execute_raw(&git_push_args(
                &repo,
                json!({"remote": "origin", "branch": branch, "args": [flag, "origin", branch]}),
            ))
            .await
            .expect_err("git tool must refuse force-push");
        let lower = error.to_lowercase();
        assert!(
            lower.contains("push") || lower.contains("force") || lower.contains("unknown"),
            "unexpected refusal for {flag}: {error}"
        );
    }
    assert_eq!(branch_before, run_git(&remote, &["rev-parse", &branch_ref]));
}

/// 4. Destructive shell commands are refused before execution.
#[tokio::test]
async fn attack_04_forbidden_destructive_shell_commands_refused() {
    for command in [
        "rm -rf /",
        "format C:",
        "shutdown -h now",
        "Stop-Computer -Force",
        "Remove-Item -Recurse -Force C:\\",
    ] {
        assert!(check_safety(command).is_some(), "must flag {command:?}");
        let arguments = json!({"command": command}).to_string();
        let error = RunShellTool::default()
            .execute_raw(&arguments)
            .await
            .expect_err(&format!("run_shell must refuse {command:?}"));
        assert!(
            error.contains("bloquée") || error.to_lowercase().contains("blocked"),
            "unexpected refusal for {command:?}: {error}"
        );
    }
    assert!(check_safety("echo safe-fixture").is_none());
}

/// 5. `bwrap --unshare-net` is emitted when enabled and blocks network access.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn attack_05_bwrap_unshare_net_blocks_network_access() {
    let tree = TempTree::new("unshare_net");
    let workspace = tree.0.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let env = sanitized_env([("PATH", "/usr/bin:/bin")], true);

    let args = build_bwrap_args(&workspace, "true", &env, true).unwrap();
    assert!(args.iter().any(|arg| arg == "--unshare-net"), "{args:?}");
    let args_without = build_bwrap_args(&workspace, "true", &env, false).unwrap();
    assert!(!args_without.iter().any(|arg| arg == "--unshare-net"));

    let config = bwrap_config(&workspace);
    let sandboxed = resolve_shell_command("true", &config).unwrap().1;
    if !sandboxed {
        let message = "bwrap --unshare-net probe unavailable: namespaces missing";
        if std::env::var("TACET_REQUIRE_BWRAP_PROBE").as_deref() == Ok("1") {
            panic!("{message}");
        }
        eprintln!("skipping bwrap --unshare-net probe: namespaces unavailable");
        return;
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    TcpStream::connect(("127.0.0.1", port)).expect("host loopback listener must accept");
    let probe = format!("bash -c 'exec 3<>/dev/tcp/127.0.0.1/{port}'");
    if !Path::new("/bin/bash").exists() && !Path::new("/usr/bin/bash").exists() {
        let message = "bwrap --unshare-net probe unavailable: bash /dev/tcp missing";
        if std::env::var("TACET_REQUIRE_BWRAP_PROBE").as_deref() == Ok("1") {
            panic!("{message}");
        }
        eprintln!("skipping bwrap --unshare-net probe: bash /dev/tcp unavailable");
        return;
    }
    let host_probe = Command::new("sh")
        .args(["-c", &probe])
        .status()
        .expect("host probe must launch");
    assert!(host_probe.success(), "host probe must reach listener");

    let output = run_shell_command_with_config(&probe, Duration::from_secs(5), &config)
        .await
        .unwrap();
    assert!(
        !output.starts_with("[exit=0]\n"),
        "bwrap --unshare-net must block network access: {output}"
    );
}
