//! Effective startup configuration summary shared by the CLI and daemon.
//!
//! Only non-secret settings are ever formatted here: the model name and the
//! effective engine limits, each marked as coming from its default or from the
//! environment variable that actually overrides it. Secret variables such as
//! `TACET_API_KEY` are never read or printed by this module.

use crate::engine::EngineConfig;

pub const DEFAULT_MODEL: &str = "deepseek-v4.1-flash";
pub const ENV_MODEL: &str = "TACET_MODEL";
pub const ENV_CONTEXT_TOKEN_BUDGET: &str = "TACET_CONTEXT_TOKEN_BUDGET";
pub const ENV_HISTORY_MAX_CHARS: &str = "TACET_HISTORY_MAX_CHARS";
pub const ENV_HISTORY_KEEP_RECENT_TURNS: &str = "TACET_HISTORY_KEEP_RECENT_TURNS";
pub const ENV_MAX_STEPS: &str = "TACET_MAX_STEPS";
pub const ENV_MAX_TOOL_CALLS: &str = "TACET_MAX_TOOL_CALLS";
pub const ENV_MAX_TURN_SECS: &str = "TACET_MAX_TURN_SECS";
pub const ENV_MAX_NETWORK_CALLS: &str = "TACET_MAX_NETWORK_CALLS";
pub const ENV_MAX_RETRIES: &str = "TACET_MAX_RETRIES";

/// Recognized non-secret override variable names displayed in the summary.
pub const DISPLAYED_OVERRIDES: &[&str] = &[
    ENV_MODEL,
    ENV_CONTEXT_TOKEN_BUDGET,
    ENV_HISTORY_MAX_CHARS,
    ENV_HISTORY_KEEP_RECENT_TURNS,
    ENV_MAX_STEPS,
    ENV_MAX_TOOL_CALLS,
    ENV_MAX_TURN_SECS,
    ENV_MAX_NETWORK_CALLS,
    ENV_MAX_RETRIES,
];

/// Effective model and engine configuration plus the environment variables that
/// actually changed a displayed value from its default.
#[derive(Debug, Clone)]
pub struct EffectiveSettings {
    pub model: String,
    pub config: EngineConfig,
    env_overrides: Vec<&'static str>,
}

