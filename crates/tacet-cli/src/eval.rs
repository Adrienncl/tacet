//! Banc d'essai `tacet eval` (Étape 1.5) :
//! Mesure objectivement le taux de réussite (%), le coût exact en tokens
//! et la latence (Rust vs LLM) sur 4 tâches représentatives.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use tacet_core::engine::{EngineConfig, TacetEngine};
use tacet_core::events::EngineEvent;
use tacet_core::metrics::TurnMetrics;
use tacet_core::openai::OpenAiCompatibleClient;
use tacet_tools::default_tools;

struct EvalResult {
    id: &'static str,
    passed: bool,
    reason: String,
    tool_trace: Vec<String>,
    metrics: TurnMetrics,
}

pub async fn run_eval_suite(
    client: OpenAiCompatibleClient,
    system_prompt: &str,
    config: EngineConfig,
) {
    println!("=== TACET EVAL — Banc d'essai v0.1 ===");
    println!(
        "Modèle : {} | Plafond outil : {} chars | Max étapes : {}\n",
        client.model(),
        config.tool_max_chars,
        config.max_steps
    );

    let mut results = Vec::new();

    // T1 : Recherche précise dans le code
    results.push(
        run_single_task(
            "T1_search_precision",
            "Dans quel fichier exact et quelle formule est calculée la fonction `estimated_tokens_saved` ? Donne le nom du fichier et la formule.",
            &client,
            system_prompt,
            &config,
            |ans| {
                let low = ans.to_lowercase();
                let ok_file = low.contains("metrics.rs");
                let ok_formula = low.contains("/ 4") || low.contains("/4") || low.contains("divisé par 4");
                if ok_file && ok_formula {
                    (true, "fichier + formule trouvés".into())
                } else {
                    (false, format!("attendu metrics.rs + /4 (reçu: {})", truncate(ans, 90)))
                }
            },
        )
        .await,
    );

    // T2 : Lecture + Synthèse documentaire (le cas qui coûtait 7 856 tokens au test initial)
    results.push(
        run_single_task(
            "T2_doc_summary",
            "Quelles sont les 4 règles d'or de ARCHITECTURE.md ? Cite les 4 termes exacts : SessionHistory, OutputVault, TurnMetrics, EngineEvent.",
            &client,
            system_prompt,
            &config,
            |ans| {
                let low = ans.to_lowercase();
                let required = ["sessionhistory", "outputvault", "turnmetrics", "engineevent"];
                let missing: Vec<&&str> = required.iter().filter(|k| !low.contains(**k)).collect();
                if missing.is_empty() {
                    (true, "4/4 règles citées".into())
                } else {
                    (false, format!("manquant: {missing:?}"))
                }
            },
        )
        .await,
    );

    // T3 : Extraction dans un GROS fichier (Cargo.lock ~ 40 000+ chars)
    results.push(
        run_single_task(
            "T3_large_file_lock",
            "Dans Cargo.lock, quelle version exacte du crate `reqwest` est verrouillée ? Réponds uniquement avec le numéro de version.",
            &client,
            system_prompt,
            &config,
            |ans| {
                if ans.contains("0.12.28") {
                    (true, "version exacte 0.12.28".into())
                } else {
                    (false, format!("attendu 0.12.28 (reçu: {})", truncate(ans, 80)))
                }
            },
        )
        .await,
    );

    // T4 : Multi-tours consécutifs (vérifie la qualité + 0 fuite d'outil dans SessionHistory)
    results.push(run_multi_turn_task(&client, system_prompt, &config).await);

    // T5 : Récupération web filtrée en Rust (HTML -> texte pur sans bruit)
    results.push(
        run_single_task(
            "T5_web_html_strip",
            "Récupère https://example.com avec `http_fetch` et donne uniquement le titre principal de la page.",
            &client,
            system_prompt,
            &config,
            |ans| {
                if ans.to_lowercase().contains("example domain") {
                    (true, "titre 'Example Domain' extrait".into())
                } else {
                    (false, format!("attendu 'Example Domain' (reçu: {})", truncate(ans, 80)))
                }
            },
        )
        .await,
    );

    print_summary(&results, client.model(), &config);
}

