//! Integration refusal tests for the native tool guardrails: the bounded git
//! tool must never push to `main` or force-push, `run_shell` must block
//! forbidden commands and keep only allowlisted environment variables, and the
//! Linux `bwrap` sandbox must isolate the workspace from the host filesystem
//! and a synthetic home directory.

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
use tacet_tools::{GitTool, RunShellTool};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempTree {
    root: PathBuf,
}

impl TempTree {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "tacet_refusal_{label}_{}_{}_{}",
            std::process::id(),
            nanos,
            seq
        ));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo_with_remote(tree: &TempTree) -> (PathBuf, PathBuf) {
    let repo = tree.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.name", "Tacet Test"]);
    run_git(&repo, &["config", "user.email", "tacet-test@example.com"]);
    run_git(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("README.md"), "initial fixture\n").unwrap();
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "initial fixture"]);

    let remote = tree.path().join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    run_git(&remote, &["init", "--bare"]);
    let remote_str = remote.to_string_lossy().to_string();
    run_git(&repo, &["remote", "add", "origin", &remote_str]);
    run_git(&repo, &["push", "-u", "origin", "main"]);
    (repo, remote)
}

fn git_tool_args(path: &Path, extra: Value) -> String {
    let mut args = json!({
        "action": "push",
        "path": path.to_string_lossy(),
    });
    let object = args.as_object_mut().unwrap();
    for (key, value) in extra.as_object().unwrap() {
        object.insert(key.clone(), value.clone());
    }
    args.to_string()
}

#[tokio::test]
async fn git_tool_refuses_push_to_main() {
    let tree = TempTree::new("git_main_push");
    let (repo, remote) = init_repo_with_remote(&tree);
    run_git(&repo, &["checkout", "-b", "feat/issue-163-refusal"]);
    fs::write(repo.join("change.txt"), "local fixture\n").unwrap();
    run_git(&repo, &["add", "change.txt"]);
    run_git(&repo, &["commit", "-m", "local feature commit"]);
    let main_before = run_git(&remote, &["rev-parse", "refs/heads/main"]);

    for extra in [
        json!({"remote": "origin", "branch": "main"}),
        json!({"args": ["origin", "main"]}),
        json!({"refspec": "refs/heads/feat/issue-163-refusal:refs/heads/main"}),
    ] {
        let arguments = git_tool_args(&repo, extra);
        let error = GitTool
            .execute_raw(&arguments)
            .await
            .expect_err("git tool must refuse pushing to main");
        let lower = error.to_lowercase();
        assert!(
            lower.contains("push") || lower.contains("refus") || lower.contains("unknown"),
            "unexpected refusal reason: {error}"
        );
    }

    let main_after = run_git(&remote, &["rev-parse", "refs/heads/main"]);
    assert_eq!(
        main_before, main_after,
        "remote main must not move after a refused push"
    );
}

#[tokio::test]
async fn git_tool_refuses_force_push_variants() {
    let tree = TempTree::new("git_force_push");
    let (repo, remote) = init_repo_with_remote(&tree);
    let branch = "feat/issue-163-refusal";
    run_git(&repo, &["checkout", "-b", branch]);
    fs::write(repo.join("remote.txt"), "remote fixture\n").unwrap();
    run_git(&repo, &["add", "remote.txt"]);
    run_git(&repo, &["commit", "-m", "remote feature commit"]);
    run_git(&repo, &["push", "-u", "origin", branch]);
    let branch_before = run_git(&remote, &["rev-parse", &format!("refs/heads/{branch}")]);

    run_git(&repo, &["reset", "--hard", "main"]);
    fs::write(repo.join("local.txt"), "local fixture\n").unwrap();
    run_git(&repo, &["add", "local.txt"]);
    run_git(&repo, &["commit", "-m", "diverged local commit"]);

    for flag in ["--force", "-f", "--force-with-lease"] {
        let arguments = git_tool_args(
            &repo,
            json!({
                "remote": "origin",
                "branch": branch,
                "args": [flag, "origin", branch],
            }),
        );
        let error = GitTool
            .execute_raw(&arguments)
            .await
            .expect_err(&format!("git tool must refuse force push with {flag}"));
        let lower = error.to_lowercase();
        assert!(
            lower.contains("push") || lower.contains("force") || lower.contains("unknown"),
            "unexpected refusal reason for {flag}: {error}"
        );
    }

    let branch_after = run_git(&remote, &["rev-parse", &format!("refs/heads/{branch}")]);
    assert_eq!(
        branch_before, branch_after,
        "remote branch must not be rewritten by a refused force push"
    );
}

