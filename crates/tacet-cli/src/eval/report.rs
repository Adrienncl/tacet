//! Structured JSON reports, multi-run statistics (`pass@1`, `pass^k`, median/P90),
//! and automated baseline regression diffing for `tacet eval` v0.3.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tacet_core::metrics::TurnMetrics;

pub const REPORT_SCHEMA_VERSION: u32 = 1;
pub const CACHE_DISCOUNT: f64 = 0.1;

fn default_driver() -> String {
    "api".to_string()
}

/// Single execution result for one task in one pass.
#[derive(Debug, Clone)]
pub struct TaskObservation {
    pub id: &'static str,
    pub category: &'static str,
    pub passed: bool,
    pub reason: String,
    pub tool_trace: Vec<String>,
    pub metrics: TurnMetrics,
    /// Wall-clock duration of the task in milliseconds (all turns and checks).
    pub duration_ms: u64,
}

/// Complete serialized report for an eval campaign (`tacet` or `raw`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalReport {
    pub schema_version: u32,
    pub timestamp_unix: u64,
    pub git_sha: Option<String>,
    /// Driver profile used for threshold lookup (currently `api`).
    #[serde(default = "default_driver")]
    pub driver: String,
    pub model: String,
    pub suite: String,
    pub mode: String,
    pub runs: usize,
    pub temperature: Option<f32>,
    #[serde(alias = "tool_max_chars")]
    pub context_token_budget: usize,
    pub max_steps: usize,
    pub summary: SuiteStats,
    pub tasks: Vec<TaskAggregate>,
}

/// Aggregated statistical metrics across all passes of a suite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteStats {
    pub total_tasks: usize,
    pub total_passed_runs: usize,
    pub total_runs: usize,
    /// Mean pass rate across all tasks and passes (0.0..=1.0).
    pub pass_at_1: f64,
    /// Fraction of tasks that passed ALL `k` passes (0.0..=1.0).
    pub pass_pow_k: f64,
    pub median_total_tokens: u64,
    pub p90_total_tokens: u64,
    pub median_effective_prompt_tokens: f64,
    pub p90_effective_prompt_tokens: f64,
    pub avg_cache_hit_rate: f64,
    pub median_llm_ms: u64,
    /// 95th percentile of per-pass total LLM latency.
    #[serde(default)]
    pub p95_llm_ms: u64,
    pub median_tool_rust_ms: u64,
    /// Median wall-clock duration of a task observation (all tasks, all passes).
    #[serde(default)]
    pub median_task_duration_ms: u64,
    /// 95th percentile wall-clock duration of a task observation.
    #[serde(default)]
    pub p95_task_duration_ms: u64,
    pub total_tool_calls: usize,
    /// `read_vault` calls across all passes (Tacet arm only; the raw arm has no vault).
    #[serde(default)]
    pub total_vault_reads: usize,
    /// `SessionHistory` compaction passes across all passes (Tacet arm only; raw has none).
    #[serde(default)]
    pub total_history_compactions: u32,
    /// Characters removed from `SessionHistory` across all passes.
    #[serde(default)]
    pub total_history_compacted_chars: usize,
    pub total_tokens: u64,
    /// Total tokens divided by the number of passed runs (0 when nothing passed).
    #[serde(default)]
    pub tokens_per_success: u64,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub completion_tokens: u64,
    pub estimated_tokens_saved: usize,
}

