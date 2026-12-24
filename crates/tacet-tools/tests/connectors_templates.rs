//! Integration tests validating every everyday connector starter template
//! under `templates/connectors/` through Tacet's real MCP config loader and
//! skill loader to prevent schema drift and privacy/guardrail regressions.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use tacet_core::skills::{discover_skills, load_skill, SKILLS_DIR};
use tacet_tools::mcp::MAX_RESPONSE_BYTES;
use tacet_tools::{load_mcp_config, McpConfig, McpNetworkPolicy, ReadSkillTool, Tool};

const MAX_TIMEOUT_MS: u64 = 120_000;
const EXPECTED_PACKS: &[(&str, &str, McpNetworkPolicy)] = &[
    ("email", "email-assistant", McpNetworkPolicy::Host),
    ("calendar", "calendar-assistant", McpNetworkPolicy::Host),
    ("files", "files-assistant", McpNetworkPolicy::None),
];

fn templates_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("templates/connectors")
}

fn temp_workspace(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tacet-connectors-test-{label}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(SKILLS_DIR)).expect("create temp .tacet/skills");
    dir
}

fn assert_no_privacy_leaks(path: &Path, content: &str) {
    for forbidden in [
        "/home/",
        "/Users/",
        "C:\\Users\\",
        "sk-",
        "ghp_",
        "github_pat_",
        "AIza",
        "BEGIN PRIVATE KEY",
        "BEGIN RSA PRIVATE KEY",
        "BEGIN OPENSSH PRIVATE KEY",
    ] {
        assert!(
            !content.contains(forbidden),
            "template '{}' must not contain forbidden pattern '{forbidden}'",
            path.display()
        );
    }
}

