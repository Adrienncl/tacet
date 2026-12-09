//! Boucle centrale du moteur Tacet (`TacetEngine`).
//! Garantit les 4 Règles d'Or :
//! - `TurnScratchpad` purgé dès la réponse finale.
//! - Toute sortie d'outil passe par `enforce_output_budget` + `OutputVault`.
//! - Mesure exacte des tokens et des millisecondes dans `TurnMetrics`.
//! - Émission d'`EngineEvent` indépendants de toute interface.

use std::time::Instant;

use serde_json::Value;

use crate::events::EngineEvent;
use crate::llm::{LlmProvider, LlmTurnOutput};
use crate::memory::{ArchivedTurn, OutputVault, SessionHistory, TurnScratchpad, VaultId};
use crate::metrics::TurnMetrics;
use crate::tool::{enforce_output_budget, Tool, ToolSpec};

const READ_VAULT_SPEC: ToolSpec = ToolSpec {
    name: "read_vault",
    short_description: "Lit une tranche d'une sortie tronquée dans le vault (ex: vault#1).",
    parameters_json_schema: r#"{"type":"object","properties":{"vault_id":{"type":"integer","description":"Numéro du vault (ex: 1 pour vault#1)"},"offset_chars":{"type":"integer","description":"Position de départ en caractères"},"max_chars":{"type":"integer","description":"Nombre max de caractères à lire"}},"required":["vault_id"]}"#,
};

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub max_steps: usize,
    pub tool_max_chars: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_steps: 8,
            tool_max_chars: 3000,
        }
    }
}

pub struct TacetEngine<P: LlmProvider> {
    provider: P,
    history: SessionHistory,
    vault: OutputVault,
    tools: Vec<Box<dyn Tool>>,
    config: EngineConfig,
    archived_turns: Vec<ArchivedTurn>,
}

impl<P: LlmProvider> TacetEngine<P> {
    pub fn new(
        provider: P,
        system_prompt: impl Into<String>,
        tools: Vec<Box<dyn Tool>>,
        config: EngineConfig,
    ) -> Self {
        Self {
            provider,
            history: SessionHistory::with_system_prompt(system_prompt),
            vault: OutputVault::new(),
            tools,
            config,
            archived_turns: Vec::new(),
        }
    }

    pub fn history(&self) -> &SessionHistory {
        &self.history
    }

    pub fn archived_turns(&self) -> &[ArchivedTurn] {
        &self.archived_turns
    }

    pub fn vault_entries_count(&self) -> usize {
        self.vault.total_entries()
    }

