mod archive;
mod commands;
mod connectors;
mod detection;
mod eval;
mod init;
mod mcp;
mod open;
mod queue;
mod restore;
mod session;
mod task;
mod task_lock;
mod trigger_sources;
mod triggers;
mod update;

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tacet_core::cancellation::CancellationToken;
use tacet_core::engine::{EngineConfig, TacetEngine};
use tacet_core::events::EngineEvent;
use tacet_core::instructions::compose_system_prompt;
use tacet_core::llm::LlmProvider;
use tacet_core::memory::SessionHistory;
use tacet_core::metrics::TurnMetrics;
use tacet_core::openai::OpenAiCompatibleClient;
use tacet_core::permissions::PermissionRulesConfig;
use tacet_core::startup::EffectiveSettings;
use tacet_core::subagent::SubagentTool;
use tacet_core::tool::Tool;
use tacet_drivers::{ApiDriver, DriverKind};
use tacet_store::Store;
use tacet_tools::default_tools;

const SYSTEM_PROMPT: &str = "Tu es Tacet, assistant autonome rapide et sobre en tokens. \
Les fichiers du projet sont dans le dossier courant ('.'). \
Si un nom de fichier est connu, appelle `read_file` directement ; pour un symbole ou une version, utilise `search_text` ; n'utilise `run_shell` que si aucun outil fichier/recherche/web ne suffit. \
Inspecte seulement ce qui est nécessaire, puis utilise `edit_file` (pour une modification ciblée d'un fichier existant) ou `write_file` dès que la modification est claire ; garde du budget pour l'écriture et la vérification au lieu de relire plusieurs fois. \
Réponds de façon concise.";

