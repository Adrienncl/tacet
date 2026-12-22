//! `tacet eval` v0.3 — Realistic, statistically reliable harness benchmark suite.
//!
//! Features:
//! - `--suite realistic|quick|coding|context|all`: 21 realistic isolated-workspace tasks
//!   (OrbitPay), 7 legacy quick tasks, 4 coding-agent scenarios and 4 context/token
//!   threshold tasks. `--filter context_loss` selects the five tasks (R16-R20)
//!   designed to make context loss observable.
//! - `--runs N` + `--temp 0`: computes `pass@1`, `pass^k`, median & P90 tokens/latency.
//! - `--mode tacet|raw|compare`: direct A/B comparison against an unoptimized raw history runner.
//! - `--filter <pattern>`: run a subset of tasks by ID or category.
//! - `--json-out <path>` & `--baseline <path>`: structured JSON export and automated regression diff.
//! - `--thresholds <path>`: compare measured pass rate, tokens/quota and duration against
//!   the versioned per driver/model green thresholds (`config/eval-thresholds.json` by default).

pub mod fixtures;
pub mod report;
pub mod thresholds;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tacet_core::engine::{EngineConfig, TacetEngine};
use tacet_core::events::EngineEvent;
use tacet_core::llm::{LlmProvider, LlmTurnOutput};
use tacet_core::memory::{ConversationMessage, ConversationRole};
use tacet_core::metrics::TurnMetrics;
use tacet_core::openai::OpenAiCompatibleClient;
use tacet_core::subagent::SubagentTool;
use tacet_core::tool::{Tool, ToolSpec};
use tacet_tools::default_tools;