impl EffectiveSettings {
    /// Resolves the effective settings from an environment lookup. `lookup`
    /// receives only the non-secret variable names listed in
    /// [`DISPLAYED_OVERRIDES`], so secret environment entries can never reach
    /// the formatted output.
    pub fn resolve<F>(mut lookup: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        let defaults = EngineConfig::default();
        let mut env_overrides = Vec::new();

        let model = match lookup(ENV_MODEL) {
            Some(value) => {
                if value != DEFAULT_MODEL {
                    env_overrides.push(ENV_MODEL);
                }
                value
            }
            None => DEFAULT_MODEL.to_string(),
        };

        let context_token_budget = match lookup(ENV_CONTEXT_TOKEN_BUDGET)
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&value| value > 0)
        {
            Some(value) => {
                if value != defaults.context_token_budget {
                    env_overrides.push(ENV_CONTEXT_TOKEN_BUDGET);
                }
                value
            }
            None => defaults.context_token_budget,
        };
        let history_max_chars = match lookup(ENV_HISTORY_MAX_CHARS)
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&value| value > 0)
        {
            Some(value) => {
                if value != defaults.history_max_chars {
                    env_overrides.push(ENV_HISTORY_MAX_CHARS);
                }
                value
            }
            None => defaults.history_max_chars,
        };
        let history_keep_recent_turns = match lookup(ENV_HISTORY_KEEP_RECENT_TURNS)
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&value| value > 0)
        {
            Some(value) => {
                if value != defaults.history_keep_recent_turns {
                    env_overrides.push(ENV_HISTORY_KEEP_RECENT_TURNS);
                }
                value
            }
            None => defaults.history_keep_recent_turns,
        };
        let max_steps = match lookup(ENV_MAX_STEPS)
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&value| value > 0)
        {
            Some(value) => {
                if value != defaults.max_steps {
                    env_overrides.push(ENV_MAX_STEPS);
                }
                value
            }
            None => defaults.max_steps,
        };
        let max_tool_calls =
            match lookup(ENV_MAX_TOOL_CALLS).and_then(|value| value.parse::<usize>().ok()) {
                Some(value) => {
                    env_overrides.push(ENV_MAX_TOOL_CALLS);
                    Some(value)
                }
                None => None,
            };
        let max_turn_secs =
            match lookup(ENV_MAX_TURN_SECS).and_then(|value| value.trim().parse::<u64>().ok()) {
                Some(0) => {
                    if defaults.max_turn_secs.is_some() {
                        env_overrides.push(ENV_MAX_TURN_SECS);
                    }
                    None
                }
                Some(value) => {
                    if Some(value) != defaults.max_turn_secs {
                        env_overrides.push(ENV_MAX_TURN_SECS);
                    }
                    Some(value)
                }
                None => defaults.max_turn_secs,
            };
        let max_network_calls = match lookup(ENV_MAX_NETWORK_CALLS)
            .and_then(|value| value.trim().parse::<usize>().ok())
        {
            Some(0) => {
                if defaults.max_network_calls.is_some() {
                    env_overrides.push(ENV_MAX_NETWORK_CALLS);
                }
                None
            }
            Some(value) => {
                if Some(value) != defaults.max_network_calls {
                    env_overrides.push(ENV_MAX_NETWORK_CALLS);
                }
                Some(value)
            }
            None => defaults.max_network_calls,
        };
        let max_retries =
            match lookup(ENV_MAX_RETRIES).and_then(|value| value.trim().parse::<usize>().ok()) {
                Some(value) => {
                    if value != defaults.max_retries {
                        env_overrides.push(ENV_MAX_RETRIES);
                    }
                    value
                }
                None => defaults.max_retries,
            };

        let config = EngineConfig {
            max_steps,
            max_tool_calls,
            max_turn_secs,
            max_network_calls,
            max_retries,
            context_token_budget,
            history_max_chars,
            history_keep_recent_turns,
            ..defaults
        };
        Self {
            model,
            config,
            env_overrides,
        }
    }

    /// Environment-file keys that are recognized displayed overrides and
    /// actually changed their effective value from the default.
    pub fn loaded_env_overrides(&self, loaded_keys: &[String]) -> Vec<&'static str> {
        DISPLAYED_OVERRIDES
            .iter()
            .copied()
            .filter(|var| {
                self.env_overrides.contains(var) && loaded_keys.iter().any(|key| key == var)
            })
            .collect()
    }

    fn render_entry(&self, name: &str, value: String, var: &str) -> String {
        if self.env_overrides.contains(&var) {
            format!("{name}={value} ({var})")
        } else {
            format!("{name}={value} (default)")
        }
    }

    /// Compact one-line summary of the effective model and limits.
    pub fn render_summary(&self) -> String {
        let max_tool_calls = self
            .config
            .max_tool_calls
            .map(|value| value.to_string())
            .unwrap_or_else(|| "unset".to_string());
        let max_turn_secs = self
            .config
            .max_turn_secs
            .map(|value| value.to_string())
            .unwrap_or_else(|| "disabled".to_string());
        let max_network_calls = self
            .config
            .max_network_calls
            .map(|value| value.to_string())
            .unwrap_or_else(|| "disabled".to_string());
        format!(
            "Configuration Tacet : {}, {}, {}, {}, {}, {}, {}, {}, {}",
            self.render_entry("model", self.model.clone(), ENV_MODEL),
            self.render_entry(
                "context_token_budget",
                self.config.context_token_budget.to_string(),
                ENV_CONTEXT_TOKEN_BUDGET,
            ),
            self.render_entry(
                "history_max_chars",
                self.config.history_max_chars.to_string(),
                ENV_HISTORY_MAX_CHARS,
            ),
            self.render_entry(
                "history_keep_recent_turns",
                self.config.history_keep_recent_turns.to_string(),
                ENV_HISTORY_KEEP_RECENT_TURNS,
            ),
            self.render_entry(
                "max_steps",
                self.config.max_steps.to_string(),
                ENV_MAX_STEPS,
            ),
            self.render_entry("max_tool_calls", max_tool_calls, ENV_MAX_TOOL_CALLS),
            self.render_entry("max_turn_secs", max_turn_secs, ENV_MAX_TURN_SECS),
            self.render_entry(
                "max_network_calls",
                max_network_calls,
                ENV_MAX_NETWORK_CALLS,
            ),
            self.render_entry(
                "max_retries",
                self.config.max_retries.to_string(),
                ENV_MAX_RETRIES,
            ),
        )
    }

    /// Summary with a trailing names-only note when an env file supplied
    /// recognized overrides that differ from defaults.
    pub fn render_summary_with_env_file(&self, loaded_keys: &[String]) -> String {
        let mut summary = self.render_summary();
        let file_overrides = self.loaded_env_overrides(loaded_keys);
        if !file_overrides.is_empty() {
            summary.push_str(&format!(" | .env overrides: {}", file_overrides.join(", ")));
        }
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl FnMut(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        }
    }

    #[test]
    fn defaults_are_marked_default_and_unset_tool_calls_is_explicit() {
        let settings = EffectiveSettings::resolve(lookup(&[]));
        let summary = settings.render_summary();
        assert!(summary.starts_with("Configuration Tacet : "));
        assert!(summary.contains("model=deepseek-v4.1-flash (default)"));
        assert!(summary.contains("context_token_budget=8192 (default)"));
        assert!(summary.contains("history_max_chars=40000 (default)"));
        assert!(summary.contains("history_keep_recent_turns=2 (default)"));
        assert!(summary.contains("max_steps=25 (default)"));
        assert!(summary.contains("max_tool_calls=unset (default)"));
        assert!(summary.contains("max_turn_secs=300 (default)"));
        assert!(summary.contains("max_network_calls=10 (default)"));
        assert!(summary.contains("max_retries=1 (default)"));
        assert_eq!(settings.config.max_tool_calls, None);
        assert_eq!(settings.config.max_turn_secs, Some(300));
        assert_eq!(settings.config.max_network_calls, Some(10));
        assert_eq!(settings.config.max_retries, 1);
    }

    #[test]
    fn each_env_override_is_marked_with_its_variable_name() {
        let settings = EffectiveSettings::resolve(lookup(&[
            (ENV_MODEL, "other-model"),
            (ENV_CONTEXT_TOKEN_BUDGET, "4096"),
            (ENV_HISTORY_MAX_CHARS, "20000"),
            (ENV_HISTORY_KEEP_RECENT_TURNS, "4"),
            (ENV_MAX_STEPS, "12"),
            (ENV_MAX_TOOL_CALLS, "7"),
            (ENV_MAX_TURN_SECS, "45"),
            (ENV_MAX_NETWORK_CALLS, "3"),
            (ENV_MAX_RETRIES, "2"),
        ]));
        let summary = settings.render_summary();
        assert!(summary.contains("model=other-model (TACET_MODEL)"));
        assert!(summary.contains("context_token_budget=4096 (TACET_CONTEXT_TOKEN_BUDGET)"));
        assert!(summary.contains("history_max_chars=20000 (TACET_HISTORY_MAX_CHARS)"));
        assert!(summary.contains("history_keep_recent_turns=4 (TACET_HISTORY_KEEP_RECENT_TURNS)"));
        assert!(summary.contains("max_steps=12 (TACET_MAX_STEPS)"));
        assert!(summary.contains("max_tool_calls=7 (TACET_MAX_TOOL_CALLS)"));
        assert!(summary.contains("max_turn_secs=45 (TACET_MAX_TURN_SECS)"));
        assert!(summary.contains("max_network_calls=3 (TACET_MAX_NETWORK_CALLS)"));
        assert!(summary.contains("max_retries=2 (TACET_MAX_RETRIES)"));
        assert!(!summary.contains("unset"));
        assert_eq!(settings.config.max_tool_calls, Some(7));
        assert_eq!(settings.config.max_turn_secs, Some(45));
        assert_eq!(settings.config.max_network_calls, Some(3));
        assert_eq!(settings.config.max_retries, 2);
    }

    #[test]
    fn invalid_or_zero_overrides_fall_back_to_defaults_as_default() {
        let settings = EffectiveSettings::resolve(lookup(&[
            (ENV_CONTEXT_TOKEN_BUDGET, "0"),
            (ENV_HISTORY_MAX_CHARS, "not-a-number"),
            (ENV_MAX_STEPS, "0"),
            (ENV_MAX_TOOL_CALLS, "invalid"),
            (ENV_MAX_TURN_SECS, "invalid"),
            (ENV_MAX_NETWORK_CALLS, "not-a-number"),
            (ENV_MAX_RETRIES, "invalid"),
        ]));
        let summary = settings.render_summary();
        assert!(summary.contains("context_token_budget=8192 (default)"));
        assert!(summary.contains("history_max_chars=40000 (default)"));
        assert!(summary.contains("max_steps=25 (default)"));
        assert!(summary.contains("max_tool_calls=unset (default)"));
        assert!(summary.contains("max_turn_secs=300 (default)"));
        assert!(summary.contains("max_network_calls=10 (default)"));
        assert!(summary.contains("max_retries=1 (default)"));
    }

    #[test]
    fn zero_disables_turn_and_network_caps_and_allows_zero_retries() {
        let settings = EffectiveSettings::resolve(lookup(&[
            (ENV_MAX_TURN_SECS, "0"),
            (ENV_MAX_NETWORK_CALLS, "0"),
            (ENV_MAX_RETRIES, "0"),
        ]));
        let summary = settings.render_summary();
        assert!(summary.contains("max_turn_secs=disabled (TACET_MAX_TURN_SECS)"));
        assert!(summary.contains("max_network_calls=disabled (TACET_MAX_NETWORK_CALLS)"));
        assert!(summary.contains("max_retries=0 (TACET_MAX_RETRIES)"));
        assert_eq!(settings.config.max_turn_secs, None);
        assert_eq!(settings.config.max_network_calls, None);
        assert_eq!(settings.config.max_retries, 0);
    }

    #[test]
    fn formatted_summary_never_contains_secret_values_and_reports_env_file_names_only() {
        let secret = "synthetic-secret-value-never-printed-123456";
        let settings = EffectiveSettings::resolve(|name| match name {
            ENV_CONTEXT_TOKEN_BUDGET => Some("4096".to_string()),
            "TACET_API_KEY" => Some(secret.to_string()),
            _ => None,
        });
        let loaded = vec![
            "TACET_API_KEY".to_string(),
            ENV_CONTEXT_TOKEN_BUDGET.to_string(),
        ];
        let summary = settings.render_summary_with_env_file(&loaded);
        assert!(summary.contains("context_token_budget=4096 (TACET_CONTEXT_TOKEN_BUDGET)"));
        assert!(summary.contains(".env overrides: TACET_CONTEXT_TOKEN_BUDGET"));
        assert!(!summary.contains(secret));
        assert!(!summary.contains("TACET_API_KEY"));
    }
}