#[tokio::main]
async fn main() {
    let loaded_env_keys = load_dotenv();

    let base_url =
        env::var("TACET_API_BASE_URL").unwrap_or_else(|_| "https://opencode.ai/zen/go/v1".into());
    let settings = EffectiveSettings::resolve(|name| env::var(name).ok());
    let model = settings.model.clone();
    let engine_config = settings.config.clone();

    let args: Vec<String> = env::args().skip(1).collect();
    let mut eval_options: Option<eval::EvalOptions> = None;

    if args.first().map(|s| s.as_str()) == Some("queue") {
        if args[1..].iter().any(|a| a == "--help" || a == "-h") {
            queue::print_help();
            return;
        }
        let code = queue::run(&args[1..]);
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    if args.first().map(|s| s.as_str()) == Some("triggers") {
        if args[1..].iter().any(|a| a == "--help" || a == "-h") {
            triggers::print_help();
            return;
        }
        let code = triggers::run(&args[1..]).await;
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    if args.first().map(|s| s.as_str()) == Some("archive") {
        if args[1..].iter().any(|a| a == "--help" || a == "-h") {
            archive::print_help();
            return;
        }
        let code = archive::run(&args[1..]);
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    if args.first().map(|s| s.as_str()) == Some("connectors") {
        if args[1..].iter().any(|a| a == "--help" || a == "-h") {
            connectors::print_help();
            return;
        }
        let code = connectors::run(&args[1..]);
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    if args.first().map(|s| s.as_str()) == Some("mcp") {
        if args.len() == 1 || (args.len() == 2 && (args[1] == "--help" || args[1] == "-h")) {
            mcp::print_help();
            return;
        }
        let code = mcp::run(&args[1..]).await;
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    if args.first().map(|s| s.as_str()) == Some("init") {
        if args[1..].iter().any(|a| a == "--help" || a == "-h") {
            init::print_help();
            return;
        }
        let code = init::run(&args[1..]);
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    if args.first().map(|s| s.as_str()) == Some("update") {
        if args[1..].iter().any(|a| a == "--help" || a == "-h") {
            update::print_help();
            return;
        }
        let code = update::run(&args[1..]).await;
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    if args.first().map(|s| s.as_str()) == Some("restore") {
        if args[1..].iter().any(|a| a == "--help" || a == "-h") {
            restore::print_help();
            return;
        }
        let code = restore::run(&args[1..]);
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    if args.first().map(|s| s.as_str()) == Some("open") {
        if args[1..].iter().any(|a| a == "--help" || a == "-h") {
            open::print_open_help();
            return;
        }
        let code = open::run_open(&args[1..]).await;
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    if args.first().map(|s| s.as_str()) == Some("pair") {
        if args[1..].iter().any(|a| a == "--help" || a == "-h") {
            open::print_pair_help();
            return;
        }
        let code = open::run_pair(&args[1..]).await;
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    if args.first().map(|s| s.as_str()) == Some("eval") {
        if args.iter().any(|a| a == "--help" || a == "-h") {
            print_eval_help();
            return;
        }
        let opts = parse_eval_options(&args[1..]);
        if let Err(err) = eval::validate_eval_options(&opts) {
            eprintln!("Erreur : {err}");
            std::process::exit(2);
        }
        if opts.list_only {
            eval::print_task_list(&opts);
            return;
        }
        eval_options = Some(opts);
    }

    let mut task_options = None;
    if args.first().map(|s| s.as_str()) == Some("task") {
        if args[1..]
            .iter()
            .take_while(|a| a.as_str() != "--")
            .any(|a| a == "--help" || a == "-h")
        {
            task::print_help();
            return;
        }
        match task::parse_task_options(&args[1..]) {
            Ok(options) => task_options = Some(options),
            Err(err) => {
                let json_requested = args[1..]
                    .iter()
                    .take_while(|arg| arg.as_str() != "--")
                    .any(|arg| arg == "--json");
                if json_requested {
                    let code = task::report_preflight_failure(true, &err);
                    std::process::exit(code);
                }
                eprintln!("Erreur : {err}");
                eprintln!("{}", task::usage());
                std::process::exit(1);
            }
        }
        if let Some(options) = task_options.as_ref() {
            if let Err(err) = task::dry_run_preflight(options) {
                let code = task::report_preflight_failure(options.json, &err);
                std::process::exit(code);
            }
        }
        if task_options
            .as_ref()
            .is_some_and(|o| task::is_subscription_driver(o.driver))
        {
            let options = task_options.take().expect("task options");
            let summary = settings.render_summary_with_env_file(&loaded_env_keys);
            eprintln!("{summary}");
            let (provider, events) = task::driver_provider(
                options.driver,
                options.driver_bin.as_deref(),
                options.model.as_deref(),
            );
            let code = task::run_task(provider, engine_config, options, Some(events)).await;
            if code != 0 {
                std::process::exit(code);
            }
            return;
        }
    }

    let ask_options = if args.first().map(|s| s.as_str()) == Some("ask") {
        match parse_ask_options(&args[1..]) {
            Ok(options) => Some(options),
            Err(err) => {
                eprintln!("Erreur : {err}");
                eprintln!("Usage : tacet ask [--driver <name>] [--driver-bin <path>] [--model <name>] [--session-id <id>] \"ta question\"");
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    if let Some(options) = ask_options.as_ref() {
        if task::is_subscription_driver(options.driver) {
            let summary = settings.render_summary_with_env_file(&loaded_env_keys);
            eprintln!("{summary}");
            let (provider, _events) = task::driver_provider(
                options.driver,
                options.driver_bin.as_deref(),
                options.model.as_deref(),
            );
            let provider: Arc<dyn LlmProvider> = Arc::new(provider);
            let code = run_ask(provider, engine_config, options).await;
            if code != 0 {
                std::process::exit(code);
            }
            return;
        }
    }

    let effective_model = eval_options
        .as_ref()
        .and_then(|options| options.model.clone())
        .or_else(|| {
            task_options
                .as_ref()
                .and_then(|options| options.model.clone())
        })
        .or_else(|| {
            ask_options
                .as_ref()
                .and_then(|options| options.model.clone())
        })
        .unwrap_or(model);
    let api_key = match env::var("TACET_API_KEY") {
        Ok(k)
            if !k.trim().is_empty()
                && !k.contains("colle_ta_cle")
                && !k.contains("your_api_key_here") =>
        {
            k
        }
        _ => {
            if let Some(options) = task_options.as_ref().filter(|options| options.json) {
                let code = task::report_preflight_failure(
                    options.json,
                    "TACET_API_KEY absente ou non configurée.",
                );
                std::process::exit(code);
            }
            eprintln!("Erreur : variable TACET_API_KEY absente ou non configurée.");
            eprintln!("Copie `.env.example` vers `.env` et colle ta clé OpenCode Go.");
            std::process::exit(1);
        }
    };

    let client = OpenAiCompatibleClient::new(base_url, api_key, effective_model.as_str());
    let model_name = client.model().to_string();
    let startup_summary = settings.render_summary_with_env_file(&loaded_env_keys);

    match args.first().map(|s| s.as_str()) {
        Some("models") => {
            println!("Récupération des modèles disponibles...");
            match client.list_models().await {
                Ok(models) => {
                    for m in models {
                        println!(" - {m}");
                    }
                }
                Err(err) => {
                    eprintln!("Échec /models : {err}");
                    std::process::exit(1);
                }
            }
        }
        Some("eval") => {
            let eval_opts = eval_options
                .take()
                .unwrap_or_else(|| parse_eval_options(&args[1..]));
            let eval_client = client.with_temperature(eval_opts.temperature);
            let exit_code =
                eval::run_eval_suite(eval_client, SYSTEM_PROMPT, engine_config, eval_opts).await;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
        }
        Some("task") => {
            eprintln!("{startup_summary}");
            let options = task_options.expect("task options parsed before client setup");
            let driver = ApiDriver::with_client(client, Some(effective_model.clone()));
            let exit_code = task::run_task(driver, engine_config, options, None).await;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
        }
        Some("ask") => {
            let options = ask_options.unwrap_or_else(|| AskOptions {
                prompt: args[1..].join(" "),
                driver: DriverKind::Api,
                driver_bin: None,
                model: None,
                session_id: None,
                agent: None,
            });
            if options.prompt.trim().is_empty() {
                eprintln!("Usage : tacet ask \"ta question\"");
                std::process::exit(1);
            }
            eprintln!("{startup_summary}");
            let provider: Arc<dyn LlmProvider> = Arc::new(ApiDriver::with_client(
                client,
                Some(effective_model.clone()),
            ));
            let code = run_ask(provider, engine_config, &options).await;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Some("resume") => {
            let mut confirm_writes = false;
            let mut session_id_arg: Option<&str> = None;
            let mut agent_arg: Option<String> = None;
            let mut index = 1;
            while index < args.len() {
                let arg = &args[index];
                if arg == "--confirm-writes" {
                    confirm_writes = true;
                } else if arg == "--agent" {
                    let raw = args.get(index + 1).unwrap_or_else(|| {
                        eprintln!("Erreur : --agent expects a profile name");
                        std::process::exit(1);
                    });
                    agent_arg = match task::validate_agent_value(raw) {
                        Ok(value) => Some(value),
                        Err(err) => {
                            eprintln!("Erreur : {err}");
                            std::process::exit(1);
                        }
                    };
                    index += 1;
                } else if session_id_arg.is_none() && !arg.trim().is_empty() {
                    session_id_arg = Some(arg.as_str());
                }
                index += 1;
            }
            let Some(session_id) = session_id_arg else {
                eprintln!(
                    "Usage : tacet resume <session-id> [--confirm-writes] [--agent <profile>]"
                );
                std::process::exit(1);
            };
            let path = session::database_path();
            if !path.exists() {
                eprintln!("Erreur : session inconnue `{session_id}`.");
                std::process::exit(1);
            }
            let mut store = match session::open_session_store(&path) {
                Ok(store) => store,
                Err(err) => {
                    eprintln!(
                        "Erreur ouverture base de sessions `{}` : {err}",
                        path.display()
                    );
                    std::process::exit(1);
                }
            };
            let resumed = match session::resume_session(
                &store,
                session_id,
                engine_config.history_max_chars,
                engine_config.history_keep_recent_turns,
            ) {
                Ok(resumed) => resumed,
                Err(err) => {
                    eprintln!("Erreur : {err}");
                    std::process::exit(1);
                }
            };
            let session::ResumedSession {
                history,
                mut next_turn_index,
                compaction,
            } = resumed;
            let session_id = session_id.to_string();
            let system_prompt = history
                .messages()
                .first()
                .map(|message| message.content.clone())
                .unwrap_or_default();
            print_chat_header(
                &model_name,
                &engine_config,
                &startup_summary,
                &session_id,
                true,
            );
            if let Some(report) = compaction {
                println!(
                    "[mémoire] Historique compacté à la reprise ({} messages résumés, {} conservés)",
                    report.removed, report.kept
                );
            }
            run_interactive(
                client,
                system_prompt,
                engine_config,
                confirm_writes,
                Some(history),
                &mut store,
                &session_id,
                &mut next_turn_index,
                agent_arg,
            )
            .await;
        }
        _ => {
            let confirm_writes = args.iter().any(|arg| arg == "--confirm-writes");
            let mut agent_arg: Option<String> = None;
            let mut index = 0;
            while index < args.len() {
                if args[index] == "--agent" {
                    let raw = args.get(index + 1).unwrap_or_else(|| {
                        eprintln!("Erreur : --agent expects a profile name");
                        std::process::exit(1);
                    });
                    agent_arg = match task::validate_agent_value(raw) {
                        Ok(value) => Some(value),
                        Err(err) => {
                            eprintln!("Erreur : {err}");
                            std::process::exit(1);
                        }
                    };
                    index += 1;
                }
                index += 1;
            }
            let path = session::database_path();
            let mut store = match session::open_session_store(&path) {
                Ok(store) => store,
                Err(err) => {
                    eprintln!(
                        "Erreur ouverture base de sessions `{}` : {err}",
                        path.display()
                    );
                    std::process::exit(1);
                }
            };
            let workspace_root = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let system_prompt = compose_system_prompt(
                SYSTEM_PROMPT,
                &workspace_root,
                engine_config.context_token_budget,
            );
            let session_id = match session::create_persisted_session(&mut store, &system_prompt) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("Erreur création session : {err}");
                    std::process::exit(1);
                }
            };
            let mut next_turn_index = 0u32;
            print_chat_header(
                &model_name,
                &engine_config,
                &startup_summary,
                &session_id,
                false,
            );
            run_interactive(
                client,
                system_prompt,
                engine_config,
                confirm_writes,
                None,
                &mut store,
                &session_id,
                &mut next_turn_index,
                agent_arg,
            )
            .await;
        }
    }
}

async fn cli_tools(
    provider: Arc<dyn LlmProvider>,
    engine_config: &EngineConfig,
) -> Vec<Box<dyn Tool>> {
    let mut tools = default_tools();
    tools.push(Box::new(SubagentTool::new(
        provider,
        Arc::new(default_tools),
        engine_config.clone(),
    )));
    let (mcp_tools, mcp_warnings) =
        tacet_tools::load_mcp_tools(std::path::Path::new(".tacet/mcp.json")).await;
    for warning in mcp_warnings {
        eprintln!("[mcp] {warning}");
    }
    tools.extend(mcp_tools);
    tools
}

fn print_chat_header(
    model: &str,
    config: &EngineConfig,
    summary: &str,
    session_id: &str,
    resumed: bool,
) {
    println!("=== TACET v0.1.0 (Étape 1 — Banc d'essai CLI) ===");
    if resumed {
        println!("Session reprise : {session_id}");
    } else {
        println!("Session : {session_id} (reprendre : tacet resume {session_id})");
    }
    println!(
        "Modèle : {} | Budget contexte : {} tokens (estimés) | Max étapes : {}",
        model, config.context_token_budget, config.max_steps
    );
    println!("{summary}");
    println!("Commandes : tape ta demande, /help, ou 'exit' pour quitter.\n");
}

struct ChatLoopContext {
    provider: Arc<dyn LlmProvider>,
    system_prompt: String,
    engine_config: EngineConfig,
    confirm_writes: bool,
    permission_rules: Option<PermissionRulesConfig>,
    agent: Option<(String, Option<String>)>,
}

async fn build_chat_engine(
    context: &ChatLoopContext,
    history: Option<SessionHistory>,
) -> Result<TacetEngine<Arc<dyn LlmProvider>>, String> {
    let tools = cli_tools(Arc::clone(&context.provider), &context.engine_config).await;
    let gate = session::build_permission_gate_for_agent(
        context.confirm_writes,
        context.permission_rules.clone(),
        context
            .agent
            .as_ref()
            .map(|(name, role)| (name.as_str(), role.as_deref())),
    );
    match history {
        Some(history) => TacetEngine::with_history(
            Arc::clone(&context.provider),
            history,
            tools,
            context.engine_config.clone(),
        )
        .map(|engine| engine.with_permission_gate(gate))
        .map_err(|err| format!("historique stocké invalide : {err}")),
        None => Ok(TacetEngine::new(
            Arc::clone(&context.provider),
            context.system_prompt.clone(),
            tools,
            context.engine_config.clone(),
        )
        .with_permission_gate(gate)),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_interactive(
    client: OpenAiCompatibleClient,
    system_prompt: String,
    engine_config: EngineConfig,
    confirm_writes: bool,
    history: Option<SessionHistory>,
    store: &mut Store,
    session_id: &str,
    next_turn_index: &mut u32,
    agent: Option<String>,
) {
    let provider: Arc<dyn LlmProvider> = Arc::new(client);
    let rules = session::load_workspace_permission_rules().unwrap_or_else(|err| {
        eprintln!("Erreur : {err}");
        std::process::exit(1)
    });
    let rules = session::merge_agent_permissions(Path::new("."), agent.as_deref(), rules);
    let agent = agent.map(|name| session::resolve_agent_identity(Path::new("."), &name));
    let context = ChatLoopContext {
        provider,
        system_prompt,
        engine_config,
        confirm_writes,
        permission_rules: rules,
        agent,
    };
    let mut engine = build_chat_engine(&context, history)
        .await
        .unwrap_or_else(|err| {
            eprintln!("Erreur : {err}");
            std::process::exit(1)
        });
    let mut telemetry = commands::SessionTelemetry::default();
    let stdin = io::stdin();
    loop {
        print!("vous > ");
        let _ = io::stdout().flush();

        let mut line = String::new();
        if stdin.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "exit" || trimmed == "quit" {
            break;
        }

        let command_context = commands::CommandContext {
            telemetry: &telemetry,
            confirm_writes: context.confirm_writes,
            permission_rules: context.permission_rules.as_ref(),
            history_len: engine.history().messages().len(),
        };
        match commands::dispatch(trimmed, &command_context) {
            Some(commands::CommandOutcome::Print(text)) => {
                println!("{text}\n");
                continue;
            }
            Some(commands::CommandOutcome::Clear) => {
                let reset = build_chat_engine(&context, None).await.and_then(|fresh| {
                    session::reset_persisted_session(store, session_id, &context.system_prompt)
                        .map(|()| {
                            engine = fresh;
                            *next_turn_index = 0;
                        })
                        .map_err(|err| err.to_string())
                });
                match reset {
                    Ok(()) => println!("[clear] Historique effacé.\n"),
                    Err(err) => {
                        eprintln!("\n[erreur] Impossible d'effacer la session : {err}\n");
                    }
                }
                continue;
            }
            None => {}
        }

        let mut streamed = false;
        let result = {
            let cancellation = CancellationToken::new();
            let turn = session::run_turn_and_persist_cancellable(
                &mut engine,
                store,
                session_id,
                next_turn_index,
                trimmed,
                cancellation.clone(),
                |ev| print_engine_event(ev, &mut streamed),
            );
            tokio::pin!(turn);
            tokio::select! {
                result = &mut turn => result,
                _ = tokio::signal::ctrl_c() => {
                    eprintln!("\n[annulation] Interruption demandée, arrêt du tour en cours...");
                    cancellation.cancel();
                    (&mut turn).await
                }
            }
        };
        match result {
            Ok((answer, metrics)) => {
                telemetry.record(&metrics);
                if streamed {
                    print_ticket(&metrics, engine.history().messages().len());
                } else {
                    print_answer_and_ticket(&answer, &metrics, engine.history().messages().len());
                }
            }
            Err(session::TurnError::Engine(err)) => {
                eprintln!("\n[erreur moteur] {err}");
            }
            Err(session::TurnError::Cancelled) => {
                eprintln!("\n[tour annulé]");
            }
            Err(session::TurnError::Persistence(err)) => {
                eprintln!("\n[erreur persistance] {err}");
                eprintln!(
                    "Session interrompue pour éviter un historique désynchronisé. Reprends avec `tacet resume {session_id}`."
                );
                break;
            }
        }
        println!();
    }
}

fn print_engine_event(event: EngineEvent, streamed: &mut bool) {
    match event {
        EngineEvent::AnswerDelta { delta } => {
            if !*streamed {
                print!("\ntacet > ");
                *streamed = true;
            }
            print!("{delta}");
            let _ = io::stdout().flush();
        }
        EngineEvent::ToolStarted {
            tool_name,
            arguments_json,
        } => {
            println!("  [outil] `{tool_name}`({arguments_json})...");
        }
        EngineEvent::ToolPermissionDenied { tool_name, reason } => {
            println!("  [permission] `{tool_name}` refusé : {reason}");
        }
        EngineEvent::ToolCompleted {
            tool_name,
            duration_ms,
            raw_chars,
            sent_chars,
            vault_id,
        } => {
            let vault_note = vault_id
                .map(|id| format!(" -> surplus archivé dans {id}"))
                .unwrap_or_default();
            println!(
                "  [outil] `{tool_name}` fini en {duration_ms} ms ({raw_chars} chars bruts -> {sent_chars} chars envoyés{vault_note})"
            );
        }
        EngineEvent::ScratchpadPurged { entries_cleared } => {
            println!(
                "  [mémoire] Scratchpad purgé ({entries_cleared} étapes d'outils retirées du contexte LLM)"
            );
        }
        EngineEvent::ToolBudgetExhausted { calls_used } => {
            println!(
                "  [budget] {calls_used} appels d'outils atteints : synthèse forcée sans outil"
            );
        }
        EngineEvent::HistoryCompacted { removed, kept } => {
            println!(
                "  [mémoire] Historique compacté entre deux tours ({removed} messages résumés, {kept} conservés)"
            );
        }
        EngineEvent::TurnCompleted { .. } => {
            if *streamed {
                println!("\n");
            }
        }
        EngineEvent::TurnCancelled => {
            if *streamed {
                println!("\n");
            }
        }
        EngineEvent::TurnStarted { .. } => {}
    }
}

struct AskOptions {
    prompt: String,
    driver: DriverKind,
    driver_bin: Option<PathBuf>,
    model: Option<String>,
    session_id: Option<String>,
    agent: Option<String>,
}

fn parse_ask_options(args: &[String]) -> Result<AskOptions, String> {
    let mut prompt_parts = Vec::new();
    let mut driver = DriverKind::Api;
    let mut driver_bin = None;
    let mut model = None;
    let mut session_id = None;
    let mut agent = None;
    let mut literal = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        index += 1;
        if !literal {
            match arg.as_str() {
                "--" => {
                    literal = true;
                    continue;
                }
                "--driver" => {
                    let raw = args
                        .get(index)
                        .ok_or_else(|| "--driver expects a name".to_string())?;
                    index += 1;
                    driver = task::parse_driver(raw)?;
                    continue;
                }
                "--driver-bin" => {
                    let raw = args
                        .get(index)
                        .ok_or_else(|| "--driver-bin expects a path".to_string())?;
                    index += 1;
                    if raw.trim().is_empty() {
                        return Err("--driver-bin expects a non-empty path".to_string());
                    }
                    driver_bin = Some(PathBuf::from(raw.trim()));
                    continue;
                }
                "--model" => {
                    let raw = args
                        .get(index)
                        .ok_or_else(|| "--model expects a name".to_string())?;
                    index += 1;
                    model = Some(task::validate_model_value(raw)?);
                    continue;
                }
                "--session-id" | "--session" => {
                    let raw = args
                        .get(index)
                        .ok_or_else(|| "--session-id expects an id".to_string())?;
                    index += 1;
                    session_id = Some(task::validate_session_id_value(raw)?);
                    continue;
                }
                "--agent" => {
                    let raw = args
                        .get(index)
                        .ok_or_else(|| "--agent expects a profile name".to_string())?;
                    index += 1;
                    agent = Some(task::validate_agent_value(raw)?);
                    continue;
                }
                _ => {}
            }
        }
        prompt_parts.push(arg.clone());
    }
    if driver_bin.is_some() && !task::is_subscription_driver(driver) {
        return Err("--driver-bin requires a subscription --driver".to_string());
    }
    let prompt = prompt_parts.join(" ");
    if prompt.trim().is_empty() {
        return Err("empty ask prompt".to_string());
    }
    Ok(AskOptions {
        prompt,
        driver,
        driver_bin,
        model,
        session_id,
        agent,
    })
}

async fn run_ask(
    provider: Arc<dyn LlmProvider>,
    engine_config: EngineConfig,
    options: &AskOptions,
) -> i32 {
    let workspace_root = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let system_prompt = compose_system_prompt(
        SYSTEM_PROMPT,
        &workspace_root,
        engine_config.context_token_budget,
    );
    let tools = cli_tools(Arc::clone(&provider), &engine_config).await;
    let rules = session::load_permission_rules(Path::new(session::WORKSPACE_PERMISSIONS_PATH))
        .unwrap_or_else(|err| {
            eprintln!("Erreur : {err}");
            std::process::exit(1)
        });
    let rules = session::merge_agent_permissions(&workspace_root, options.agent.as_deref(), rules);
    let agent_identity = options
        .agent
        .as_deref()
        .map(|agent| session::resolve_agent_identity(&workspace_root, agent));
    let gate = session::build_permission_gate_for_agent(
        false,
        rules,
        agent_identity
            .as_ref()
            .map(|(name, role)| (name.as_str(), role.as_deref())),
    );
    let mut engine = TacetEngine::new(provider, system_prompt.clone(), tools, engine_config)
        .with_permission_gate(gate);
    let Some(session_id) = options.session_id.as_deref() else {
        run_and_print(&mut engine, &options.prompt).await;
        return 0;
    };
    let path = session::database_path();
    let mut store = match session::open_session_store(&path) {
        Ok(store) => store,
        Err(err) => {
            eprintln!(
                "Erreur ouverture base de sessions `{}` : {err}",
                path.display()
            );
            return 1;
        }
    };
    let session_id =
        match session::ensure_persisted_session(&mut store, Some(session_id), &system_prompt) {
            Ok(id) => id,
            Err(err) => {
                eprintln!("Erreur création session : {err}");
                return 1;
            }
        };
    let mut turn_index = session::next_turn_index(&store, &session_id).unwrap_or_default();
    let mut streamed = false;
    let result = session::run_turn_and_persist(
        &mut engine,
        &mut store,
        &session_id,
        &mut turn_index,
        &options.prompt,
        |ev| print_engine_event(ev, &mut streamed),
    )
    .await;
    match result {
        Ok((answer, metrics)) => {
            if streamed {
                print_ticket(&metrics, engine.history().messages().len());
            } else {
                print_answer_and_ticket(&answer, &metrics, engine.history().messages().len());
            }
            0
        }
        Err(err) => {
            eprintln!("\n[erreur moteur] {err}");
            1
        }
    }
}

async fn run_and_print<P: LlmProvider>(engine: &mut TacetEngine<P>, prompt: &str) {
    let mut streamed = false;
    let result = engine
        .run_turn(prompt, |ev| print_engine_event(ev, &mut streamed))
        .await;

    match result {
        Ok((answer, metrics)) => {
            if streamed {
                print_ticket(&metrics, engine.history().messages().len());
            } else {
                print_answer_and_ticket(&answer, &metrics, engine.history().messages().len());
            }
        }
        Err(err) => {
            eprintln!("\n[erreur moteur] {err}");
        }
    }
}

fn print_answer_and_ticket(answer: &str, metrics: &TurnMetrics, history_len: usize) {
    println!("\ntacet > {answer}\n");
    print_ticket(metrics, history_len);
}

fn print_eval_help() {
    println!("Usage: tacet eval [OPTIONS]");
    println!(
        "  --suite <realistic|quick|coding|context|all>  Task suite to run (default: realistic)"
    );
    println!("  --mode <tacet|raw|compare>     Runner mode (default: tacet)");
    println!("  --runs <N>                     Number of passes for pass@1 / pass^k (default: 1)");
    println!("  --temp <float>                 Sampling temperature (default: 0.0)");
    println!("  --filter <pattern>             Filter tasks by ID or category substring");
    println!("  --model <name>                 Override the model used for this eval run");
    println!("  --driver <name>                Driver profile for threshold lookup (default: api)");
    println!("  --thresholds <path>            Threshold config JSON (default: built-in config/eval-thresholds.json)");
    println!("  --json-out <path>              Save structured JSON report to <path>");
    println!("  --baseline <path>              Compare against a saved baseline JSON report");
    println!("  --list                         List selected tasks without calling the LLM");
    println!();
    println!("Thresholds gate: measured suite pass@1, per-task tokens/quota and per-task duration are compared to the profile matching driver + model + suite + mode. Exit code is 0 when the threshold passes, 1 when it is missed and 2 on invalid options/config.");
}

fn parse_eval_options(args: &[String]) -> eval::EvalOptions {
    let mut opts = eval::EvalOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" if i + 1 < args.len() => {
                opts.mode = match args[i + 1].as_str() {
                    "raw" => eval::EvalMode::Raw,
                    "compare" => eval::EvalMode::Compare,
                    _ => eval::EvalMode::Tacet,
                };
                i += 2;
            }
            "--suite" if i + 1 < args.len() => {
                opts.suite = match args[i + 1].as_str() {
                    "quick" => eval::EvalSuite::Quick,
                    "coding" => eval::EvalSuite::Coding,
                    "context" => eval::EvalSuite::Context,
                    "all" => eval::EvalSuite::All,
                    _ => eval::EvalSuite::Realistic,
                };
                i += 2;
            }
            "--runs" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<usize>() {
                    opts.runs = n.max(1);
                }
                i += 2;
            }
            "--temp" if i + 1 < args.len() => {
                opts.temperature = args[i + 1].parse::<f32>().ok();
                i += 2;
            }
            "--filter" if i + 1 < args.len() => {
                opts.filter = Some(args[i + 1].clone());
                i += 2;
            }
            "--json-out" if i + 1 < args.len() => {
                opts.json_out = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--baseline" if i + 1 < args.len() => {
                opts.baseline = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--thresholds" if i + 1 < args.len() => {
                opts.thresholds = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--driver" if i + 1 < args.len() => {
                opts.driver = args[i + 1].trim().to_ascii_lowercase();
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                opts.model = Some(args[i + 1].clone());
                i += 2;
            }
            "--list" => {
                opts.list_only = true;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    opts
}

fn print_ticket(metrics: &TurnMetrics, history_len: usize) {
    println!("--- Ticket Télémétrie Tacet ---");
    println!(
        "Tokens LLM    : {} prompt ({} cachés, {:.0}% hit, ~{:.0} équiv. 0.1x) + {} réponse = {} total",
        metrics.prompt_tokens,
        metrics.cached_tokens,
        metrics.cache_hit_rate() * 100.0,
        metrics.effective_prompt_tokens(0.1),
        metrics.completion_tokens,
        metrics.total_tokens()
    );
    println!(
        "Filtrage Rust : {} chars filtrés (~{} tokens bruts évités)",
        metrics.saved_tool_chars(),
        metrics.estimated_tokens_saved()
    );
    println!(
        "Temps         : Rust {} ms | LLM {} ms | Appels outils : {}",
        metrics.tool_rust_ms, metrics.llm_ms, metrics.tool_calls_count
    );
    println!(
        "Historique    : {} messages propres (0 trace d'outil conservée)",
        history_len
    );
    if metrics.history_compactions > 0 {
        println!(
            "Compaction    : {} passe(s) | {} chars repliés (~{} tokens économisés)",
            metrics.history_compactions,
            metrics.history_compacted_chars,
            metrics.estimated_history_tokens_saved()
        );
    }
    println!("-------------------------------");
}

/// Loads a simple `.env` file (`KEY=VALUE`) with no external dependency and
/// returns the variable names actually set from the file (never their values).
fn load_dotenv() -> Vec<String> {
    let mut loaded = Vec::new();
    let candidates = [Path::new(".env"), Path::new("../../.env")];
    for path in candidates {
        if let Ok(content) = fs::read_to_string(path) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((key, val)) = line.split_once('=') {
                    let key = key.trim();
                    let val = val.trim().trim_matches('"').trim_matches('\'');
                    if env::var(key).is_err() {
                        env::set_var(key, val);
                        loaded.push(key.to_string());
                    }
                }
            }
            break;
        }
    }
    loaded
}

#[cfg(test)]
mod tests {
    use super::SYSTEM_PROMPT;

    #[test]
    fn system_prompt_steers_early_write_and_budget_reservation() {
        assert!(SYSTEM_PROMPT.contains("write_file"));
        assert!(SYSTEM_PROMPT.contains("dès que la modification est claire"));
        assert!(SYSTEM_PROMPT.contains("au lieu de relire"));
    }
}
