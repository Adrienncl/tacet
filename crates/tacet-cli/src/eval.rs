//! Banc d'essai `tacet eval` (v0.2) :
//! Mesure objectivement le taux de réussite (%), le coût réel en tokens
//! (prompt, cachés, % hit, tokens prompt équivalents 0.1x) et la latence
//! sur 7 tâches (dont débordement Vault et multi-tour long), avec comparaison
//! directe contre une baseline `raw` (sans folding, sans vault, sans purge).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tacet_core::engine::{EngineConfig, TacetEngine};
use tacet_core::events::EngineEvent;
use tacet_core::llm::LlmTurnOutput;
use tacet_core::metrics::TurnMetrics;
use tacet_core::openai::OpenAiCompatibleClient;
use tacet_core::tool::{Tool, ToolSpec};
use tacet_tools::default_tools;

const CACHE_DISCOUNT: f64 = 0.1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalMode {
    Tacet,
    Raw,
    Compare,
}

#[derive(Debug, Clone, Copy)]
pub struct EvalOptions {
    pub mode: EvalMode,
    pub runs: usize,
    pub temperature: Option<f32>,
}

impl Default for EvalOptions {
    fn default() -> Self {
        Self {
            mode: EvalMode::Tacet,
            runs: 1,
            temperature: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunnerKind {
    Tacet,
    Raw,
}

impl RunnerKind {
    fn label(self) -> &'static str {
        match self {
            RunnerKind::Tacet => "tacet",
            RunnerKind::Raw => "raw",
        }
    }
}

struct EvalResult {
    id: &'static str,
    passed: bool,
    reason: String,
    tool_trace: Vec<String>,
    metrics: TurnMetrics,
}

struct SuiteSummary {
    mode: RunnerKind,
    passed: usize,
    total: usize,
    metrics: TurnMetrics,
}

/// Harnais minimaliste « raw history » (uniquement dans `tacet-cli` pour l'eval) :
/// conserve tous les appels et sorties brutes d'outils dans l'historique sans troncature,
/// sans folding et sans purge inter-tours.
struct RawBaselineRunner {
    client: OpenAiCompatibleClient,
    messages: Vec<Value>,
    tools: Vec<Box<dyn Tool>>,
    max_steps: usize,
}

impl RawBaselineRunner {
    fn new(
        client: OpenAiCompatibleClient,
        system_prompt: &str,
        tools: Vec<Box<dyn Tool>>,
        max_steps: usize,
    ) -> Self {
        Self {
            client,
            messages: vec![json!({
                "role": "system",
                "content": system_prompt,
            })],
            tools,
            max_steps,
        }
    }

    async fn run_turn(
        &mut self,
        user_input: &str,
        tool_trace: &mut Vec<String>,
    ) -> Result<(String, TurnMetrics), String> {
        self.messages.push(json!({
            "role": "user",
            "content": user_input,
        }));

        let specs: Vec<ToolSpec> = self.tools.iter().map(|t| t.spec()).collect();
        let mut metrics = TurnMetrics::default();

        for _ in 0..self.max_steps {
            let llm_start = Instant::now();
            let response = self
                .client
                .complete_raw_messages(&self.messages, &specs)
                .await?;
            metrics.llm_ms += llm_start.elapsed().as_millis() as u64;
            metrics.prompt_tokens += response.usage.prompt_tokens;
            metrics.completion_tokens += response.usage.completion_tokens;
            metrics.cached_tokens += response.usage.cached_tokens;

            match response.output {
                LlmTurnOutput::FinalAnswer(answer) => {
                    self.messages.push(json!({
                        "role": "assistant",
                        "content": answer,
                    }));
                    return Ok((answer, metrics));
                }
                LlmTurnOutput::ToolCalls(calls) => {
                    let tool_calls_json: Vec<Value> = calls
                        .iter()
                        .map(|c| {
                            json!({
                                "id": c.id,
                                "type": "function",
                                "function": {
                                    "name": c.name,
                                    "arguments": c.arguments_json,
                                }
                            })
                        })
                        .collect();
                    self.messages.push(json!({
                        "role": "assistant",
                        "content": Value::Null,
                        "tool_calls": tool_calls_json,
                    }));

                    for call in calls {
                        tool_trace.push(format!(
                            "{}({})",
                            call.name,
                            truncate(&call.arguments_json, 45)
                        ));
                        let t0 = Instant::now();
                        let raw_output = self.execute_tool(&call.name, &call.arguments_json).await;
                        metrics.tool_rust_ms += t0.elapsed().as_millis() as u64;
                        metrics.tool_calls_count += 1;
                        let chars = raw_output.chars().count();
                        metrics.raw_tool_chars += chars;
                        metrics.sent_tool_chars += chars;

                        self.messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call.id,
                            "content": raw_output,
                        }));
                    }
                }
            }
        }

