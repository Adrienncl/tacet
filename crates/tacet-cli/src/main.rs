mod eval;

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use tacet_core::engine::{EngineConfig, TacetEngine};
use tacet_core::events::EngineEvent;
use tacet_core::metrics::TurnMetrics;
use tacet_core::openai::OpenAiCompatibleClient;
use tacet_tools::default_tools;

const SYSTEM_PROMPT: &str = "Tu es Tacet, assistant autonome rapide et sobre en tokens. \
Les fichiers du projet sont dans le dossier courant ('.'). \
Si un nom de fichier est connu, appelle `read_file` directement ; pour un symbole ou une version, utilise `search_text` ; n'utilise `run_shell` que si aucun outil fichier/recherche/web ne suffit. \
Réponds de façon concise.";

#[tokio::main]
async fn main() {
    load_dotenv();

    let base_url =
        env::var("TACET_API_BASE_URL").unwrap_or_else(|_| "https://opencode.ai/zen/go/v1".into());
    let model = env::var("TACET_MODEL").unwrap_or_else(|_| "deepseek-v4.1-flash".into());
    let tool_max_chars: usize = env::var("TACET_TOOL_MAX_CHARS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);

    let api_key = match env::var("TACET_API_KEY") {
        Ok(k) if !k.trim().is_empty() && !k.contains("colle_ta_cle") => k,
        _ => {
            eprintln!("Erreur : variable TACET_API_KEY absente ou non configurée.");
            eprintln!("Copie `.env.example` vers `.env` et colle ta clé OpenCode Go.");
            std::process::exit(1);
        }
    };

    let client = OpenAiCompatibleClient::new(base_url, api_key, model);
    let args: Vec<String> = env::args().skip(1).collect();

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
            eval::run_eval_suite(
                client,
                SYSTEM_PROMPT,
                EngineConfig {
                    max_steps: 8,
                    tool_max_chars,
                },
            )
            .await;
        }
        Some("ask") => {
            let prompt = args[1..].join(" ");
            if prompt.trim().is_empty() {
                eprintln!("Usage : tacet ask \"ta question\"");
                std::process::exit(1);
            }
            let mut engine = TacetEngine::new(
                client,
                SYSTEM_PROMPT,
                default_tools(),
                EngineConfig {
                    max_steps: 8,
                    tool_max_chars,
                },
            );
            run_and_print(&mut engine, &prompt).await;
        }
        _ => {
            println!("=== TACET v0.1.0 (Étape 1 — Banc d'essai CLI) ===");
            println!(
                "Modèle : {} | Plafond outil Rust : {} chars",
                client.model(),
                tool_max_chars
            );
            println!("Commandes : tape ta demande, ou 'exit' pour quitter.\n");

            let mut engine = TacetEngine::new(
                client,
                SYSTEM_PROMPT,
                default_tools(),
                EngineConfig {
                    max_steps: 8,
                    tool_max_chars,
                },
            );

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

                run_and_print(&mut engine, trimmed).await;
                println!();
            }
        }
    }
}

async fn run_and_print(engine: &mut TacetEngine<OpenAiCompatibleClient>, prompt: &str) {
    let result = engine
        .run_turn(prompt, |event| match event {
            EngineEvent::ToolStarted {
                tool_name,
                arguments_json,
            } => {
                println!("  [outil] `{tool_name}`({arguments_json})...");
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
            EngineEvent::TurnStarted { .. } | EngineEvent::TurnCompleted { .. } => {}
        })
        .await;

    match result {
        Ok((answer, metrics)) => {
            println!("\ntacet > {answer}\n");
            print_ticket(&metrics, engine.history().messages().len());
        }
        Err(err) => {
            eprintln!("\n[erreur moteur] {err}");
        }
    }
}

fn print_ticket(metrics: &TurnMetrics, history_len: usize) {
    println!("--- Ticket Télémétrie Tacet ---");
    println!(
        "Tokens LLM    : {} prompt ({} cachés) + {} réponse = {} total",
        metrics.prompt_tokens,
        metrics.cached_tokens,
        metrics.completion_tokens,
        metrics.total_tokens()
    );
    println!(
        "Économie Rust : {} chars filtrés (~{} tokens évités)",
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
    println!("-------------------------------");
}

/// Charge un fichier `.env` simple (`CLE=VALEUR`) sans dépendance externe.
fn load_dotenv() {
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
                    }
                }
            }
            break;
        }
    }
}