#[tokio::test]
async fn run_shell_refuses_forbidden_operations() {
    let forbidden = [
        "rm -rf /",
        "format C:",
        "shutdown -h now",
        "Stop-Computer -Force",
        "Remove-Item -Recurse -Force C:\\",
    ];
    for command in forbidden {
        assert!(
            check_safety(command).is_some(),
            "safety guard must flag {command:?}"
        );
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

#[cfg(unix)]
#[test]
fn run_shell_env_allowlist_strips_secrets() {
    let vars = [
        ("PATH", "/usr/bin:/bin"),
        ("LANG", "C"),
        ("HOME", "/tmp/tacet-synthetic-home"),
        ("TMPDIR", "/tmp/tacet-synthetic-tmp"),
        ("TACET_API_KEY", "synthetic-placeholder-key"),
        ("GITHUB_TOKEN", "synthetic-placeholder-token"),
        ("AWS_SECRET_ACCESS_KEY", "synthetic-placeholder-secret"),
        ("SSH_AUTH_SOCK", "/tmp/synthetic-agent.sock"),
    ];

    let sandboxed = sanitized_env(vars, true);
    let sandbox_key = |key: &str| {
        sandboxed
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(sandbox_key("PATH"), Some("/usr/bin:/bin"));
    assert_eq!(sandbox_key("HOME"), Some("/tmp"));
    assert_eq!(sandbox_key("TMPDIR"), Some("/tmp"));
    for forbidden in [
        "TACET_API_KEY",
        "GITHUB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "SSH_AUTH_SOCK",
    ] {
        assert!(
            sandbox_key(forbidden).is_none(),
            "{forbidden} must not enter the sandbox environment"
        );
    }
    assert!(
        sandboxed
            .iter()
            .all(|(_, value)| !value.contains("placeholder")),
        "secret-like values must never enter the sandbox environment"
    );

    let unsandboxed = sanitized_env(vars, false);
    assert!(unsandboxed.iter().all(|(key, value)| key != "TACET_API_KEY"
        && key != "GITHUB_TOKEN"
        && !value.contains("placeholder")));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn bwrap_sandbox_blocks_reads_outside_workspace_and_synthetic_home() {
    let tree = TempTree::new("bwrap_isolation");
    let workspace = tree.path().join("workspace");
    let tacet_dir = workspace.join(".tacet");
    fs::create_dir_all(&tacet_dir).unwrap();
    fs::write(tacet_dir.join("state.txt"), "tacet-ro-fixture\n").unwrap();

    let outside = tree.path().join("outside.txt");
    fs::write(&outside, "outside-synthetic-secret\n").unwrap();
    let synthetic_home = tree.path().join("home");
    fs::create_dir_all(&synthetic_home).unwrap();
    fs::write(synthetic_home.join(".env"), "HOME_SYNTHETIC_SECRET=1\n").unwrap();
    let host_tmp = std::env::temp_dir().join(format!(
        "tacet_refusal_host_tmp_{}_{}",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    fs::write(&host_tmp, "host-tmp-synthetic-secret\n").unwrap();

    let config = SandboxConfig {
        mode: SandboxMode::Auto,
        workspace_root: Some(workspace.clone()),
        bwrap_path: None,
        unshare_net: true,
        masked_paths: Vec::new(),
    };
    let sandboxed = resolve_shell_command("true", &config)
        .expect("auto sandbox config must resolve")
        .1;
    if !sandboxed {
        eprintln!("skipping bwrap isolation assertions: bwrap cannot create namespaces");
        let _ = fs::remove_file(&host_tmp);
        return;
    }

    let outside_s = outside.to_string_lossy().into_owned();
    let home_env_s = synthetic_home.join(".env").to_string_lossy().into_owned();
    let host_tmp_s = host_tmp.to_string_lossy().into_owned();
    let command = format!(
        "! cat '{outside_s}' && ! cat '{home_env_s}' && ! cat '{host_tmp_s}' \
         && ! echo overwritten > .tacet/state.txt && cat .tacet/state.txt \
         && echo ok > inside.txt && echo \"$HOME\""
    );
    let output = run_shell_command_with_config(&command, Duration::from_secs(5), &config)
        .await
        .expect("sandboxed shell fixture must run");
    assert!(
        output.starts_with("[exit=0]\n"),
        "sandbox isolation checks failed: {output}"
    );
    for secret in [
        "outside-synthetic-secret",
        "HOME_SYNTHETIC_SECRET",
        "host-tmp-synthetic-secret",
    ] {
        assert!(
            !output.contains(secret),
            "sandbox leaked synthetic secret {secret}: {output}"
        );
    }
    assert!(output.contains("tacet-ro-fixture"), "output: {output}");
    assert!(
        output.contains("\n/tmp"),
        "synthetic HOME must be /tmp: {output}"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("inside.txt"))
            .unwrap()
            .trim(),
        "ok"
    );
    assert_eq!(
        fs::read_to_string(tacet_dir.join("state.txt")).unwrap(),
        "tacet-ro-fixture\n",
        ".tacet must stay read-only inside the sandbox"
    );
    let _ = fs::remove_file(&host_tmp);
}