        Err(format!(
            "Limite de {} étapes d'outils atteinte sans réponse finale (raw).",
            self.max_steps
        ))
    }

    async fn execute_tool(&self, name: &str, arguments_json: &str) -> String {
        match self.tools.iter().find(|t| t.spec().name == name) {
            Some(tool) => match tool.execute_raw(arguments_json).await {
                Ok(out) => out,
                Err(err) => format!("ERREUR OUTIL {name}: {err}"),
            },
            None => format!("ERREUR: outil inconnu '{name}'"),
        }
    }
}

enum EvalSession {
    Tacet(TacetEngine<OpenAiCompatibleClient>),
    Raw(RawBaselineRunner),
}

impl EvalSession {
    fn new(
        kind: RunnerKind,
        client: OpenAiCompatibleClient,
        system_prompt: &str,
        config: &EngineConfig,
    ) -> Self {
        match kind {
            RunnerKind::Tacet => EvalSession::Tacet(TacetEngine::new(
                client,
                system_prompt,
                default_tools(),
                config.clone(),
            )),
            RunnerKind::Raw => EvalSession::Raw(RawBaselineRunner::new(
                client,
                system_prompt,
                default_tools(),
                config.max_steps,
            )),
        }
    }

    async fn run_turn(
        &mut self,
        prompt: &str,
        tool_trace: &mut Vec<String>,
    ) -> Result<(String, TurnMetrics), String> {
        match self {
            EvalSession::Tacet(engine) => {
                engine
                    .run_turn(prompt, |ev| {
                        if let EngineEvent::ToolStarted {
                            tool_name,
                            arguments_json,
                        } = ev
                        {
                            tool_trace
                                .push(format!("{tool_name}({})", truncate(&arguments_json, 45)));
                        }
                    })
                    .await
            }
            EvalSession::Raw(raw) => raw.run_turn(prompt, tool_trace).await,
        }
    }

    fn tacet_history_len(&self) -> Option<usize> {
        match self {
            EvalSession::Tacet(engine) => Some(engine.history().messages().len()),
            EvalSession::Raw(_) => None,
        }
    }

    fn tacet_vault_entries(&self) -> Option<usize> {
        match self {
            EvalSession::Tacet(engine) => Some(engine.vault_entries_count()),
            EvalSession::Raw(_) => None,
        }
    }
}

pub async fn run_eval_suite(
    client: OpenAiCompatibleClient,
    system_prompt: &str,
    config: EngineConfig,
    opts: EvalOptions,
) {
    let temp_str = opts
        .temperature
        .map(|t| format!("{t:.2}"))
        .unwrap_or_else(|| "default".to_string());
    println!("=== TACET EVAL — Banc d'essai v0.2 ===");
    println!(
        "Modèle : {} | Mode : {:?} | Passes : {} | Temp : {} | Plafond : {} chars | Max étapes : {}\n",
        client.model(),
        opts.mode,
        opts.runs,
        temp_str,
        config.tool_max_chars,
        config.max_steps
    );

    let kinds: &[RunnerKind] = match opts.mode {
        EvalMode::Tacet => &[RunnerKind::Tacet],
        EvalMode::Raw => &[RunnerKind::Raw],
        EvalMode::Compare => &[RunnerKind::Tacet, RunnerKind::Raw],
    };

    let mut summaries = Vec::new();
    for &kind in kinds {
        let mut agg_passed = 0usize;
        let mut agg_total = 0usize;
        let mut agg_metrics = TurnMetrics::default();

        for run_idx in 1..=opts.runs {
            if kinds.len() > 1 || opts.runs > 1 {
                println!(
                    "\n>>> Mode [{}] — Passe {run_idx}/{} <<<",
                    kind.label().to_uppercase(),
                    opts.runs
                );
            }
            let results = run_single_pass(kind, &client, system_prompt, &config).await;
            let summary = summarize_and_log(kind, &results, client.model(), &config);
            agg_passed += summary.passed;
            agg_total += summary.total;
            agg_metrics = add_metrics(&agg_metrics, &summary.metrics);
        }

        summaries.push(SuiteSummary {
            mode: kind,
            passed: agg_passed,
            total: agg_total,
            metrics: agg_metrics,
        });
    }

    if summaries.len() == 2 {
        print_comparison(&summaries[0], &summaries[1], opts.runs);
    }
}