/// Aggregated statistics for a single task across `k` passes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskAggregate {
    pub id: String,
    pub category: String,
    pub runs: usize,
    pub passed_runs: usize,
    pub pass_at_1: f64,
    pub pass_all: bool,
    pub median_total_tokens: u64,
    pub p90_total_tokens: u64,
    pub median_effective_prompt_tokens: f64,
    pub avg_cache_hit_rate: f64,
    pub median_llm_ms: u64,
    /// 95th percentile of this task's LLM latency across passes.
    #[serde(default)]
    pub p95_llm_ms: u64,
    /// Median wall-clock duration of this task across passes.
    #[serde(default)]
    pub median_duration_ms: u64,
    /// 95th percentile wall-clock duration of this task across passes.
    #[serde(default)]
    pub p95_duration_ms: u64,
    pub avg_tool_calls: f64,
    /// Average `read_vault` calls per pass.
    #[serde(default)]
    pub avg_vault_reads: f64,
    /// Average `SessionHistory` compaction passes per run.
    #[serde(default)]
    pub avg_history_compactions: f64,
    /// Average characters removed from `SessionHistory` per run.
    #[serde(default)]
    pub avg_history_compacted_chars: f64,
    /// Total tokens across passes divided by passed runs (0 when nothing passed).
    #[serde(default)]
    pub tokens_per_success: u64,
    pub last_tool_trace: Vec<String>,
    pub last_reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Improved,
    Regressed,
    Neutral,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Improved => "IMPROVED",
            Verdict::Regressed => "REGRESSED",
            Verdict::Neutral => "NEUTRAL",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BaselineDiff {
    pub pass_at_1_delta_pts: f64,
    pub pass_pow_k_delta_pts: f64,
    pub median_tokens_delta_pct: f64,
    pub median_eff_prompt_delta_pct: f64,
    pub cache_hit_delta_pts: f64,
    pub median_llm_ms_delta_pct: f64,
    pub improved_tasks: Vec<String>,
    pub regressed_tasks: Vec<String>,
    pub verdict: Verdict,
}

#[derive(Debug, Clone)]
pub struct ReportMetadata<'a> {
    pub driver: &'a str,
    pub model: &'a str,
    pub suite: &'a str,
    pub mode: &'a str,
    pub runs: usize,
    pub temperature: Option<f32>,
    pub context_token_budget: usize,
    pub max_steps: usize,
}

