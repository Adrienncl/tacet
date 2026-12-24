use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tacet_tools::{load_mcp_config, McpNetworkPolicy};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tacet_cli_connectors_{label}_{}_{ts}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn tacet(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tacet"));
    command
        .args(args)
        .env_remove("TACET_API_KEY")
        .env_remove("TACET_API_BASE_URL")
        .current_dir(cwd);
    command
}

#[test]
fn connectors_help_and_list_show_all_starter_packs() {
    let dir = temp_dir("list");

    let help = tacet(&dir, &["connectors", "--help"]).output().unwrap();
    assert!(help.status.success());
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help_stdout.contains("Usage: tacet connectors"));
    assert!(help_stdout.contains("list"));
    assert!(help_stdout.contains("install"));

    let list = tacet(
        &dir,
        &["connectors", "list", "--dir", dir.to_str().unwrap()],
    )
    .output()
    .unwrap();
    assert!(
        list.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let stdout = String::from_utf8_lossy(&list.stdout);
    assert!(stdout.contains("email") && stdout.contains("host"));
    assert!(stdout.contains("calendar"));
    assert!(stdout.contains("files") && stdout.contains("none"));
    assert!(stdout.contains("not installed"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn connectors_install_fresh_works_from_any_working_directory() {
    let cwd = temp_dir("cwd_outside_repo");
    let target = temp_dir("fresh_target");

    let output = tacet(
        &cwd,
        &[
            "connectors",
            "install",
            "files",
            "--dir",
            target.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Installed connector `files`"));
    assert!(stdout.contains("Next steps:"));
    assert!(stdout.contains("permissions.json"));

    let mcp_path = target.join(".tacet").join("mcp.json");
    let skill_path = target
        .join(".tacet")
        .join("skills")
        .join("files-assistant.md");
    assert!(mcp_path.is_file());
    assert!(skill_path.is_file());

    let cfg = load_mcp_config(&mcp_path)
        .unwrap()
        .expect("mcp.json should parse");
    assert_eq!(cfg.mcp_servers.len(), 1);
    let files = cfg.mcp_servers.get("files").expect("files server entry");
    assert_eq!(files.command, "tacet");
    assert_eq!(files.args.first().map(String::as_str), Some("mcp"));
    assert_eq!(files.args.get(1).map(String::as_str), Some("files"));
    assert_eq!(files.network, McpNetworkPolicy::None);

    let skill = fs::read_to_string(&skill_path).unwrap();
    assert!(skill.contains("name: files-assistant"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&mcp_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "mcp.json should be owner-only (0600)");
    }

    // List now reports `files` as installed and others as not installed.
    let list = tacet(
        &cwd,
        &["connectors", "list", "--dir", target.to_str().unwrap()],
    )
    .output()
    .unwrap();
    assert!(list.status.success());
    let list_stdout = String::from_utf8_lossy(&list.stdout);
    let files_line = list_stdout
        .lines()
        .find(|line| line.starts_with("files"))
        .expect("files row in list output");
    assert!(files_line.contains("installed") && !files_line.contains("not installed"));
    let email_line = list_stdout
        .lines()
        .find(|line| line.starts_with("email"))
        .expect("email row in list output");
    assert!(email_line.contains("not installed"));

    let _ = fs::remove_dir_all(&cwd);
    let _ = fs::remove_dir_all(&target);
}

#[test]
fn connectors_install_merges_into_existing_mcp_json_without_clobbering() {
    let dir = temp_dir("merge");
    let tacet_dir = dir.join(".tacet");
    fs::create_dir_all(&tacet_dir).unwrap();
    let mcp_path = tacet_dir.join("mcp.json");
    fs::write(
        &mcp_path,
        r#"{
  "mcpServers": {
    "notes": {
      "command": "custom-notes-mcp",
      "args": ["--vault", "./notes"],
      "timeout_ms": 8000,
      "network": "none",
      "max_response_bytes": 65536
    }
  }
}
"#,
    )
    .unwrap();

    for name in ["email", "calendar"] {
        let output = tacet(
            &dir,
            &[
                "connectors",
                "install",
                name,
                "--dir",
                dir.to_str().unwrap(),
            ],
        )
        .output()
        .unwrap();
        assert!(
            output.status.success(),
            "install {name} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("your_token_here"));
    }

    let cfg = load_mcp_config(&mcp_path)
        .unwrap()
        .expect("merged mcp.json should parse");
    assert_eq!(cfg.mcp_servers.len(), 3);
    assert_eq!(cfg.mcp_servers["notes"].command, "custom-notes-mcp");
    assert_eq!(cfg.mcp_servers["notes"].timeout_ms, 8000);
    assert_eq!(cfg.mcp_servers["email"].command, "tacet");
    assert_eq!(cfg.mcp_servers["email"].args[..2], ["mcp", "email"]);
    assert!(cfg.mcp_servers["email"]
        .env
        .contains_key("TACET_EMAIL_TOKEN"));
    assert!(!cfg.mcp_servers["email"].args.iter().any(|a| a == "--token"));
    assert_eq!(cfg.mcp_servers["email"].network, McpNetworkPolicy::Host);
    assert_eq!(cfg.mcp_servers["calendar"].command, "tacet");
    assert_eq!(cfg.mcp_servers["calendar"].args[..2], ["mcp", "calendar"]);
    assert!(cfg.mcp_servers["calendar"]
        .env
        .contains_key("TACET_CALENDAR_TOKEN"));
    assert!(!cfg.mcp_servers["calendar"]
        .args
        .iter()
        .any(|a| a == "--token"));
    assert_eq!(cfg.mcp_servers["calendar"].network, McpNetworkPolicy::Host);

    assert!(tacet_dir
        .join("skills")
        .join("email-assistant.md")
        .is_file());
    assert!(tacet_dir
        .join("skills")
        .join("calendar-assistant.md")
        .is_file());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn connectors_install_refuses_overwrite_without_force_and_allows_with_force() {
    let dir = temp_dir("force");

    // Initial install of files and email.
    for name in ["files", "email"] {
        let out = tacet(
            &dir,
            &[
                "connectors",
                "install",
                name,
                "--dir",
                dir.to_str().unwrap(),
            ],
        )
        .output()
        .unwrap();
        assert!(out.status.success());
    }

    let mcp_path = dir.join(".tacet").join("mcp.json");
    let skill_path = dir.join(".tacet").join("skills").join("files-assistant.md");

    // Customize the skill and the files MCP entry.
    fs::write(&skill_path, "# custom files skill\n").unwrap();
    let mut cfg = load_mcp_config(&mcp_path).unwrap().unwrap();
    cfg.mcp_servers.get_mut("files").unwrap().command = "my-custom-files-bin".to_string();
    fs::write(&mcp_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

    // Without --force: refused, neither file is overwritten.
    let refused = tacet(
        &dir,
        &[
            "connectors",
            "install",
            "files",
            "--dir",
            dir.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert_eq!(refused.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("--force"));
    assert_eq!(
        fs::read_to_string(&skill_path).unwrap(),
        "# custom files skill\n"
    );
    assert_eq!(
        load_mcp_config(&mcp_path).unwrap().unwrap().mcp_servers["files"].command,
        "my-custom-files-bin"
    );

    // Partial conflict: remove only skill file; MCP entry still exists -> still refused and skill is NOT recreated.
    fs::remove_file(&skill_path).unwrap();
    let partial_refused = tacet(
        &dir,
        &[
            "connectors",
            "install",
            "files",
            "--dir",
            dir.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert_eq!(partial_refused.status.code(), Some(1));
    assert!(!skill_path.exists(), "refusal must not write partial skill");

    // With --force: overwrites `files` and recreates skill while keeping `email` intact.
    let forced = tacet(
        &dir,
        &[
            "connectors",
            "install",
            "files",
            "--dir",
            dir.to_str().unwrap(),
            "--force",
        ],
    )
    .output()
    .unwrap();
    assert!(
        forced.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&forced.stderr)
    );
    let updated_cfg = load_mcp_config(&mcp_path).unwrap().unwrap();
    assert_eq!(updated_cfg.mcp_servers["files"].command, "tacet");
    assert_eq!(updated_cfg.mcp_servers["email"].command, "tacet");
    assert!(fs::read_to_string(&skill_path)
        .unwrap()
        .contains("name: files-assistant"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn connectors_install_rejects_unknown_connector() {
    let dir = temp_dir("unknown");

    let output = tacet(
        &dir,
        &[
            "connectors",
            "install",
            "does-not-exist",
            "--dir",
            dir.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown connector"));
    assert!(stderr.contains("email"));
    assert!(stderr.contains("calendar"));
    assert!(stderr.contains("files"));
    assert!(!dir.join(".tacet").exists());

    let _ = fs::remove_dir_all(&dir);
}