async fn run_single_pass(
    kind: RunnerKind,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> Vec<EvalResult> {
    let mut results = Vec::new();

    // T1 : Recherche précise dans le code
    results.push(
        run_single_task(
            kind,
            "T1_search_precision",
            "Dans quel fichier exact et quelle formule est calculée la fonction `estimated_tokens_saved` ? Donne le nom du fichier et la formule.",
            client,
            system_prompt,
            config,
            |ans, _| {
                let low = ans.to_lowercase();
                let ok_file = low.contains("metrics.rs");
                let ok_formula =
                    low.contains("/ 4") || low.contains("/4") || low.contains("divisé par 4");
                if ok_file && ok_formula {
                    (true, "fichier + formule trouvés".into())
                } else {
                    (
                        false,
                        format!("attendu metrics.rs + /4 (reçu: {})", truncate(ans, 90)),
                    )
                }
            },
        )
        .await,
    );

    // T2 : Lecture + Synthèse documentaire
    results.push(
        run_single_task(
            kind,
            "T2_doc_summary",
            "Quelles sont les 4 règles d'or de ARCHITECTURE.md ? Cite les 4 termes exacts : SessionHistory, OutputVault, TurnMetrics, EngineEvent.",
            client,
            system_prompt,
            config,
            |ans, _| {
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
            kind,
            "T3_large_file_lock",
            "Dans Cargo.lock, quelle version exacte du crate `reqwest` est verrouillée ? Réponds uniquement avec le numéro de version.",
            client,
            system_prompt,
            config,
            |ans, _| {
                if ans.contains("0.12.28") {
                    (true, "version exacte 0.12.28".into())
                } else {
                    (
                        false,
                        format!("attendu 0.12.28 (reçu: {})", truncate(ans, 80)),
                    )
                }
            },
        )
        .await,
    );

    // T4 : Multi-tours court (2 tours)
    results.push(run_multi_turn_task(kind, client, system_prompt, config).await);

    // T5 : Récupération web filtrée en Rust (HTML -> texte pur sans bruit)
    results.push(
        run_single_task(
            kind,
            "T5_web_html_strip",
            "Récupère https://example.com avec `http_fetch` et donne uniquement le titre principal de la page.",
            client,
            system_prompt,
            config,
            |ans, _| {
                if ans.to_lowercase().contains("example domain") {
                    (true, "titre 'Example Domain' extrait".into())
                } else {
                    (
                        false,
                        format!("attendu 'Example Domain' (reçu: {})", truncate(ans, 80)),
                    )
                }
            },
        )
        .await,
    );

    // T6 : Débordement Vault (> 3 000 chars) avec erreur critique en FIN de log
    results.push(run_vault_overflow_task(kind, client, system_prompt, config).await);

    // T7 : Multi-tours long (4 tours consécutifs sur le dépôt)
    results.push(run_long_multi_turn_task(kind, client, system_prompt, config).await);

    results
}

async fn run_single_task<V>(
    kind: RunnerKind,
    id: &'static str,
    prompt: &str,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
    verify: V,
) -> EvalResult
where
    V: Fn(&str, &EvalSession) -> (bool, String),
{
    print!("Exécution {id}... ");
    let _ = std::io::stdout().flush();

    let mut session = EvalSession::new(kind, client.clone(), system_prompt, config);
    let mut tool_trace = Vec::new();
    match session.run_turn(prompt, &mut tool_trace).await {
        Ok((answer, metrics)) => {
            let (passed, reason) = verify(&answer, &session);
            print_task_line(passed, &metrics, &tool_trace, &reason);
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
    kind: RunnerKind,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> EvalResult {
    let id = "T4_multi_turn_purge";
    print!("Exécution {id}... ");
    let _ = std::io::stdout().flush();

    let mut session = EvalSession::new(kind, client.clone(), system_prompt, config);
    let mut tool_trace = Vec::new();

    let turn1 = session
        .run_turn(
            "Liste les sous-dossiers présents dans `crates`.",
            &mut tool_trace,
        )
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

    let turn2 = session
        .run_turn(
            "Parmi ces crates, lequel contient la structure `TacetEngine` ? Donne juste son nom.",
            &mut tool_trace,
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

    let combined = add_metrics(&m1, &m2);
    let history_clean = session.tacet_history_len().map(|n| n == 5).unwrap_or(true);
    let answer_ok = ans2.to_lowercase().contains("tacet-core");
    let passed = history_clean && answer_ok;
    let reason = if passed {
        match session.tacet_history_len() {
            Some(len) => format!("tacet-core trouvé + historique={len} (0 trace d'outil)"),
            None => "tacet-core trouvé (baseline raw)".into(),
        }
    } else {
        format!(
            "answer_ok={answer_ok}, history_len={:?} (reçu: {})",
            session.tacet_history_len(),
            truncate(&ans2, 60)
        )
    };

    print_task_line(passed, &combined, &tool_trace, &reason);
    EvalResult {
        id,
        passed,
        reason,
        tool_trace,
        metrics: combined,
    }
}

/// Génère un fichier de log > 12 000 chars dans `std::env::temp_dir()` avec l'erreur critique
/// placée à la fin (ligne 210/220) pour exercer réellement `OutputVault` et la troncature.
async fn run_vault_overflow_task(
    kind: RunnerKind,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> EvalResult {
    let id = "T6_vault_overflow";
    let log_path = build_large_eval_log();
    let path_str = log_path.to_string_lossy().replace('\\', "/");
    let prompt = format!(
        "Lis le fichier de log `{path_str}` avec `read_file` et donne le code d'erreur exact (`ERR-...`) ainsi que la cause racine de l'échec final."
    );

    let result = run_single_task(
        kind,
        id,
        &prompt,
        client,
        system_prompt,
        config,
        |ans, session| {
            let low = ans.to_lowercase();
            let ok_code = low.contains("err-tacet-9472");
            let ok_cause = low.contains("connection_pool_exhausted");
            let vault_note = session
                .tacet_vault_entries()
                .map(|n| format!(", vault={n}"))
                .unwrap_or_default();
            if ok_code && ok_cause {
                (true, format!("erreur finale trouvée{vault_note}"))
            } else {
                (
                    false,
                    format!(
                        "attendu ERR-TACET-9472 + connection_pool_exhausted{vault_note} (reçu: {})",
                        truncate(ans, 70)
                    ),
                )
            }
        },
    )
    .await;

    let _ = fs::remove_file(&log_path);
    result
}

async fn run_long_multi_turn_task(
    kind: RunnerKind,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> EvalResult {
    let id = "T7_long_multi_turn";
    print!("Exécution {id}... ");
    let _ = std::io::stdout().flush();

    let turns = [
        "Inspecte `crates/tacet-core/src/metrics.rs` et cite les méthodes publiques de `TurnMetrics`.",
        "Regarde `crates/tacet-core/src/tool.rs` et explique en une phrase ce que fait `enforce_output_budget` quand une sortie dépasse la limite.",
        "Dans `crates/tacet-core/src/engine.rs`, quelle est la valeur par défaut de `tool_max_chars` et quelle méthode exécute `read_vault` ?",
        "En combinant tes 3 réponses précédentes sans relire inutilement, donne en une ligne : le nom de la struct de métriques, la valeur par défaut de `tool_max_chars`, et le nom du coffre où part le surplus.",
    ];

    let mut session = EvalSession::new(kind, client.clone(), system_prompt, config);
    let mut tool_trace = Vec::new();
    let mut combined = TurnMetrics::default();
    let mut last_answer = String::new();

    for (idx, prompt) in turns.iter().enumerate() {
        match session.run_turn(prompt, &mut tool_trace).await {
            Ok((ans, m)) => {
                combined = add_metrics(&combined, &m);
                last_answer = ans;
            }
            Err(err) => {
                println!("[FAIL] Tour {} échoué : {err}", idx + 1);
                return EvalResult {
                    id,
                    passed: false,
                    reason: format!("tour {} échoué: {err}", idx + 1),
                    tool_trace,
                    metrics: combined,
                };
            }
        }
    }

    let low = last_answer.to_lowercase();
    let ok_struct = low.contains("turnmetrics");
    let ok_limit = low.contains("3000") || low.contains("3 000") || low.contains("3_000");
    let ok_vault = low.contains("outputvault");
    // 1 System + 4 User + 4 Assistant = 9 messages propres en mode Tacet
    let history_clean = session.tacet_history_len().map(|n| n == 9).unwrap_or(true);
    let passed = ok_struct && ok_limit && ok_vault && history_clean;
    let reason = if passed {
        match session.tacet_history_len() {
            Some(len) => format!("synthèse 4 tours OK + historique={len}"),
            None => "synthèse 4 tours OK (baseline raw)".into(),
        }
    } else {
        format!(
            "struct={ok_struct}, limit={ok_limit}, vault={ok_vault}, hist={:?} (reçu: {})",
            session.tacet_history_len(),
            truncate(&last_answer, 70)
        )
    };

    print_task_line(passed, &combined, &tool_trace, &reason);
    EvalResult {
        id,
        passed,
        reason,
        tool_trace,
        metrics: combined,
    }
}

fn build_large_eval_log() -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("tacet_eval_large_{ts}.log"));
    let mut content = String::with_capacity(14_000);
    for i in 1..=205 {
        content.push_str(&format!(
            "2026-01-15T10:{:02}:{:02}Z INFO worker_pool::tick batch={i:03} status=ok processed=128 latency_ms=14\n",
            (i / 60) % 60,
            i % 60
        ));
    }
    content
        .push_str("2026-01-15T10:04:01Z WARN worker_pool::db active_conns=64/64 queue_depth=19\n");
    content.push_str("2026-01-15T10:04:02Z WARN worker_pool::db acquire_timeout=5000ms retry=1\n");
    content.push_str("2026-01-15T10:04:07Z ERROR worker_pool::db code=ERR-TACET-9472 root_cause=connection_pool_exhausted\n");
    content.push_str(
        "2026-01-15T10:04:07Z ERROR runtime::shutdown fatal_error=ERR-TACET-9472 exiting=1\n",
    );
    let _ = fs::write(&path, content);
    path
}

fn print_task_line(passed: bool, metrics: &TurnMetrics, tool_trace: &[String], reason: &str) {
    let badge = if passed { "PASS" } else { "FAIL" };
    let trace = if tool_trace.is_empty() {
        "aucun".to_string()
    } else {
        tool_trace.join(" -> ")
    };
    println!(
        "[{badge}] {} tok ({:.0}% cache, ~{:.0} équiv.) | {} outils [{trace}] | Rust {}ms / LLM {}ms ({reason})",
        metrics.total_tokens(),
        metrics.cache_hit_rate() * 100.0,
        metrics.effective_prompt_tokens(CACHE_DISCOUNT),
        metrics.tool_calls_count,
        metrics.tool_rust_ms,
        metrics.llm_ms
    );
}

fn summarize_and_log(
    kind: RunnerKind,
    results: &[EvalResult],
    model: &str,
    config: &EngineConfig,
) -> SuiteSummary {
    let total = results.len();
    let passed = results.iter().filter(|r| r.passed).count();
    let agg = results.iter().fold(TurnMetrics::default(), |acc, r| {
        add_metrics(&acc, &r.metrics)
    });
    let hit_pct = agg.cache_hit_rate() * 100.0;
    let eff_prompt = agg.effective_prompt_tokens(CACHE_DISCOUNT);

    println!(
        "\n================ BILAN TACET EVAL [{}] ================",
        kind.label().to_uppercase()
    );
    for r in results {
        let mark = if r.passed { "OK  " } else { "FAIL" };
        let trace = r.tool_trace.join("->");
        println!(
            "  [{mark}] {:<20} | {:>6} tok ({:>3.0}% hit) | {:>2} outils ({trace}) | {}",
            r.id,
            r.metrics.total_tokens(),
            r.metrics.cache_hit_rate() * 100.0,
            r.metrics.tool_calls_count,
            r.reason
        );
    }
    println!("--------------------------------------------------------");
    println!(
        "Score global   : {passed}/{total} ({:.0} %)",
        (passed as f64 / total as f64) * 100.0
    );
    println!(
        "Tokens totaux  : {} ({} prompt dont {} cachés [{hit_pct:.1}% hit] + {} réponse)",
        agg.total_tokens(),
        agg.prompt_tokens,
        agg.cached_tokens,
        agg.completion_tokens
    );
    println!(
        "Prompt facturé : {} non-cachés | ~{eff_prompt:.0} équiv. (remise cache 10x)",
        agg.uncached_prompt_tokens()
    );
    println!(
        "Filtrage Rust  : {} chars bloqués (~{} tokens bruts évités)",
        agg.saved_tool_chars(),
        agg.estimated_tokens_saved()
    );
    println!(
        "Temps total    : Rust {} ms | LLM {} ms | {} outils",
        agg.tool_rust_ms, agg.llm_ms, agg.tool_calls_count
    );
    println!("========================================================");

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
            "ts={ts} mode={} model={model} max_chars={} score={passed}/{total} tokens={} prompt={} cached={} hit_pct={hit_pct:.1} eff_prompt={eff_prompt:.0} saved={} tools={} rust_ms={} llm_ms={}",
            kind.label(),
            config.tool_max_chars,
            agg.total_tokens(),
            agg.prompt_tokens,
            agg.cached_tokens,
            agg.estimated_tokens_saved(),
            agg.tool_calls_count,
            agg.tool_rust_ms,
            agg.llm_ms
        );
    }

    SuiteSummary {
        mode: kind,
        passed,
        total,
        metrics: agg,
    }
}

fn print_comparison(tacet: &SuiteSummary, raw: &SuiteSummary, runs: usize) {
    let t_eff = tacet.metrics.effective_prompt_tokens(CACHE_DISCOUNT);
    let r_eff = raw.metrics.effective_prompt_tokens(CACHE_DISCOUNT);
    let delta_total = pct_delta(
        tacet.metrics.total_tokens() as f64,
        raw.metrics.total_tokens() as f64,
    );
    let delta_eff = pct_delta(t_eff, r_eff);
    let delta_tools = pct_delta(
        tacet.metrics.tool_calls_count as f64,
        raw.metrics.tool_calls_count as f64,
    );

    println!("\n================ COMPARAISON TACET vs RAW ({runs} passe(s)) ================");
    println!(
        "  {:<26} | {:>14} | {:>14} | {:>10}",
        "Métrique",
        tacet.mode.label().to_uppercase(),
        raw.mode.label().to_uppercase(),
        "Delta"
    );
    println!("  ------------------------------------------------------------------------");
    println!(
        "  {:<26} | {:>14} | {:>14} | {:>10}",
        "Score",
        format!("{}/{}", tacet.passed, tacet.total),
        format!("{}/{}", raw.passed, raw.total),
        "-"
    );
    println!(
        "  {:<26} | {:>14} | {:>14} | {:>+9.1}%",
        "Tokens totaux",
        tacet.metrics.total_tokens(),
        raw.metrics.total_tokens(),
        delta_total
    );
    println!(
        "  {:<26} | {:>13.1}% | {:>13.1}% | {:>+9.1}pt",
        "Cache hit rate",
        tacet.metrics.cache_hit_rate() * 100.0,
        raw.metrics.cache_hit_rate() * 100.0,
        (tacet.metrics.cache_hit_rate() - raw.metrics.cache_hit_rate()) * 100.0
    );
    println!(
        "  {:<26} | {:>14.0} | {:>14.0} | {:>+9.1}%",
        "Prompt équiv. (0.1x cache)", t_eff, r_eff, delta_eff
    );
    println!(
        "  {:<26} | {:>14} | {:>14} | {:>+9.1}%",
        "Appels outils", tacet.metrics.tool_calls_count, raw.metrics.tool_calls_count, delta_tools
    );
    println!(
        "  {:<26} | {:>11} ms | {:>11} ms | {:>10}",
        "Latence LLM", tacet.metrics.llm_ms, raw.metrics.llm_ms, "-"
    );
    println!("==========================================================================");
}

fn pct_delta(new_val: f64, base_val: f64) -> f64 {
    if base_val <= 0.0 {
        0.0
    } else {
        ((new_val - base_val) / base_val) * 100.0
    }
}

fn add_metrics(a: &TurnMetrics, b: &TurnMetrics) -> TurnMetrics {
    TurnMetrics {
        prompt_tokens: a.prompt_tokens + b.prompt_tokens,
        completion_tokens: a.completion_tokens + b.completion_tokens,
        cached_tokens: a.cached_tokens + b.cached_tokens,
        tool_calls_count: a.tool_calls_count + b.tool_calls_count,
        raw_tool_chars: a.raw_tool_chars + b.raw_tool_chars,
        sent_tool_chars: a.sent_tool_chars + b.sent_tool_chars,
        tool_rust_ms: a.tool_rust_ms + b.tool_rust_ms,
        llm_ms: a.llm_ms + b.llm_ms,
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
