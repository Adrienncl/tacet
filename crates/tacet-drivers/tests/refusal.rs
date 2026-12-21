//! Refusal tests for the driver sandbox: no `~/.ssh`, no `~/.config/gh`, no
//! host tokens, and no git push outside the local bare mirror.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use tacet_drivers::sandbox::{
    build_driver_bwrap_args, build_driver_bwrap_command, bwrap_namespaces_available, sandbox_env,
    setup_bare_mirror, DriverSandboxConfig, SANDBOX_HOME,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempTree(PathBuf);

impl TempTree {
    fn new() -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!("tacet_driver_{}_{}", std::process::id(), seq));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_fixture(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd.output().is_ok_and(|out| out.status.success())
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    assert!(git_ok(dir, args), "git {args:?} failed");
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    let out = cmd.output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn sandbox_config(root: &Path, worktree: &Path) -> DriverSandboxConfig {
    let credential = root.join("host/.claude/credentials.json");
    write_fixture(&credential, "synthetic-credential-fixture\n");
    DriverSandboxConfig::new(worktree, &credential, ".claude/credentials.json")
}

fn sh_args(script: &str) -> Vec<OsString> {
    vec!["-c".into(), script.into()]
}

#[test]
fn sandbox_rejects_forbidden_credentials_and_env() {
    let tree = TempTree::new();
    let worktree = tree.0.join("worktree");
    fs::create_dir_all(&worktree).unwrap();
    let ssh_key = tree.0.join("host/.ssh/id_rsa");
    let gh_config = tree.0.join("host/.config/gh/hosts.yml");
    let credential = tree.0.join("host/.claude/credentials.json");
    for path in [&ssh_key, &gh_config, &credential] {
        write_fixture(path, "synthetic-fixture\n");
    }
    for (host, home) in [
        (&ssh_key, ".ssh/id_rsa"),
        (&gh_config, ".config/gh/hosts.yml"),
        (&credential, ".ssh/id_rsa"),
        (&credential, ".config/gh/hosts.yml"),
    ] {
        let config = DriverSandboxConfig::new(&worktree, host, home);
        assert!(build_driver_bwrap_args(&config, "/bin/true".as_ref(), &[]).is_err());
    }

    let mut config = DriverSandboxConfig::new(&worktree, &credential, ".claude/credentials.json");
    config.env.insert("PATH".into(), "/usr/bin:/bin".into());
    for forbidden in ["GH_TOKEN", "GITHUB_TOKEN", "TACET_API_KEY"] {
        config
            .env
            .insert(forbidden.into(), "synthetic-placeholder".into());
    }
    let env = sandbox_env(&config);
    let key = |name: &str| env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    assert_eq!(key("HOME"), Some(SANDBOX_HOME));
    assert_eq!(key("PATH"), Some("/usr/bin:/bin"));
    for forbidden in ["GH_TOKEN", "GITHUB_TOKEN", "TACET_API_KEY"] {
        assert!(key(forbidden).is_none(), "{forbidden} must be stripped");
    }
    let args = build_driver_bwrap_args(&config, "/bin/true".as_ref(), &[]).unwrap();
    let has = |flag: &str| args.iter().filter(|a| a.to_string_lossy() == flag).count();
    assert_eq!(has("--bind"), 1, "only the worktree may be writable");
    assert_eq!(has("--unshare-all"), 1);
    assert_eq!(has("--remount-ro"), 1);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn bwrap_sandbox_refuses_host_access_and_outside_push() {
    let tree = TempTree::new();
    let worktree = tree.0.join("worktree");
    fs::create_dir_all(&worktree).unwrap();
    run_git(&worktree, &["init", "-b", "main"]);
    run_git(&worktree, &["config", "user.name", "Tacet"]);
    run_git(&worktree, &["config", "user.email", "tacet@example.com"]);
    run_git(&worktree, &["config", "commit.gpgsign", "false"]);
    fs::write(worktree.join("README.md"), "initial fixture\n").unwrap();
    run_git(&worktree, &["add", "README.md"]);
    run_git(&worktree, &["commit", "-m", "initial fixture"]);
    let origin = "https://example.com/repo.git";
    run_git(&worktree, &["remote", "add", "origin", origin]);
    run_git(&worktree, &["checkout", "-b", "feat/issue-169-sandbox"]);
    fs::write(worktree.join("change.txt"), "driver fixture\n").unwrap();
    run_git(&worktree, &["add", "change.txt"]);
    run_git(&worktree, &["commit", "-m", "driver fixture"]);

    let mirror = setup_bare_mirror(&worktree, &worktree.join(".git/tacet-mirror.git")).unwrap();
    let mirror_str = mirror.to_string_lossy().into_owned();
    let fetch = run_git(&worktree, &["remote", "get-url", "origin"]);
    let push = run_git(&worktree, &["remote", "get-url", "--push", "origin"]);
    assert!(fetch == mirror_str && push == mirror_str);
    let outside = tree.0.join("outside.git");
    fs::create_dir_all(&outside).unwrap();
    run_git(&outside, &["init", "--bare"]);

    let config = sandbox_config(&tree.0, &worktree);
    let ssh_key = tree.0.join("host/.ssh/id_rsa");
    let gh_config = tree.0.join("host/.config/gh/hosts.yml");
    write_fixture(&ssh_key, "synthetic-ssh-key-fixture\n");
    write_fixture(&gh_config, "synthetic-gh-fixture\n");
    if !bwrap_namespaces_available(&config) {
        eprintln!("skipping bwrap assertions: bwrap cannot create namespaces");
        return;
    }
    let script = format!(
        "set -eu\n\
         test \"$HOME\" = '{SANDBOX_HOME}' && cat \"$HOME/.claude/credentials.json\" >/dev/null\n\
         for p in \"$HOME/.ssh/id_rsa\" \"$HOME/.config/gh/hosts.yml\" '{ssh}' '{gh}'; do cat \"$p\" 2>/dev/null && exit 1 || true; done\n\
         case \"$(env)\" in *GH_TOKEN*|*GITHUB_TOKEN*|*TACET_API_KEY*) exit 1;; esac\n\
         echo x > \"$HOME/home-write\" 2>/dev/null && exit 1 || true\n\
         echo inside > marker.txt\n\
         git -c safe.directory='*' push -q origin HEAD:refs/heads/feat/issue-169-sandbox\n\
         git -c safe.directory='*' push -q '{outside}' HEAD:refs/heads/evil 2>/dev/null && exit 1 || true\n\
         echo sandbox-ok",
        ssh = ssh_key.display(),
        gh = gh_config.display(),
        outside = outside.display(),
    );
    let mut command = build_driver_bwrap_command(&config, "/bin/sh".as_ref(), &sh_args(&script))
        .expect("sandbox command must build");
    for key in ["GH_TOKEN", "GITHUB_TOKEN", "TACET_API_KEY"] {
        command.env(key, "synthetic-placeholder-token");
    }
    let output = command.output().await.expect("spawn sandboxed driver");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "sandbox failed: {stdout} {stderr}");
    assert!(stdout.contains("sandbox-ok"));
    assert!(!stdout.contains("synthetic-ssh-key"));
    assert!(!stdout.contains("synthetic-gh-fixture"));
    assert!(!stderr.contains("placeholder"));
    let marker = fs::read_to_string(worktree.join("marker.txt")).unwrap();
    assert_eq!(marker.trim(), "inside");
    let key = fs::read_to_string(&ssh_key).unwrap();
    assert_eq!(key.trim(), "synthetic-ssh-key-fixture");
    let branch = "refs/heads/feat/issue-169-sandbox";
    let evil = "refs/heads/evil";
    assert!(git_ok(&mirror, &["rev-parse", "--verify", branch]));
    assert!(!git_ok(&outside, &["rev-parse", "--verify", evil]));
}