    /// Exécute une tâche complète et retourne la réponse finale + son ticket `TurnMetrics`.
    pub async fn run_turn<F>(
        &mut self,
        user_input: &str,
        mut on_event: F,
    ) -> Result<(String, TurnMetrics), String>
    where
        F: FnMut(EngineEvent),
    {
        on_event(EngineEvent::TurnStarted {
            user_input: user_input.to_string(),
        });

        let mut scratchpad = TurnScratchpad::new();
        let mut metrics = TurnMetrics::default();
        let mut last_step_tool_count = 0usize;

        for step in 0..self.config.max_steps {
            // Opti #3 : compresse les anciens résultats d'outils déjà lus aux étapes précédentes
            if step >= 2 {
                scratchpad.fold_older_results(last_step_tool_count.max(1), 160);
            }

            // Opti #1 (Lazy Tools) : n'injecte `read_vault` que si le Vault contient au moins 1 entrée
            let specs = self.active_tool_specs();

            let llm_start = Instant::now();
            let response = self
                .provider
                .complete(&self.history, user_input, &scratchpad, &specs)
                .await?;
            metrics.llm_ms += llm_start.elapsed().as_millis() as u64;
            metrics.prompt_tokens += response.usage.prompt_tokens;
            metrics.completion_tokens += response.usage.completion_tokens;

            match response.output {
                LlmTurnOutput::FinalAnswer(answer) => {
                    let entries_cleared = scratchpad.entries().len();
                    let archived = scratchpad.purge_into_archive();
                    if entries_cleared > 0 {
                        self.archived_turns.push(archived);
                        on_event(EngineEvent::ScratchpadPurged { entries_cleared });
                    }

                    // Règle d'Or #1 : seuls les messages propres entrent dans SessionHistory.
                    self.history.push_user(user_input);
                    self.history.push_assistant(&answer);

                    on_event(EngineEvent::TurnCompleted {
                        final_answer: answer.clone(),
                        metrics: metrics.clone(),
                    });
                    return Ok((answer, metrics));
                }
                LlmTurnOutput::ToolCalls(calls) => {
                    last_step_tool_count = calls.len();
                    // Enregistre d'abord toutes les demandes d'outils de cette étape
                    for call in &calls {
                        scratchpad.record_request(&call.id, &call.name, &call.arguments_json);
                    }

                    // Exécute chaque outil en Rust et applique le plafond de tokens
                    for call in calls {
                        on_event(EngineEvent::ToolStarted {
                            tool_name: call.name.clone(),
                            arguments_json: call.arguments_json.clone(),
                        });

                        let tool_start = Instant::now();
                        let raw_output = self.execute_tool(&call.name, &call.arguments_json).await;
                        let duration_ms = tool_start.elapsed().as_millis() as u64;
                        metrics.tool_rust_ms += duration_ms;
                        metrics.tool_calls_count += 1;

                        let bounded = enforce_output_budget(
                            &call.name,
                            raw_output,
                            self.config.tool_max_chars,
                            &mut self.vault,
                        );

                        metrics.raw_tool_chars += bounded.raw_chars;
                        metrics.sent_tool_chars += bounded.sent_chars;

                        scratchpad.record_result(
                            call.id,
                            call.name.clone(),
                            bounded.preview_for_llm,
                            bounded.vault_id,
                        );

                        on_event(EngineEvent::ToolCompleted {
                            tool_name: call.name,
                            duration_ms,
                            raw_chars: bounded.raw_chars,
                            sent_chars: bounded.sent_chars,
                            vault_id: bounded.vault_id,
                        });
                    }
                }
            }
        }

        Err(format!(
            "Limite de {} étapes d'outils atteinte sans réponse finale.",
            self.config.max_steps
        ))
    }

    fn active_tool_specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self.tools.iter().map(|t| t.spec()).collect();
        if self.vault.total_entries() > 0 {
            specs.push(READ_VAULT_SPEC);
        }
        specs
    }

    async fn execute_tool(&self, name: &str, arguments_json: &str) -> String {
        if name == READ_VAULT_SPEC.name {
            return self.execute_read_vault(arguments_json);
        }

        match self.tools.iter().find(|t| t.spec().name == name) {
            Some(tool) => match tool.execute_raw(arguments_json).await {
                Ok(out) => out,
                Err(err) => format!("ERREUR OUTIL {name}: {err}"),
            },
            None => format!("ERREUR: outil inconnu '{name}'"),
        }
    }

    fn execute_read_vault(&self, arguments_json: &str) -> String {
        let parsed: Value = match serde_json::from_str(arguments_json) {
            Ok(v) => v,
            Err(e) => return format!("ERREUR JSON read_vault: {e}"),
        };

        let Some(id_num) = parsed.get("vault_id").and_then(|v| v.as_u64()) else {
            return "ERREUR read_vault: paramètre 'vault_id' (entier) requis.".to_string();
        };
        let offset = parsed
            .get("offset_chars")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let max_chars = parsed
            .get("max_chars")
            .and_then(|v| v.as_u64())
            .unwrap_or(self.config.tool_max_chars as u64) as usize;

        match self.vault.read_slice(VaultId(id_num), offset, max_chars) {
            Some(slice) => slice,
            None => format!("ERREUR read_vault: vault#{id_num} introuvable."),
        }
    }
}