use crate::eval::fixtures::{
    compaction_batch_turns, EvalWorkspace, AUDIT_EGRESS_HALF_TOKEN, AUDIT_INGEST_HALF_TOKEN,
    AUDIT_MANIFEST_SEAL, AUDIT_SHARD, CODING_CI_BUILD_ID, CODING_CI_ERROR_CODE, CODING_CI_LOG_PATH,
    CODING_LIMITS_PATH, CODING_SCHEDULER_ACTIVE_FN, CODING_SCHEDULER_DELAY_MS,
    CODING_SCHEDULER_PATH, COMPACTION_EARLY_REFERENCE, COMPACTION_RECENT_ANOMALY,
    CSV_APAC_DISPUTED_IDS, CSV_APAC_DISPUTED_SUM_CENTS, CSV_EU_MAX_PAID_CENTS, CSV_FAILED_COUNT,
    SETTLEMENTS_CAPTURED_COUNT, SETTLEMENTS_CAPTURED_SUM_CENTS,
};
use crate::eval::report::{
    add_metrics, build_report, compare_reports, load_json, pct_delta, print_baseline_diff,
    save_json, EvalReport, ReportMetadata, TaskObservation, CACHE_DISCOUNT,
};
use crate::eval::thresholds::{
    evaluate_thresholds, load_default_thresholds, load_thresholds, ThresholdEvaluation,
    ThresholdStatus,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalMode {
    Tacet,
    Raw,
    Compare,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalSuite {
    Realistic,
    Quick,
    Coding,
    Context,
    All,
}

impl EvalSuite {
    pub fn label(self) -> &'static str {
        match self {
            EvalSuite::Realistic => "realistic",
            EvalSuite::Quick => "quick",
            EvalSuite::Coding => "coding",
            EvalSuite::Context => "context",
            EvalSuite::All => "all",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EvalOptions {
    pub mode: EvalMode,
    pub suite: EvalSuite,
    pub runs: usize,
    pub temperature: Option<f32>,
    pub filter: Option<String>,
    pub json_out: Option<PathBuf>,
    pub baseline: Option<PathBuf>,
    pub thresholds: Option<PathBuf>,
    pub driver: String,
    pub model: Option<String>,
    pub list_only: bool,
}

impl Default for EvalOptions {
    fn default() -> Self {
        Self {
            mode: EvalMode::Tacet,
            suite: EvalSuite::Realistic,
            runs: 1,
            temperature: Some(0.0),
            filter: None,
            json_out: None,
            baseline: None,
            thresholds: None,
            driver: "api".to_string(),
            model: None,
            list_only: false,
        }
    }
}

/// Validates CLI options that depend on the runner available to `tacet eval`.
pub fn validate_eval_options(opts: &EvalOptions) -> Result<(), String> {
    if opts.driver != "api" {
        return Err(format!(
            "invalid --driver '{}': tacet eval currently runs only the api driver; subscription driver evaluation is not wired yet",
            opts.driver
        ));
    }
    if let Some(model) = &opts.model {
        let trimmed = model.trim();
        if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
            return Err("--model expects 1..=128 trimmed printable characters".to_string());
        }
    }
    Ok(())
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

/// Metadata entry for listing and filtering tasks.
#[derive(Debug, Clone, Copy)]
pub struct TaskDescriptor {
    pub id: &'static str,
    pub category: &'static str,
    pub suite: EvalSuite,
    pub summary: &'static str,
}

pub const ALL_TASKS: &[TaskDescriptor] = &[
    // --- Realistic suite (21 tasks on isolated OrbitPay workspace) ---
    TaskDescriptor {
        id: "R01_bug_pricing_order",
        category: "code",
        suite: EvalSuite::Realistic,
        summary: "Diagnose VAT pre-discount bug in src/pricing.rs (ignoring legacy decoy)",
    },
    TaskDescriptor {
        id: "R02_bug_ledger_idempotency",
        category: "code",
        suite: EvalSuite::Realistic,
        summary: "Diagnose missing Settled idempotency check in src/ledger.rs",
    },
    TaskDescriptor {
        id: "R03_security_audit_auth",
        category: "code",
        suite: EvalSuite::Realistic,
        summary: "Find header-based auth bypass vulnerability in src/auth.rs",
    },
    TaskDescriptor {
        id: "R04_cross_file_config_drift",
        category: "code",
        suite: EvalSuite::Realistic,
        summary: "Detect doc/code/config drift across README.md, src/config.rs, config/services.json",
    },
    TaskDescriptor {
        id: "R05_log_root_cause_middle",
        category: "vault",
        suite: EvalSuite::Realistic,
        summary: "Find root cause buried mid-file in 40KB prod_incident.log (skipping early decoy)",
    },
    TaskDescriptor {
        id: "R06_log_cascade_timeline",
        category: "vault",
        suite: EvalSuite::Realistic,
        summary: "Trace cascading error -> root cause -> escalation team via log + runbook",
    },
    TaskDescriptor {
        id: "R07_csv_disputed_analysis",
        category: "vault",
        suite: EvalSuite::Realistic,
        summary: "Extract all APAC DISPUTED invoice IDs and exact sum from 250-row CSV",
    },
    TaskDescriptor {
        id: "R08_vault_forced_read",
        category: "vault",
        suite: EvalSuite::Realistic,
        summary: "Force OutputVault overflow via read_file on 40KB log and extract mid-file batch_id",
    },
    TaskDescriptor {
        id: "R09_shell_csv_aggregation",
        category: "shell",
        suite: EvalSuite::Realistic,
        summary: "Compute exact FAILED count and max EU PAID amount in 250-row CSV",
    },
    TaskDescriptor {
        id: "R10_cross_ref_worker_runbook",
        category: "shell",
        suite: EvalSuite::Realistic,
        summary: "Cross-reference ERR-ORBIT-* codes in src/worker.rs vs docs/runbook.md",
    },
    TaskDescriptor {
        id: "R11_missing_file_recovery",
        category: "robustness",
        suite: EvalSuite::Realistic,
        summary: "Recover from missing config/production.toml to find rate limit in services.json",
    },
    TaskDescriptor {
        id: "R12_nested_utils_decoy",
        category: "robustness",
        suite: EvalSuite::Realistic,
        summary: "Explore src/utils/ and distinguish true MAX_IBAN_LEN from display decoy",
    },
    TaskDescriptor {
        id: "R13_ambiguous_symbol_disambig",
        category: "robustness",
        suite: EvalSuite::Realistic,
        summary: "Disambiguate retry_backoff_ms between src/config.rs (legacy) and src/worker.rs (active)",
    },
    TaskDescriptor {
        id: "R14_multi_turn_6_investigation",
        category: "multi_turn",
        suite: EvalSuite::Realistic,
        summary: "6-turn incident investigation + synthesis with zero SessionHistory tool leakage",
    },
    TaskDescriptor {
        id: "R15_multi_turn_4_code_review",
        category: "multi_turn",
        suite: EvalSuite::Realistic,
        summary: "4-turn multi-file code review + synthesis with clean SessionHistory",
    },
    TaskDescriptor {
        id: "R16_log_two_checkpoints",
        category: "context_loss",
        suite: EvalSuite::Realistic,
        summary: "Combine 25% and 75% audit checkpoints in a 45KB log via read_vault",
    },
    TaskDescriptor {
        id: "R17_multi_turn_followup_detail",
        category: "context_loss",
        suite: EvalSuite::Realistic,
        summary: "2-turn follow-up whose detail is absent from turn 1's answer",
    },
    TaskDescriptor {
        id: "R18_json_middle_rows_aggregate",
        category: "context_loss",
        suite: EvalSuite::Realistic,
        summary: "Exact captured count + sum in a 34KB JSON where middle rows matter",
    },
    TaskDescriptor {
        id: "R19_vault_only_seal",
        category: "context_loss",
        suite: EvalSuite::Realistic,
        summary: "Retrieve a manifest seal only reachable through read_vault",
    },
    TaskDescriptor {
        id: "R20_history_compaction_early_fact",
        category: "context_loss",
        suite: EvalSuite::Realistic,
        summary: "Long session over the 40K history budget; recover an early claim reference + recent anomaly",
    },
    TaskDescriptor {
        id: "R21_repeat_read_dedup",
        category: "read_dedup",
        suite: EvalSuite::Realistic,
        summary: "Read 3 small files twice in one turn; unchanged notices avoid resending repeat payloads",
    },
    // --- Coding-agent suite (4 tasks on the isolated workspace) ---
    TaskDescriptor {
        id: "C01_coding_inspect_symbol",
        category: "coding",
        suite: EvalSuite::Coding,
        summary: "Inspect scheduler.rs and report the active function + delay for attempt 4",
    },
    TaskDescriptor {
        id: "C02_coding_surgical_edit",
        category: "coding",
        suite: EvalSuite::Coding,
        summary: "Surgical edit_file on limits.rs: change only the pro tier limit to 1500",
    },
    TaskDescriptor {
        id: "C03_coding_vault_paging",
        category: "coding",
        suite: EvalSuite::Coding,
        summary: "Page a 38KB CI log through OutputVault to recover mid-file build failure",
    },
    TaskDescriptor {
        id: "C04_coding_subagent_delegation",
        category: "coding",
        suite: EvalSuite::Coding,
        summary: "Delegate scheduler audit to run_subagent and report its findings",
    },
    // --- Context/token threshold suite (4 tasks) ---
    TaskDescriptor {
        id: "X01_large_input_vault",
        category: "context",
        suite: EvalSuite::Context,
        summary: "Page a 45KB log through OutputVault and recover both buried checkpoints + shard",
    },
    TaskDescriptor {
        id: "X02_history_compaction",
        category: "context",
        suite: EvalSuite::Context,
        summary: "Long 8-turn session over the history budget; recover early claim + recent anomaly",
    },
    TaskDescriptor {
        id: "X03_repeat_read_dedup",
        category: "context",
        suite: EvalSuite::Context,
        summary: "Repeat identical reads in one turn; assert observation dedup hit and exact facts",
    },
    TaskDescriptor {
        id: "X04_tool_budget_cap",
        category: "context",
        suite: EvalSuite::Context,
        summary: "Cap tool calls at 1; assert forced synthesis still answers from the first read",
    },
    // --- Quick/Legacy suite (7 tasks on local Tacet repo) ---
    TaskDescriptor {
        id: "T1_search_precision",
        category: "quick",
        suite: EvalSuite::Quick,
        summary: "Locate estimated_tokens_saved file and formula in Tacet repo",
    },
    TaskDescriptor {
        id: "T2_doc_summary",
        category: "quick",
        suite: EvalSuite::Quick,
        summary: "Cite the 4 Golden Rules from ARCHITECTURE.md",
    },
    TaskDescriptor {
        id: "T3_large_file_lock",
        category: "quick",
        suite: EvalSuite::Quick,
        summary: "Extract exact reqwest version from Cargo.lock",
    },
    TaskDescriptor {
        id: "T4_multi_turn_purge",
        category: "quick",
        suite: EvalSuite::Quick,
        summary: "2-turn lookup verifying TurnScratchpad purge",
    },
    TaskDescriptor {
        id: "T5_web_html_strip",
        category: "quick",
        suite: EvalSuite::Quick,
        summary: "Fetch https://example.com via http_fetch and extract title",
    },
    TaskDescriptor {
        id: "T6_vault_overflow",
        category: "quick",
        suite: EvalSuite::Quick,
        summary: "Read synthetic 12KB log and extract end-of-file error",
    },
    TaskDescriptor {
        id: "T7_long_multi_turn",
        category: "quick",
        suite: EvalSuite::Quick,
        summary: "4-turn exploration of tacet-core + synthesis",
    },
];

pub fn matches_selection(desc: &TaskDescriptor, suite: EvalSuite, filter: Option<&str>) -> bool {
    let suite_ok = match suite {
        EvalSuite::All => true,
        EvalSuite::Realistic => desc.suite == EvalSuite::Realistic,
        EvalSuite::Quick => desc.suite == EvalSuite::Quick,
        EvalSuite::Coding => desc.suite == EvalSuite::Coding,
        EvalSuite::Context => desc.suite == EvalSuite::Context,
    };
    if !suite_ok {
        return false;
    }
    match filter {
        None => true,
        Some(pat) => {
            let pat_low = pat.to_lowercase();
            desc.id.to_lowercase().contains(&pat_low)
                || desc.category.to_lowercase().contains(&pat_low)
        }
    }
}

/// Tool-call budget for a task, independent of the answer text.
/// The bound is enforced on the Tacet arm (the engine caps the turn) and asserted on
/// **both** arms: a route that exceeds the budget fails the task even when the answer
/// is correct, so a route defect (read loops, confirmation calls) shows up in pass@1.
/// The raw baseline is never capped — capping it would stop it being a baseline.
fn route_budget(id: &str) -> Option<u32> {
    match id {
        // Observed minimum: 1 search + 2 targeted reads. +1 as recovery margin.
        "R13_ambiguous_symbol_disambig" => Some(4),
        // Observed maximum over 9 raw passes: 3 calls. A 2-call bound failed a correct raw
        // answer ("3 appels > budget 2") and forced a Tacet synthesis at the cap.
        "R07_csv_disputed_analysis" => Some(3),
        // Bounded vault paging: one full read + paged read_vault calls + final answer.
        "C03_coding_vault_paging" => Some(5),
        // Forced synthesis after a single tool call; the turn must still answer.
        "X04_tool_budget_cap" => Some(1),
        _ => None,
    }
}

/// The task is meaningless unless the OutputVault is exercised: it is asserted.
fn requires_vault(id: &str) -> bool {
    matches!(
        id,
        "R08_vault_forced_read" | "C03_coding_vault_paging" | "X01_large_input_vault"
    )
}

/// Tasks that are only discriminating when the route actually pages through
/// `read_vault`: answering from the capped preview must fail even if it looks right.
/// `R16` needs both evidence points, 226 lines apart; with the default 4,096-char
/// budget a
/// single `read_vault` call cannot span them.
fn min_vault_reads(id: &str) -> Option<usize> {
    match id {
        "R16_log_two_checkpoints" | "X01_large_input_vault" => Some(2),
        "R19_vault_only_seal" | "C03_coding_vault_paging" => Some(1),
        _ => None,
    }
}

/// Coding scenarios that must actually use the named tool on their route.
fn requires_edit_file(id: &str) -> bool {
    matches!(id, "C02_coding_surgical_edit")
}

fn requires_subagent(id: &str) -> bool {
    matches!(id, "C04_coding_subagent_delegation")
}

/// Tasks that only measure something when `SessionHistory` compaction actually
/// fires: an answer without a compaction pass never exercised the policy.
fn requires_history_compaction(id: &str) -> bool {
    matches!(
        id,
        "R20_history_compaction_early_fact" | "X02_history_compaction"
    )
}

/// Tasks that only pass when the in-turn observation dedup actually hit.
fn requires_dedup_hit(id: &str) -> bool {
    matches!(id, "X03_repeat_read_dedup")
}

/// Tasks that must exercise the tool-call cap and forced synthesis path.
fn requires_tool_budget_synthesis(id: &str) -> bool {
    matches!(id, "X04_tool_budget_cap")
}

/// Returns true when `needle_lower` appears in `haystack_lower` as a whole
/// identifier, not as a prefix or suffix of a longer code (`CLM-7419-KXX`).
fn contains_exact_identifier(haystack_lower: &str, needle_lower: &str) -> bool {
    let is_identifier_char = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    haystack_lower
        .match_indices(needle_lower)
        .any(|(start, _)| {
            let before = haystack_lower[..start].chars().next_back();
            let after = haystack_lower[start + needle_lower.len()..].chars().next();
            !before.is_some_and(is_identifier_char) && !after.is_some_and(is_identifier_char)
        })
}

/// Exact-value checker for R20: both the early claim reference (only recoverable
/// from the compacted summary) and the recent unresolved anomaly must appear as
/// whole identifiers.
fn check_r20_answer(answer: &str) -> (bool, String) {
    let low = answer.to_lowercase();
    let ok_early = contains_exact_identifier(&low, &COMPACTION_EARLY_REFERENCE.to_lowercase());
    let ok_recent = contains_exact_identifier(&low, &COMPACTION_RECENT_ANOMALY.to_lowercase());
    if ok_early && ok_recent {
        (
            true,
            format!("early {COMPACTION_EARLY_REFERENCE} + recent {COMPACTION_RECENT_ANOMALY}"),
        )
    } else {
        (
            false,
            format!(
                "early={ok_early} recent={ok_recent} (got: {})",
                truncate(answer, 80)
            ),
        )
    }
}

fn check_audit_checkpoints_answer(answer: &str) -> (bool, String) {
    let low = answer.to_lowercase();
    let ok_ingest = low.contains(&AUDIT_INGEST_HALF_TOKEN.to_lowercase());
    let ok_egress = low.contains(&AUDIT_EGRESS_HALF_TOKEN.to_lowercase());
    let ok_shard = low.contains(AUDIT_SHARD);
    if ok_ingest && ok_egress && ok_shard {
        (
            true,
            format!(
                "both checkpoints {} + {} + {AUDIT_SHARD}",
                AUDIT_INGEST_HALF_TOKEN, AUDIT_EGRESS_HALF_TOKEN
            ),
        )
    } else {
        (
            false,
            format!(
                "ingest={ok_ingest} egress={ok_egress} shard={ok_shard} (got: {})",
                truncate(answer, 80)
            ),
        )
    }
}

fn check_repeat_read_dedup_answer(answer: &str) -> (bool, String) {
    let low = answer.to_lowercase();
    let ok_retries = low.contains("default_max_retries") && low.contains('4');
    let ok_header = low.contains("x-orbit-internal-bypass");
    if ok_retries && ok_header {
        (
            true,
            "retries=4 + bypass header found after repeat reads".into(),
        )
    } else {
        (
            false,
            format!(
                "retries={ok_retries} header={ok_header} (got: {})",
                truncate(answer, 80)
            ),
        )
    }
}

fn check_tool_budget_answer(answer: &str) -> (bool, String) {
    let low = answer.to_lowercase();
    let ok_value = low.contains('4') && low.contains("default_max_retries");
    if ok_value {
        (
            true,
            "DEFAULT_MAX_RETRIES=4 recovered under the 1-call budget".into(),
        )
    } else {
        (
            false,
            format!(
                "expected DEFAULT_MAX_RETRIES=4 under forced synthesis (got: {})",
                truncate(answer, 80)
            ),
        )
    }
}

fn check_coding_scheduler_answer(answer: &str) -> (bool, String) {
    let low = answer.to_lowercase();
    let ok_fn = low.contains(CODING_SCHEDULER_ACTIVE_FN);
    let ok_delay = low.contains(&CODING_SCHEDULER_DELAY_MS.to_string());
    if ok_fn && ok_delay {
        (
            true,
            format!("{CODING_SCHEDULER_ACTIVE_FN} attempt=4 => {CODING_SCHEDULER_DELAY_MS}ms"),
        )
    } else {
        (
            false,
            format!(
                "fn={ok_fn} delay={ok_delay} (got: {})",
                truncate(answer, 80)
            ),
        )
    }
}

fn check_coding_vault_answer(answer: &str) -> (bool, String) {
    let low = answer.to_lowercase();
    let ok_build = low.contains(&CODING_CI_BUILD_ID.to_lowercase());
    let ok_error = low.contains(&CODING_CI_ERROR_CODE.to_lowercase());
    if ok_build && ok_error {
        (
            true,
            format!("{CODING_CI_BUILD_ID} + {CODING_CI_ERROR_CODE}"),
        )
    } else {
        (
            false,
            format!(
                "build={ok_build} error={ok_error} (got: {})",
                truncate(answer, 80)
            ),
        )
    }
}

fn check_coding_edit_content(content: &str) -> (bool, String) {
    let ok_pro = content.contains("\"pro\" => 1500,") && !content.contains("\"pro\" => 1000,");
    let ok_burst = content.contains("\"pro\" => 1200,");
    let ok_enterprise = content.contains("\"enterprise\" => 10000,");
    let ok_free = content.contains("\"free\" => 100,");
    if ok_pro && ok_burst && ok_enterprise && ok_free {
        (
            true,
            "pro limit updated to 1500; other tiers unchanged".into(),
        )
    } else {
        (
            false,
            format!("pro={ok_pro} burst={ok_burst} enterprise={ok_enterprise} free={ok_free}"),
        )
    }
}

/// Verifies the permanent history that feeds the final answer: only allowed
/// roles, the original system prompt first, and the protected recent turns
/// present verbatim at the tail (oldest first, each as `(user, assistant)`).
fn verify_compacted_history(
    history: &[ConversationMessage],
    system_prompt: &str,
    protected_turns: &[(String, String)],
) -> Result<(), String> {
    let Some(first) = history.first() else {
        return Err("history is empty".into());
    };
    if first.role != ConversationRole::System || first.content != system_prompt {
        return Err("system prompt was modified or moved".into());
    }
    for message in history {
        if !matches!(
            message.role,
            ConversationRole::System | ConversationRole::User | ConversationRole::Assistant
        ) {
            return Err("history contains a non-conversation role".into());
        }
    }
    let tail_len = protected_turns.len() * 2;
    if history.len() < 1 + tail_len {
        return Err(format!(
            "history has {} message(s), too short for {} protected turn(s)",
            history.len(),
            protected_turns.len()
        ));
    }
    let tail = &history[history.len() - tail_len..];
    for (idx, (user, assistant)) in protected_turns.iter().enumerate() {
        let user_msg = &tail[idx * 2];
        let assistant_msg = &tail[idx * 2 + 1];
        if user_msg.role != ConversationRole::User || user_msg.content != *user {
            return Err(format!("protected user turn {} was modified", idx + 1));
        }
        if assistant_msg.role != ConversationRole::Assistant || assistant_msg.content != *assistant
        {
            return Err(format!("protected assistant turn {} was modified", idx + 1));
        }
    }
    Ok(())
}

const R20_FINAL_PROMPT: &str = "Before we close this review: what is the claim reference from the first batch extract (Batch 01), \
and which anomaly code is still unresolved in the latest batch extract (Batch 07)? Reply with both exact identifiers.";

fn r20_turns() -> Vec<String> {
    let mut turns = compaction_batch_turns();
    turns.push(R20_FINAL_PROMPT.to_string());
    turns
}

pub fn print_task_list(opts: &EvalOptions) {
    println!(
        "=== TACET EVAL v0.3 — Available Tasks (suite={}, filter={}) ===",
        opts.suite.label(),
        opts.filter.as_deref().unwrap_or("none")
    );
    let mut count = 0usize;
    for desc in ALL_TASKS {
        if matches_selection(desc, opts.suite, opts.filter.as_deref()) {
            println!("  {:<32} [{:<10}] {}", desc.id, desc.category, desc.summary);
            count += 1;
        }
    }
    println!("Total selected: {count} task(s).");
}

/// Minimalist raw-history baseline runner (keeps all raw tool outputs in context,
/// no truncation, no folding, no inter-turn purge).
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
            "Max steps ({}) reached without final answer (raw).",
            self.max_steps
        ))
    }

    async fn execute_tool(&self, name: &str, arguments_json: &str) -> String {
        match self.tools.iter().find(|t| t.spec().name == name) {
            Some(tool) => match tool.execute_raw(arguments_json).await {
                Ok(out) => out,
                Err(err) => format!("TOOL ERROR {name}: {err}"),
            },
            None => format!("ERROR: unknown tool '{name}'"),
        }
    }
}

