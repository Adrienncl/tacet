use std::path::Path;

use tacet_core::metrics::TurnMetrics;
use tacet_core::permissions::PermissionRulesConfig;
use tacet_core::skills::{discover_skills, SKILLS_DIR};

use crate::session::{GATED_TOOLS, WORKSPACE_PERMISSIONS_PATH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SlashCommand {
    Help,
    Cost,
    Skills,
    Permissions,
    Clear,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CommandOutcome {
    Print(String),
    Clear,
}

pub(crate) struct CommandContext<'a> {
    pub(crate) telemetry: &'a SessionTelemetry,
    pub(crate) confirm_writes: bool,
    pub(crate) permission_rules: Option<&'a PermissionRulesConfig>,
    pub(crate) history_len: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionTelemetry {
    pub(crate) turns: u32,
    pub(crate) prompt: u32,
    pub(crate) reply: u32,
    pub(crate) cached: u32,
    pub(crate) tools: u32,
    pub(crate) rust: u64,
    pub(crate) llm: u64,
}

impl SessionTelemetry {
    pub(crate) fn record(&mut self, m: &TurnMetrics) {
        self.turns = self.turns.saturating_add(1);
        self.prompt = self.prompt.saturating_add(m.prompt_tokens);
        self.reply = self.reply.saturating_add(m.completion_tokens);
        self.cached = self.cached.saturating_add(m.cached_tokens);
        self.tools = self.tools.saturating_add(m.tool_calls_count);
        self.rust = self.rust.saturating_add(m.tool_rust_ms);
        self.llm = self.llm.saturating_add(m.llm_ms);
    }
}

pub(crate) fn parse_slash_command(input: &str) -> Option<SlashCommand> {
    let rest = input.trim().strip_prefix('/')?;
    let name = rest
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    Some(match name.as_str() {
        "help" => SlashCommand::Help,
        "cost" => SlashCommand::Cost,
        "skills" => SlashCommand::Skills,
        "permissions" => SlashCommand::Permissions,
        "clear" => SlashCommand::Clear,
        _ => SlashCommand::Unknown(format!("/{name}")),
    })
}

pub(crate) fn dispatch(input: &str, ctx: &CommandContext<'_>) -> Option<CommandOutcome> {
    let command = parse_slash_command(input)?;
    Some(match command {
        SlashCommand::Help => CommandOutcome::Print(HELP.to_string()),
        SlashCommand::Cost => CommandOutcome::Print(render_cost(ctx.telemetry, ctx.history_len)),
        SlashCommand::Skills => CommandOutcome::Print(render_skills(Path::new("."))),
        SlashCommand::Permissions => {
            CommandOutcome::Print(render_permissions(ctx.confirm_writes, ctx.permission_rules))
        }
        SlashCommand::Clear => CommandOutcome::Clear,
        SlashCommand::Unknown(command) => CommandOutcome::Print(format!(
            "Commande inconnue : {command}. Tape /help pour la liste des commandes."
        )),
    })
}

const HELP: &str = "Commandes locales (aucun token LLM consommé) :\n  /help         liste les commandes disponibles\n  /cost         télémétrie cumulée de la session (tokens et temps)\n  /skills       liste les compétences découvertes dans .tacet/skills/*.md\n  /permissions  affiche le mode et les règles de permissions actifs\n  /clear        efface l'historique de la session en cours\n  exit, quit    quitte le chat";

pub(crate) fn render_cost(telemetry: &SessionTelemetry, history_len: usize) -> String {
    let t = *telemetry;
    let total = t.prompt.saturating_add(t.reply);
    let hit = if t.prompt == 0 {
        0.0
    } else {
        t.cached.min(t.prompt) as f64 * 100.0 / t.prompt as f64
    };
    format!(
        "--- Télémétrie cumulée de la session ---\n\
         Tours         : {}\n\
         Tokens LLM    : {} prompt ({} cachés, {:.0}% hit) + {} réponse = {} total\n\
         Temps         : Rust {} ms | LLM {} ms | Appels outils : {}\n\
         Historique    : {} messages propres",
        t.turns, t.prompt, t.cached, hit, t.reply, total, t.rust, t.llm, t.tools, history_len
    )
}

pub(crate) fn render_skills(workspace_root: &Path) -> String {
    let skills = discover_skills(workspace_root);
    if skills.is_empty() {
        return format!("Aucune compétence découverte dans {SKILLS_DIR}/*.md.");
    }
    let listed: String = skills
        .iter()
        .map(|s| format!("\n  - {} : {}", s.name, s.summary))
        .collect();
    format!("Compétences découvertes ({SKILLS_DIR}/*.md) :{listed}")
}

pub(crate) fn render_permissions(
    confirm_writes: bool,
    rules: Option<&PermissionRulesConfig>,
) -> String {
    let mode = if confirm_writes {
        format!("confirmation interactive ({})", GATED_TOOLS.join(", "))
    } else {
        "autorisation automatique".to_string()
    };
    let mut out = format!("Mode permissions : {mode}");
    match rules {
        None => out.push_str(&format!(
            "\nRègles workspace : aucune ({WORKSPACE_PERMISSIONS_PATH} absent)"
        )),
        Some(r) => {
            out.push_str(&format!(
                "\nRègles workspace ({WORKSPACE_PERMISSIONS_PATH}) : {} allow, {} deny, {} agents, {} rôles",
                r.allow.len(),
                r.deny.len(),
                r.agents.len(),
                r.roles.len()
            ));
            for (label, list) in [("allow", &r.allow), ("deny", &r.deny)] {
                for rule in list {
                    let prefix = rule
                        .prefix
                        .as_deref()
                        .map(|p| format!(" (prefix: {p})"))
                        .unwrap_or_default();
                    out.push_str(&format!("\n  {label} : {}{prefix}", rule.tool));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_slash_commands_and_ignores_regular_input() {
        assert_eq!(parse_slash_command(" /help "), Some(SlashCommand::Help));
        assert_eq!(parse_slash_command("/COST x"), Some(SlashCommand::Cost));
        assert_eq!(parse_slash_command("/skills"), Some(SlashCommand::Skills));
        assert_eq!(parse_slash_command("/clear"), Some(SlashCommand::Clear));
        assert!(matches!(
            parse_slash_command("/nope"),
            Some(SlashCommand::Unknown(_))
        ));
        assert_eq!(parse_slash_command("hello /help"), None);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn dispatches_commands_locally_and_sends_regular_input_to_llm() {
        let mut telemetry = SessionTelemetry::default();
        telemetry.turns = 2;
        telemetry.prompt = 150;
        telemetry.reply = 20;
        telemetry.cached = 40;
        let rules = PermissionRulesConfig::from_json(
            r#"{"allow":[{"tool":"read_file"}],"deny":[{"tool":"run_shell","prefix":"rm"}]}"#,
        )
        .unwrap();
        let ctx = CommandContext {
            telemetry: &telemetry,
            confirm_writes: false,
            permission_rules: Some(&rules),
            history_len: 3,
        };
        let print = |input| match dispatch(input, &ctx) {
            Some(CommandOutcome::Print(text)) => text,
            other => panic!("expected output for {input}, got {other:?}"),
        };
        let help = print("/help");
        assert!(help.contains("/cost") && help.contains("/permissions"));
        let cost = print("/cost");
        assert!(cost.contains("Tours         : 2") && cost.contains("170 total"));
        let perms = print("/permissions");
        assert!(perms.contains("autorisation automatique") && perms.contains("1 allow, 1 deny"));
        assert!(perms.contains("run_shell (prefix: rm)"));
        assert!(print("/wat").contains("Commande inconnue : /wat"));
        assert_eq!(dispatch("/clear", &ctx), Some(CommandOutcome::Clear));
        assert_eq!(dispatch("bonjour", &ctx), None);
    }

    #[test]
    fn skills_lists_discovered_workspace_skills() {
        let root = std::env::temp_dir().join(format!("tacet_cli_cmd_{}", std::process::id()));
        assert!(render_skills(&root).contains("Aucune compétence"));
        let dir = root.join(SKILLS_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("deploy.md"), "# Deploy\nShip the app\n").unwrap();
        assert!(render_skills(&root).contains("Deploy : Ship the app"));
        let _ = fs::remove_dir_all(&root);
    }
}