async fn run_single_task<V>(
    id: &'static str,
    prompt: &str,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
    verify: V,
) -> EvalResult
where
    V: Fn(&str) -> (bool, String),
{
    print!("Exécution {id}... ");
    let _ = std::io::stdout().flush();

    let mut engine = TacetEngine::new(
        client.clone(),
        system_prompt,
        default_tools(),
        config.clone(),
    );

    let mut tool_trace = Vec::new();
    match engine
        .run_turn(prompt, |ev| {
            if let EngineEvent::ToolStarted {
                tool_name,
                arguments_json,
            } = ev
            {
                tool_trace.push(format!("{tool_name}({})", truncate(&arguments_json, 45)));
            }
        })
        .await
    {
        Ok((answer, metrics)) => {
            let (passed, reason) = verify(&answer);
            let badge = if passed { "PASS" } else { "FAIL" };
            let trace = if tool_trace.is_empty() {
                "aucun".to_string()
            } else {
                tool_trace.join(" -> ")
            };
            println!(
                "[{badge}] {} tokens | {} outils [{trace}] | Rust {}ms / LLM {}ms ({reason})",
                metrics.total_tokens(),
                metrics.tool_calls_count,
                metrics.tool_rust_ms,
                metrics.llm_ms
            );
            EvalResult {
                id,
                passed,
                reason,
                tool_trace,
                metrics,
            }
        }
        Err(err) => {
            println!("[FAIL] Erreur moteur : {err}");
            EvalResult {
                id,
                passed: false,
                reason: err,
                tool_trace,
                metrics: TurnMetrics::default(),
            }
        }
    }
}