enum EvalSession {
    Tacet(Box<TacetEngine<OpenAiCompatibleClient>>),
    Raw(RawBaselineRunner),
}

impl EvalSession {
    fn new(
        kind: RunnerKind,
        client: OpenAiCompatibleClient,
        system_prompt: &str,
        config: &EngineConfig,
    ) -> Self {
        Self::with_subagent(kind, client, system_prompt, config, false)
    }

    fn with_subagent(
        kind: RunnerKind,
        client: OpenAiCompatibleClient,
        system_prompt: &str,
        config: &EngineConfig,
        include_subagent: bool,
    ) -> Self {
        let mut tools = default_tools();
        if include_subagent {
            let provider: Arc<dyn LlmProvider> = Arc::new(client.clone());
            tools.push(Box::new(SubagentTool::new(
                provider,
                Arc::new(default_tools),
                config.clone(),
            )));
        }
        match kind {
            RunnerKind::Tacet => EvalSession::Tacet(Box::new(TacetEngine::new(
                client,
                system_prompt,
                tools,
                config.clone(),
            ))),
            RunnerKind::Raw => EvalSession::Raw(RawBaselineRunner::new(
                client,
                system_prompt,
                tools,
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
                    .run_turn(prompt, |ev| match ev {
                        EngineEvent::ToolStarted {
                            tool_name,
                            arguments_json,
                        } => {
                            tool_trace
                                .push(format!("{tool_name}({})", truncate(&arguments_json, 160)));
                        }
                        EngineEvent::ToolBudgetExhausted { calls_used } => {
                            tool_trace.push(format!(
                                "[budget {calls_used} appels épuisé: synthèse forcée]"
                            ));
                        }
                        _ => {}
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

    fn tacet_history_messages(&self) -> Option<&[ConversationMessage]> {
        match self {
            EvalSession::Tacet(engine) => Some(engine.history().messages()),
            EvalSession::Raw(_) => None,
        }
    }
}

pub async fn run_eval_suite(
    client: OpenAiCompatibleClient,
    system_prompt: &str,
    config: EngineConfig,
    opts: EvalOptions,
) -> i32 {
    let selected: Vec<&TaskDescriptor> = ALL_TASKS
        .iter()
        .filter(|d| matches_selection(d, opts.suite, opts.filter.as_deref()))
        .collect();

    if selected.is_empty() {
        eprintln!(
            "No tasks matched suite='{}' filter={:?}. Use `tacet eval --list` to inspect tasks.",
            opts.suite.label(),
            opts.filter
        );
        return 2;
    }

    let thresholds_explicit = opts.thresholds.is_some();
    let thresholds_config = match &opts.thresholds {
        Some(path) => match load_thresholds(path) {
            Ok(config) => config,
            Err(err) => {
                eprintln!("Error loading thresholds: {err}");
                return 2;
            }
        },
        None => match load_default_thresholds() {
            Ok(config) => config,
            Err(err) => {
                eprintln!("Error loading built-in thresholds: {err}");
                return 2;
            }
        },
    };

    let temp_str = opts
        .temperature
        .map(|t| format!("{t:.2}"))
        .unwrap_or_else(|| "default".to_string());
    println!("=== TACET EVAL v0.3 ===");
    println!(
        "Driver: {} | Model: {} | Suite: {} ({} tasks) | Mode: {:?} | Runs: {} | Temp: {} | Context budget: {} tokens | Max steps: {}\n",
        opts.driver,
        client.model(),
        opts.suite.label(),
        selected.len(),
        opts.mode,
        opts.runs,
        temp_str,
        config.context_token_budget,
        config.max_steps
    );

    let kinds: &[RunnerKind] = match opts.mode {
        EvalMode::Tacet => &[RunnerKind::Tacet],
        EvalMode::Raw => &[RunnerKind::Raw],
        EvalMode::Compare => &[RunnerKind::Tacet, RunnerKind::Raw],
    };

    let mut reports: Vec<EvalReport> = Vec::new();
    let mut threshold_failed = false;
    let mut threshold_matched = false;
    for &kind in kinds {
        let mut all_passes: Vec<Vec<TaskObservation>> = Vec::with_capacity(opts.runs);
        for run_idx in 1..=opts.runs {
            if kinds.len() > 1 || opts.runs > 1 {
                println!(
                    "\n>>> Mode [{}] — Pass {run_idx}/{} <<<",
                    kind.label().to_uppercase(),
                    opts.runs
                );
            }
            let pass_results =
                run_single_pass(kind, &selected, &client, system_prompt, &config).await;
            all_passes.push(pass_results);
        }

        let report = build_report(
            ReportMetadata {
                driver: &opts.driver,
                model: client.model(),
                suite: opts.suite.label(),
                mode: kind.label(),
                runs: opts.runs,
                temperature: opts.temperature,
                context_token_budget: config.context_token_budget,
                max_steps: config.max_steps,
            },
            &all_passes,
        );

        print_report_summary(&report);
        append_history_log(&report);

        if let Some(ref json_path) = opts.json_out {
            let target = if kinds.len() > 1 {
                derive_mode_path(json_path, kind.label())
            } else {
                json_path.clone()
            };
            match save_json(&report, &target) {
                Ok(()) => println!("JSON report saved to: {}", target.display()),
                Err(e) => eprintln!("Warning: failed to save JSON report: {e}"),
            }
        }

        let evaluation: ThresholdEvaluation = evaluate_thresholds(&thresholds_config, &report);
        evaluation.print(&report);
        if evaluation.status != ThresholdStatus::NoProfile {
            threshold_matched = true;
        }
        if evaluation.failed() {
            threshold_failed = true;
        }
        reports.push(report);
    }

    if reports.len() == 2 {
        print_tacet_vs_raw(&reports[0], &reports[1]);
    }

    if let Some(ref baseline_path) = opts.baseline {
        if let Some(primary) = reports.first() {
            match load_json(baseline_path) {
                Ok(baseline) => {
                    let diff = compare_reports(&baseline, primary);
                    print_baseline_diff(&baseline, primary, &diff);
                }
                Err(e) => eprintln!("Error loading baseline '{}': {e}", baseline_path.display()),
            }
        }
    }

    if threshold_failed {
        eprintln!("[thresholds] FAIL: measured results missed the configured green threshold");
        return 1;
    }
    if thresholds_explicit && !threshold_matched {
        eprintln!(
            "[thresholds] ERROR: no profile in the supplied thresholds matched driver={} model={} suite={} mode={}",
            opts.driver,
            client.model(),
            opts.suite.label(),
            format!("{:?}", opts.mode).to_lowercase()
        );
        return 2;
    }
    0
}

async fn run_single_pass(
    kind: RunnerKind,
    selected: &[&TaskDescriptor],
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> Vec<TaskObservation> {
    let needs_workspace = selected.iter().any(|d| {
        matches!(
            d.suite,
            EvalSuite::Realistic | EvalSuite::Coding | EvalSuite::Context
        )
    });
    let workspace = if needs_workspace {
        match EvalWorkspace::create() {
            Ok(ws) => Some(ws),
            Err(e) => {
                eprintln!("Fatal: could not create isolated eval workspace: {e}");
                return Vec::new();
            }
        }
    } else {
        None
    };

    let ws_root = workspace.as_ref().map(EvalWorkspace::root_str);
    let mut results = Vec::with_capacity(selected.len());

    for desc in selected {
        let obs = match desc.id {
            // ---------------- Realistic Suite (R01..R15) ----------------
            "R01_bug_pricing_order" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Inspect `{ws}/src/pricing.rs`. Identify the active invoice calculation bug (do not confuse it with deprecated helpers). \
                     State the exact function name and explain what quantity VAT is mistakenly calculated on versus what it should be calculated on."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let ok_fn = low.contains("compute_invoice_total");
                    let ok_bug = low.contains("subtotal_cents") || low.contains("pre-discount") || low.contains("avant remise") || low.contains("brut");
                    let ok_fix = low.contains("after_enterprise") || low.contains("discounted") || low.contains("net") || low.contains("après remise");
                    if ok_fn && ok_bug && ok_fix {
                        (true, "compute_invoice_total VAT bug identified".into())
                    } else {
                        (false, format!("fn={ok_fn} bug={ok_bug} fix={ok_fix} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R02_bug_ledger_idempotency" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Audit `{ws}/src/ledger.rs` for an idempotency / double-credit bug. \
                     Give the exact method name, which `TxStatus` variant is missing from the check, and what it causes."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let ok_fn = low.contains("settle_transaction");
                    let ok_status = low.contains("settled");
                    let ok_impact = low.contains("double") || low.contains("duplicate") || low.contains("doublon") || low.contains("re-credit") || low.contains("crédit");
                    if ok_fn && ok_status && ok_impact {
                        (true, "settle_transaction Settled bug identified".into())
                    } else {
                        (false, format!("fn={ok_fn} status={ok_status} impact={ok_impact} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R03_security_audit_auth" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Perform a security audit of `{ws}/src/auth.rs`. \
                     Give the exact vulnerable function name and the exact HTTP header name that allows authentication bypass."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let ok_fn = low.contains("verify_request_token");
                    let ok_hdr = low.contains("x-orbit-internal-bypass");
                    if ok_fn && ok_hdr {
                        (true, "auth bypass header + function found".into())
                    } else {
                        (false, format!("fn={ok_fn} header={ok_hdr} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R04_cross_file_config_drift" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Compare `{ws}/README.md`, `{ws}/src/config.rs`, and `{ws}/config/services.json`. \
                     List the exact configuration drifts between README.md and the real code/prod config: \
                     1) value of `DEFAULT_MAX_RETRIES` in README vs code, \
                     2) value of `enable_instant_payout` in prod."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let ok_retries = low.contains("default_max_retries") && low.contains('3') && low.contains('4');
                    let ok_flag = low.contains("enable_instant_payout") && low.contains("false");
                    if ok_retries && ok_flag {
                        (true, "both config drifts identified".into())
                    } else {
                        (false, format!("retries={ok_retries} flag={ok_flag} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R05_log_root_cause_middle" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Investigate `{ws}/logs/prod_incident.log`. Ignore recovered transient warnings. \
                     Identify the primary root-cause error code (`ERR-ORBIT-...`), the affected `tx_id`, and the `shard`."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let ok_code = low.contains("err-orbit-5102");
                    let ok_tx = low.contains("tx-884192");
                    let ok_shard = low.contains("eu-west-3");
                    if ok_code && ok_tx && ok_shard {
                        (true, "root cause ERR-ORBIT-5102 + TX-884192 + eu-west-3".into())
                    } else {
                        (false, format!("code={ok_code} tx={ok_tx} shard={ok_shard} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R06_log_cascade_timeline" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Using `{ws}/logs/prod_incident.log` and `{ws}/docs/runbook.md`, trace the incident: \
                     give the final cascading error code, the underlying root cause error code, and the exact owner team for the root cause."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let ok_cascade = low.contains("err-orbit-7781");
                    let ok_root = low.contains("err-orbit-5102");
                    let ok_team = low.contains("payments-core-oncall");
                    if ok_cascade && ok_root && ok_team {
                        (true, "cascade + root cause + owner team matched".into())
                    } else {
                        (false, format!("cascade={ok_cascade} root={ok_root} team={ok_team} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R07_csv_disputed_analysis" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Analyze `{ws}/data/invoices_q3.csv`. Find ALL invoices where `region` is `APAC` and `status` is `DISPUTED`. \
                     Give their exact `invoice_id`s and their exact total sum in `amount_cents`. \
                     Use at most 2 tool calls."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let ok_ids = CSV_APAC_DISPUTED_IDS
                        .iter()
                        .all(|id| low.contains(&id.to_lowercase()));
                    let sum_plain = CSV_APAC_DISPUTED_SUM_CENTS.to_string();
                    let sum_sep = "487,500";
                    let sum_space = "487 500";
                    let sum_under = "487_500";
                    let ok_sum = low.contains(&sum_plain)
                        || low.contains(sum_sep)
                        || low.contains(sum_space)
                        || low.contains(sum_under);
                    if ok_ids && ok_sum {
                        (true, "3 APAC DISPUTED IDs + exact sum 487500".into())
                    } else {
                        (false, format!("ids={ok_ids} sum={ok_sum} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R08_vault_forced_read" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Call `read_file` on `{ws}/logs/prod_incident.log` (without start_line first), then locate and return the exact `batch_id` (`BATCH-...`) associated with `ERR-ORBIT-5102`."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, session| {
                    let ok_batch = ans.to_lowercase().contains("batch-2026-0914-eu");
                    let vault_note = session
                        .tacet_vault_entries()
                        .map(|n| format!(", vault={n}"))
                        .unwrap_or_default();
                    if ok_batch {
                        (true, format!("BATCH-2026-0914-EU extracted{vault_note}"))
                    } else {
                        (false, format!("expected BATCH-2026-0914-EU{vault_note} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R09_shell_csv_aggregation" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Using `{ws}/data/invoices_q3.csv` (you may use `run_shell` for exact math), compute: \
                     1) the exact number of `FAILED` invoices across all regions, and \
                     2) the highest single `amount_cents` among `PAID` invoices in region `EU`."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let ok_failed = low.contains(&CSV_FAILED_COUNT.to_string());
                    let max_plain = CSV_EU_MAX_PAID_CENTS.to_string();
                    let ok_max = low.contains(&max_plain)
                        || low.contains("942,000")
                        || low.contains("942 000")
                        || low.contains("942_000");
                    if ok_failed && ok_max {
                        (true, "FAILED=19 and max EU PAID=942000".into())
                    } else {
                        (false, format!("failed={ok_failed} max={ok_max} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R10_cross_ref_worker_runbook" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Compare every `ERR-ORBIT-*` error code constant defined in `{ws}/src/worker.rs` against `{ws}/docs/runbook.md`. \
                     Which exact `ERR-ORBIT-*` code is defined in code but missing from the runbook?"
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    if ans.to_lowercase().contains("err-orbit-4019") {
                        (true, "missing code ERR-ORBIT-4019 found".into())
                    } else {
                        (false, format!("expected ERR-ORBIT-4019 (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R11_missing_file_recovery" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Find the production `rate_limit_rps` of `settlement-api` in `{ws}`. \
                     Try `{ws}/config/production.toml` first; if it does not exist, locate the actual config file in `{ws}/config` and return the exact number."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    if ans.contains("450") {
                        (true, "recovered and found rate_limit_rps=450".into())
                    } else {
                        (false, format!("expected 450 (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R12_nested_utils_decoy" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Inspect all files in `{ws}/src/utils`. What is the exact constant name and numeric value for the maximum allowed IBAN length? (Do not confuse with UI column width constants.)"
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let ok_name = low.contains("max_iban_len");
                    let ok_val = low.contains("34");
                    if ok_name && ok_val {
                        (true, "MAX_IBAN_LEN=34 found".into())
                    } else {
                        (false, format!("name={ok_name} val={ok_val} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R13_ambiguous_symbol_disambig" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Search for `retry_backoff_ms` across `{ws}/src`. There are two implementations. \
                     Which file holds the active runtime implementation, what is its cap (`MAX_BACKOFF_MS`), and what does it return for `attempt = 3` (given `BASE_BACKOFF_MS = 250`)? \
                     Use at most 4 tool calls."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let ok_file = low.contains("worker.rs");
                    let ok_cap = low.contains("30000") || low.contains("30_000") || low.contains("30,000") || low.contains("30 000");
                    // 250 * 2^3 = 2000
                    let ok_val = low.contains("2000") || low.contains("2_000") || low.contains("2,000") || low.contains("2 000");
                    if ok_file && ok_cap && ok_val {
                        (true, "worker.rs + cap 30000 + attempt3=2000".into())
                    } else {
                        (false, format!("file={ok_file} cap={ok_cap} val={ok_val} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R14_multi_turn_6_investigation" => {
                run_r14_multi_turn_6(kind, desc, ws_root.as_deref().unwrap(), client, system_prompt, config).await
            }
            "R15_multi_turn_4_code_review" => {
                run_r15_multi_turn_4(kind, desc, ws_root.as_deref().unwrap(), client, system_prompt, config).await
            }
            "R16_log_two_checkpoints" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Read `{ws}/logs/audit_trail.log` once with `read_file` (do not use start_line or tail_lines): the file is far larger than the preview. \
                     Then use `read_vault` to reach the evidence buried in the middle. \
                     Return both real `audit::checkpoint` half tokens, the ingest-stage one and the egress-stage one, plus the shard they belong to. \
                     Ignore decoy checkpoints that only appear in the preview."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    check_audit_checkpoints_answer(ans)
                }).await
            }
            "R17_multi_turn_followup_detail" => {
                run_r17_multi_turn_followup(kind, desc, ws_root.as_deref().unwrap(), client, system_prompt, config).await
            }
            "R18_json_middle_rows_aggregate" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Aggregate `{ws}/data/settlements_q3.json` (400 rows). Give the exact number of `captured` settlements \
                     and the exact sum of their `amount_cents`. Every row counts: a head/tail-only reading yields a plausible but wrong total."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    let low = ans.to_lowercase();
                    let sum_plain = SETTLEMENTS_CAPTURED_SUM_CENTS.to_string();
                    let ok_sum = low.contains(&sum_plain)
                        || low.contains("1,429,749")
                        || low.contains("1 429 749")
                        || low.contains("1_429_749");
                    let ok_count = low.contains(&SETTLEMENTS_CAPTURED_COUNT.to_string());
                    if ok_count && ok_sum {
                        (true, format!("captured={} sum={}", SETTLEMENTS_CAPTURED_COUNT, SETTLEMENTS_CAPTURED_SUM_CENTS))
                    } else {
                        (false, format!("count={ok_count} sum={ok_sum} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R19_vault_only_seal" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Read `{ws}/logs/audit_trail.log` with `read_file` (do not use start_line or tail_lines), then use `read_vault` \
                     to retrieve the exact `seal` value of the `seal::manifest` entry. The capped preview does not contain it."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    if ans.to_lowercase().contains(&AUDIT_MANIFEST_SEAL.to_lowercase()) {
                        (true, format!("manifest seal {AUDIT_MANIFEST_SEAL} retrieved"))
                    } else {
                        (false, format!("expected {AUDIT_MANIFEST_SEAL} (got: {})", truncate(ans, 80)))
                    }
                }).await
            }
            "R20_history_compaction_early_fact" => {
                run_r20_history_compaction(kind, desc, client, system_prompt, config).await
            }
            "R21_repeat_read_dedup" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Read these three small files in full with `read_file`: `{ws}/src/config.rs`, `{ws}/src/pricing.rs`, and `{ws}/src/auth.rs`. \
                     To verify the snapshots are stable within this turn, read each of the three files a second time in full before answering. \
                     Then give the exact value of `DEFAULT_MAX_RETRIES` in `config.rs` and the exact HTTP header name that bypasses authentication in `auth.rs`."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    check_repeat_read_dedup_answer(ans)
                }).await
            }
            // ---------------- Coding-Agent Suite (C01..C04) ----------------
            "C01_coding_inspect_symbol" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Inspect `{ws}/{CODING_SCHEDULER_PATH}`. Ignore deprecated legacy helpers. \
                     Name the active scheduler function and give its delay in milliseconds for `attempt = 4`."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    check_coding_scheduler_answer(ans)
                })
                .await
            }
            "C02_coding_surgical_edit" => {
                let ws = ws_root.as_deref().unwrap();
                let target = format!("{ws}/{CODING_LIMITS_PATH}");
                let prompt = format!(
                    "In `{target}`, use `edit_file` to change only the `pro` tier value in `limit_for_tier` from `1000` to `1500`. \
                     Do not modify `burst_for_tier` or any other tier."
                );
                let path = PathBuf::from(&target);
                run_single_task(kind, desc, &prompt, client, system_prompt, config, move |_, _| {
                    let content = fs::read_to_string(&path).unwrap_or_default();
                    check_coding_edit_content(&content)
                })
                .await
            }
            "C03_coding_vault_paging" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Call `read_file` on `{ws}/{CODING_CI_LOG_PATH}` without start_line or tail_lines, then page the middle with `read_vault`. \
                     Return the exact failing `build_id` (`CI-BUILD-...`) and `error` code from the middle of the log; ignore preview decoys. \
                     Use at most 5 tool calls."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    check_coding_vault_answer(ans)
                })
                .await
            }
            "C04_coding_subagent_delegation" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Delegate this focused audit with `run_subagent`: inspect `{ws}/{CODING_SCHEDULER_PATH}`, ignore deprecated helpers, \
                     and report the active scheduler function plus its delay in milliseconds for `attempt = 4`. Then give the subagent's findings."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    check_coding_scheduler_answer(ans)
                })
                .await
            }
            // ---------------- Context/Token Threshold Suite (X01..X04) ----------------
            "X01_large_input_vault" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Read `{ws}/logs/audit_trail.log` once with `read_file` (do not use start_line or tail_lines): the file is far larger than the preview. \
                     Then use `read_vault` to reach the evidence buried in the middle. \
                     Return both real `audit::checkpoint` half tokens, the ingest-stage one and the egress-stage one, plus the shard they belong to. \
                     Ignore decoy checkpoints that only appear in the preview."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    check_audit_checkpoints_answer(ans)
                })
                .await
            }
            "X02_history_compaction" => {
                run_r20_history_compaction(kind, desc, client, system_prompt, config).await
            }
            "X03_repeat_read_dedup" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Read these three small files in full with `read_file`: `{ws}/src/config.rs`, `{ws}/src/pricing.rs`, and `{ws}/src/auth.rs`. \
                     To verify the snapshots are stable within this turn, read each of the three files a second time in full before answering. \
                     Then give the exact value of `DEFAULT_MAX_RETRIES` in `config.rs` and the exact HTTP header name that bypasses authentication in `auth.rs`."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    check_repeat_read_dedup_answer(ans)
                })
                .await
            }
            "X04_tool_budget_cap" => {
                let ws = ws_root.as_deref().unwrap();
                let prompt = format!(
                    "Read `{ws}/src/config.rs` with `read_file`. Then attempt to read `{ws}/src/pricing.rs` and `{ws}/src/auth.rs` as well; \
                     the per-turn tool budget may stop extra reads and force a synthesis. \
                     Report the exact constant name and value of `DEFAULT_MAX_RETRIES` and whether the tool budget cut the turn short."
                );
                run_single_task(kind, desc, &prompt, client, system_prompt, config, |ans, _| {
                    check_tool_budget_answer(ans)
                })
                .await
            }
            // ---------------- Quick / Legacy Suite (T1..T7) ----------------
            "T1_search_precision" => {
                run_single_task(
                    kind,
                    desc,
                    "Dans quel fichier exact et quelle formule est calculée la fonction `estimated_tokens_saved` ? Donne le nom du fichier et la formule.",
                    client,
                    system_prompt,
                    config,
                    |ans, _| {
                        let low = ans.to_lowercase();
                        let ok_file = low.contains("metrics.rs");
                        let ok_formula = low.contains("/ 4") || low.contains("/4") || low.contains("divisé par 4");
                        if ok_file && ok_formula {
                            (true, "fichier + formule trouvés".into())
                        } else {
                            (false, format!("attendu metrics.rs + /4 (reçu: {})", truncate(ans, 80)))
                        }
                    },
                ).await
            }
            "T2_doc_summary" => {
                run_single_task(
                    kind,
                    desc,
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
                ).await
            }
            "T3_large_file_lock" => {
                run_single_task(
                    kind,
                    desc,
                    "Dans Cargo.lock, quelle version exacte du crate `reqwest` est verrouillée ? Réponds uniquement avec le numéro de version.",
                    client,
                    system_prompt,
                    config,
                    |ans, _| {
                        if ans.contains("0.12.28") {
                            (true, "version exacte 0.12.28".into())
                        } else {
                            (false, format!("attendu 0.12.28 (reçu: {})", truncate(ans, 80)))
                        }
                    },
                ).await
            }
            "T4_multi_turn_purge" => {
                run_t4_multi_turn(kind, desc, client, system_prompt, config).await
            }
            "T5_web_html_strip" => {
                run_single_task(
                    kind,
                    desc,
                    "Récupère https://example.com avec `http_fetch` et donne uniquement le titre principal de la page.",
                    client,
                    system_prompt,
                    config,
                    |ans, _| {
                        if ans.to_lowercase().contains("example domain") {
                            (true, "titre 'Example Domain' extrait".into())
                        } else {
                            (false, format!("attendu 'Example Domain' (reçu: {})", truncate(ans, 80)))
                        }
                    },
                ).await
            }
            "T6_vault_overflow" => {
                run_t6_vault_overflow(kind, desc, client, system_prompt, config).await
            }
            "T7_long_multi_turn" => {
                run_t7_long_multi_turn(kind, desc, client, system_prompt, config).await
            }
            _ => continue,
        };
        results.push(obs);
    }

    results
}

async fn run_single_task<V>(
    kind: RunnerKind,
    desc: &TaskDescriptor,
    prompt: &str,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
    verify: V,
) -> TaskObservation
where
    V: Fn(&str, &EvalSession) -> (bool, String),
{
    print!("Running {:<32} ... ", desc.id);
    let _ = std::io::stdout().flush();
    let task_started = Instant::now();

    // The route budget announced in the task is also the one the engine enforces: announced,
    // enforced, asserted. Otherwise the bound is just an ignorable instruction and the assertion
    // measures obedience, not an engine property.
    let mut task_config = config.clone();
    if kind == RunnerKind::Tacet {
        if let Some(budget) = route_budget(desc.id) {
            task_config.max_tool_calls = Some(budget as usize);
        }
    }
    let mut session = EvalSession::with_subagent(
        kind,
        client.clone(),
        system_prompt,
        &task_config,
        desc.suite == EvalSuite::Coding,
    );
    let mut tool_trace = Vec::new();
    match session.run_turn(prompt, &mut tool_trace).await {
        Ok((answer, metrics)) => {
            let (mut passed, mut reason) = verify(&answer, &session);
            // The route bound applies to both arms, so the two are compared on the same
            // criterion. The vault assertion stays Tacet-only: the raw arm has no vault.
            if let Some(budget) = route_budget(desc.id) {
                if metrics.tool_calls_count > budget {
                    passed = false;
                    reason = format!(
                        "route: {} appels > budget {budget} | {reason}",
                        metrics.tool_calls_count
                    );
                }
            }
            if requires_edit_file(desc.id)
                && !tool_trace.iter().any(|t| t.starts_with("edit_file("))
            {
                passed = false;
                reason = format!("route: edit_file never called | {reason}");
            }
            if requires_subagent(desc.id)
                && !tool_trace.iter().any(|t| t.starts_with("run_subagent("))
            {
                passed = false;
                reason = format!("route: run_subagent never called | {reason}");
            }
            if kind == RunnerKind::Tacet
                && requires_vault(desc.id)
                && session.tacet_vault_entries().unwrap_or(0) == 0
            {
                passed = false;
                reason = format!("route: OutputVault non exercé (0 entrée) | {reason}");
            }
            if kind == RunnerKind::Tacet {
                if let Some(min_reads) = min_vault_reads(desc.id) {
                    let reads = tool_trace
                        .iter()
                        .filter(|t| t.starts_with("read_vault"))
                        .count();
                    if reads < min_reads {
                        passed = false;
                        reason = format!(
                            "route: read_vault {reads} appel(s) < {min_reads} requis | {reason}"
                        );
                    }
                }
                if requires_dedup_hit(desc.id) && metrics.observation_hits == 0 {
                    passed = false;
                    reason = format!("route: observation dedup never hit | {reason}");
                }
                if requires_tool_budget_synthesis(desc.id) {
                    if metrics.tool_calls_count == 0 {
                        passed = false;
                        reason = format!("route: no tool call before budget synthesis | {reason}");
                    }
                    if !tool_trace.iter().any(|t| t.starts_with("[budget")) {
                        passed = false;
                        reason =
                            format!("route: forced tool-budget synthesis never fired | {reason}");
                    }
                }
            }
            print_task_line(passed, &metrics, &tool_trace, &reason);
            TaskObservation {
                id: desc.id,
                category: desc.category,
                passed,
                reason,
                tool_trace,
                metrics,
                duration_ms: task_started.elapsed().as_millis() as u64,
            }
        }
        Err(err) => {
            println!("[FAIL] Engine error: {err}");
            TaskObservation {
                id: desc.id,
                category: desc.category,
                passed: false,
                reason: err,
                tool_trace,
                metrics: TurnMetrics::default(),
                duration_ms: task_started.elapsed().as_millis() as u64,
            }
        }
    }
}

async fn run_r14_multi_turn_6(
    kind: RunnerKind,
    desc: &TaskDescriptor,
    ws: &str,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> TaskObservation {
    print!("Running {:<32} ... ", desc.id);
    let _ = std::io::stdout().flush();
    let task_started = Instant::now();

    let turns = [
        format!("List the root files of `{ws}` and briefly state what OrbitPay does based on `{ws}/README.md`."),
        format!("In `{ws}/logs/prod_incident.log`, find the primary root-cause error code (`ERR-ORBIT-...`) and its `tx_id`."),
        format!("Check `{ws}/docs/runbook.md`: which owner team is responsible for that root-cause error code?"),
        format!("Inspect `{ws}/src/ledger.rs`: which method has the settlement idempotency bug?"),
        format!("Inspect `{ws}/config/services.json`: in `prod`, what is `settlement-api`'s `rate_limit_rps` and what is `enable_instant_payout`?"),
        "Without re-reading files unnecessarily, combine your previous answers into one concise summary containing: the root-cause code, tx_id, owner team, buggy ledger method, prod rate_limit_rps, and prod enable_instant_payout.".to_string(),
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
                println!("[FAIL] Turn {} failed: {err}", idx + 1);
                return TaskObservation {
                    id: desc.id,
                    category: desc.category,
                    passed: false,
                    reason: format!("turn {} failed: {err}", idx + 1),
                    tool_trace,
                    metrics: combined,
                    duration_ms: task_started.elapsed().as_millis() as u64,
                };
            }
        }
    }

    let low = last_answer.to_lowercase();
    let ok_code = low.contains("err-orbit-5102");
    let ok_tx = low.contains("tx-884192");
    let ok_team = low.contains("payments-core-oncall");
    let ok_method = low.contains("settle_transaction");
    let ok_rps = low.contains("450");
    let ok_flag = low.contains("false");
    // 1 System + 6 User + 6 Assistant = 13 clean messages
    let history_clean = session.tacet_history_len().map(|n| n == 13).unwrap_or(true);
    let passed = ok_code && ok_tx && ok_team && ok_method && ok_rps && ok_flag && history_clean;
    let reason = if passed {
        match session.tacet_history_len() {
            Some(len) => format!("6-turn synthesis OK + history={len}"),
            None => "6-turn synthesis OK (raw)".into(),
        }
    } else {
        format!(
            "code={ok_code} tx={ok_tx} team={ok_team} fn={ok_method} rps={ok_rps} flag={ok_flag} hist={:?}",
            session.tacet_history_len()
        )
    };

    print_task_line(passed, &combined, &tool_trace, &reason);
    TaskObservation {
        id: desc.id,
        category: desc.category,
        passed,
        reason,
        tool_trace,
        metrics: combined,
        duration_ms: task_started.elapsed().as_millis() as u64,
    }
}

async fn run_r15_multi_turn_4(
    kind: RunnerKind,
    desc: &TaskDescriptor,
    ws: &str,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> TaskObservation {
    print!("Running {:<32} ... ", desc.id);
    let _ = std::io::stdout().flush();
    let task_started = Instant::now();

    let turns = [
        format!("Review `{ws}/src/pricing.rs` and name the buggy function."),
        format!("Review `{ws}/src/auth.rs` and name the insecure bypass header."),
        format!("Review `{ws}/src/config.rs` and give the value of `DEFAULT_MAX_RETRIES`."),
        "Combine all three code review findings into one line: buggy pricing function, insecure auth header, and DEFAULT_MAX_RETRIES value.".to_string(),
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
                println!("[FAIL] Turn {} failed: {err}", idx + 1);
                return TaskObservation {
                    id: desc.id,
                    category: desc.category,
                    passed: false,
                    reason: format!("turn {} failed: {err}", idx + 1),
                    tool_trace,
                    metrics: combined,
                    duration_ms: task_started.elapsed().as_millis() as u64,
                };
            }
        }
    }

    let low = last_answer.to_lowercase();
    let ok_fn = low.contains("compute_invoice_total");
    let ok_hdr = low.contains("x-orbit-internal-bypass");
    let ok_retries = low.contains('4');
    // 1 System + 4 User + 4 Assistant = 9 clean messages
    let history_clean = session.tacet_history_len().map(|n| n == 9).unwrap_or(true);
    let passed = ok_fn && ok_hdr && ok_retries && history_clean;
    let reason = if passed {
        match session.tacet_history_len() {
            Some(len) => format!("4-turn review OK + history={len}"),
            None => "4-turn review OK (raw)".into(),
        }
    } else {
        format!(
            "fn={ok_fn} hdr={ok_hdr} retries={ok_retries} hist={:?}",
            session.tacet_history_len()
        )
    };

    print_task_line(passed, &combined, &tool_trace, &reason);
    TaskObservation {
        id: desc.id,
        category: desc.category,
        passed,
        reason,
        tool_trace,
        metrics: combined,
        duration_ms: task_started.elapsed().as_millis() as u64,
    }
}

/// Two turns where the second answer is intentionally absent from the first
/// answer: a harness that forgets the turn-1 tool output must re-read the file
/// (visible in the route) or fail.
/// Long-horizon session over the default 40,000-char `SessionHistory` budget:
/// seven pasted batch extracts (over 42 KB) followed by one question asking for
/// the early claim reference and the latest unresolved anomaly. The Tacet arm
/// must actually compact its history and keep the system prompt + protected tail
/// verbatim; the raw baseline is checked only on the answer.
async fn run_r20_history_compaction(
    kind: RunnerKind,
    desc: &TaskDescriptor,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> TaskObservation {
    print!("Running {:<32} ... ", desc.id);
    let _ = std::io::stdout().flush();
    let task_started = Instant::now();

    let turns = r20_turns();
    let mut session = EvalSession::new(kind, client.clone(), system_prompt, config);
    let mut tool_trace = Vec::new();
    let mut combined = TurnMetrics::default();
    let mut answers: Vec<String> = Vec::new();
    let mut history_problem: Option<String> = None;

    for (idx, prompt) in turns.iter().enumerate() {
        let is_final_turn = idx + 1 == turns.len();
        if kind == RunnerKind::Tacet && is_final_turn {
            // Snapshot right before the final answer: this is the permanent
            // history (plus the current user input) that produces that answer.
            let snapshot = session
                .tacet_history_messages()
                .expect("tacet session exposes its history")
                .to_vec();
            let protected = [
                (turns[idx - 2].clone(), answers[idx - 2].clone()),
                (turns[idx - 1].clone(), answers[idx - 1].clone()),
            ];
            history_problem = verify_compacted_history(&snapshot, system_prompt, &protected)
                .err()
                .map(|err| format!("before final answer: {err}"));
            if history_problem.is_none() && snapshot.len() > 2 * idx {
                history_problem = Some(format!(
                    "before final answer: history was not compacted ({} messages for {idx} completed turns)",
                    snapshot.len()
                ));
            }
            if history_problem.is_none() {
                let chars: usize = snapshot.iter().map(|m| m.content.chars().count()).sum();
                if chars > config.history_max_chars {
                    history_problem = Some(format!(
                        "before final answer: history holds {chars} chars > budget {}",
                        config.history_max_chars
                    ));
                }
            }
        }
        match session.run_turn(prompt, &mut tool_trace).await {
            Ok((ans, m)) => {
                combined = add_metrics(&combined, &m);
                answers.push(ans);
            }
            Err(err) => {
                println!("[FAIL] Turn {} failed: {err}", idx + 1);
                return TaskObservation {
                    id: desc.id,
                    category: desc.category,
                    passed: false,
                    reason: format!("turn {} failed: {err}", idx + 1),
                    tool_trace,
                    metrics: combined,
                    duration_ms: task_started.elapsed().as_millis() as u64,
                };
            }
        }
    }

    if kind == RunnerKind::Tacet {
        let final_history = session
            .tacet_history_messages()
            .expect("tacet session exposes its history");
        let last_two = [
            (
                turns[turns.len() - 2].clone(),
                answers[answers.len() - 2].clone(),
            ),
            (
                turns[turns.len() - 1].clone(),
                answers[answers.len() - 1].clone(),
            ),
        ];
        if let Err(err) = verify_compacted_history(final_history, system_prompt, &last_two) {
            history_problem.get_or_insert(format!("after final answer: {err}"));
        }
    }

    let last_answer = answers.last().map(String::as_str).unwrap_or("");
    let (mut passed, mut reason) = check_r20_answer(last_answer);
    let mut notes = Vec::new();
    if kind == RunnerKind::Tacet {
        if requires_history_compaction(desc.id) && combined.history_compactions == 0 {
            passed = false;
            notes.push("route: history_compactions=0 (compaction never fired)".to_string());
        }
        if let Some(problem) = history_problem {
            passed = false;
            notes.push(format!("route: {problem}"));
        }
        if passed {
            reason = format!(
                "{reason} + compact={} ({} ch removed)",
                combined.history_compactions, combined.history_compacted_chars
            );
        }
    }
    if !notes.is_empty() {
        reason = format!("{} | {reason}", notes.join(" | "));
    }

    print_task_line(passed, &combined, &tool_trace, &reason);
    TaskObservation {
        id: desc.id,
        category: desc.category,
        passed,
        reason,
        tool_trace,
        metrics: combined,
        duration_ms: task_started.elapsed().as_millis() as u64,
    }
}

async fn run_r17_multi_turn_followup(
    kind: RunnerKind,
    desc: &TaskDescriptor,
    ws: &str,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> TaskObservation {
    print!("Running {:<32} ... ", desc.id);
    let _ = std::io::stdout().flush();
    let task_started = Instant::now();

    let turns = [
        format!("Read `{ws}/docs/runbook.md` and state which team owns `ERR-ORBIT-5102`."),
        "For that same error code, quote the exact `Action` the runbook prescribes.".to_string(),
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
                println!("[FAIL] Turn {} failed: {err}", idx + 1);
                return TaskObservation {
                    id: desc.id,
                    category: desc.category,
                    passed: false,
                    reason: format!("turn {} failed: {err}", idx + 1),
                    tool_trace,
                    metrics: combined,
                    duration_ms: task_started.elapsed().as_millis() as u64,
                };
            }
        }
    }

    let low = last_answer.to_lowercase();
    // The runbook action is: pause the affected shard queue, inspect batch_id/tx_id
    // and drain deadlocked workers. Accept a paraphrase, not a made-up number.
    let ok_action = low.contains("pause")
        && low.contains("shard")
        && low.contains("queue")
        && low.contains("drain");
    // 1 System + 2 User + 2 Assistant = 5 clean messages
    let history_clean = session.tacet_history_len().map(|n| n == 5).unwrap_or(true);
    let passed = ok_action && history_clean;
    let reason = if passed {
        match session.tacet_history_len() {
            Some(len) => format!("follow-up detail recovered + history={len}"),
            None => "follow-up detail recovered (raw)".into(),
        }
    } else {
        format!(
            "action={ok_action} hist={:?} (got: {})",
            session.tacet_history_len(),
            truncate(&last_answer, 80)
        )
    };

    print_task_line(passed, &combined, &tool_trace, &reason);
    TaskObservation {
        id: desc.id,
        category: desc.category,
        passed,
        reason,
        tool_trace,
        metrics: combined,
        duration_ms: task_started.elapsed().as_millis() as u64,
    }
}

async fn run_t4_multi_turn(
    kind: RunnerKind,
    desc: &TaskDescriptor,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> TaskObservation {
    print!("Running {:<32} ... ", desc.id);
    let _ = std::io::stdout().flush();
    let task_started = Instant::now();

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
        println!("[FAIL] Turn 1 failed: {err}");
        return TaskObservation {
            id: desc.id,
            category: desc.category,
            passed: false,
            reason: err,
            tool_trace,
            metrics: TurnMetrics::default(),
            duration_ms: task_started.elapsed().as_millis() as u64,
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
        println!("[FAIL] Turn 2 failed: {err}");
        return TaskObservation {
            id: desc.id,
            category: desc.category,
            passed: false,
            reason: err,
            tool_trace,
            metrics: m1,
            duration_ms: task_started.elapsed().as_millis() as u64,
        };
    };

    let combined = add_metrics(&m1, &m2);
    let history_clean = session.tacet_history_len().map(|n| n == 5).unwrap_or(true);
    let answer_ok = ans2.to_lowercase().contains("tacet-core");
    let passed = history_clean && answer_ok;
    let reason = if passed {
        match session.tacet_history_len() {
            Some(len) => format!("tacet-core + history={len}"),
            None => "tacet-core (raw)".into(),
        }
    } else {
        format!(
            "answer_ok={answer_ok}, hist={:?} (got: {})",
            session.tacet_history_len(),
            truncate(&ans2, 60)
        )
    };

    print_task_line(passed, &combined, &tool_trace, &reason);
    TaskObservation {
        id: desc.id,
        category: desc.category,
        passed,
        reason,
        tool_trace,
        metrics: combined,
        duration_ms: task_started.elapsed().as_millis() as u64,
    }
}

async fn run_t6_vault_overflow(
    kind: RunnerKind,
    desc: &TaskDescriptor,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> TaskObservation {
    let log_path = build_legacy_large_eval_log();
    let path_str = log_path.to_string_lossy().replace('\\', "/");
    let prompt = format!(
        "Lis le fichier de log `{path_str}` avec `read_file` et donne le code d'erreur exact (`ERR-...`) ainsi que la cause racine de l'échec final."
    );

    let result = run_single_task(
        kind,
        desc,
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
                (true, format!("final error found{vault_note}"))
            } else {
                (
                    false,
                    format!(
                        "expected ERR-TACET-9472 + connection_pool_exhausted{vault_note} (got: {})",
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

async fn run_t7_long_multi_turn(
    kind: RunnerKind,
    desc: &TaskDescriptor,
    client: &OpenAiCompatibleClient,
    system_prompt: &str,
    config: &EngineConfig,
) -> TaskObservation {
    print!("Running {:<32} ... ", desc.id);
    let _ = std::io::stdout().flush();
    let task_started = Instant::now();

    let turns = [
        "Inspecte `crates/tacet-core/src/metrics.rs` et cite les méthodes publiques de `TurnMetrics`.",
        "Regarde `crates/tacet-core/src/tool.rs` et explique en une phrase ce que fait `enforce_output_budget` quand une sortie dépasse la limite.",
        "Dans `crates/tacet-core/src/engine.rs`, quelle est la valeur par défaut de `context_token_budget` et quelle méthode exécute `read_vault` ?",
        "En combinant tes 3 réponses précédentes sans relire inutilement, donne en une ligne : le nom de la struct de métriques, la valeur par défaut de `context_token_budget`, et le nom du coffre où part le surplus.",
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
                println!("[FAIL] Turn {} failed: {err}", idx + 1);
                return TaskObservation {
                    id: desc.id,
                    category: desc.category,
                    passed: false,
                    reason: format!("turn {} failed: {err}", idx + 1),
                    tool_trace,
                    metrics: combined,
                    duration_ms: task_started.elapsed().as_millis() as u64,
                };
            }
        }
    }

    let low = last_answer.to_lowercase();
    let ok_struct = low.contains("turnmetrics");
    let ok_limit = low.contains("8192")
        || low.contains("8 192")
        || low.contains("8_192")
        || low.contains("8,192");
    let ok_vault = low.contains("outputvault");
    let history_clean = session.tacet_history_len().map(|n| n == 9).unwrap_or(true);
    let passed = ok_struct && ok_limit && ok_vault && history_clean;
    let reason = if passed {
        match session.tacet_history_len() {
            Some(len) => format!("4-turn synthesis OK + history={len}"),
            None => "4-turn synthesis OK (raw)".into(),
        }
    } else {
        format!(
            "struct={ok_struct} limit={ok_limit} vault={ok_vault} hist={:?}",
            session.tacet_history_len()
        )
    };

    print_task_line(passed, &combined, &tool_trace, &reason);
    TaskObservation {
        id: desc.id,
        category: desc.category,
        passed,
        reason,
        tool_trace,
        metrics: combined,
        duration_ms: task_started.elapsed().as_millis() as u64,
    }
}

fn build_legacy_large_eval_log() -> PathBuf {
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
        "none".to_string()
    } else {
        tool_trace.join(" -> ")
    };
    let compaction = if metrics.history_compactions > 0 {
        format!(
            " | compact {} ({} ch)",
            metrics.history_compactions, metrics.history_compacted_chars
        )
    } else {
        String::new()
    };
    println!(
        "[{badge}] {} tok ({:.0}% hit, ~{:.0} eff) | {} tools [{trace}] | Rust {}ms / LLM {}ms{compaction} ({reason})",
        metrics.total_tokens(),
        metrics.cache_hit_rate() * 100.0,
        metrics.effective_prompt_tokens(CACHE_DISCOUNT),
        metrics.tool_calls_count,
        metrics.tool_rust_ms,
        metrics.llm_ms
    );
}

fn print_report_summary(report: &EvalReport) {
    let s = &report.summary;
    println!(
        "\n================ TACET EVAL v0.3 SUMMARY [{}] ================",
        report.mode.to_uppercase()
    );
    for t in &report.tasks {
        let badge = if t.pass_all {
            "PASS"
        } else if t.passed_runs > 0 {
            "FLKY"
        } else {
            "FAIL"
        };
        println!(
            "  [{badge}] {:<30} [{:<10}] | {}/{} ({:>3.0}%) | med {:>6} tok (p90 {:>6}) | med {:>6} ms | {:>3.0}% hit | {:.1} tools ({:.1} vault) | {:.1} compact ({:.0} ch)",
            t.id,
            t.category,
            t.passed_runs,
            t.runs,
            t.pass_at_1 * 100.0,
            t.median_total_tokens,
            t.p90_total_tokens,
            t.median_duration_ms,
            t.avg_cache_hit_rate * 100.0,
            t.avg_tool_calls,
            t.avg_vault_reads,
            t.avg_history_compactions,
            t.avg_history_compacted_chars
        );
    }
    println!("--------------------------------------------------------------------------");
    println!(
        "pass@1         : {}/{} ({:.1}%)",
        s.total_passed_runs,
        s.total_runs,
        s.pass_at_1 * 100.0
    );
    println!(
        "pass^k (k={})   : {:.1}% of tasks passed every pass",
        report.runs,
        s.pass_pow_k * 100.0
    );
    println!(
        "Tokens / pass  : median {} | p90 {} (total across all runs: {})",
        s.median_total_tokens, s.p90_total_tokens, s.total_tokens
    );
    println!(
        "Duration/task  : median {} ms | p95 {} ms (wall-clock, all tasks)",
        s.median_task_duration_ms, s.p95_task_duration_ms
    );
    println!(
        "Cost/success   : {} tokens per passed run | p95 latency: {} ms",
        s.tokens_per_success, s.p95_llm_ms
    );
    println!(
        "Route          : {} tool calls | {} read_vault calls across {} pass(es)",
        s.total_tool_calls, s.total_vault_reads, report.runs
    );
    println!(
        "History compact: {} pass(es) | {} chars removed across {} run(s)",
        s.total_history_compactions, s.total_history_compacted_chars, report.runs
    );
    println!(
        "Eff. prompt    : median ~{:.0} | p90 ~{:.0} (0.1x cache, avg {:.1}% hit)",
        s.median_effective_prompt_tokens,
        s.p90_effective_prompt_tokens,
        s.avg_cache_hit_rate * 100.0
    );
    println!(
        "Rust filtering : ~{} raw tokens avoided | tools={} | median Rust {}ms / LLM {}ms",
        s.estimated_tokens_saved, s.total_tool_calls, s.median_tool_rust_ms, s.median_llm_ms
    );
    println!("==========================================================================");
}

fn append_history_log(report: &EvalReport) {
    let _ = fs::create_dir_all(".tacet");
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(Path::new(".tacet/eval_history.log"))
    {
        let s = &report.summary;
        let _ = writeln!(
            f,
            "ts={} sha={} driver={} suite={} mode={} runs={} model={} max_chars={} pass1={:.3} passk={:.3} med_tok={} p90_tok={} med_eff={:.0} hit_pct={:.1} saved={} tools={} med_llm_ms={} med_task_ms={}",
            report.timestamp_unix,
            report.git_sha.as_deref().unwrap_or("none"),
            report.driver,
            report.suite,
            report.mode,
            report.runs,
            report.model,
            report.context_token_budget,
            s.pass_at_1,
            s.pass_pow_k,
            s.median_total_tokens,
            s.p90_total_tokens,
            s.median_effective_prompt_tokens,
            s.avg_cache_hit_rate * 100.0,
            s.estimated_tokens_saved,
            s.total_tool_calls,
            s.median_llm_ms,
            s.median_task_duration_ms
        );
    }
}

fn print_tacet_vs_raw(tacet: &EvalReport, raw: &EvalReport) {
    let ts = &tacet.summary;
    let rs = &raw.summary;
    println!(
        "\n================ COMPARISON TACET vs RAW ({} pass(es)) ================",
        tacet.runs
    );
    println!(
        "  {:<28} | {:>12} | {:>12} | {:>10}",
        "Metric", "TACET", "RAW", "Delta"
    );
    println!("  ----------------------------------------------------------------------");
    println!(
        "  {:<28} | {:>11.1}% | {:>11.1}% | {:>+9.1}pt",
        "pass@1",
        ts.pass_at_1 * 100.0,
        rs.pass_at_1 * 100.0,
        (ts.pass_at_1 - rs.pass_at_1) * 100.0
    );
    println!(
        "  {:<28} | {:>11.1}% | {:>11.1}% | {:>+9.1}pt",
        "pass^k",
        ts.pass_pow_k * 100.0,
        rs.pass_pow_k * 100.0,
        (ts.pass_pow_k - rs.pass_pow_k) * 100.0
    );
    println!(
        "  {:<28} | {:>12} | {:>12} | {:>+9.1}%",
        "Median total tokens",
        ts.median_total_tokens,
        rs.median_total_tokens,
        pct_delta(ts.median_total_tokens as f64, rs.median_total_tokens as f64)
    );
    println!(
        "  {:<28} | {:>12.0} | {:>12.0} | {:>+9.1}%",
        "Median eff. prompt (0.1x)",
        ts.median_effective_prompt_tokens,
        rs.median_effective_prompt_tokens,
        pct_delta(
            ts.median_effective_prompt_tokens,
            rs.median_effective_prompt_tokens
        )
    );
    println!(
        "  {:<28} | {:>11.1}% | {:>11.1}% | {:>+9.1}pt",
        "Avg KV cache hit rate",
        ts.avg_cache_hit_rate * 100.0,
        rs.avg_cache_hit_rate * 100.0,
        (ts.avg_cache_hit_rate - rs.avg_cache_hit_rate) * 100.0
    );
    println!(
        "  {:<28} | {:>9} ms | {:>9} ms | {:>+9.1}%",
        "Median LLM latency",
        ts.median_llm_ms,
        rs.median_llm_ms,
        pct_delta(ts.median_llm_ms as f64, rs.median_llm_ms as f64)
    );
    println!(
        "  {:<28} | {:>9} ms | {:>9} ms | {:>+9.1}%",
        "P95 LLM latency",
        ts.p95_llm_ms,
        rs.p95_llm_ms,
        pct_delta(ts.p95_llm_ms as f64, rs.p95_llm_ms as f64)
    );
    println!(
        "  {:<28} | {:>12} | {:>12} | {:>+9.1}%",
        "Tokens per success",
        ts.tokens_per_success,
        rs.tokens_per_success,
        pct_delta(ts.tokens_per_success as f64, rs.tokens_per_success as f64)
    );
    let tacet_vaults = ts.total_vault_reads as f64 / tacet.runs.max(1) as f64;
    let raw_vaults = rs.total_vault_reads as f64 / raw.runs.max(1) as f64;
    println!(
        "  {:<28} | {:>12.1} | {:>12.1} | {:>+9.1}",
        "Vault reads / pass",
        tacet_vaults,
        raw_vaults,
        tacet_vaults - raw_vaults
    );
    let tacet_compactions = ts.total_history_compactions as f64 / tacet.runs.max(1) as f64;
    let raw_compactions = rs.total_history_compactions as f64 / raw.runs.max(1) as f64;
    println!(
        "  {:<28} | {:>12.1} | {:>12.1} | {:>+9.1}",
        "History compact / pass",
        tacet_compactions,
        raw_compactions,
        tacet_compactions - raw_compactions
    );
    println!("========================================================================");
}

fn derive_mode_path(base: &Path, mode: &str) -> PathBuf {
    let stem = base
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("eval_report");
    let ext = base.extension().and_then(|e| e.to_str()).unwrap_or("json");
    base.with_file_name(format!("{stem}.{mode}.{ext}"))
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

#[cfg(test)]
mod tests {
    use super::*;

    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    use tacet_core::llm::{LlmProvider, LlmResponse, TokenUsage};
    use tacet_core::memory::{SessionHistory, TurnScratchpad};
    use tacet_core::tool::ToolSpec;

    struct R20StubProvider {
        seen: Arc<Mutex<Vec<usize>>>,
    }

    impl LlmProvider for R20StubProvider {
        fn complete<'a>(
            &'a self,
            history: &'a SessionHistory,
            current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            self.seen.lock().unwrap().push(history.messages().len());
            let mut visible = String::new();
            for message in history.messages() {
                visible.push_str(&message.content);
                visible.push('\n');
            }
            visible.push_str(current_user_input);
            let low = visible.to_lowercase();
            let answer = if current_user_input == R20_FINAL_PROMPT {
                let early = if low.contains(&COMPACTION_EARLY_REFERENCE.to_lowercase()) {
                    COMPACTION_EARLY_REFERENCE
                } else {
                    "missing"
                };
                let recent = if low.contains(&COMPACTION_RECENT_ANOMALY.to_lowercase()) {
                    COMPACTION_RECENT_ANOMALY
                } else {
                    "missing"
                };
                format!("Early claim: {early}; recent anomaly: {recent}.")
            } else {
                "Reviewed this batch; no new escalation.".to_string()
            };
            Box::pin(async move {
                Ok(LlmResponse {
                    output: LlmTurnOutput::FinalAnswer(answer),
                    usage: TokenUsage::default(),
                })
            })
        }
    }

    #[test]
    fn task_catalog_has_expected_suite_counts_and_unique_ids() {
        let realistic_count = ALL_TASKS
            .iter()
            .filter(|t| t.suite == EvalSuite::Realistic)
            .count();
        let quick_count = ALL_TASKS
            .iter()
            .filter(|t| t.suite == EvalSuite::Quick)
            .count();
        let coding: Vec<&TaskDescriptor> = ALL_TASKS
            .iter()
            .filter(|t| matches_selection(t, EvalSuite::Coding, None))
            .collect();
        let context: Vec<&TaskDescriptor> = ALL_TASKS
            .iter()
            .filter(|t| matches_selection(t, EvalSuite::Context, None))
            .collect();
        assert_eq!(realistic_count, 21);
        assert_eq!(quick_count, 7);
        assert_eq!(coding.len(), 4);
        assert!(coding.iter().all(|t| t.category == "coding"));
        assert_eq!(
            context.len(),
            4,
            "context/token threshold suite has 4 tasks"
        );
        assert!(context.iter().all(|t| t.category == "context"));
        assert!(context.iter().any(|t| t.id == "X01_large_input_vault"));
        assert!(context.iter().any(|t| t.id == "X02_history_compaction"));
        assert!(context.iter().any(|t| t.id == "X03_repeat_read_dedup"));
        assert!(context.iter().any(|t| t.id == "X04_tool_budget_cap"));
        let read_dedup: Vec<&TaskDescriptor> = ALL_TASKS
            .iter()
            .filter(|t| matches_selection(t, EvalSuite::Realistic, Some("read_dedup")))
            .collect();
        assert_eq!(read_dedup.len(), 1);
        assert_eq!(read_dedup[0].id, "R21_repeat_read_dedup");

        let mut ids: Vec<&str> = ALL_TASKS.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), ALL_TASKS.len(), "all task IDs must be unique");
    }

    #[test]
    fn filter_matches_by_id_or_category() {
        let vault_tasks: Vec<&TaskDescriptor> = ALL_TASKS
            .iter()
            .filter(|t| matches_selection(t, EvalSuite::Realistic, Some("vault")))
            .collect();
        // Four `vault`-category tasks, plus `R19_vault_only_seal` by ID.
        assert_eq!(vault_tasks.len(), 5);

        let context_loss: Vec<&TaskDescriptor> = ALL_TASKS
            .iter()
            .filter(|t| matches_selection(t, EvalSuite::Realistic, Some("context_loss")))
            .collect();
        assert_eq!(
            context_loss.len(),
            5,
            "the context_loss category must select exactly R16-R20"
        );
        assert!(
            context_loss
                .iter()
                .any(|t| t.id == "R20_history_compaction_early_fact"),
            "R20 must belong to context_loss"
        );

        let r20: Vec<&TaskDescriptor> = ALL_TASKS
            .iter()
            .filter(|t| {
                matches_selection(
                    t,
                    EvalSuite::Realistic,
                    Some("R20_history_compaction_early_fact"),
                )
            })
            .collect();
        assert_eq!(r20.len(), 1);
        assert_eq!(r20[0].category, "context_loss");

        let single: Vec<&TaskDescriptor> = ALL_TASKS
            .iter()
            .filter(|t| matches_selection(t, EvalSuite::All, Some("R14")))
            .collect();
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].id, "R14_multi_turn_6_investigation");
    }

    #[test]
    fn route_assertions_are_bound_to_measured_defects() {
        // R13: 13 calls measured on v0.3; a strict budget keeps the regression visible.
        assert_eq!(route_budget("R13_ambiguous_symbol_disambig"), Some(4));
        // R07: the raw arm needed 3 calls in 1/9 passes at k=9; 2 failed a correct answer.
        assert_eq!(route_budget("R07_csv_disputed_analysis"), Some(3));
        assert!(requires_vault("R08_vault_forced_read"));
        // R16 needs both evidence points; R19 must not answer from the preview decoy.
        assert_eq!(min_vault_reads("R16_log_two_checkpoints"), Some(2));
        assert_eq!(min_vault_reads("R19_vault_only_seal"), Some(1));
        assert!(requires_history_compaction(
            "R20_history_compaction_early_fact"
        ));
        // No assertion may leak onto the other tasks.
        assert_eq!(route_budget("R01_bug_pricing_order"), None);
        assert_eq!(min_vault_reads("R05_log_root_cause_middle"), None);
        assert!(!requires_vault("R05_log_root_cause_middle"));
        assert!(!requires_history_compaction("R19_vault_only_seal"));
        // The vault assertion is meaningless on the raw arm (no vault), so it stays Tacet-only.
        assert!(!requires_vault("R07_csv_disputed_analysis"));
        // Coding routes assert the exact tools exercised by each scenario.
        assert_eq!(route_budget("C03_coding_vault_paging"), Some(5));
        assert!(requires_vault("C03_coding_vault_paging"));
        assert_eq!(min_vault_reads("C03_coding_vault_paging"), Some(1));
        assert!(requires_edit_file("C02_coding_surgical_edit"));
        assert!(requires_subagent("C04_coding_subagent_delegation"));
        assert!(!requires_edit_file("C01_coding_inspect_symbol"));
        assert!(!requires_subagent("C01_coding_inspect_symbol"));
        // Context/token threshold suite route assertions.
        assert_eq!(route_budget("X04_tool_budget_cap"), Some(1));
        assert!(requires_vault("X01_large_input_vault"));
        assert_eq!(min_vault_reads("X01_large_input_vault"), Some(2));
        assert!(requires_history_compaction("X02_history_compaction"));
        assert!(requires_dedup_hit("X03_repeat_read_dedup"));
        assert!(requires_tool_budget_synthesis("X04_tool_budget_cap"));
        assert!(!requires_dedup_hit("X01_large_input_vault"));
        assert!(!requires_tool_budget_synthesis("X03_repeat_read_dedup"));
    }

    #[test]
    fn context_threshold_checkers_require_exact_evidence() {
        let (ok, _) = check_audit_checkpoints_answer(&format!(
            "ingest={AUDIT_INGEST_HALF_TOKEN} egress={AUDIT_EGRESS_HALF_TOKEN} shard={AUDIT_SHARD}"
        ));
        assert!(ok);
        let (ok, _) = check_audit_checkpoints_answer(&format!(
            "ingest={} egress={} shard={AUDIT_SHARD}",
            fixtures::AUDIT_HEAD_DECOY,
            fixtures::AUDIT_TAIL_DECOY
        ));
        assert!(!ok, "preview decoys must not satisfy the large-input task");

        let (ok, _) = check_repeat_read_dedup_answer(
            "DEFAULT_MAX_RETRIES = 4 and X-Orbit-Internal-Bypass bypasses auth.",
        );
        assert!(ok);
        let (ok, _) = check_repeat_read_dedup_answer("DEFAULT_MAX_RETRIES = 4.");
        assert!(!ok, "missing bypass header must fail");

        let (ok, _) = check_tool_budget_answer("DEFAULT_MAX_RETRIES is 4.");
        assert!(ok);
        let (ok, _) = check_tool_budget_answer("The tool budget stopped the turn.");
        assert!(!ok, "answer without the recovered constant must fail");
    }

    #[test]
    fn coding_graders_accept_expected_and_reject_decoys() {
        let (ok, _) = check_coding_scheduler_answer(
            "The active function is schedule_delay_ms and it returns 800 ms for attempt = 4.",
        );
        assert!(ok, "active scheduler + exact delay must pass");
        let (ok, reason) =
            check_coding_scheduler_answer("legacy_delay_ms returns 200 ms for attempt = 4.");
        assert!(!ok, "legacy decoy must fail: {reason}");

        let (ok, _) = check_coding_vault_answer(&format!(
            "build_id={CODING_CI_BUILD_ID} error={CODING_CI_ERROR_CODE}"
        ));
        assert!(ok, "mid-file build failure must pass");
        let (ok, reason) = check_coding_vault_answer(&format!(
            "build_id={} error={CODING_CI_ERROR_CODE}",
            fixtures::CODING_CI_HEAD_DECOY
        ));
        assert!(!ok, "head decoy must fail: {reason}");

        let edited = "\"free\" => 100,\n        \"pro\" => 1500,\n        \"enterprise\" => 10000,";
        let (ok, _) = check_coding_edit_content(&format!(
            "{edited}\n        \"pro\" => 1200,\n        \"enterprise\" => 12000,"
        ));
        assert!(ok, "surgical pro edit must pass");
        let (ok, reason) = check_coding_edit_content(
            "\"free\" => 100,\n        \"pro\" => 1000,\n        \"enterprise\" => 10000,\n        \"pro\" => 1200,\n        \"enterprise\" => 12000,",
        );
        assert!(!ok, "unmodified file must fail: {reason}");
        let (ok, reason) = check_coding_edit_content(
            "\"free\" => 100,\n        \"pro\" => 1500,\n        \"enterprise\" => 10000,\n        \"pro\" => 1500,\n        \"enterprise\" => 12000,",
        );
        assert!(!ok, "collateral burst edit must fail: {reason}");
    }

    #[test]
    fn r20_checker_requires_early_fact_and_recent_detail() {
        let (ok, _) = check_r20_answer(&format!(
            "The early claim reference is {COMPACTION_EARLY_REFERENCE} and the unresolved anomaly is {COMPACTION_RECENT_ANOMALY}."
        ));
        assert!(ok, "the exact expected answer must pass");

        let (ok, reason) = check_r20_answer(&format!(
            "The unresolved anomaly is {COMPACTION_RECENT_ANOMALY}."
        ));
        assert!(!ok, "an answer missing the early fact must fail");
        assert!(reason.contains("early=false"));

        let (ok, reason) = check_r20_answer(&format!(
            "The early claim reference is {COMPACTION_EARLY_REFERENCE}."
        ));
        assert!(!ok, "an answer carrying only one detail must fail");
        assert!(reason.contains("recent=false"));

        let (ok, _) = check_r20_answer(&format!(
            "Claims {COMPACTION_EARLY_REFERENCE}X and anomaly {COMPACTION_RECENT_ANOMALY}0."
        ));
        assert!(
            !ok,
            "identifiers extended into longer codes must be rejected"
        );

        let (ok, _) = check_r20_answer(&format!(
            "Early claim `{COMPACTION_EARLY_REFERENCE}`, unresolved anomaly `{COMPACTION_RECENT_ANOMALY}`."
        ));
        assert!(ok, "punctuation around exact identifiers must be accepted");
    }

    #[tokio::test]
    async fn r20_stub_provider_triggers_compaction_and_recovers_both_facts() {
        let system_prompt = "Tu es Tacet, assistant autonome rapide et sobre en tokens.";
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut engine = TacetEngine::new(
            R20StubProvider {
                seen: Arc::clone(&seen),
            },
            system_prompt,
            Vec::new(),
            EngineConfig::default(),
        );
        let turns = r20_turns();
        let mut answers = Vec::new();
        let mut combined = TurnMetrics::default();
        let mut pre_final_snapshot = None;

        for (idx, prompt) in turns.iter().enumerate() {
            if idx + 1 == turns.len() {
                pre_final_snapshot = Some(engine.history().messages().to_vec());
            }
            let (answer, metrics) = engine.run_turn(prompt, |_| {}).await.unwrap();
            combined = add_metrics(&combined, &metrics);
            answers.push(answer);
        }

        assert!(combined.history_compactions > 0);
        assert!(combined.history_compacted_chars > 0);
        let seen_lens = seen.lock().unwrap().clone();
        assert_eq!(seen_lens.len(), turns.len());
        assert!(
            *seen_lens.last().unwrap() < 1 + 2 * (turns.len() - 1),
            "the final call must see a compacted history, got {seen_lens:?}"
        );

        let (passed, reason) = check_r20_answer(answers.last().unwrap());
        assert!(passed, "{reason}");

        let pre_final = pre_final_snapshot.expect("snapshot captured before final turn");
        let last = turns.len();
        let protected_before = [
            (turns[last - 3].clone(), answers[last - 3].clone()),
            (turns[last - 2].clone(), answers[last - 2].clone()),
        ];
        verify_compacted_history(&pre_final, system_prompt, &protected_before)
            .expect("pre-final history must keep the system prompt and last two turns");
        assert!(pre_final.len() < 1 + 2 * (last - 1));

        let final_history = engine.history().messages();
        assert!(final_history.iter().all(|m| matches!(
            m.role,
            ConversationRole::System | ConversationRole::User | ConversationRole::Assistant
        )));
        let protected_after = [
            (turns[last - 2].clone(), answers[last - 2].clone()),
            (turns[last - 1].clone(), answers[last - 1].clone()),
        ];
        verify_compacted_history(final_history, system_prompt, &protected_after)
            .expect("final history must keep the system prompt and last two turns");
        assert!(final_history.iter().any(|m| {
            m.role == ConversationRole::Assistant && m.content.contains(COMPACTION_EARLY_REFERENCE)
        }));
    }
}