/// Builds a complete `EvalReport` from `passes` (outer vec = passes `1..=k`, inner vec = tasks).
pub fn build_report(meta: ReportMetadata<'_>, passes: &[Vec<TaskObservation>]) -> EvalReport {
    let timestamp_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // Collect ordered task IDs from first pass
    let mut task_order: Vec<(&'static str, &'static str)> = Vec::new();
    if let Some(first) = passes.first() {
        for obs in first {
            task_order.push((obs.id, obs.category));
        }
    }

    let mut per_task_obs: HashMap<&'static str, Vec<&TaskObservation>> = HashMap::new();
    for pass in passes {
        for obs in pass {
            per_task_obs.entry(obs.id).or_default().push(obs);
        }
    }

    let mut tasks = Vec::with_capacity(task_order.len());
    for (id, category) in &task_order {
        let obs_list = per_task_obs.get(id).map(Vec::as_slice).unwrap_or(&[]);
        let runs = obs_list.len();
        let passed_runs = obs_list.iter().filter(|o| o.passed).count();
        let pass_at_1 = if runs == 0 {
            0.0
        } else {
            passed_runs as f64 / runs as f64
        };
        let pass_all = runs > 0 && passed_runs == runs;

        let mut tok_vals: Vec<u64> = obs_list
            .iter()
            .map(|o| u64::from(o.metrics.total_tokens()))
            .collect();
        let mut eff_vals: Vec<f64> = obs_list
            .iter()
            .map(|o| o.metrics.effective_prompt_tokens(CACHE_DISCOUNT))
            .collect();
        let mut llm_vals: Vec<u64> = obs_list.iter().map(|o| o.metrics.llm_ms).collect();
        let mut duration_vals: Vec<u64> = obs_list.iter().map(|o| o.duration_ms).collect();

        let sum_prompt: u64 = obs_list
            .iter()
            .map(|o| u64::from(o.metrics.prompt_tokens))
            .sum();
        let sum_cached: u64 = obs_list
            .iter()
            .map(|o| u64::from(o.metrics.cached_tokens))
            .sum();
        let avg_cache_hit_rate = if sum_prompt == 0 {
            0.0
        } else {
            sum_cached as f64 / sum_prompt as f64
        };
        let avg_tool_calls = if runs == 0 {
            0.0
        } else {
            obs_list
                .iter()
                .map(|o| u64::from(o.metrics.tool_calls_count))
                .sum::<u64>() as f64
                / runs as f64
        };
        let vault_reads: usize = obs_list
            .iter()
            .map(|o| count_vault_reads(&o.tool_trace))
            .sum();
        let avg_vault_reads = if runs == 0 {
            0.0
        } else {
            vault_reads as f64 / runs as f64
        };
        let history_compactions: u32 = obs_list.iter().map(|o| o.metrics.history_compactions).sum();
        let history_compacted_chars: usize = obs_list
            .iter()
            .map(|o| o.metrics.history_compacted_chars)
            .sum();
        let avg_history_compactions = if runs == 0 {
            0.0
        } else {
            history_compactions as f64 / runs as f64
        };
        let avg_history_compacted_chars = if runs == 0 {
            0.0
        } else {
            history_compacted_chars as f64 / runs as f64
        };
        let task_total_tokens: u64 = obs_list
            .iter()
            .map(|o| u64::from(o.metrics.total_tokens()))
            .sum();
        let tokens_per_success = if passed_runs == 0 {
            0
        } else {
            task_total_tokens / passed_runs as u64
        };
        let last_tool_trace = obs_list
            .last()
            .map(|o| o.tool_trace.clone())
            .unwrap_or_default();
        let last_reason = obs_list
            .last()
            .map(|o| o.reason.clone())
            .unwrap_or_default();

        tasks.push(TaskAggregate {
            id: (*id).to_string(),
            category: (*category).to_string(),
            runs,
            passed_runs,
            pass_at_1,
            pass_all,
            median_total_tokens: percentile_u64(&mut tok_vals, 0.50),
            p90_total_tokens: percentile_u64(&mut tok_vals, 0.90),
            median_effective_prompt_tokens: percentile_f64(&mut eff_vals, 0.50),
            avg_cache_hit_rate,
            median_llm_ms: percentile_u64(&mut llm_vals, 0.50),
            p95_llm_ms: percentile_u64(&mut llm_vals, 0.95),
            median_duration_ms: percentile_u64(&mut duration_vals, 0.50),
            p95_duration_ms: percentile_u64(&mut duration_vals, 0.95),
            avg_tool_calls,
            avg_vault_reads,
            avg_history_compactions,
            avg_history_compacted_chars,
            tokens_per_success,
            last_tool_trace,
            last_reason,
        });
    }

    // Per-pass totals for suite-level median/P90
    let mut pass_total_tokens: Vec<u64> = Vec::with_capacity(passes.len());
    let mut pass_eff_prompt: Vec<f64> = Vec::with_capacity(passes.len());
    let mut pass_llm_ms: Vec<u64> = Vec::with_capacity(passes.len());
    let mut pass_rust_ms: Vec<u64> = Vec::with_capacity(passes.len());
    let mut task_durations: Vec<u64> = Vec::new();

    let mut agg_metrics = TurnMetrics::default();
    let mut total_passed_runs = 0usize;
    let mut total_runs = 0usize;
    let mut total_vault_reads = 0usize;

    for pass in passes {
        let mut pm = TurnMetrics::default();
        for obs in pass {
            pm = add_metrics(&pm, &obs.metrics);
            task_durations.push(obs.duration_ms);
            total_vault_reads += count_vault_reads(&obs.tool_trace);
            if obs.passed {
                total_passed_runs += 1;
            }
            total_runs += 1;
        }
        pass_total_tokens.push(u64::from(pm.total_tokens()));
        pass_eff_prompt.push(pm.effective_prompt_tokens(CACHE_DISCOUNT));
        pass_llm_ms.push(pm.llm_ms);
        pass_rust_ms.push(pm.tool_rust_ms);
        agg_metrics = add_metrics(&agg_metrics, &pm);
    }

    let total_tasks = tasks.len();
    let pass_at_1 = if total_runs == 0 {
        0.0
    } else {
        total_passed_runs as f64 / total_runs as f64
    };
    let pass_pow_k = if total_tasks == 0 {
        0.0
    } else {
        tasks.iter().filter(|t| t.pass_all).count() as f64 / total_tasks as f64
    };

    let total_tokens = u64::from(agg_metrics.total_tokens());
    let summary = SuiteStats {
        total_tasks,
        total_passed_runs,
        total_runs,
        pass_at_1,
        pass_pow_k,
        median_total_tokens: percentile_u64(&mut pass_total_tokens, 0.50),
        p90_total_tokens: percentile_u64(&mut pass_total_tokens, 0.90),
        median_effective_prompt_tokens: percentile_f64(&mut pass_eff_prompt, 0.50),
        p90_effective_prompt_tokens: percentile_f64(&mut pass_eff_prompt, 0.90),
        avg_cache_hit_rate: agg_metrics.cache_hit_rate(),
        median_llm_ms: percentile_u64(&mut pass_llm_ms, 0.50),
        p95_llm_ms: percentile_u64(&mut pass_llm_ms, 0.95),
        median_tool_rust_ms: percentile_u64(&mut pass_rust_ms, 0.50),
        median_task_duration_ms: percentile_u64(&mut task_durations, 0.50),
        p95_task_duration_ms: percentile_u64(&mut task_durations, 0.95),
        total_tool_calls: agg_metrics.tool_calls_count as usize,
        total_vault_reads,
        total_history_compactions: agg_metrics.history_compactions,
        total_history_compacted_chars: agg_metrics.history_compacted_chars,
        total_tokens,
        tokens_per_success: if total_passed_runs == 0 {
            0
        } else {
            total_tokens / total_passed_runs as u64
        },
        prompt_tokens: u64::from(agg_metrics.prompt_tokens),
        cached_tokens: u64::from(agg_metrics.cached_tokens),
        completion_tokens: u64::from(agg_metrics.completion_tokens),
        estimated_tokens_saved: agg_metrics.estimated_tokens_saved(),
    };

    EvalReport {
        schema_version: REPORT_SCHEMA_VERSION,
        timestamp_unix,
        git_sha: detect_git_sha(),
        driver: meta.driver.to_string(),
        model: meta.model.to_string(),
        suite: meta.suite.to_string(),
        mode: meta.mode.to_string(),
        runs: meta.runs,
        temperature: meta.temperature,
        context_token_budget: meta.context_token_budget,
        max_steps: meta.max_steps,
        summary,
        tasks,
    }
}