async fn run_multi_turn_task(
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> EvalResult {
    let id = "T4_multi_turn_purge";
    print!("Exécution {id}... ");
    let _ = std::io::stdout().flush();

    let mut engine = TacetEngine::new(
        client.clone(),
        system_prompt,
        default_tools(),
        config.clone(),
    );

    let mut tool_trace = Vec::new();
    let turn1 = engine
        .run_turn("Liste les sous-dossiers présents dans `crates`.", |ev| {
            if let EngineEvent::ToolStarted {
                tool_name,
                arguments_json,
            } = ev
            {
                tool_trace.push(format!("{tool_name}({})", truncate(&arguments_json, 45)));
            }
        })
        .await;
    let Ok((_, m1)) = turn1 else {
        let err = turn1.unwrap_err();
        println!("[FAIL] Tour 1 échoué : {err}");
        return EvalResult {
            id,
            passed: false,
            reason: err,
            tool_trace,
            metrics: TurnMetrics::default(),
        };
    };

    let turn2 = engine
        .run_turn(
            "Parmi ces crates, lequel contient la structure `TacetEngine` ? Donne juste son nom.",
            |ev| {
                if let EngineEvent::ToolStarted {
                    tool_name,
                    arguments_json,
                } = ev
                {
                    tool_trace.push(format!("{tool_name}({})", truncate(&arguments_json, 45)));
                }
            },
        )
        .await;
    let Ok((ans2, m2)) = turn2 else {
        let err = turn2.unwrap_err();
        println!("[FAIL] Tour 2 échoué : {err}");
        return EvalResult {
            id,
            passed: false,
            reason: err,
            tool_trace,
            metrics: m1,
        };
    };

    let combined = TurnMetrics {
        prompt_tokens: m1.prompt_tokens + m2.prompt_tokens,
        completion_tokens: m1.completion_tokens + m2.completion_tokens,
        cached_tokens: m1.cached_tokens + m2.cached_tokens,
        tool_calls_count: m1.tool_calls_count + m2.tool_calls_count,
        raw_tool_chars: m1.raw_tool_chars + m2.raw_tool_chars,
        sent_tool_chars: m1.sent_tool_chars + m2.sent_tool_chars,
        tool_rust_ms: m1.tool_rust_ms + m2.tool_rust_ms,
        llm_ms: m1.llm_ms + m2.llm_ms,
    };

    // Après 2 tours : 1 System + 2 User + 2 Assistant = 5 messages exacts (0 outil conservé)
    let history_clean = engine.history().messages().len() == 5;
    let answer_ok = ans2.to_lowercase().contains("tacet-core");
    let passed = history_clean && answer_ok;
    let reason = if passed {
        "tacet-core trouvé + historique=5 (0 trace d'outil)".into()
    } else {
        format!(
            "answer_ok={answer_ok}, history_len={} (reçu: {})",
            engine.history().messages().len(),
            truncate(&ans2, 60)
        )
    };

    let badge = if passed { "PASS" } else { "FAIL" };
    let trace = tool_trace.join(" -> ");
    println!(
        "[{badge}] {} tokens | {} outils [{trace}] | Rust {}ms / LLM {}ms ({reason})",
        combined.total_tokens(),
        combined.tool_calls_count,
        combined.tool_rust_ms,
        combined.llm_ms
    );

    EvalResult {
        id,
        passed,
        reason,
        tool_trace,
        metrics: combined,
    }
}

fn print_summary(results: &[EvalResult], model: &str, config: &EngineConfig) {
    let total = results.len();
    let passed = results.iter().filter(|r| r.passed).count();
    let total_tokens: u32 = results.iter().map(|r| r.metrics.total_tokens()).sum();
    let total_prompt: u32 = results.iter().map(|r| r.metrics.prompt_tokens).sum();
    let total_cached: u32 = results.iter().map(|r| r.metrics.cached_tokens).sum();
    let total_completion: u32 = results.iter().map(|r| r.metrics.completion_tokens).sum();
    let total_saved: usize = results
        .iter()
        .map(|r| r.metrics.estimated_tokens_saved())
        .sum();
    let total_tools: u32 = results.iter().map(|r| r.metrics.tool_calls_count).sum();
    let total_rust_ms: u64 = results.iter().map(|r| r.metrics.tool_rust_ms).sum();
    let total_llm_ms: u64 = results.iter().map(|r| r.metrics.llm_ms).sum();

    println!("\n================ BILAN TACET EVAL ================");
    for r in results {
        let mark = if r.passed { "OK  " } else { "FAIL" };
        let trace = r.tool_trace.join("->");
        println!(
            "  [{mark}] {:<20} | {:>5} tok | {:>2} outils ({trace}) | {}",
            r.id,
            r.metrics.total_tokens(),
            r.metrics.tool_calls_count,
            r.reason
        );
    }
    println!("--------------------------------------------------");
    println!(
        "Score global  : {passed}/{total} ({:.0} %)",
        (passed as f64 / total as f64) * 100.0
    );
    println!("Tokens totaux : {total_tokens} ({total_prompt} prompt dont {total_cached} cachés + {total_completion} réponse)");
    println!("Tokens évités : ~{total_saved} (filtrage Rust / Vault)");
    println!(
        "Temps total   : Rust {total_rust_ms} ms | LLM {total_llm_ms} ms | {total_tools} outils"
    );
    println!("==================================================");

    // Enregistre la ligne dans `.tacet/eval_history.log` (ignoré par Git) pour comparer les runs
    let _ = fs::create_dir_all(".tacet");
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(Path::new(".tacet/eval_history.log"))
    {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(
            f,
            "ts={ts} model={model} max_chars={} score={passed}/{total} tokens={total_tokens} cached={total_cached} saved={total_saved} tools={total_tools} rust_ms={total_rust_ms} llm_ms={total_llm_ms}",
            config.tool_max_chars
        );
    }
}

fn truncate(s: &str, max: usize) -> String {
    let clean = s.replace('\n', " ");
    if clean.chars().count() <= max {
        clean
    } else {
        let head: String = clean.chars().take(max).collect();
        format!("{head}...")
    }
}