#[test]
fn starter_mcp_templates_parse_validate_and_enforce_bounds() {
    let root = templates_root();
    assert!(
        root.is_dir(),
        "templates/connectors directory must exist at '{}'",
        root.display()
    );

    let mut discovered_packs = Vec::new();
    for entry in fs::read_dir(&root).expect("read templates/connectors") {
        let entry = entry.expect("dir entry");
        if entry.path().is_dir() {
            discovered_packs.push(entry.file_name().to_string_lossy().to_string());
        }
    }
    discovered_packs.sort();

    let mut expected_names: Vec<String> = EXPECTED_PACKS
        .iter()
        .map(|(pack, _, _)| (*pack).to_string())
        .collect();
    expected_names.sort();
    assert_eq!(
        discovered_packs, expected_names,
        "every starter pack under templates/connectors/ must be covered by this test"
    );

    let mut merged_servers = BTreeMap::new();

    for (pack, _skill_name, expected_network) in EXPECTED_PACKS {
        let mcp_path = root.join(pack).join("mcp.json");
        assert!(
            mcp_path.is_file(),
            "missing MCP config template '{}'",
            mcp_path.display()
        );

        let raw = fs::read_to_string(&mcp_path).expect("read mcp.json");
        assert_no_privacy_leaks(&mcp_path, &raw);

        let config = load_mcp_config(&mcp_path)
            .unwrap_or_else(|err| panic!("failed to load '{}': {err}", mcp_path.display()))
            .unwrap_or_else(|| panic!("expected Some(McpConfig) for '{}'", mcp_path.display()));

        assert!(
            !config.mcp_servers.is_empty(),
            "'{}' must declare at least one MCP server",
            mcp_path.display()
        );

        for (server_name, server) in &config.mcp_servers {
            server.validate().unwrap_or_else(|err| {
                panic!(
                    "server '{server_name}' in '{}' failed validation: {err}",
                    mcp_path.display()
                )
            });
            assert_eq!(
                server.command, "tacet",
                "server '{server_name}' in pack '{pack}' must use the built-in tacet binary"
            );
            assert!(
                server.args.len() >= 2 && server.args[0] == "mcp" && server.args[1] == *pack,
                "server '{server_name}' in pack '{pack}' must invoke `tacet mcp {pack}`: {:?}",
                server.args
            );
            assert!(
                !server.args.iter().any(|arg| arg == "--token"),
                "server '{server_name}' in pack '{pack}' must never pass --token on argv"
            );
            assert!(
                (1..=MAX_TIMEOUT_MS).contains(&server.timeout_ms),
                "server '{server_name}' timeout_ms {} out of bounds",
                server.timeout_ms
            );
            assert!(
                (1..=MAX_RESPONSE_BYTES).contains(&server.max_response_bytes),
                "server '{server_name}' max_response_bytes {} out of bounds",
                server.max_response_bytes
            );
            assert_eq!(
                server.network, *expected_network,
                "server '{server_name}' in pack '{pack}' has unexpected network policy"
            );

            #[cfg(target_os = "linux")]
            if *expected_network == McpNetworkPolicy::None {
                let bwrap_args =
                    tacet_tools::mcp::build_mcp_bwrap_args(Path::new("."), server, &[])
                        .expect("build bwrap args for offline MCP server");
                let rendered: Vec<String> = bwrap_args
                    .iter()
                    .map(|arg| arg.to_string_lossy().to_string())
                    .collect();
                assert!(
                    rendered.iter().any(|arg| arg == "--unshare-net"),
                    "offline server '{server_name}' must run with --unshare-net"
                );
            }

            let prev = merged_servers.insert(server_name.clone(), server.clone());
            assert!(
                prev.is_none(),
                "duplicate server name '{server_name}' across starter templates"
            );
        }
    }

    // Verify all starter packs can be merged cleanly into a single `.tacet/mcp.json`.
    let workspace = temp_workspace("merged-mcp");
    let merged_path = workspace.join(".tacet/mcp.json");
    let merged_json = serde_json::to_string_pretty(&McpConfig {
        mcp_servers: merged_servers,
    })
    .expect("serialize merged McpConfig");
    fs::write(&merged_path, merged_json).expect("write merged mcp.json");

    let reloaded = load_mcp_config(&merged_path)
        .expect("reload merged mcp.json")
        .expect("merged mcp.json must be Some");
    assert_eq!(reloaded.mcp_servers.len(), EXPECTED_PACKS.len());
    let _ = fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn starter_skill_templates_discover_load_and_require_human_approval() {
    let root = templates_root();
    let workspace = temp_workspace("skills");
    let skills_dir = workspace.join(SKILLS_DIR);

    let mut expected_contents = BTreeMap::new();
    for (pack, expected_skill_name, _) in EXPECTED_PACKS {
        let pack_dir = root.join(pack);
        let mut md_files: Vec<PathBuf> = fs::read_dir(&pack_dir)
            .expect("read starter pack directory")
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("md"))
            .collect();
        md_files.sort();
        assert_eq!(
            md_files.len(),
            1,
            "pack '{pack}' should contain exactly one skill markdown file"
        );

        let src = &md_files[0];
        let content = fs::read_to_string(src).expect("read skill template");
        assert_no_privacy_leaks(src, &content);
        assert!(
            content.to_ascii_lowercase().contains("human approval"),
            "skill '{}' must explicitly require human approval before mutating actions",
            src.display()
        );

        let file_name = src.file_name().expect("skill file name");
        fs::write(skills_dir.join(file_name), &content).expect("copy skill into temp workspace");
        expected_contents.insert((*expected_skill_name).to_string(), content);
    }

    let discovered = discover_skills(&workspace);
    assert_eq!(
        discovered.len(),
        EXPECTED_PACKS.len(),
        "all starter skills must be discovered by tacet_core::skills::discover_skills"
    );

    let read_skill_tool = ReadSkillTool::in_dir(&workspace);
    for summary in &discovered {
        assert!(
            expected_contents.contains_key(&summary.name),
            "unexpected discovered skill name '{}'",
            summary.name
        );
        assert!(
            !summary.summary.is_empty() && summary.summary != "(no description)",
            "skill '{}' must provide a meaningful frontmatter description",
            summary.name
        );
        assert!(
            summary.summary.chars().count() <= 160,
            "skill '{}' summary must fit within 160 chars",
            summary.name
        );

        let loaded = load_skill(&workspace, &summary.name)
            .unwrap_or_else(|err| panic!("load_skill('{}') failed: {err}", summary.name));
        assert_eq!(
            loaded, expected_contents[&summary.name],
            "loaded skill '{}' must match template verbatim",
            summary.name
        );

        let tool_args = serde_json::json!({ "name": summary.name }).to_string();
        let tool_output = read_skill_tool
            .execute_raw(&tool_args)
            .await
            .unwrap_or_else(|err| panic!("ReadSkillTool('{}') failed: {err}", summary.name));
        assert_eq!(tool_output, expected_contents[&summary.name]);
    }

    let _ = fs::remove_dir_all(&workspace);
}
