//! Everyday connector starter pack management (`tacet connectors`).
//!
//! Embeds the curated starter connector templates (`email`, `calendar`, `files`)
//! via `include_str!` so `tacet connectors list` and `tacet connectors install`
//! work from any working directory, including precompiled release binaries.

use std::fs;
use std::path::{Path, PathBuf};

use tacet_tools::{load_mcp_config, McpConfig, McpServerConfig};

/// Metadata and embedded template contents for a starter connector pack.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ConnectorPack {
    pub name: &'static str,
    pub description: &'static str,
    pub network: &'static str,
    pub skill_filename: &'static str,
    pub mcp_json: &'static str,
    pub skill_markdown: &'static str,
    pub has_credentials: bool,
}

pub(crate) const STARTER_PACKS: &[ConnectorPack] = &[
    ConnectorPack {
        name: "email",
        description: "Triage, summarize, and draft emails (human approval for send/delete)",
        network: "host",
        skill_filename: "email-assistant.md",
        mcp_json: include_str!("../../../templates/connectors/email/mcp.json"),
        skill_markdown: include_str!("../../../templates/connectors/email/email-assistant.md"),
        has_credentials: true,
    },
    ConnectorPack {
        name: "calendar",
        description: "Daily agenda briefings and conflict checks (human approval for edits)",
        network: "host",
        skill_filename: "calendar-assistant.md",
        mcp_json: include_str!("../../../templates/connectors/calendar/mcp.json"),
        skill_markdown: include_str!(
            "../../../templates/connectors/calendar/calendar-assistant.md"
        ),
        has_credentials: true,
    },
    ConnectorPack {
        name: "files",
        description: "Search, summarize, and organize local files offline (bwrap --unshare-net)",
        network: "none",
        skill_filename: "files-assistant.md",
        mcp_json: include_str!("../../../templates/connectors/files/mcp.json"),
        skill_markdown: include_str!("../../../templates/connectors/files/files-assistant.md"),
        has_credentials: false,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListOptions {
    pub dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallOptions {
    pub name: String,
    pub dir: PathBuf,
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConnectorsCommand {
    List(ListOptions),
    Install(InstallOptions),
}

pub(crate) fn usage() -> &'static str {
    "Usage: tacet connectors <list|install> [OPTIONS]\n\n\
  tacet connectors list [--dir <path>]\n\
    List available everyday connector packs, their network sandbox mode,\n\
    and installation status under <dir>/.tacet/ (default: current directory).\n\n\
  tacet connectors install <name> [--dir <path>] [--force]\n\
    Install a starter connector pack (email, calendar, files) into <dir>/.tacet/:\n\
      - Writes <dir>/.tacet/skills/<name>-assistant.md\n\
      - Creates or safely merges the server entry into <dir>/.tacet/mcp.json\n\
    Refuses to overwrite an existing skill file or MCP server entry unless --force is passed.\n\n\
  --dir <path>    Target workspace directory (default: .)\n\
  --force         Overwrite existing skill file or MCP server entry of the same name\n\
  -h, --help      Show this help"
}

pub(crate) fn print_help() {
    println!("{}", usage());
}

fn bounded_argument(raw: &str) -> String {
    raw.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(80)
        .collect()
}

fn available_names() -> String {
    STARTER_PACKS
        .iter()
        .map(|pack| pack.name)
        .collect::<Vec<_>>()
        .join(", ")
}

fn find_pack(name: &str) -> Option<&'static ConnectorPack> {
    STARTER_PACKS.iter().find(|pack| pack.name == name)
}

fn parse_dir_value(args: &[String], index: usize, dir: &mut Option<PathBuf>) -> Result<(), String> {
    let value = args
        .get(index + 1)
        .ok_or_else(|| "--dir requires a path".to_string())?;
    if value.trim().is_empty() {
        return Err("--dir requires a non-empty path".to_string());
    }
    if dir.replace(PathBuf::from(value)).is_some() {
        return Err("--dir specified more than once".to_string());
    }
    Ok(())
}

pub(crate) fn parse_args(args: &[String]) -> Result<ConnectorsCommand, String> {
    let Some(subcommand) = args.first().map(String::as_str) else {
        return Err("missing subcommand (expected `list` or `install`)".to_string());
    };
    match subcommand {
        "list" => parse_list_args(&args[1..]),
        "install" => parse_install_args(&args[1..]),
        other => Err(format!(
            "unknown connectors subcommand `{}` (expected `list` or `install`)",
            bounded_argument(other)
        )),
    }
}

fn parse_list_args(args: &[String]) -> Result<ConnectorsCommand, String> {
    let mut dir: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--dir" => {
                parse_dir_value(args, index, &mut dir)?;
                index += 2;
            }
            other => {
                return Err(format!("unknown option `{}`", bounded_argument(other)));
            }
        }
    }
    Ok(ConnectorsCommand::List(ListOptions {
        dir: dir.unwrap_or_else(|| PathBuf::from(".")),
    }))
}

