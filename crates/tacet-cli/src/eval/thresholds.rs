//! Versioned green thresholds for `tacet eval`.
//!
//! Thresholds live outside the model loop in `config/eval-thresholds.json`.
//! The benchmark measures deterministic task outcomes plus tokens/quota and
//! wall-clock duration; this module only compares those measurements against
//! the numeric profile selected by driver + model + suite + mode.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::eval::report::EvalReport;

/// Embedded copy of the versioned repository configuration.
pub const DEFAULT_THRESHOLDS_JSON: &str = include_str!("../../../../config/eval-thresholds.json");
pub const THRESHOLDS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThresholdsConfig {
    pub schema_version: u32,
    pub description: String,
    pub profiles: Vec<ThresholdProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThresholdProfile {
    pub driver: String,
    pub model: String,
    pub suite: String,
    pub mode: String,
    /// Minimum suite pass@1 in `0.0..=1.0`.
    pub min_pass_rate: f64,
    /// Default cap on each task's median consumed tokens (prompt + completion).
    pub max_tokens_per_task: u64,
    /// Default cap on each task's median wall-clock duration in milliseconds.
    pub max_duration_ms_per_task: u64,
    #[serde(default)]
    pub tasks: BTreeMap<String, TaskThreshold>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskThreshold {
    #[serde(default)]
    pub min_pass_rate: Option<f64>,
    #[serde(default)]
    pub max_tokens_per_task: Option<u64>,
    #[serde(default)]
    pub max_duration_ms_per_task: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThresholdStatus {
    Pass,
    Fail,
    NoProfile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThresholdCheck {
    pub metric: String,
    pub observed: String,
    pub limit: String,
    pub passed: bool,
}

#[derive(Debug, Clone)]
pub struct ThresholdEvaluation {
    pub profile: Option<String>,
    pub checks: Vec<ThresholdCheck>,
    pub status: ThresholdStatus,
}

impl ThresholdEvaluation {
    pub fn failed(&self) -> bool {
        self.status == ThresholdStatus::Fail
    }

    pub fn print(&self, report: &EvalReport) {
        let label = self.profile.as_deref().unwrap_or("no matching profile");
        println!(
            "\n================ THRESHOLDS [{label} | suite={} | mode={}] ================",
            report.suite, report.mode
        );
        if self.status == ThresholdStatus::NoProfile {
            println!(
                "  [SKIP] no threshold profile for driver={} model={} suite={} mode={}",
                report.driver, report.model, report.suite, report.mode
            );
            println!(
                "================================================================================"
            );
            return;
        }
        for check in &self.checks {
            let badge = if check.passed { "PASS" } else { "FAIL" };
            println!(
                "  [{badge}] {:<34} observed {:<24} threshold {}",
                check.metric, check.observed, check.limit
            );
        }
        let verdict = if self.status == ThresholdStatus::Pass {
            "PASS"
        } else {
            "FAIL"
        };
        let failed = self.checks.iter().filter(|check| !check.passed).count();
        if failed == 0 {
            println!(
                "  Verdict: [{verdict}] ({} check(s) met)",
                self.checks.len()
            );
        } else {
            println!(
                "  Verdict: [{verdict}] ({failed}/{} check(s) missed)",
                self.checks.len()
            );
        }
        println!(
            "================================================================================"
        );
    }
}

pub fn load_default_thresholds() -> Result<ThresholdsConfig, String> {
    parse_thresholds(DEFAULT_THRESHOLDS_JSON)
}

pub fn load_thresholds(path: &Path) -> Result<ThresholdsConfig, String> {
    let raw = fs::read_to_string(path)
        .map_err(|err| format!("failed to read thresholds '{}': {err}", path.display()))?;
    parse_thresholds(&raw).map_err(|err| format!("invalid thresholds '{}': {err}", path.display()))
}

pub fn parse_thresholds(raw: &str) -> Result<ThresholdsConfig, String> {
    let config: ThresholdsConfig =
        serde_json::from_str(raw).map_err(|err| format!("invalid thresholds JSON: {err}"))?;
    validate_thresholds(&config)?;
    Ok(config)
}

fn validate_rate(name: &str, rate: f64) -> Result<(), String> {
    if !rate.is_finite() || !(0.0..=1.0).contains(&rate) {
        return Err(format!("{name} must be between 0.0 and 1.0, got {rate}"));
    }
    Ok(())
}

fn validate_thresholds(config: &ThresholdsConfig) -> Result<(), String> {
    if config.schema_version != THRESHOLDS_SCHEMA_VERSION {
        return Err(format!(
            "unsupported thresholds schema_version {} (expected {THRESHOLDS_SCHEMA_VERSION})",
            config.schema_version
        ));
    }
    if config.profiles.is_empty() {
        return Err("thresholds config has no profiles".to_string());
    }
    let mut seen = std::collections::BTreeSet::new();
    for profile in &config.profiles {
        for (label, value) in [
            ("driver", &profile.driver),
            ("model", &profile.model),
            ("suite", &profile.suite),
            ("mode", &profile.mode),
        ] {
            if value.trim().is_empty() {
                return Err(format!("threshold profile has an empty {label}"));
            }
        }
        let key = format!(
            "{}/{}/{}/{}",
            profile.driver, profile.model, profile.suite, profile.mode
        );
        if !seen.insert(key.clone()) {
            return Err(format!("duplicate threshold profile {key}"));
        }
        validate_rate(&format!("{key} min_pass_rate"), profile.min_pass_rate)?;
        if profile.max_tokens_per_task == 0 {
            return Err(format!("{key} max_tokens_per_task must be > 0"));
        }
        if profile.max_duration_ms_per_task == 0 {
            return Err(format!("{key} max_duration_ms_per_task must be > 0"));
        }
        for (task_id, task) in &profile.tasks {
            if let Some(rate) = task.min_pass_rate {
                validate_rate(&format!("{key} {task_id} min_pass_rate"), rate)?;
            }
            if task.max_tokens_per_task == Some(0) {
                return Err(format!("{key} {task_id} max_tokens_per_task must be > 0"));
            }
            if task.max_duration_ms_per_task == Some(0) {
                return Err(format!(
                    "{key} {task_id} max_duration_ms_per_task must be > 0"
                ));
            }
        }
    }
    Ok(())
}

pub fn select_profile<'a>(
    config: &'a ThresholdsConfig,
    driver: &str,
    model: &str,
    suite: &str,
    mode: &str,
) -> Option<&'a ThresholdProfile> {
    config.profiles.iter().find(|profile| {
        profile.driver == driver
            && profile.model == model
            && profile.suite == suite
            && profile.mode == mode
    })
}

/// Compares a measured report against the profile matching its driver, model,
/// suite and mode. The result is purely mechanical: no model grades its own work.
pub fn evaluate_thresholds(config: &ThresholdsConfig, report: &EvalReport) -> ThresholdEvaluation {
    let Some(profile) = select_profile(
        config,
        &report.driver,
        &report.model,
        &report.suite,
        &report.mode,
    ) else {
        return ThresholdEvaluation {
            profile: None,
            checks: Vec::new(),
            status: ThresholdStatus::NoProfile,
        };
    };

    let mut checks = Vec::new();
    let pass_ok = report.summary.pass_at_1 + 1e-9 >= profile.min_pass_rate;
    checks.push(ThresholdCheck {
        metric: "suite pass@1".to_string(),
        observed: format!(
            "{:.1}% ({}/{})",
            report.summary.pass_at_1 * 100.0,
            report.summary.total_passed_runs,
            report.summary.total_runs
        ),
        limit: format!(">= {:.1}%", profile.min_pass_rate * 100.0),
        passed: pass_ok,
    });

    for task in &report.tasks {
        let overrides = profile.tasks.get(&task.id);
        if let Some(min_rate) = overrides.and_then(|entry| entry.min_pass_rate) {
            checks.push(ThresholdCheck {
                metric: format!("{} pass@1", task.id),
                observed: format!("{:.1}%", task.pass_at_1 * 100.0),
                limit: format!(">= {:.1}%", min_rate * 100.0),
                passed: task.pass_at_1 + 1e-9 >= min_rate,
            });
        }
        let max_tokens = overrides
            .and_then(|entry| entry.max_tokens_per_task)
            .unwrap_or(profile.max_tokens_per_task);
        checks.push(ThresholdCheck {
            metric: format!("{} tokens/task", task.id),
            observed: format!("{} tok", task.median_total_tokens),
            limit: format!("<= {max_tokens} tok"),
            passed: task.median_total_tokens <= max_tokens,
        });
        let max_duration = overrides
            .and_then(|entry| entry.max_duration_ms_per_task)
            .unwrap_or(profile.max_duration_ms_per_task);
        checks.push(ThresholdCheck {
            metric: format!("{} duration/task", task.id),
            observed: format!("{} ms", task.median_duration_ms),
            limit: format!("<= {max_duration} ms"),
            passed: task.median_duration_ms <= max_duration,
        });
    }

    let status = if checks.iter().all(|check| check.passed) {
        ThresholdStatus::Pass
    } else {
        ThresholdStatus::Fail
    };
    ThresholdEvaluation {
        profile: Some(format!("{}/{}", profile.driver, profile.model)),
        checks,
        status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::report::{build_report, ReportMetadata, TaskObservation};
    use tacet_core::metrics::TurnMetrics;

    fn observation(
        id: &'static str,
        passed: bool,
        prompt_tokens: u32,
        duration_ms: u64,
    ) -> TaskObservation {
        TaskObservation {
            id,
            category: "context",
            passed,
            reason: if passed { "ok".into() } else { "fail".into() },
            tool_trace: vec!["read_file".into()],
            duration_ms,
            metrics: TurnMetrics {
                prompt_tokens,
                completion_tokens: 0,
                ..TurnMetrics::default()
            },
        }
    }

    fn report(driver: &str, model: &str, passes: Vec<Vec<TaskObservation>>) -> EvalReport {
        build_report(
            ReportMetadata {
                driver,
                model,
                suite: "context",
                mode: "tacet",
                runs: passes.len(),
                temperature: Some(0.0),
                context_token_budget: 8192,
                max_steps: 25,
            },
            &passes,
        )
    }

    #[test]
    fn embedded_config_is_valid_and_has_per_driver_model_profiles() {
        let config = load_default_thresholds().expect("embedded thresholds must parse");
        assert_eq!(config.schema_version, THRESHOLDS_SCHEMA_VERSION);
        assert!(config.profiles.len() >= 2);
        let keys: std::collections::BTreeSet<(String, String)> = config
            .profiles
            .iter()
            .map(|profile| (profile.driver.clone(), profile.model.clone()))
            .collect();
        assert!(keys.contains(&("api".into(), "deepseek-v4.1-flash".into())));
        assert!(keys.contains(&("opencode".into(), "deepseek-v4".into())));
        assert!(keys.contains(&("agy".into(), "gemini-2.5-pro".into())));
        assert!(keys.contains(&("claude".into(), "claude-sonnet".into())));
        let api = select_profile(&config, "api", "deepseek-v4.1-flash", "context", "tacet")
            .expect("default api profile must exist");
        let opencode = select_profile(&config, "opencode", "deepseek-v4", "context", "tacet")
            .expect("opencode profile must exist");
        assert_ne!(api.driver, opencode.driver);
        assert_ne!(
            api.max_duration_ms_per_task, opencode.max_duration_ms_per_task,
            "profiles must carry their own per driver/model values"
        );
    }

    #[test]
    fn passes_below_threshold_and_fails_above_tokens_duration_or_pass_rate() {
        let config = parse_thresholds(
            r#"{
              "schema_version": 1,
              "description": "test",
              "profiles": [{
                "driver": "api",
                "model": "test-model",
                "suite": "context",
                "mode": "tacet",
                "min_pass_rate": 1.0,
                "max_tokens_per_task": 1000,
                "max_duration_ms_per_task": 500,
                "tasks": {
                  "X01": {"max_tokens_per_task": 800, "max_duration_ms_per_task": 400}
                }
              }]
            }"#,
        )
        .unwrap();

        let under = report(
            "api",
            "test-model",
            vec![vec![observation("X01", true, 500, 300)]],
        );
        let eval = evaluate_thresholds(&config, &under);
        assert_eq!(eval.status, ThresholdStatus::Pass);
        assert!(eval.checks.iter().all(|check| check.passed));
        assert_eq!(eval.profile.as_deref(), Some("api/test-model"));

        let over_tokens = report(
            "api",
            "test-model",
            vec![vec![observation("X01", true, 900, 300)]],
        );
        let eval = evaluate_thresholds(&config, &over_tokens);
        assert_eq!(eval.status, ThresholdStatus::Fail);
        assert!(eval
            .checks
            .iter()
            .any(|check| !check.passed && check.metric.contains("tokens/task")));

        let over_duration = report(
            "api",
            "test-model",
            vec![vec![observation("X01", true, 500, 450)]],
        );
        let eval = evaluate_thresholds(&config, &over_duration);
        assert_eq!(eval.status, ThresholdStatus::Fail);
        assert!(eval
            .checks
            .iter()
            .any(|check| !check.passed && check.metric.contains("duration/task")));

        let low_pass_rate = report(
            "api",
            "test-model",
            vec![vec![observation("X01", false, 500, 300)]],
        );
        let eval = evaluate_thresholds(&config, &low_pass_rate);
        assert_eq!(eval.status, ThresholdStatus::Fail);
        assert!(eval
            .checks
            .iter()
            .any(|check| !check.passed && check.metric == "suite pass@1"));
    }

    #[test]
    fn selects_profile_by_driver_and_model_and_skips_unknown_pairs() {
        let config = load_default_thresholds().unwrap();
        let api = report(
            "api",
            "deepseek-v4.1-flash",
            vec![vec![observation("X01_large_input_vault", true, 100, 100)]],
        );
        assert_eq!(
            evaluate_thresholds(&config, &api).profile.as_deref(),
            Some("api/deepseek-v4.1-flash")
        );

        let opencode = report(
            "opencode",
            "deepseek-v4",
            vec![vec![observation("X01_large_input_vault", true, 100, 100)]],
        );
        assert_eq!(
            evaluate_thresholds(&config, &opencode).profile.as_deref(),
            Some("opencode/deepseek-v4")
        );

        let unknown = report(
            "codex",
            "unknown-model",
            vec![vec![observation("X01_large_input_vault", true, 100, 100)]],
        );
        let eval = evaluate_thresholds(&config, &unknown);
        assert_eq!(eval.status, ThresholdStatus::NoProfile);
        assert!(eval.profile.is_none());
    }

    #[test]
    fn rejects_invalid_schema_version_and_bad_rates() {
        let wrong_version =
            parse_thresholds(r#"{"schema_version": 2, "description": "x", "profiles": []}"#);
        assert!(wrong_version.unwrap_err().contains("schema_version"));

        let bad_rate = parse_thresholds(
            r#"{
              "schema_version": 1,
              "description": "x",
              "profiles": [{
                "driver": "api", "model": "m", "suite": "context", "mode": "tacet",
                "min_pass_rate": 1.5, "max_tokens_per_task": 10, "max_duration_ms_per_task": 10
              }]
            }"#,
        );
        assert!(bad_rate.unwrap_err().contains("min_pass_rate"));
    }
}