pub fn save_json(report: &EvalReport, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create parent directory: {e}"))?;
        }
    }
    let json = serde_json::to_string_pretty(report)
        .map_err(|e| format!("Failed to serialize report: {e}"))?;
    fs::write(path, json).map_err(|e| format!("Failed to write JSON report: {e}"))
}

pub fn load_json(path: &Path) -> Result<EvalReport, String> {
    let raw =
        fs::read_to_string(path).map_err(|e| format!("Failed to read baseline report: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("Invalid baseline JSON report: {e}"))
}

/// Compares a candidate report against a saved baseline report.
pub fn compare_reports(baseline: &EvalReport, current: &EvalReport) -> BaselineDiff {
    let pass_at_1_delta_pts = (current.summary.pass_at_1 - baseline.summary.pass_at_1) * 100.0;
    let pass_pow_k_delta_pts = (current.summary.pass_pow_k - baseline.summary.pass_pow_k) * 100.0;
    let median_tokens_delta_pct = pct_delta(
        current.summary.median_total_tokens as f64,
        baseline.summary.median_total_tokens as f64,
    );
    let median_eff_prompt_delta_pct = pct_delta(
        current.summary.median_effective_prompt_tokens,
        baseline.summary.median_effective_prompt_tokens,
    );
    let cache_hit_delta_pts =
        (current.summary.avg_cache_hit_rate - baseline.summary.avg_cache_hit_rate) * 100.0;
    let median_llm_ms_delta_pct = pct_delta(
        current.summary.median_llm_ms as f64,
        baseline.summary.median_llm_ms as f64,
    );

    let base_map: HashMap<&str, &TaskAggregate> =
        baseline.tasks.iter().map(|t| (t.id.as_str(), t)).collect();

    let mut improved_tasks = Vec::new();
    let mut regressed_tasks = Vec::new();

    for cur in &current.tasks {
        if let Some(base) = base_map.get(cur.id.as_str()) {
            let diff = cur.pass_at_1 - base.pass_at_1;
            if diff > 1e-6 {
                improved_tasks.push(format!(
                    "{} ({:.0}% -> {:.0}%)",
                    cur.id,
                    base.pass_at_1 * 100.0,
                    cur.pass_at_1 * 100.0
                ));
            } else if diff < -1e-6 {
                regressed_tasks.push(format!(
                    "{} ({:.0}% -> {:.0}%)",
                    cur.id,
                    base.pass_at_1 * 100.0,
                    cur.pass_at_1 * 100.0
                ));
            }
        }
    }

    let verdict = if pass_at_1_delta_pts < -0.5
        || !regressed_tasks.is_empty()
        || (pass_at_1_delta_pts.abs() <= 0.5 && median_eff_prompt_delta_pct > 5.0)
    {
        Verdict::Regressed
    } else if pass_at_1_delta_pts > 0.5
        || (pass_at_1_delta_pts.abs() <= 0.5 && median_eff_prompt_delta_pct < -3.0)
    {
        Verdict::Improved
    } else {
        Verdict::Neutral
    };

    BaselineDiff {
        pass_at_1_delta_pts,
        pass_pow_k_delta_pts,
        median_tokens_delta_pct,
        median_eff_prompt_delta_pct,
        cache_hit_delta_pts,
        median_llm_ms_delta_pct,
        improved_tasks,
        regressed_tasks,
        verdict,
    }
}

pub fn print_baseline_diff(baseline: &EvalReport, current: &EvalReport, diff: &BaselineDiff) {
    let base_sha = baseline.git_sha.as_deref().unwrap_or("unknown");
    let cur_sha = current.git_sha.as_deref().unwrap_or("unknown");

    println!("\n================ DIFF vs BASELINE ({base_sha} -> {cur_sha}) ================");
    if baseline.model != current.model {
        println!(
            "  [WARN] Model mismatch: baseline='{}' vs current='{}'",
            baseline.model, current.model
        );
    }
    if baseline.suite != current.suite {
        println!(
            "  [WARN] Suite mismatch: baseline='{}' vs current='{}'",
            baseline.suite, current.suite
        );
    }
    println!(
        "  {:<28} | {:>12} | {:>12} | {:>10}",
        "Metric", "Baseline", "Current", "Delta"
    );
    println!("  ----------------------------------------------------------------------");
    println!(
        "  {:<28} | {:>11.1}% | {:>11.1}% | {:>+9.1}pt",
        "pass@1",
        baseline.summary.pass_at_1 * 100.0,
        current.summary.pass_at_1 * 100.0,
        diff.pass_at_1_delta_pts
    );
    println!(
        "  {:<28} | {:>11.1}% | {:>11.1}% | {:>+9.1}pt",
        "pass^k (all passes)",
        baseline.summary.pass_pow_k * 100.0,
        current.summary.pass_pow_k * 100.0,
        diff.pass_pow_k_delta_pts
    );
    println!(
        "  {:<28} | {:>12} | {:>12} | {:>+9.1}%",
        "Median total tokens",
        baseline.summary.median_total_tokens,
        current.summary.median_total_tokens,
        diff.median_tokens_delta_pct
    );
    println!(
        "  {:<28} | {:>12.0} | {:>12.0} | {:>+9.1}%",
        "Median eff. prompt (0.1x)",
        baseline.summary.median_effective_prompt_tokens,
        current.summary.median_effective_prompt_tokens,
        diff.median_eff_prompt_delta_pct
    );
    println!(
        "  {:<28} | {:>11.1}% | {:>11.1}% | {:>+9.1}pt",
        "Avg KV cache hit rate",
        baseline.summary.avg_cache_hit_rate * 100.0,
        current.summary.avg_cache_hit_rate * 100.0,
        diff.cache_hit_delta_pts
    );
    println!(
        "  {:<28} | {:>9} ms | {:>9} ms | {:>+9.1}%",
        "Median LLM latency",
        baseline.summary.median_llm_ms,
        current.summary.median_llm_ms,
        diff.median_llm_ms_delta_pct
    );
    if !diff.improved_tasks.is_empty() {
        println!("  Improved tasks  : {}", diff.improved_tasks.join(", "));
    }
    if !diff.regressed_tasks.is_empty() {
        println!("  Regressed tasks : {}", diff.regressed_tasks.join(", "));
    }
    println!("  Verdict         : [{}]", diff.verdict.label());
    println!("========================================================================");
}

/// Counts `read_vault` calls in a recorded tool trace. The raw baseline has no
/// vault and never records one, so this reads 0 on that arm.
fn count_vault_reads(trace: &[String]) -> usize {
    trace.iter().filter(|t| t.starts_with("read_vault")).count()
}

pub fn add_metrics(a: &TurnMetrics, b: &TurnMetrics) -> TurnMetrics {
    TurnMetrics {
        prompt_tokens: a.prompt_tokens + b.prompt_tokens,
        completion_tokens: a.completion_tokens + b.completion_tokens,
        cached_tokens: a.cached_tokens + b.cached_tokens,
        tool_calls_count: a.tool_calls_count + b.tool_calls_count,
        raw_tool_chars: a.raw_tool_chars + b.raw_tool_chars,
        sent_tool_chars: a.sent_tool_chars + b.sent_tool_chars,
        tool_rust_ms: a.tool_rust_ms + b.tool_rust_ms,
        llm_ms: a.llm_ms + b.llm_ms,
        history_compactions: a.history_compactions + b.history_compactions,
        history_compacted_chars: a.history_compacted_chars + b.history_compacted_chars,
        context_token_budget: a.context_token_budget.max(b.context_token_budget),
        peak_working_context_tokens: a
            .peak_working_context_tokens
            .max(b.peak_working_context_tokens),
        observation_hits: a.observation_hits + b.observation_hits,
        observation_misses: a.observation_misses + b.observation_misses,
    }
}

pub fn pct_delta(new_val: f64, base_val: f64) -> f64 {
    if base_val <= 0.0 {
        0.0
    } else {
        ((new_val - base_val) / base_val) * 100.0
    }
}

pub fn percentile_u64(values: &mut [u64], p: f64) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let idx = ((values.len() - 1) as f64 * p).round() as usize;
    values[idx.min(values.len() - 1)]
}

pub fn percentile_f64(values: &mut [f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let idx = ((values.len() - 1) as f64 * p).round() as usize;
    values[idx.min(values.len() - 1)]
}

fn detect_git_sha() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.is_empty() {
        None
    } else {
        Some(sha)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(
        id: &'static str,
        passed: bool,
        prompt: u32,
        cached: u32,
        llm_ms: u64,
    ) -> TaskObservation {
        TaskObservation {
            id,
            category: "code",
            passed,
            reason: if passed { "ok".into() } else { "fail".into() },
            tool_trace: vec!["read_file".into()],
            duration_ms: llm_ms + 10,
            metrics: TurnMetrics {
                prompt_tokens: prompt,
                completion_tokens: 100,
                cached_tokens: cached,
                tool_calls_count: 2,
                raw_tool_chars: 1000,
                sent_tool_chars: 400,
                tool_rust_ms: 5,
                llm_ms,
                history_compactions: 0,
                history_compacted_chars: 0,
                context_token_budget: 0,
                peak_working_context_tokens: 0,
                observation_hits: 0,
                observation_misses: 0,
            },
        }
    }

    #[test]
    fn computes_pass_at_1_pass_pow_k_and_percentiles() {
        // 2 tasks across 3 runs:
        // T1 passes 3/3 (pass_all = true)
        // T2 passes 2/3 (pass_all = false)
        let passes = vec![
            vec![
                obs("T1", true, 1000, 500, 400),
                obs("T2", true, 2000, 1000, 600),
            ],
            vec![
                obs("T1", true, 1200, 600, 450),
                obs("T2", false, 3000, 1000, 900),
            ],
            vec![
                obs("T1", true, 1100, 550, 420),
                obs("T2", true, 2100, 1000, 620),
            ],
        ];

        let report = build_report(
            ReportMetadata {
                driver: "api",
                model: "test-model",
                suite: "realistic",
                mode: "tacet",
                runs: 3,
                temperature: Some(0.0),
                context_token_budget: 16_384,
                max_steps: 10,
            },
            &passes,
        );

        assert_eq!(report.summary.total_tasks, 2);
        assert_eq!(report.summary.total_passed_runs, 5);
        assert_eq!(report.summary.total_runs, 6);
        assert!((report.summary.pass_at_1 - (5.0 / 6.0)).abs() < 1e-6);
        assert!((report.summary.pass_pow_k - 0.5).abs() < 1e-6);

        // Pass totals: pass1=3200, pass2=4400, pass3=3400 -> sorted: 3200, 3400, 4400 -> median=3400
        assert_eq!(report.summary.median_total_tokens, 3400);
        assert_eq!(report.summary.p90_total_tokens, 4400);
    }

    #[test]
    fn computes_cost_per_success_p95_latency_and_vault_reads() {
        let mut pass_obs = obs("T1", true, 1000, 500, 100);
        pass_obs.tool_trace = vec![
            "read_vault({\"vault_id\":1})".into(),
            "read_vault({\"vault_id\":1,\"start_line\":100})".into(),
        ];
        let fail_obs = obs("T1", false, 3000, 0, 900);

        let report = build_report(
            ReportMetadata {
                driver: "api",
                model: "test-model",
                suite: "realistic",
                mode: "tacet",
                runs: 2,
                temperature: Some(0.0),
                context_token_budget: 16_384,
                max_steps: 10,
            },
            &[vec![pass_obs], vec![fail_obs]],
        );

        // (1000 + 100) + (3000 + 100) = 4200 tokens for one passed run.
        assert_eq!(report.summary.tokens_per_success, 4200);
        assert_eq!(report.summary.p95_llm_ms, 900);
        assert_eq!(report.summary.total_vault_reads, 2);

        let task = &report.tasks[0];
        assert_eq!(task.tokens_per_success, 4200);
        assert!((task.avg_vault_reads - 1.0).abs() < 1e-9);
        assert_eq!(task.p95_llm_ms, 900);
    }

    #[test]
    fn baseline_diff_detects_improvement_and_regression() {
        let base_passes = vec![vec![
            obs("T1", true, 2000, 500, 500),
            obs("T2", true, 2000, 500, 500),
        ]];
        let better_tokens_passes = vec![vec![
            obs("T1", true, 1200, 600, 400),
            obs("T2", true, 1200, 600, 400),
        ]];
        let regressed_task_passes = vec![vec![
            obs("T1", true, 1000, 600, 300),
            obs("T2", false, 1000, 600, 300),
        ]];

        let meta = ReportMetadata {
            driver: "api",
            model: "test-model",
            suite: "realistic",
            mode: "tacet",
            runs: 1,
            temperature: Some(0.0),
            context_token_budget: 16_384,
            max_steps: 10,
        };

        let base = build_report(meta.clone(), &base_passes);
        let better = build_report(meta.clone(), &better_tokens_passes);
        let regressed = build_report(meta, &regressed_task_passes);

        let diff_imp = compare_reports(&base, &better);
        assert_eq!(diff_imp.verdict, Verdict::Improved);
        assert!(diff_imp.median_eff_prompt_delta_pct < -30.0);

        let diff_reg = compare_reports(&base, &regressed);
        assert_eq!(diff_reg.verdict, Verdict::Regressed);
        assert_eq!(diff_reg.regressed_tasks.len(), 1);
    }

    #[test]
    fn computes_history_compaction_metrics_per_task_and_suite() {
        let mut compacted = obs("T1", true, 1000, 500, 100);
        compacted.metrics.history_compactions = 2;
        compacted.metrics.history_compacted_chars = 8_000;
        let noop = obs("T1", true, 1000, 500, 100);

        let report = build_report(
            ReportMetadata {
                driver: "api",
                model: "test-model",
                suite: "realistic",
                mode: "tacet",
                runs: 2,
                temperature: Some(0.0),
                context_token_budget: 16_384,
                max_steps: 10,
            },
            &[vec![compacted], vec![noop]],
        );

        let task = &report.tasks[0];
        assert!((task.avg_history_compactions - 1.0).abs() < 1e-9);
        assert!((task.avg_history_compacted_chars - 4_000.0).abs() < 1e-9);
        assert_eq!(report.summary.total_history_compactions, 2);
        assert_eq!(report.summary.total_history_compacted_chars, 8_000);
    }

    #[test]
    fn json_report_round_trip() {
        let passes = vec![vec![obs("T1", true, 1500, 750, 350)]];
        let report = build_report(
            ReportMetadata {
                driver: "api",
                model: "test-model",
                suite: "quick",
                mode: "tacet",
                runs: 1,
                temperature: Some(0.0),
                context_token_budget: 16_384,
                max_steps: 8,
            },
            &passes,
        );

        let path = std::env::temp_dir().join(format!(
            "tacet_eval_report_test_{}.json",
            std::process::id()
        ));
        save_json(&report, &path).expect("save_json should succeed");
        let loaded = load_json(&path).expect("load_json should succeed");
        let _ = fs::remove_file(&path);

        assert_eq!(loaded.schema_version, REPORT_SCHEMA_VERSION);
        assert_eq!(loaded.model, "test-model");
        assert_eq!(loaded.tasks.len(), 1);
        assert_eq!(loaded.summary.median_total_tokens, 1600);
    }
}