fn parse_install_args(args: &[String]) -> Result<ConnectorsCommand, String> {
    let mut name: Option<String> = None;
    let mut dir: Option<PathBuf> = None;
    let mut force = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--dir" => {
                parse_dir_value(args, index, &mut dir)?;
                index += 2;
            }
            "--force" => {
                force = true;
                index += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{}`", bounded_argument(other)));
            }
            positional => {
                if name.replace(positional.to_string()).is_some() {
                    return Err(format!(
                        "unexpected extra argument `{}`",
                        bounded_argument(positional)
                    ));
                }
                index += 1;
            }
        }
    }
    let name =
        name.ok_or_else(|| format!("missing connector name (available: {})", available_names()))?;
    Ok(ConnectorsCommand::Install(InstallOptions {
        name,
        dir: dir.unwrap_or_else(|| PathBuf::from(".")),
        force,
    }))
}

fn parse_pack_server(pack: &ConnectorPack) -> Result<McpServerConfig, String> {
    let config: McpConfig = serde_json::from_str(pack.mcp_json).map_err(|err| {
        format!(
            "embedded MCP template for `{}` is invalid JSON: {err}",
            pack.name
        )
    })?;
    let server = config.mcp_servers.get(pack.name).cloned().ok_or_else(|| {
        format!(
            "embedded MCP template for `{}` is missing server entry `{}`",
            pack.name, pack.name
        )
    })?;
    server.validate().map_err(|err| {
        format!(
            "embedded MCP template for `{}` failed validation: {err}",
            pack.name
        )
    })?;
    Ok(server)
}

fn install_status(
    dir: &Path,
    mcp_config: Option<&McpConfig>,
    pack: &ConnectorPack,
) -> &'static str {
    let has_mcp = mcp_config.is_some_and(|cfg| cfg.mcp_servers.contains_key(pack.name));
    let has_skill = dir
        .join(".tacet")
        .join("skills")
        .join(pack.skill_filename)
        .is_file();
    match (has_mcp, has_skill) {
        (true, true) => "installed",
        (true, false) => "partial (mcp only)",
        (false, true) => "partial (skill only)",
        (false, false) => "not installed",
    }
}

fn run_list(options: &ListOptions) -> Result<(), String> {
    let mcp_path = options.dir.join(".tacet").join("mcp.json");
    let mcp_config = load_mcp_config(&mcp_path)?;

    println!(
        "{:<10} {:<8} {:<20} DESCRIPTION",
        "CONNECTOR", "NETWORK", "STATUS"
    );
    for pack in STARTER_PACKS {
        let status = install_status(&options.dir, mcp_config.as_ref(), pack);
        println!(
            "{:<10} {:<8} {:<20} {}",
            pack.name, pack.network, status, pack.description
        );
    }
    println!();
    println!("Install a connector with: tacet connectors install <name>");
    Ok(())
}

fn run_install(options: &InstallOptions) -> Result<(), String> {
    let pack = find_pack(&options.name).ok_or_else(|| {
        format!(
            "unknown connector `{}` (available: {})",
            bounded_argument(&options.name),
            available_names()
        )
    })?;

    let server_config = parse_pack_server(pack)?;

    let tacet_dir = options.dir.join(".tacet");
    let skills_dir = tacet_dir.join("skills");
    let skill_path = skills_dir.join(pack.skill_filename);
    let mcp_path = tacet_dir.join("mcp.json");

    // Validate all preconditions before writing anything so a refusal never leaves a partial install.
    if skill_path.exists() && !options.force {
        return Err(format!(
            "skill file `{}` already exists (re-run with `--force` to overwrite)",
            skill_path.display()
        ));
    }

    let mut mcp_config = load_mcp_config(&mcp_path)?.unwrap_or_default();
    if mcp_config.mcp_servers.contains_key(pack.name) && !options.force {
        return Err(format!(
            "MCP server `{}` already exists in `{}` (re-run with `--force` to overwrite)",
            pack.name,
            mcp_path.display()
        ));
    }

    fs::create_dir_all(&skills_dir).map_err(|err| {
        format!(
            "failed to create skills directory `{}`: {err}",
            skills_dir.display()
        )
    })?;

    mcp_config
        .mcp_servers
        .insert(pack.name.to_string(), server_config);
    let mut rendered_mcp = serde_json::to_string_pretty(&mcp_config)
        .map_err(|err| format!("failed to serialize MCP config: {err}"))?;
    rendered_mcp.push('\n');

    fs::write(&mcp_path, rendered_mcp)
        .map_err(|err| format!("failed to write `{}`: {err}", mcp_path.display()))?;
    set_owner_only_permissions(&mcp_path)?;

    fs::write(&skill_path, pack.skill_markdown)
        .map_err(|err| format!("failed to write `{}`: {err}", skill_path.display()))?;

    println!("Installed connector `{}`:", pack.name);
    println!("  MCP config : {}", mcp_path.display());
    println!("  Skill      : {}", skill_path.display());
    println!("  Network    : {}", pack.network);
    println!();
    println!("Next steps:");
    if pack.has_credentials {
        println!(
            "  1. Edit {} to replace placeholder host/account values (example.com) and set the secret token in `env` (`your_token_here`, never on argv).",
            mcp_path.display()
        );
    } else {
        println!(
            "  1. Edit {} to verify the `--root` folder.",
            mcp_path.display()
        );
    }
    println!(
        "  2. Review {} so mutating MCP tools require human approval (`ask`).",
        tacet_dir.join("permissions.json").display()
    );
    Ok(())
}

#[cfg(unix)]
fn set_owner_only_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let perms = fs::Permissions::from_mode(0o600);
    fs::set_permissions(path, perms)
        .map_err(|err| format!("failed to set permissions on `{}`: {err}", path.display()))
}

#[cfg(not(unix))]
fn set_owner_only_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn run_inner(args: &[String]) -> Result<(), String> {
    let command =
        parse_args(args).map_err(|err| format!("{err}\nTry `tacet connectors --help`"))?;
    match command {
        ConnectorsCommand::List(options) => run_list(&options),
        ConnectorsCommand::Install(options) => run_install(&options),
    }
}

pub(crate) fn run(args: &[String]) -> i32 {
    match run_inner(args) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("Erreur : {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tacet_tools::McpNetworkPolicy;

    #[test]
    fn embedded_starter_packs_are_valid_and_match_metadata() {
        assert_eq!(STARTER_PACKS.len(), 3);
        for pack in STARTER_PACKS {
            let config: McpConfig = serde_json::from_str(pack.mcp_json)
                .unwrap_or_else(|err| panic!("pack {} mcp.json invalid: {err}", pack.name));
            assert_eq!(
                config.mcp_servers.len(),
                1,
                "pack {} must declare exactly one server",
                pack.name
            );
            let server = config
                .mcp_servers
                .get(pack.name)
                .unwrap_or_else(|| panic!("pack {} missing server key", pack.name));
            server
                .validate()
                .unwrap_or_else(|err| panic!("pack {} failed validation: {err}", pack.name));
            let expected_network = match pack.network {
                "host" => McpNetworkPolicy::Host,
                "none" => McpNetworkPolicy::None,
                other => panic!("unexpected network policy {other}"),
            };
            assert_eq!(server.network, expected_network);
            assert!(
                pack.skill_markdown
                    .contains(&format!("name: {}-assistant", pack.name)),
                "pack {} skill frontmatter must match name",
                pack.name
            );
        }
    }

    #[test]
    fn parse_args_accepts_list_and_install_variants() {
        let to_vec = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        assert_eq!(
            parse_args(&to_vec(&["list"])).unwrap(),
            ConnectorsCommand::List(ListOptions {
                dir: PathBuf::from(".")
            })
        );
        assert_eq!(
            parse_args(&to_vec(&["list", "--dir", "workspace"])).unwrap(),
            ConnectorsCommand::List(ListOptions {
                dir: PathBuf::from("workspace")
            })
        );
        assert_eq!(
            parse_args(&to_vec(&["install", "email"])).unwrap(),
            ConnectorsCommand::Install(InstallOptions {
                name: "email".to_string(),
                dir: PathBuf::from("."),
                force: false,
            })
        );
        assert_eq!(
            parse_args(&to_vec(&["install", "--force", "files", "--dir", "ws"])).unwrap(),
            ConnectorsCommand::Install(InstallOptions {
                name: "files".to_string(),
                dir: PathBuf::from("ws"),
                force: true,
            })
        );
    }

    #[test]
    fn parse_args_rejects_invalid_invocations() {
        let to_vec = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        for bad in [
            &[][..],
            &["bogus"],
            &["list", "--bogus"],
            &["list", "--dir"],
            &["list", "--dir", ""],
            &["install"],
            &["install", "email", "extra"],
            &["install", "email", "--dir"],
            &["install", "email", "--unknown"],
        ] {
            assert!(
                parse_args(&to_vec(bad)).is_err(),
                "expected error for {bad:?}"
            );
        }
    }
}
