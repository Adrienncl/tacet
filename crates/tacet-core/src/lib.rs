//! `tacet-core` — core of the Tacet autonomous agent harness.

pub mod engine;
pub mod events;
pub mod llm;
pub mod memory;
pub mod metrics;
pub mod openai;
pub mod tool;

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    use crate::engine::{
        EngineConfig, TacetEngine, DEFAULT_TOOL_MAX_CHARS, FORCED_SYNTHESIS_RETRY_INSTRUCTION,
    };
    use crate::llm::{
        contains_tool_call_markup, LlmProvider, LlmResponse, LlmTurnOutput, TokenUsage, ToolCall,
    };
    use crate::memory::{
        ConversationMessage, ConversationRole, HistoryError, OutputVault, ScratchpadEntry,
        SessionHistory, TurnScratchpad,
    };
    use crate::metrics::TurnMetrics;
    use crate::tool::{enforce_output_budget, Tool, ToolSpec};

    #[test]
    fn scratchpad_is_purged_and_never_pollutes_session_history() {
        let mut history = SessionHistory::with_system_prompt("Tu es Tacet.");
        history.push_user("Combien de fichiers y a-t-il dans le dossier ?");

        let mut scratchpad = TurnScratchpad::new();
        scratchpad.record_request("call_1", "list_files", r#"{"path":"."}"#);
        scratchpad.record_result("call_1", "list_files", "3 fichiers trouvés", None);
        assert_eq!(scratchpad.entries().len(), 2);

        let archived = scratchpad.purge_into_archive();
        history.push_assistant("Il y a 3 fichiers dans le dossier.");

        assert_eq!(archived.entries.len(), 2);
        assert_eq!(history.messages().len(), 3);
        assert!(history.messages().iter().all(|m| matches!(
            m.role,
            ConversationRole::System | ConversationRole::User | ConversationRole::Assistant
        )));
    }

    #[test]
    fn large_tool_output_is_capped_and_stored_in_vault() {
        let mut vault = OutputVault::new();
        let huge_output = "A".repeat(10_000);

        let bounded = enforce_output_budget("read_file", huge_output, 400, &mut vault);

        assert_eq!(bounded.raw_chars, 10_000);
        assert!(bounded.sent_chars < 550);
        assert!(bounded.vault_id.is_some());
        assert_eq!(vault.total_entries(), 1);

        let id = bounded.vault_id.unwrap();
        let slice = vault.read_slice(id, 0, 10).unwrap();
        assert_eq!(slice, "AAAAAAAAAA");
    }

    #[test]
    fn metrics_accurately_estimate_saved_tokens() {
        let metrics = TurnMetrics {
            prompt_tokens: 180,
            completion_tokens: 45,
            cached_tokens: 60,
            tool_calls_count: 1,
            raw_tool_chars: 10_000,
            sent_tool_chars: 480,
            tool_rust_ms: 3,
            llm_ms: 620,
            history_compactions: 1,
            history_compacted_chars: 8_000,
        };

        assert_eq!(metrics.total_tokens(), 225);
        assert_eq!(metrics.uncached_prompt_tokens(), 120);
        assert!((metrics.cache_hit_rate() - (60.0 / 180.0)).abs() < 1e-6);
        assert!((metrics.effective_prompt_tokens(0.1) - 126.0).abs() < 1e-6);
        assert_eq!(metrics.saved_tool_chars(), 9_520);
        assert_eq!(metrics.estimated_tokens_saved(), 2_380);
        assert_eq!(metrics.estimated_history_tokens_saved(), 2_000);

        let empty = TurnMetrics::default();
        assert_eq!(empty.cache_hit_rate(), 0.0);
        assert_eq!(empty.uncached_prompt_tokens(), 0);
        assert_eq!(empty.effective_prompt_tokens(0.1), 0.0);
        assert_eq!(empty.estimated_history_tokens_saved(), 0);
    }

    struct HugeLogTool;
    impl Tool for HugeLogTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "huge_log",
                short_description: "Retourne un gros log de test",
                parameters_json_schema: r#"{"type":"object","properties":{}}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            _arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            Box::pin(async { Ok("LOG_LINE ".repeat(1_000)) })
        }
    }

    struct FixedReadFileTool {
        output: String,
    }

    impl Tool for FixedReadFileTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "read_file",
                short_description: "Retourne un contenu fixe de test",
                parameters_json_schema: r#"{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            _arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            let output = self.output.clone();
            Box::pin(async move { Ok(output) })
        }
    }

    struct OneReadFileThenAnswerProvider {
        step: Mutex<usize>,
    }

    impl LlmProvider for OneReadFileThenAnswerProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let step = {
                let mut guard = self.step.lock().unwrap();
                let current = *guard;
                *guard += 1;
                current
            };
            Box::pin(async move {
                if step == 0 {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: "call_read_1".to_string(),
                            name: "read_file".to_string(),
                            arguments_json: r#"{"path":"fixture"}"#.to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("ok".to_string()),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    fn archived_read_file_result(
        engine: &TacetEngine<OneReadFileThenAnswerProvider>,
    ) -> (String, Option<crate::memory::VaultId>) {
        engine
            .archived_turns()
            .iter()
            .flat_map(|turn| turn.entries.iter())
            .find_map(|entry| match entry {
                ScratchpadEntry::BoundedToolResult {
                    preview_for_llm,
                    vault_id,
                    ..
                } => Some((preview_for_llm.clone(), *vault_id)),
                _ => None,
            })
            .expect("a read_file result must be archived")
    }

    #[tokio::test]
    async fn default_preview_budget_returns_small_read_file_in_full() {
        assert_eq!(EngineConfig::default().tool_max_chars, 4096);
        assert_eq!(DEFAULT_TOOL_MAX_CHARS, 4096);

        let raw = format!("DÉBUT\n{}\nFIN", "é".repeat(3_092));
        assert_eq!(raw.chars().count(), 3_102);
        assert!(
            raw.len() > raw.chars().count(),
            "test must include multibyte chars"
        );

        let mut engine = TacetEngine::new(
            OneReadFileThenAnswerProvider {
                step: Mutex::new(0),
            },
            "Tu es Tacet.",
            vec![Box::new(FixedReadFileTool {
                output: raw.clone(),
            })],
            EngineConfig::default(),
        );

        let (_, metrics) = engine.run_turn("Lis le fichier", |_| {}).await.unwrap();
        let (preview, vault_id) = archived_read_file_result(&engine);
        assert_eq!(vault_id, None, "a 3,102-char file must not be vaulted");
        assert!(preview.starts_with(&raw), "the full file must be returned");
        assert!(!preview.contains("[truncated"));
        assert_eq!(metrics.raw_tool_chars, 3_102);
        assert_eq!(engine.vault_entries_count(), 0);
    }

    #[tokio::test]
    async fn default_preview_budget_vaults_outputs_above_the_limit() {
        let raw = "x".repeat(DEFAULT_TOOL_MAX_CHARS + 404);
        assert_eq!(raw.chars().count(), 4_500);

        let mut engine = TacetEngine::new(
            OneReadFileThenAnswerProvider {
                step: Mutex::new(0),
            },
            "Tu es Tacet.",
            vec![Box::new(FixedReadFileTool {
                output: raw.clone(),
            })],
            EngineConfig::default(),
        );

        let (_, metrics) = engine.run_turn("Lis le fichier", |_| {}).await.unwrap();
        let (preview, vault_id) = archived_read_file_result(&engine);
        assert_eq!(vault_id, Some(crate::memory::VaultId(1)));
        assert!(preview.contains("[truncated "));
        assert!(preview.contains("middle chars"));
        assert!(!preview.contains(&raw));
        assert_eq!(metrics.raw_tool_chars, 4_500);
        assert!(metrics.sent_tool_chars < 4_500);
        assert_eq!(engine.vault_entries_count(), 1);
    }

    struct MockProvider {
        step: Mutex<usize>,
    }

    impl LlmProvider for MockProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let current_step = {
                let mut guard = self.step.lock().unwrap();
                let val = *guard;
                *guard += 1;
                val
            };

            let scratchpad_len = scratchpad.entries().len();

            Box::pin(async move {
                if current_step == 0 {
                    assert_eq!(scratchpad_len, 0);
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: "call_mock_1".to_string(),
                            name: "huge_log".to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage {
                            prompt_tokens: 120,
                            completion_tokens: 20,
                            cached_tokens: 40,
                        },
                    })
                } else {
                    assert_eq!(scratchpad_len, 2);
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("Analyse terminée.".to_string()),
                        usage: TokenUsage {
                            prompt_tokens: 210,
                            completion_tokens: 15,
                            cached_tokens: 100,
                        },
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn engine_loop_caps_tool_output_and_purges_scratchpad() {
        let provider = MockProvider {
            step: Mutex::new(0),
        };
        let mut engine = TacetEngine::new(
            provider,
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 4,
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        let mut purged = false;
        let (answer, metrics) = engine
            .run_turn("Analyse le log", |ev| {
                if let crate::events::EngineEvent::ScratchpadPurged { entries_cleared } = ev {
                    assert_eq!(entries_cleared, 2);
                    purged = true;
                }
            })
            .await
            .unwrap();

        assert_eq!(answer, "Analyse terminée.");
        assert!(purged);
        assert_eq!(metrics.tool_calls_count, 1);
        assert_eq!(metrics.total_tokens(), 365);
        assert_eq!(metrics.cached_tokens, 140);
        assert_eq!(metrics.raw_tool_chars, 9_000);
        assert!(metrics.estimated_tokens_saved() > 2_000);
        assert_eq!(engine.vault_entries_count(), 1);
        assert_eq!(engine.archived_turns().len(), 1);
        // The permanent history keeps only System + User + Assistant (0 tool trace)
        assert_eq!(engine.history().messages().len(), 3);
    }

    #[test]
    fn scratchpad_folding_compresses_old_results_and_keeps_latest_intact() {
        let mut scratchpad = TurnScratchpad::new();
        scratchpad.record_request("c1", "read_file", r#"{"path":"a.txt"}"#);
        scratchpad.record_result(
            "c1",
            "read_file",
            "X".repeat(1_000),
            Some(crate::memory::VaultId(1)),
        );
        scratchpad.record_request("c2", "read_file", r#"{"path":"b.txt"}"#);
        scratchpad.record_result(
            "c2",
            "read_file",
            "Y".repeat(1_000),
            Some(crate::memory::VaultId(2)),
        );

        let folded = scratchpad.fold_older_results(1, 160, &mut OutputVault::new());
        assert_eq!(folded, 1);

        // Result #1 is compressed to 1 line, result #2 stays intact
        if let crate::memory::ScratchpadEntry::BoundedToolResult {
            preview_for_llm, ..
        } = &scratchpad.entries()[1]
        {
            assert!(preview_for_llm.starts_with("[déjà lu:"));
            assert!(preview_for_llm.len() < 200);
        } else {
            panic!("attendu BoundedToolResult à l'index 1");
        }
        if let crate::memory::ScratchpadEntry::BoundedToolResult {
            preview_for_llm, ..
        } = &scratchpad.entries()[3]
        {
            assert_eq!(preview_for_llm.len(), 1_000);
        } else {
            panic!("attendu BoundedToolResult à l'index 3");
        }
    }

    /// Provider that never stops on its own: it asks for a tool at every step and only answers
    /// when the harness withdraws the tools.
    struct NeverStopsProvider {
        calls: Mutex<usize>,
        per_step: usize,
    }

    impl LlmProvider for NeverStopsProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let (call_ids, forced) = {
                let mut guard = self.calls.lock().unwrap();
                *guard += 1;
                let base = *guard * 10;
                let ids = (0..self.per_step)
                    .map(|i| format!("call_{}", base + i))
                    .collect::<Vec<_>>();
                (ids, tools.is_empty())
            };
            Box::pin(async move {
                if forced {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("Synthèse forcée.".to_string()),
                        usage: TokenUsage {
                            prompt_tokens: 300,
                            completion_tokens: 10,
                            cached_tokens: 250,
                        },
                    })
                } else {
                    let calls = call_ids
                        .into_iter()
                        .map(|id| ToolCall {
                            id,
                            name: "huge_log".to_string(),
                            arguments_json: "{}".to_string(),
                        })
                        .collect();
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(calls),
                        usage: TokenUsage {
                            prompt_tokens: 100,
                            completion_tokens: 5,
                            cached_tokens: 0,
                        },
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn exhausted_step_budget_forces_a_final_answer_instead_of_an_error() {
        let provider = NeverStopsProvider {
            calls: Mutex::new(0),
            per_step: 1,
        };
        let mut engine = TacetEngine::new(
            provider,
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 2,
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        let mut budget_event = None;
        let (answer, metrics) = engine
            .run_turn("Analyse le log", |ev| {
                if let crate::events::EngineEvent::ToolBudgetExhausted { calls_used } = ev {
                    budget_event = Some(calls_used);
                }
            })
            .await
            .expect("budget épuisé : réponse attendue, pas une erreur");

        assert_eq!(answer, "Synthèse forcée.");
        assert_eq!(budget_event, Some(2));
        assert_eq!(metrics.tool_calls_count, 2, "aucun outil au-delà du budget");
        assert_eq!(metrics.total_tokens(), 520, "2 étapes + la synthèse forcée");
        // The forced synthesis leaves no tool trace in the permanent history.
        assert_eq!(engine.history().messages().len(), 3);
        assert_eq!(engine.vault_entries_count(), 2);
    }

    #[tokio::test]
    async fn tool_call_budget_bounds_parallel_calls_within_a_step() {
        // Two calls per step: bounding steps (max_steps=10) would not bound calls.
        let provider = NeverStopsProvider {
            calls: Mutex::new(0),
            per_step: 2,
        };
        let mut engine = TacetEngine::new(
            provider,
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 10,
                max_tool_calls: Some(3),
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        let (answer, metrics) = engine.run_turn("Analyse le log", |_| {}).await.unwrap();

        assert_eq!(answer, "Synthèse forcée.");
        assert_eq!(
            metrics.tool_calls_count, 3,
            "le plafond porte sur les appels, pas sur les steps"
        );
        assert_eq!(engine.history().messages().len(), 3);
    }

    /// Records the tool array seen at each call: its position in the payload makes it part of
    /// the cached prefix, so adding or reordering a tool mid-turn invalidates the cache.
    struct ToolArrayRecorder {
        seen: Arc<Mutex<Vec<Vec<String>>>>,
        calls: Mutex<usize>,
    }

    impl LlmProvider for ToolArrayRecorder {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            self.seen
                .lock()
                .unwrap()
                .push(tools.iter().map(|t| t.name.to_string()).collect());
            let forced = tools.is_empty();
            let call_id = {
                let mut guard = self.calls.lock().unwrap();
                *guard += 1;
                format!("call_{}", *guard)
            };
            Box::pin(async move {
                if forced {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("Synthèse forcée.".to_string()),
                        usage: TokenUsage {
                            prompt_tokens: 300,
                            completion_tokens: 10,
                            cached_tokens: 250,
                        },
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: call_id,
                            name: "huge_log".to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage {
                            prompt_tokens: 100,
                            completion_tokens: 5,
                            cached_tokens: 0,
                        },
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn tool_array_is_stable_across_steps_until_the_forced_synthesis() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = ToolArrayRecorder {
            seen: Arc::clone(&seen),
            calls: Mutex::new(0),
        };
        let mut engine = TacetEngine::new(
            provider,
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 10,
                max_tool_calls: Some(3),
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        engine.run_turn("Analyse le log", |_| {}).await.unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 4, "three tool steps then the forced synthesis");
        let first = &seen[0];
        assert!(
            first.iter().any(|name| name == "read_vault"),
            "read_vault must be offered from step 0, not injected mid-turn"
        );
        assert!(
            seen[..3].iter().all(|specs| specs == first),
            "the tool array is part of the cached prefix: it must not change between steps"
        );
        assert!(
            seen[3].is_empty(),
            "only the forced synthesis withdraws the tools, and it is the single intended \
             prefix break of a turn"
        );
    }

    struct SlowTool;
    impl Tool for SlowTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "slow_tool",
                short_description: "Sleeps 80ms and echoes input.",
                parameters_json_schema: r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            let args = arguments_json.to_string();
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                Ok(format!("done:{args}"))
            })
        }
    }

    struct ParallelMockProvider {
        step: Mutex<usize>,
    }

    impl LlmProvider for ParallelMockProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let current_step = {
                let mut guard = self.step.lock().unwrap();
                let val = *guard;
                *guard += 1;
                val
            };
            let entries: Vec<_> = scratchpad.entries().to_vec();

            Box::pin(async move {
                if current_step == 0 {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![
                            ToolCall {
                                id: "p1".into(),
                                name: "slow_tool".into(),
                                arguments_json: r#"{"id":"first"}"#.into(),
                            },
                            ToolCall {
                                id: "p2".into(),
                                name: "slow_tool".into(),
                                arguments_json: r#"{"id":"second"}"#.into(),
                            },
                            ToolCall {
                                id: "p3".into(),
                                name: "slow_tool".into(),
                                arguments_json: r#"{"id":"third"}"#.into(),
                            },
                        ]),
                        usage: TokenUsage::default(),
                    })
                } else {
                    // Verify deterministic result ordering: p1, p2, p3
                    assert_eq!(entries.len(), 6);
                    let result_ids: Vec<&str> = entries
                        .iter()
                        .filter_map(|e| match e {
                            crate::memory::ScratchpadEntry::BoundedToolResult {
                                call_id, ..
                            } => Some(call_id.as_str()),
                            _ => None,
                        })
                        .collect();
                    assert_eq!(result_ids, vec!["p1", "p2", "p3"]);
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("ok".into()),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn parallel_tool_calls_run_concurrently_and_preserve_order() {
        let mut engine = TacetEngine::new(
            ParallelMockProvider {
                step: Mutex::new(0),
            },
            "Tu es Tacet.",
            vec![Box::new(SlowTool)],
            EngineConfig::default(),
        );

        let start = std::time::Instant::now();
        let (answer, metrics) = engine.run_turn("run 3 tools", |_| {}).await.unwrap();
        let elapsed_ms = start.elapsed().as_millis();

        assert_eq!(answer, "ok");
        assert_eq!(metrics.tool_calls_count, 3);
        // 3 x 80ms sequentially would be >= 240ms; concurrently it finishes well under 200ms
        assert!(
            elapsed_ms < 200,
            "expected concurrent execution (<200ms), got {elapsed_ms}ms"
        );
    }

    #[test]
    fn head_and_tail_truncation_preserves_start_and_end_errors() {
        let mut vault = OutputVault::new();
        let mut raw = String::from("HEADER_START\n");
        for i in 1..=200 {
            raw.push_str(&format!("line {i} padding_data_here\n"));
        }
        raw.push_str("FATAL_END_ERROR: connection_pool_exhausted\n");

        let bounded = enforce_output_budget("run_shell", raw, 400, &mut vault);
        assert!(bounded.preview_for_llm.contains("HEADER_START"));
        assert!(bounded
            .preview_for_llm
            .contains("FATAL_END_ERROR: connection_pool_exhausted"));
        let id = bounded.vault_id.unwrap();

        let tail = vault.read_tail_lines(id, 2).unwrap();
        assert!(tail.contains("FATAL_END_ERROR: connection_pool_exhausted"));
        let mid = vault.read_lines(id, 10, 3).unwrap();
        assert!(mid.contains("[lines 10..12 / 202]"));
    }

    struct MultiLineLogTool;
    impl Tool for MultiLineLogTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "multi_line_log",
                short_description: "Retourne un log multi-lignes de test",
                parameters_json_schema: r#"{"type":"object","properties":{}}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            _arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            Box::pin(async {
                Ok((1..=500)
                    .map(|i| format!("LOG_LINE {i} {}", "x".repeat(40)))
                    .collect::<Vec<_>>()
                    .join("\n"))
            })
        }
    }

    /// Stores `tool_calls` outputs, then issues one `read_vault` call with `read_args`.
    struct VaultReadScenarioProvider {
        step: Mutex<usize>,
        tool_name: &'static str,
        tool_calls: usize,
        read_args: &'static str,
    }

    impl LlmProvider for VaultReadScenarioProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let step = {
                let mut guard = self.step.lock().unwrap();
                let current = *guard;
                *guard += 1;
                current
            };
            let call_id = format!("call_{step}");
            let tool_name = self.tool_name;
            let tool_calls = self.tool_calls;
            let read_args = self.read_args;
            Box::pin(async move {
                if step < tool_calls {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: call_id,
                            name: tool_name.to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                } else if step == tool_calls {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: call_id,
                            name: "read_vault".to_string(),
                            arguments_json: read_args.to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("Terminé.".to_string()),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    fn last_tool_result<P: LlmProvider>(engine: &TacetEngine<P>, tool_name: &str) -> String {
        tool_results_for(engine, tool_name)
            .pop()
            .unwrap_or_else(|| panic!("aucun résultat pour {tool_name}"))
    }

    fn tool_results_for<P: LlmProvider>(engine: &TacetEngine<P>, tool_name: &str) -> Vec<String> {
        engine
            .archived_turns()
            .iter()
            .flat_map(|turn| turn.entries.iter())
            .filter_map(|entry| match entry {
                ScratchpadEntry::BoundedToolResult {
                    tool_name: name,
                    preview_for_llm,
                    ..
                } if name == tool_name => Some(preview_for_llm.clone()),
                _ => None,
            })
            .collect()
    }

    /// Scripted provider: one `Vec<(tool_name, arguments_json)>` per turn. Each
    /// listed call is issued on its own step, then the turn ends with "Terminé.".
    struct ScriptedTurnProvider {
        scripts: Vec<Vec<(String, String)>>,
        turn: Mutex<usize>,
        step: Mutex<usize>,
    }

    impl ScriptedTurnProvider {
        fn new(scripts: Vec<Vec<(&str, String)>>) -> Self {
            Self {
                scripts: scripts
                    .into_iter()
                    .map(|calls| {
                        calls
                            .into_iter()
                            .map(|(name, args)| (name.to_string(), args))
                            .collect()
                    })
                    .collect(),
                turn: Mutex::new(0),
                step: Mutex::new(0),
            }
        }
    }

    impl LlmProvider for ScriptedTurnProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let (turn_idx, step_idx) = {
                let mut turn = self.turn.lock().unwrap();
                let mut step = self.step.lock().unwrap();
                if scratchpad.entries().is_empty() && *step > 0 {
                    *turn += 1;
                    *step = 0;
                }
                (*turn, *step)
            };
            let call = self
                .scripts
                .get(turn_idx)
                .and_then(|calls| calls.get(step_idx))
                .cloned();
            *self.step.lock().unwrap() += 1;
            Box::pin(async move {
                match call {
                    Some((name, arguments_json)) => Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: format!("call_{}", step_idx + 1),
                            name,
                            arguments_json,
                        }]),
                        usage: TokenUsage::default(),
                    }),
                    None => Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("Terminé.".to_string()),
                        usage: TokenUsage::default(),
                    }),
                }
            })
        }
    }

    /// Minimal `read_file` stand-in for engine dedup tests (tacet-core cannot depend
    /// on tacet-tools without creating a dependency cycle).
    struct TestReadFileTool;

    impl Tool for TestReadFileTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "read_file",
                short_description: "test read_file",
                parameters_json_schema: r#"{"type":"object"}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            Box::pin(async move {
                let args: serde_json::Value = serde_json::from_str(arguments_json)
                    .map_err(|e| format!("JSON invalide: {e}"))?;
                let path = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Paramètre 'path' manquant".to_string())?;
                std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))
            })
        }
    }

    struct OverwriteTestFileTool;

    impl Tool for OverwriteTestFileTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "overwrite_test_file",
                short_description: "test file overwrite",
                parameters_json_schema: r#"{"type":"object"}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            Box::pin(async move {
                let args: serde_json::Value = serde_json::from_str(arguments_json)
                    .map_err(|e| format!("JSON invalide: {e}"))?;
                let path = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Paramètre 'path' manquant".to_string())?;
                let content = args
                    .get("content")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Paramètre 'content' manquant".to_string())?;
                std::fs::write(path, content).map_err(|e| format!("write {path}: {e}"))?;
                Ok(format!("écrit {path}: {content}"))
            })
        }
    }

    struct FixedTextTool {
        payload: String,
    }

    impl Tool for FixedTextTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "fixed_text",
                short_description: "test fixed vault payload",
                parameters_json_schema: r#"{"type":"object","properties":{}}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            _arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            let payload = self.payload.clone();
            Box::pin(async move { Ok(payload) })
        }
    }

    fn token_payload() -> String {
        (0..100).map(|i| format!("{i:03};")).collect()
    }

    #[tokio::test]
    async fn read_file_repeats_are_suppressed_only_while_unchanged_and_within_one_turn() {
        let dir = std::env::temp_dir().join("tacet_test_perf_read_file_dedup");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("data.txt");
        std::fs::write(&file, format!("alpha\nbeta\ngamma\n{}\n", "x".repeat(280))).unwrap();
        let path = file.to_string_lossy().to_string();
        let alternate_path = dir.join(".").join("data.txt").to_string_lossy().to_string();

        let args_full = serde_json::json!({ "path": path }).to_string();
        let args_alt = serde_json::json!({ "path": alternate_path }).to_string();
        let args_tail = serde_json::json!({ "path": path, "tail_lines": 2 }).to_string();
        let args_slice =
            serde_json::json!({ "path": path, "start_line": 1, "max_lines": 2 }).to_string();
        let args_changed = serde_json::json!({ "path": path, "content": "changed!\n" }).to_string();

        let provider = ScriptedTurnProvider::new(vec![
            vec![
                ("read_file", args_full.clone()),
                ("read_file", args_alt),
                ("read_file", args_tail),
                ("read_file", args_slice),
            ],
            vec![
                ("read_file", args_full.clone()),
                ("overwrite_test_file", args_changed),
                ("read_file", args_full.clone()),
                ("read_file", args_full.clone()),
            ],
            vec![("read_file", args_full.clone())],
        ]);
        let mut engine = TacetEngine::new(
            provider,
            "Tu es Tacet.",
            vec![Box::new(TestReadFileTool), Box::new(OverwriteTestFileTool)],
            EngineConfig {
                max_steps: 8,
                tool_max_chars: 400,
                ..EngineConfig::default()
            },
        );

        let (_, turn1_metrics) = engine.run_turn("Lis data.txt", |_| {}).await.unwrap();
        let results = tool_results_for(&engine, "read_file");
        assert_eq!(results.len(), 4);
        assert!(results[0].contains("alpha"));
        assert!(
            results[1].contains("unchanged since call 1 (sha256 ")
                && results[1].contains("content already in context"),
            "expected unchanged notice, got: {}",
            results[1]
        );
        assert!(!results[1].contains("alpha"));
        assert!(
            results[2].contains("alpha"),
            "tail range must work normally"
        );
        assert!(
            !results[2].contains("unchanged since"),
            "a different range must not be deduplicated"
        );
        assert!(
            results[3].contains("alpha"),
            "line slice must work normally"
        );
        assert!(
            !results[3].contains("unchanged since"),
            "a different range must not be deduplicated"
        );
        for result in &results {
            assert!(result.chars().count() <= 400);
        }
        assert!(
            turn1_metrics.sent_tool_chars < turn1_metrics.raw_tool_chars,
            "suppressed repeats must show a real sent-vs-raw saving"
        );
        assert_eq!(engine.vault_entries_count(), 0);
        // Only clean user/assistant messages enter the permanent history.
        assert_eq!(engine.history().messages().len(), 3);

        // Turn 2 starts fresh, sees the overwrite, and deduplicates only after it.
        engine.run_turn("Relis data.txt", |_| {}).await.unwrap();
        let results = tool_results_for(&engine, "read_file");
        assert_eq!(results.len(), 7);
        assert!(results[4].contains("alpha"), "a new turn re-reads normally");
        assert!(results[5].contains("changed!"));
        assert!(
            !results[5].contains("unchanged since"),
            "modified content must be returned, not hidden: {}",
            results[5]
        );
        assert!(
            results[6].contains("unchanged since call 3 (sha256 ")
                && results[6].contains("content already in context"),
            "repeat after the change must point at the changed read: {}",
            results[6]
        );
        assert!(!results[6].contains("changed!"));

        // Turn 3 still starts fresh even though the file did not change between turns.
        engine.run_turn("Encore data.txt", |_| {}).await.unwrap();
        let results = tool_results_for(&engine, "read_file");
        assert_eq!(results.len(), 8);
        assert!(results[7].contains("changed!"));
        assert!(!results[7].contains("unchanged since"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_vault_tracks_line_coverage_and_serves_only_new_ranges() {
        let provider = ScriptedTurnProvider::new(vec![vec![
            ("multi_line_log", "{}".to_string()),
            (
                "read_vault",
                r#"{"vault_id":1,"start_line":1,"max_lines":10}"#.to_string(),
            ),
            (
                "read_vault",
                r#"{"vault_id":1,"start_line":5,"max_lines":11}"#.to_string(),
            ),
            (
                "read_vault",
                r#"{"vault_id":1,"start_line":1,"max_lines":10}"#.to_string(),
            ),
            ("read_vault", r#"{"vault_id":1,"tail_lines":5}"#.to_string()),
        ]]);
        let mut engine = TacetEngine::new(
            provider,
            "Tu es Tacet.",
            vec![Box::new(MultiLineLogTool)],
            EngineConfig {
                max_steps: 8,
                tool_max_chars: DEFAULT_TOOL_MAX_CHARS,
                ..EngineConfig::default()
            },
        );
        engine.run_turn("Lis le log", |_| {}).await.unwrap();

        let results = tool_results_for(&engine, "read_vault");
        assert_eq!(results.len(), 4);
        assert!(results[0].contains("1:LOG_LINE 1 "));
        assert!(results[0].contains("10:LOG_LINE 10 "));
        assert!(results[0].contains("request new"));
        assert!(results[0].contains("served lines 1-10"));
        assert!(!results[0].contains("all content served"));

        assert!(
            results[1].contains("overlap")
                && results[1].contains("already served lines 5-10")
                && results[1].contains("call served lines 11-15"),
            "expected overlap metadata, got: {}",
            results[1]
        );
        assert!(results[1].contains("[lines 11..15 / 500]"));
        assert!(results[1].contains("11:LOG_LINE 11 "));
        assert!(results[1].contains("15:LOG_LINE 15 "));
        assert!(!results[1].contains("5:LOG_LINE 5 "));
        assert!(!results[1].contains("1:LOG_LINE 1 "));

        assert!(results[2].contains("already served"));
        assert!(results[2].contains("do not read again"));
        assert!(!results[2].contains("1:LOG_LINE 1 "));

        assert!(results[3].contains("request new"));
        assert!(results[3].contains("496:LOG_LINE 496 "));
        assert!(results[3].contains("500:LOG_LINE 500 "));
        for result in &results {
            assert!(result.chars().count() <= DEFAULT_TOOL_MAX_CHARS);
        }
        assert_eq!(engine.vault_entries_count(), 1, "no nested vault entry");
        assert_eq!(engine.history().messages().len(), 3);
    }

    #[tokio::test]
    async fn read_vault_trims_char_overlap_exposes_served_ranges_and_all_served() {
        let provider = ScriptedTurnProvider::new(vec![vec![
            ("fixed_text", "{}".to_string()),
            (
                "read_vault",
                r#"{"vault_id":1,"offset_chars":0,"max_chars":120}"#.to_string(),
            ),
            (
                "read_vault",
                r#"{"vault_id":1,"offset_chars":80,"max_chars":64}"#.to_string(),
            ),
            (
                "read_vault",
                r#"{"vault_id":1,"offset_chars":0,"max_chars":120}"#.to_string(),
            ),
            (
                "read_vault",
                r#"{"vault_id":1,"offset_chars":144,"max_chars":120}"#.to_string(),
            ),
            (
                "read_vault",
                r#"{"vault_id":1,"offset_chars":264,"max_chars":200}"#.to_string(),
            ),
            (
                "read_vault",
                r#"{"vault_id":1,"offset_chars":0,"max_chars":10}"#.to_string(),
            ),
        ]]);
        let mut engine = TacetEngine::new(
            provider,
            "Tu es Tacet.",
            vec![Box::new(FixedTextTool {
                payload: token_payload(),
            })],
            EngineConfig {
                max_steps: 10,
                tool_max_chars: 400,
                ..EngineConfig::default()
            },
        );
        let (_, metrics) = engine.run_turn("Lis le vault", |_| {}).await.unwrap();
        assert_eq!(metrics.tool_calls_count, 7);

        let results = tool_results_for(&engine, "read_vault");
        assert_eq!(results.len(), 6);
        // New slice: tokens 000..029.
        assert!(results[0].contains("000;"));
        assert!(results[0].contains("029;"));
        assert!(
            !results[0].contains("030;"),
            "unexpected future token in first read: {}",
            results[0]
        );
        assert!(results[0].contains("request new"));

        // Overlap: tokens 020..035 requested, only the new 030..035 are served.
        assert!(
            results[1].contains("overlap")
                && results[1].contains("already served chars 80-119")
                && results[1].contains("call served chars 120-143"),
            "expected char overlap metadata, got: {}",
            results[1]
        );
        assert!(results[1].contains("030;"));
        assert!(results[1].contains("035;"));
        assert!(!results[1].contains("020;"));

        // Identical repeat before complete coverage: short already-served notice.
        assert!(results[2].contains("already served"));
        assert!(results[2].contains("do not read again"));
        assert!(!results[2].contains("000;"));

        // Continue with new tokens only.
        assert!(results[3].contains("call served chars 144-263"));
        assert!(results[3].contains("036;"));
        assert!(results[3].contains("065;"));
        assert!(!results[3].contains("all content served"));
        assert!(!results[3].contains("000;"));

        // Remaining chars complete the vault coverage.
        assert!(results[4].contains("call served chars 264-399"));
        assert!(results[4].contains("all content served; do not read again"));
        assert!(results[4].contains("066;"));
        assert!(results[4].contains("099;"));
        assert!(!results[4].contains("000;"));

        // Any later read answers only with the explicit all-served notice.
        assert!(results[5].contains("all content served; do not read again"));
        assert!(!results[5].contains("000;"));

        for result in &results {
            assert!(
                result.chars().count() <= 400,
                "read_vault result over budget: {} chars: {result}",
                result.chars().count()
            );
        }
        assert_eq!(engine.vault_entries_count(), 1, "no nested vault entry");
    }

    #[tokio::test]
    async fn read_vault_repeat_cap_is_terse_but_every_call_still_counts() {
        let repeat = r#"{"vault_id":1,"offset_chars":0,"max_chars":60}"#.to_string();
        let provider = ScriptedTurnProvider::new(vec![vec![
            ("fixed_text", "{}".to_string()),
            ("read_vault", repeat.clone()),
            ("read_vault", repeat.clone()),
            ("read_vault", repeat.clone()),
            ("read_vault", repeat.clone()),
            ("read_vault", repeat),
        ]]);
        let mut engine = TacetEngine::new(
            provider,
            "Tu es Tacet.",
            vec![Box::new(FixedTextTool {
                payload: token_payload(),
            })],
            EngineConfig {
                max_steps: 10,
                tool_max_chars: 400,
                ..EngineConfig::default()
            },
        );
        let (_, metrics) = engine
            .run_turn("Boucle sur le vault", |_| {})
            .await
            .unwrap();
        let results = tool_results_for(&engine, "read_vault");
        assert_eq!(results.len(), 5);
        assert!(results[0].contains("000"));
        assert!(results[1].contains("already served"));
        assert!(!results[2].contains("repeat cap reached"));
        assert!(!results[3].contains("repeat cap reached"));
        assert!(results[4].contains("repeat cap reached"));
        assert!(!results[4].contains("000"));
        assert_eq!(
            metrics.tool_calls_count, 6,
            "deduplicated repeats must still consume the global tool budget"
        );
        assert_eq!(engine.vault_entries_count(), 1);
    }

    #[tokio::test]
    async fn read_vault_coverage_resets_on_the_next_turn() {
        let read = r#"{"vault_id":1,"offset_chars":0,"max_chars":60}"#.to_string();
        // The vault persists across turns; only the per-turn coverage state resets.
        let provider = ScriptedTurnProvider::new(vec![
            vec![
                ("fixed_text", "{}".to_string()),
                ("read_vault", read.clone()),
            ],
            vec![("read_vault", read)],
        ]);
        let mut engine = TacetEngine::new(
            provider,
            "Tu es Tacet.",
            vec![Box::new(FixedTextTool {
                payload: token_payload(),
            })],
            EngineConfig {
                max_steps: 6,
                tool_max_chars: 400,
                ..EngineConfig::default()
            },
        );
        engine.run_turn("Premier tour", |_| {}).await.unwrap();
        engine.run_turn("Second tour", |_| {}).await.unwrap();
        let results = tool_results_for(&engine, "read_vault");
        assert_eq!(results.len(), 2);
        assert!(results[1].contains("000"));
        assert!(
            !results[1].contains("already served"),
            "read coverage must not persist across turns: {}",
            results[1]
        );
    }

    #[tokio::test]
    async fn read_vault_never_returns_more_than_the_preview_budget() {
        let mut engine = TacetEngine::new(
            VaultReadScenarioProvider {
                step: Mutex::new(0),
                tool_name: "huge_log",
                tool_calls: 1,
                read_args: r#"{"vault_id":1,"max_chars":100000}"#,
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 4,
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        engine.run_turn("Lis le log complet", |_| {}).await.unwrap();

        let preview = last_tool_result(&engine, "read_vault");
        let len = preview.chars().count();
        assert!(
            len <= 300,
            "read_vault returned {len} chars for a 300-char budget"
        );
        assert!(
            preview.contains("clamped"),
            "missing clamp notice: {preview}"
        );
        assert_eq!(
            engine.vault_entries_count(),
            1,
            "an oversized read_vault must not create a nested vault entry"
        );
    }

    #[tokio::test]
    async fn read_vault_clamps_to_the_new_default_without_nested_vault() {
        let mut engine = TacetEngine::new(
            VaultReadScenarioProvider {
                step: Mutex::new(0),
                tool_name: "huge_log",
                tool_calls: 1,
                read_args: r#"{"vault_id":1,"max_chars":100000}"#,
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig::default(),
        );

        engine.run_turn("Lis le log complet", |_| {}).await.unwrap();

        let preview = last_tool_result(&engine, "read_vault");
        assert!(
            preview.chars().count() <= DEFAULT_TOOL_MAX_CHARS,
            "read_vault returned {} chars for a {}-char default budget",
            preview.chars().count(),
            DEFAULT_TOOL_MAX_CHARS
        );
        assert!(
            preview.contains("request clamped to the preview budget"),
            "missing clamp notice: {preview}"
        );
        assert_eq!(
            engine.vault_entries_count(),
            1,
            "a clamped read_vault must not create a nested vault entry"
        );
    }

    #[tokio::test]
    async fn read_vault_clamps_max_lines() {
        let mut engine = TacetEngine::new(
            VaultReadScenarioProvider {
                step: Mutex::new(0),
                tool_name: "multi_line_log",
                tool_calls: 1,
                read_args: r#"{"vault_id":1,"max_lines":10000}"#,
            },
            "Tu es Tacet.",
            vec![Box::new(MultiLineLogTool)],
            EngineConfig {
                max_steps: 4,
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        engine
            .run_turn("Lis toutes les lignes", |_| {})
            .await
            .unwrap();

        let preview = last_tool_result(&engine, "read_vault");
        let len = preview.chars().count();
        assert!(
            len <= 300,
            "read_vault returned {len} chars for a 300-char budget"
        );
        assert!(
            preview.contains("clamped"),
            "missing clamp notice: {preview}"
        );
        assert!(
            preview.contains("[lines 1.."),
            "the header must report the returned range: {preview}"
        );
        assert_eq!(engine.vault_entries_count(), 1, "no nested vault entry");
    }

    #[tokio::test]
    async fn read_vault_clamps_tail_lines_to_the_end() {
        let mut engine = TacetEngine::new(
            VaultReadScenarioProvider {
                step: Mutex::new(0),
                tool_name: "multi_line_log",
                tool_calls: 1,
                read_args: r#"{"vault_id":1,"tail_lines":10000}"#,
            },
            "Tu es Tacet.",
            vec![Box::new(MultiLineLogTool)],
            EngineConfig {
                max_steps: 4,
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        engine.run_turn("Lis la fin du log", |_| {}).await.unwrap();

        let preview = last_tool_result(&engine, "read_vault");
        let len = preview.chars().count();
        assert!(
            len <= 300,
            "read_vault returned {len} chars for a 300-char budget"
        );
        assert!(
            preview.contains("clamped"),
            "missing clamp notice: {preview}"
        );
        assert!(
            preview.contains("500:LOG_LINE 500 "),
            "the tail must keep the last line: {preview}"
        );
        assert!(
            !preview.contains("1:LOG_LINE 1 "),
            "the tail must not fall back to the start: {preview}"
        );
        assert!(
            preview.contains("/ 500]"),
            "the header must report the end of the output: {preview}"
        );
        assert_eq!(engine.vault_entries_count(), 1, "no nested vault entry");
    }

    #[test]
    fn vault_evicts_oldest_when_full() {
        let mut vault = OutputVault::with_limits(2, usize::MAX);
        let first = vault.store("tool", "A".repeat(100));
        let second = vault.store("tool", "B".repeat(100));
        let third = vault.store("tool", "C".repeat(100));

        assert!(vault.is_expired(first));
        assert!(vault.read_slice(first, 0, 1).is_none());
        assert_eq!(vault.read_slice(second, 0, 1).unwrap(), "B");
        assert_eq!(vault.read_slice(third, 0, 1).unwrap(), "C");
        assert_eq!(vault.total_entries(), 2);

        // Byte budget: the oldest entry leaves as soon as the payload exceeds it.
        let mut vault = OutputVault::with_limits(10, 250);
        let first = vault.store("tool", "A".repeat(100));
        vault.store("tool", "B".repeat(100));
        vault.store("tool", "C".repeat(100));

        assert!(vault.is_expired(first));
        assert!(vault.total_bytes() <= 250);
        assert_eq!(vault.total_entries(), 2);
    }

    #[tokio::test]
    async fn evicted_vault_id_returns_a_tombstone() {
        let mut engine = TacetEngine::new(
            VaultReadScenarioProvider {
                step: Mutex::new(0),
                tool_name: "huge_log",
                tool_calls: 2,
                read_args: r#"{"vault_id":1,"max_chars":100}"#,
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 5,
                tool_max_chars: 300,
                max_vault_entries: 1,
                ..EngineConfig::default()
            },
        );

        engine
            .run_turn("Relis le premier log", |_| {})
            .await
            .unwrap();

        let preview = last_tool_result(&engine, "read_vault");
        assert!(
            preview.contains("vault#1 expired; re-read the source"),
            "unexpected tombstone: {preview}"
        );
        assert_eq!(engine.vault_entries_count(), 1);
    }

    /// Even steps ask for a tool, odd steps answer: every turn archives one tool result.
    struct AlternatingProvider {
        step: Mutex<usize>,
    }

    impl LlmProvider for AlternatingProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let step = {
                let mut guard = self.step.lock().unwrap();
                let current = *guard;
                *guard += 1;
                current
            };
            Box::pin(async move {
                if step % 2 == 0 {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: format!("call_{step}"),
                            name: "huge_log".to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("ok".to_string()),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn archive_is_bounded() {
        let mut engine = TacetEngine::new(
            AlternatingProvider {
                step: Mutex::new(0),
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 2,
                tool_max_chars: 300,
                max_archived_turns: 2,
                ..EngineConfig::default()
            },
        );

        for turn in 0..3 {
            engine
                .run_turn(&format!("tour {turn}"), |_| {})
                .await
                .unwrap();
        }

        let ids: Vec<&str> = engine
            .archived_turns()
            .iter()
            .map(|turn| {
                turn.entries
                    .iter()
                    .find_map(|entry| match entry {
                        ScratchpadEntry::ToolRequest { call_id, .. } => Some(call_id.as_str()),
                        _ => None,
                    })
                    .expect("an archived turn with tool activity holds a request")
            })
            .collect();
        assert_eq!(ids, vec!["call_2", "call_4"], "oldest turns are evicted");
        assert_eq!(engine.archived_turns().len(), 2);

        // Byte budget: a turn bigger than the budget is evicted as well.
        let mut engine = TacetEngine::new(
            AlternatingProvider {
                step: Mutex::new(0),
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 2,
                tool_max_chars: 300,
                max_archived_bytes: 1,
                ..EngineConfig::default()
            },
        );
        engine.run_turn("tour", |_| {}).await.unwrap();
        assert!(engine.archived_turns().is_empty());
        assert_eq!(engine.archived_bytes(), 0);
    }

    #[tokio::test]
    async fn long_session_keeps_vault_and_archive_bounded() {
        let config = EngineConfig {
            max_steps: 2,
            ..EngineConfig::default()
        };
        let (max_vault_entries, max_vault_bytes) =
            (config.max_vault_entries, config.max_vault_bytes);
        let (max_archived_turns, max_archived_bytes) =
            (config.max_archived_turns, config.max_archived_bytes);

        let mut engine = TacetEngine::new(
            AlternatingProvider {
                step: Mutex::new(0),
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            config,
        );

        for turn in 0..200 {
            engine
                .run_turn(&format!("tour {turn}"), |_| {})
                .await
                .unwrap();
        }

        // Every turn stores a 9 KB output and archives one result, yet both stores
        // stay at their caps instead of growing with the session length.
        assert_eq!(engine.vault_entries_count(), max_vault_entries);
        assert!(engine.vault_bytes() <= max_vault_bytes);
        assert_eq!(engine.archived_turns().len(), max_archived_turns);
        assert!(engine.archived_bytes() <= max_archived_bytes);
    }

    #[test]
    fn fold_if_over_budget_stays_append_only_under_threshold() {
        let mut vault = OutputVault::new();
        let mut scratchpad = TurnScratchpad::new();
        for i in 1..=3 {
            scratchpad.record_request(format!("c{i}"), "read_file", r#"{"path":"a.txt"}"#);
            scratchpad.record_result(format!("c{i}"), "read_file", "X".repeat(1_000), None);
        }

        // Total = 3 x 1,000 chars = 3,000 < 8,000 trigger -> no folding (KV-cache prefix intact)
        assert_eq!(
            scratchpad.fold_if_over_budget(8_000, 2_500, 2, 160, &mut vault),
            0
        );

        // Adds large results to cross the threshold
        for i in 4..=6 {
            scratchpad.record_request(format!("c{i}"), "read_file", r#"{"path":"b.txt"}"#);
            scratchpad.record_result(format!("c{i}"), "read_file", "Y".repeat(2_000), None);
        }

        // Total = 9,000 >= 8,000, 4 eligible entries (before the last 2) -> folded in one batch
        let folded = scratchpad.fold_if_over_budget(8_000, 2_500, 2, 160, &mut vault);
        assert_eq!(folded, 4);
        // A second immediate call folds nothing
        assert_eq!(
            scratchpad.fold_if_over_budget(8_000, 2_500, 2, 160, &mut vault),
            0
        );
    }

    fn folded_result<'a>(
        scratchpad: &'a TurnScratchpad,
        call_id: &str,
    ) -> (&'a str, Option<crate::memory::VaultId>) {
        for entry in scratchpad.entries() {
            if let crate::memory::ScratchpadEntry::BoundedToolResult {
                call_id: entry_call_id,
                preview_for_llm,
                vault_id,
                ..
            } = entry
            {
                if entry_call_id == call_id {
                    return (preview_for_llm, *vault_id);
                }
            }
        }
        panic!("BoundedToolResult {call_id} introuvable");
    }

    #[test]
    fn folding_never_destroys_unvaulted_results() {
        let mut vault = OutputVault::new();
        let mut scratchpad = TurnScratchpad::new();

        // 2,000 chars: below `tool_max_chars`, so `enforce_output_budget` left it unvaulted.
        let payload = format!("CONFIG_START\n{}\nCONFIG_END", "k".repeat(2_000));
        scratchpad.record_result("c1", "read_file", payload.clone(), None);
        for i in 2..=5 {
            scratchpad.record_request(format!("c{i}"), "read_file", r#"{"path":"b.txt"}"#);
            scratchpad.record_result(format!("c{i}"), "read_file", "Y".repeat(2_000), None);
        }

        let folded = scratchpad.fold_if_over_budget(8_000, 2_500, 1, 160, &mut vault);
        assert!(folded >= 1, "folding must still happen over budget");

        let (preview, vault_id) = folded_result(&scratchpad, "c1");
        assert!(preview.starts_with("[déjà lu:"));
        let id = vault_id.expect("a folded result must carry a vault id");
        let recovered = vault
            .read_slice(id, 0, payload.chars().count())
            .expect("folded result must be readable from the vault");
        assert_eq!(recovered, payload);
    }

    #[test]
    fn folding_keeps_vaulted_result_readable_byte_for_byte() {
        let mut vault = OutputVault::new();
        let raw = format!("IMPORTANT_HEAD\n{}", "z".repeat(3_990));
        let bounded = enforce_output_budget("read_file", raw.clone(), 400, &mut vault);
        let id = bounded.vault_id.expect("overflow must be vaulted");

        let mut scratchpad = TurnScratchpad::new();
        scratchpad.record_result("c1", "read_file", bounded.preview_for_llm, Some(id));
        for i in 2..=3 {
            scratchpad.record_request(format!("c{i}"), "read_file", r#"{"path":"b.txt"}"#);
            scratchpad.record_result(format!("c{i}"), "read_file", "Y".repeat(1_000), None);
        }

        let folded = scratchpad.fold_older_results(2, 160, &mut vault);
        assert_eq!(folded, 1);

        let (_, folded_id) = folded_result(&scratchpad, "c1");
        assert_eq!(folded_id, Some(id));
        let recovered = vault
            .read_slice(id, 0, raw.chars().count())
            .expect("vaulted result must stay readable");
        assert_eq!(recovered, raw);
    }

    /// Small tool used by the budget-visibility tests.
    struct SmallOutputTool {
        payload: String,
    }

    impl Tool for SmallOutputTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "small_output",
                short_description: "Retourne une petite sortie de test.",
                parameters_json_schema: r#"{"type":"object","properties":{}}"#,
            }
        }

        fn execute_raw<'a>(
            &'a self,
            _arguments_json: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            let payload = self.payload.clone();
            Box::pin(async move { Ok(payload) })
        }
    }

    /// Records the optional nudge and whether tools were offered on every completion.
    struct NudgeRecorderProvider {
        calls: Mutex<usize>,
        forced_flags: Arc<Mutex<Vec<bool>>>,
        nudges: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl LlmProvider for NudgeRecorderProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let forced = tools.is_empty();
            self.forced_flags.lock().unwrap().push(forced);
            self.nudges.lock().unwrap().push(nudge.map(str::to_owned));
            let call_number = {
                let mut guard = self.calls.lock().unwrap();
                *guard += 1;
                *guard
            };
            Box::pin(async move {
                if forced {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("Synthèse finale.".to_string()),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: format!("call_{call_number}"),
                            name: "small_output".to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    fn assert_clean_history_without_nudge(engine: &TacetEngine<NudgeRecorderProvider>) {
        let messages = engine.history().messages();
        assert_eq!(messages.len(), 3);
        assert!(messages.iter().all(|m| matches!(
            m.role,
            ConversationRole::System | ConversationRole::User | ConversationRole::Assistant
        )));
        assert!(!messages[2].content.contains("Budget de"));
        assert!(!messages[2].content.contains("aucun outil"));
        assert!(!messages[2].content.contains("déjà recueillis"));
    }

    #[tokio::test]
    async fn forced_synthesis_nudge_reports_step_budget_and_withdraws_tools() {
        let forced_flags = Arc::new(Mutex::new(Vec::new()));
        let nudges = Arc::new(Mutex::new(Vec::new()));
        let mut engine = TacetEngine::new(
            NudgeRecorderProvider {
                calls: Mutex::new(0),
                forced_flags: Arc::clone(&forced_flags),
                nudges: Arc::clone(&nudges),
            },
            "Tu es Tacet.",
            vec![Box::new(SmallOutputTool {
                payload: "OK".to_string(),
            })],
            EngineConfig {
                max_steps: 2,
                max_tool_calls: None,
                ..EngineConfig::default()
            },
        );

        let (answer, metrics) = engine.run_turn("Analyse", |_| {}).await.unwrap();

        assert_eq!(answer, "Synthèse finale.");
        assert_eq!(metrics.tool_calls_count, 2);
        assert_eq!(*forced_flags.lock().unwrap(), vec![false, false, true]);
        let nudges = nudges.lock().unwrap();
        assert_eq!(nudges[0], None);
        assert_eq!(nudges[1], None);
        let forced = nudges[2].as_deref().expect("forced synthesis instruction");
        assert!(forced.contains("Budget de 2 étapes épuisé"));
        assert!(forced.contains("aucun outil n'est plus disponible"));
        assert!(forced.contains("déjà recueillis"));
        assert_clean_history_without_nudge(&engine);
    }

    #[tokio::test]
    async fn forced_synthesis_nudge_reports_tool_call_budget_and_withdraws_tools() {
        let forced_flags = Arc::new(Mutex::new(Vec::new()));
        let nudges = Arc::new(Mutex::new(Vec::new()));
        let mut engine = TacetEngine::new(
            NudgeRecorderProvider {
                calls: Mutex::new(0),
                forced_flags: Arc::clone(&forced_flags),
                nudges: Arc::clone(&nudges),
            },
            "Tu es Tacet.",
            vec![Box::new(SmallOutputTool {
                payload: "OK".to_string(),
            })],
            EngineConfig {
                max_steps: 10,
                max_tool_calls: Some(2),
                ..EngineConfig::default()
            },
        );

        let (answer, metrics) = engine.run_turn("Analyse", |_| {}).await.unwrap();

        assert_eq!(answer, "Synthèse finale.");
        assert_eq!(metrics.tool_calls_count, 2);
        assert_eq!(*forced_flags.lock().unwrap(), vec![false, false, true]);
        let nudges = nudges.lock().unwrap();
        assert_eq!(nudges[0], None);
        assert_eq!(nudges[1], None);
        let forced = nudges[2].as_deref().expect("forced synthesis instruction");
        assert!(forced.contains("Budget de 2 appels d'outil épuisé"));
        assert!(forced.contains("aucun outil n'est plus disponible"));
        assert!(forced.contains("déjà recueillis"));
        assert_clean_history_without_nudge(&engine);
    }

    /// Records the tool-result previews seen by the provider on every completion call.
    struct BudgetSnapshotProvider {
        calls: Mutex<usize>,
        snapshots: Arc<Mutex<Vec<Vec<String>>>>,
        nudges: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl LlmProvider for BudgetSnapshotProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            scratchpad: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let previews = scratchpad
                .entries()
                .iter()
                .filter_map(|entry| match entry {
                    ScratchpadEntry::BoundedToolResult {
                        preview_for_llm, ..
                    } => Some(preview_for_llm.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            self.snapshots.lock().unwrap().push(previews);
            self.nudges.lock().unwrap().push(nudge.map(str::to_owned));
            let forced = tools.is_empty();
            let call_number = {
                let mut guard = self.calls.lock().unwrap();
                *guard += 1;
                *guard
            };
            Box::pin(async move {
                if forced {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("Synthèse finale.".to_string()),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: format!("call_{call_number}"),
                            name: "small_output".to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn tool_results_show_decreasing_budget_without_mutating_earlier_entries() {
        let snapshots = Arc::new(Mutex::new(Vec::new()));
        let nudges = Arc::new(Mutex::new(Vec::new()));
        let mut engine = TacetEngine::new(
            BudgetSnapshotProvider {
                calls: Mutex::new(0),
                snapshots: Arc::clone(&snapshots),
                nudges: Arc::clone(&nudges),
            },
            "Tu es Tacet.",
            vec![Box::new(SmallOutputTool {
                payload: "OK".to_string(),
            })],
            EngineConfig {
                max_steps: 4,
                max_tool_calls: Some(3),
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        let (answer, metrics) = engine.run_turn("Analyse", |_| {}).await.unwrap();

        assert_eq!(answer, "Synthèse finale.");
        assert_eq!(metrics.tool_calls_count, 3);
        let snapshots = snapshots.lock().unwrap();
        assert_eq!(snapshots.len(), 4, "3 tool steps then the forced synthesis");
        assert!(snapshots[0].is_empty());
        assert_eq!(
            snapshots[1],
            vec!["OK\n[tool budget: 3 steps left, 2 tool calls left]"]
        );
        assert_eq!(
            snapshots[2][1],
            "OK\n[tool budget: 2 steps left, 1 tool call left]"
        );
        assert_eq!(
            snapshots[3][2],
            "OK\n[tool budget: last call - no tools remain after this result; answer now with what you gathered]"
        );
        // Every later completion sees the earlier tool results byte-for-byte unchanged.
        for pair in snapshots.windows(2) {
            let (earlier, later) = (&pair[0], &pair[1]);
            assert!(later.len() >= earlier.len());
            assert_eq!(&later[..earlier.len()], &earlier[..]);
        }
        let forced = nudges.lock().unwrap()[3]
            .clone()
            .expect("forced instruction");
        assert!(forced.contains("Budget de 3 appels d'outil épuisé"));
        assert_eq!(engine.history().messages().len(), 3);
    }

    #[tokio::test]
    async fn budget_footer_reserves_room_within_preview_budget() {
        let payload = "A".repeat(240);
        struct OneToolThenAnswerProvider;
        impl LlmProvider for OneToolThenAnswerProvider {
            fn complete<'a>(
                &'a self,
                _history: &'a SessionHistory,
                _current_user_input: &'a str,
                scratchpad: &'a TurnScratchpad,
                _tools: &'a [ToolSpec],
                _nudge: Option<&'a str>,
            ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>>
            {
                let done = !scratchpad.entries().is_empty();
                Box::pin(async move {
                    if done {
                        Ok(LlmResponse {
                            output: LlmTurnOutput::FinalAnswer("Terminé.".to_string()),
                            usage: TokenUsage::default(),
                        })
                    } else {
                        Ok(LlmResponse {
                            output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                                id: "call_1".to_string(),
                                name: "small_output".to_string(),
                                arguments_json: "{}".to_string(),
                            }]),
                            usage: TokenUsage::default(),
                        })
                    }
                })
            }
        }

        let mut engine = TacetEngine::new(
            OneToolThenAnswerProvider,
            "Tu es Tacet.",
            vec![Box::new(SmallOutputTool { payload })],
            EngineConfig {
                max_steps: 5,
                max_tool_calls: Some(4),
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        let (_, metrics) = engine.run_turn("Analyse", |_| {}).await.unwrap();
        let preview = last_tool_result(&engine, "small_output");
        assert!(preview.ends_with("\n[tool budget: 4 steps left, 3 tool calls left]"));
        assert!(
            preview.chars().count() <= 300,
            "result plus footer exceeded the 300-char budget: {} chars",
            preview.chars().count()
        );
        assert_eq!(
            engine.vault_entries_count(),
            0,
            "small result stays unvaulted"
        );
        assert_eq!(metrics.sent_tool_chars, preview.chars().count());
    }

    /// Three-file read-only-heavy scenario: the model reads every file and never
    /// writes; the footers warn it on the last call and the forced synthesis states
    /// the exact exhausted budget so it can answer from the evidence gathered.
    struct ThreeFileReadOnlyProvider {
        calls: Mutex<usize>,
        nudges: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl LlmProvider for ThreeFileReadOnlyProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let forced = tools.is_empty();
            self.nudges.lock().unwrap().push(nudge.map(str::to_owned));
            let call_number = {
                let mut guard = self.calls.lock().unwrap();
                *guard += 1;
                *guard
            };
            let nudge_owned = nudge.map(str::to_owned);
            Box::pin(async move {
                if forced {
                    let nudge = nudge_owned.unwrap_or_default();
                    let answer = if nudge.contains("Budget de 3 appels d'outil épuisé")
                        && nudge.contains("aucun outil n'est plus disponible")
                    {
                        "Budget de 3 appels d'outil épuisé : aucun outil disponible ; synthèse des 3 fichiers lus.".to_string()
                    } else {
                        "outils indisponibles".to_string()
                    };
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer(answer),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: format!("read_{call_number}"),
                            name: "small_output".to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn three_file_read_only_scenario_reports_budget_reason_in_final_answer() {
        let nudges = Arc::new(Mutex::new(Vec::new()));
        let mut engine = TacetEngine::new(
            ThreeFileReadOnlyProvider {
                calls: Mutex::new(0),
                nudges: Arc::clone(&nudges),
            },
            "Tu es Tacet. Utilise write_file dès que la modification est claire.",
            vec![Box::new(SmallOutputTool {
                payload: "fichier lu".to_string(),
            })],
            EngineConfig {
                max_steps: 10,
                max_tool_calls: Some(3),
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        let (answer, metrics) = engine.run_turn("Corrige le bug", |_| {}).await.unwrap();

        assert_eq!(metrics.tool_calls_count, 3);
        assert!(answer.contains("Budget de 3 appels d'outil épuisé"));
        assert!(!answer.contains("outils indisponibles"));
        let nudges = nudges.lock().unwrap();
        let forced = nudges.last().unwrap().as_deref().unwrap();
        assert!(forced.contains("Budget de 3 appels d'outil épuisé"));
        assert!(forced.contains("aucun outil n'est plus disponible"));
        // The archived read results show the decreasing budget and the last-call warning.
        let previews: Vec<String> = engine
            .archived_turns()
            .iter()
            .flat_map(|turn| turn.entries.iter())
            .filter_map(|entry| match entry {
                ScratchpadEntry::BoundedToolResult {
                    preview_for_llm, ..
                } => Some(preview_for_llm.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(previews.len(), 3);
        assert!(previews[0].contains("9 steps left, 2 tool calls left"));
        assert!(previews[1].contains("8 steps left, 1 tool call left"));
        assert!(previews[2].contains("last call - no tools remain"));
        // Only clean user/assistant messages enter the permanent history.
        assert_eq!(engine.history().messages().len(), 3);
        assert_eq!(engine.history().messages()[2].content, answer);
    }

    /// A provider that answers the forced synthesis with its tool-call template,
    /// which it can only deliver through the text `content` field.
    struct MarkupOnForcedSynthesisProvider {
        calls: Mutex<usize>,
    }

    impl LlmProvider for MarkupOnForcedSynthesisProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let forced = tools.is_empty();
            let call_id = {
                let mut guard = self.calls.lock().unwrap();
                *guard += 1;
                format!("call_{}", *guard)
            };
            Box::pin(async move {
                if forced {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer(
                            "  |DSML|tool_calls> |DSML|invoke name=\"read_vault\">".to_string(),
                        ),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: call_id,
                            name: "huge_log".to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn forced_synthesis_rejects_tool_call_markup_instead_of_returning_garbage() {
        let mut engine = TacetEngine::new(
            MarkupOnForcedSynthesisProvider {
                calls: Mutex::new(0),
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 1,
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        let err = engine
            .run_turn("Analyse le log", |_| {})
            .await
            .expect_err("tool-call markup is not a final answer");

        assert!(err.contains("markup"), "unexpected error: {err}");
        // The step budget is the real cause here, not the tool-call budget.
        assert!(err.contains("étapes"), "wrong cause: {err}");
        // The turn is not closed on garbage: no user/assistant pair entered the history.
        assert_eq!(engine.history().messages().len(), 1);
        assert!(engine.archived_turns().is_empty());
        // The tool output itself is still available out of context.
        assert_eq!(engine.vault_entries_count(), 1);
    }

    /// Answers the forced synthesis with markup once, then with clean prose. Records
    /// the optional retry instruction passed on each completion call.
    struct MarkupThenCleanProvider {
        forced_calls: Mutex<usize>,
        nudges: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl LlmProvider for MarkupThenCleanProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let forced = tools.is_empty();
            self.nudges.lock().unwrap().push(nudge.map(str::to_owned));
            let forced_call = if forced {
                let mut guard = self.forced_calls.lock().unwrap();
                let current = *guard;
                *guard += 1;
                Some(current)
            } else {
                None
            };
            Box::pin(async move {
                if !forced {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: "call_retry_1".to_string(),
                            name: "huge_log".to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                } else if forced_call == Some(0) {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer(
                            "  |DSML|tool_calls> |DSML|invoke name=\"read_vault\">".to_string(),
                        ),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer(
                            "Le log contient 1 000 lignes LOG_LINE.".to_string(),
                        ),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn forced_synthesis_retries_once_with_plain_text_instruction() {
        let nudges = Arc::new(Mutex::new(Vec::new()));
        let mut engine = TacetEngine::new(
            MarkupThenCleanProvider {
                forced_calls: Mutex::new(0),
                nudges: Arc::clone(&nudges),
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 2,
                max_tool_calls: Some(1),
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        let (answer, metrics) = engine.run_turn("Analyse le log", |_| {}).await.unwrap();

        assert_eq!(answer, "Le log contient 1 000 lignes LOG_LINE.");
        assert_eq!(metrics.tool_calls_count, 1);
        // One main-loop call, one forced synthesis carrying the budget instruction,
        // one retry carrying the plain-text instruction.
        let nudges = nudges.lock().unwrap();
        assert_eq!(nudges.len(), 3);
        assert_eq!(nudges[0], None);
        let budget_nudge = nudges[1].as_deref().expect("budget instruction expected");
        assert!(budget_nudge.contains("Budget de 1 appels d'outil épuisé"));
        assert!(budget_nudge.contains("aucun outil n'est plus disponible"));
        assert!(budget_nudge.contains("déjà recueillis"));
        assert_eq!(
            nudges[2],
            Some(FORCED_SYNTHESIS_RETRY_INSTRUCTION.to_string())
        );
        // Only the clean answer enters history; the retry instruction does not leak.
        assert_eq!(engine.history().messages().len(), 3);
        let last = &engine.history().messages()[2];
        assert_eq!(last.content, answer);
        assert!(!last.content.contains(FORCED_SYNTHESIS_RETRY_INSTRUCTION));
        assert!(!last.content.contains("Budget de 1 appels d'outil épuisé"));
        assert_eq!(engine.archived_turns().len(), 1);
    }

    /// Always answers the forced synthesis with markup, and counts the calls so
    /// the test can assert that exactly one retry is attempted.
    struct AlwaysMarkupProvider {
        forced_calls: Arc<Mutex<usize>>,
    }

    impl LlmProvider for AlwaysMarkupProvider {
        fn complete<'a>(
            &'a self,
            _history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            let forced = tools.is_empty();
            if forced {
                *self.forced_calls.lock().unwrap() += 1;
            }
            Box::pin(async move {
                if forced {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer(
                            "<|tool_call|>{\"name\":\"read_vault\"}".to_string(),
                        ),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: "call_always_1".to_string(),
                            name: "huge_log".to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn forced_synthesis_gives_up_after_one_retry_and_reports_the_call_budget() {
        let forced_calls = Arc::new(Mutex::new(0));
        let mut engine = TacetEngine::new(
            AlwaysMarkupProvider {
                forced_calls: Arc::clone(&forced_calls),
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 5,
                max_tool_calls: Some(1),
                tool_max_chars: 300,
                ..EngineConfig::default()
            },
        );

        let err = engine
            .run_turn("Analyse le log", |_| {})
            .await
            .expect_err("a second markup answer must fail the turn");

        assert!(err.contains("appels d'outil"), "wrong cause: {err}");
        assert!(err.contains("markup"), "missing markup: {err}");
        assert_eq!(*forced_calls.lock().unwrap(), 2, "exactly one retry");
        // The turn is not closed on garbage: no user/assistant pair entered the history.
        assert_eq!(engine.history().messages().len(), 1);
        assert!(engine.archived_turns().is_empty());
        assert_eq!(engine.vault_entries_count(), 1);
    }

    #[test]
    fn tool_call_markup_detection_does_not_flag_legitimate_answers() {
        assert!(contains_tool_call_markup(
            "  |DSML|tool_calls> |DSML|invoke name=\"read_vault\">"
        ));
        assert!(contains_tool_call_markup("invoke name='read_file'"));
        assert!(contains_tool_call_markup("<|tool_call|>{}"));
        assert!(!contains_tool_call_markup(
            "Le champ `tool_calls` de la réponse contient les appels demandés."
        ));
        assert!(!contains_tool_call_markup(
            "Appelle simplement read_file sur invoices_q3.csv, puis réponds."
        ));
    }

    fn seeded_history(turns: usize, filler: usize) -> SessionHistory {
        let mut history = SessionHistory::with_system_prompt("Tu es Tacet.");
        for turn in 0..turns {
            history.push_user(format!("question {turn} {}", "x".repeat(filler)));
            history.push_assistant(format!("réponse {turn} {}", "y".repeat(filler)));
        }
        history
    }

    #[test]
    fn history_compaction_folds_oldest_turns_and_protects_the_system_and_recent_turns() {
        let mut history = seeded_history(10, 200);
        let original = history.messages().to_vec();
        let chars_before = history.total_chars();

        let report = history
            .compact_to_budget(1_200, 2)
            .expect("an over-budget history must be compacted");

        assert!(report.removed >= 12);
        assert_eq!(report.kept, history.messages().len());
        assert_eq!(report.chars_before, chars_before);
        assert_eq!(report.saved_chars(), chars_before - report.chars_after);
        assert!(report.saved_chars() > 0);
        assert!(history.total_chars() < chars_before);

        // The system prompt is never touched, and so are the last two turns.
        assert_eq!(history.messages()[0], original[0]);
        let tail = &history.messages()[history.messages().len() - 4..];
        assert_eq!(tail, &original[original.len() - 4..]);

        // The replacement is a single assistant summary: still no Tool role anywhere.
        assert_eq!(history.messages()[1].role, ConversationRole::Assistant);
        assert!(history.messages()[1]
            .content
            .starts_with("[Mémoire compactée"));
        assert!(history
            .messages()
            .iter()
            .all(|message| message.role != ConversationRole::System || message == &original[0]));
    }

    #[test]
    fn history_compaction_is_a_noop_under_budget_and_deterministic() {
        let mut small = seeded_history(3, 20);
        let before = small.messages().to_vec();
        assert!(small.compact_to_budget(100_000, 2).is_none());
        assert_eq!(small.messages(), before.as_slice());

        // Same input, same summary: no timestamp and no LLM call enters the prompt.
        let mut first = seeded_history(6, 120);
        let mut second = seeded_history(6, 120);
        let first_report = first.compact_to_budget(800, 2).unwrap();
        let second_report = second.compact_to_budget(800, 2).unwrap();

        assert_eq!(first_report, second_report);
        assert_eq!(first.messages(), second.messages());
        assert!(first.messages()[1]
            .content
            .starts_with("[Mémoire compactée"));
    }

    fn summary_text(history: &SessionHistory) -> &str {
        history
            .messages()
            .iter()
            .find(|message| message.content.starts_with("[Mémoire compactée"))
            .expect("a compaction summary is expected")
            .content
            .as_str()
    }

    #[test]
    fn history_compaction_never_inserts_an_empty_summary() {
        // Empty contents: no non-empty summary can be built, so nothing is inserted.
        let mut history = SessionHistory::with_system_prompt("S");
        history.push_user("");
        history.push_assistant("");
        let before = history.messages().to_vec();
        assert!(history.compact_to_budget(0, 0).is_none());
        assert_eq!(history.messages(), before.as_slice());

        // A one-character block leaves a zero-char summary budget: same outcome.
        let mut history = SessionHistory::with_system_prompt("S");
        history.push_user("a");
        history.push_assistant("");
        let before = history.messages().to_vec();
        assert!(history.compact_to_budget(1, 0).is_none());
        assert_eq!(history.messages(), before.as_slice());
    }

    #[test]
    fn history_compaction_counts_original_messages_only() {
        let mut history = SessionHistory::with_system_prompt("S");
        for turn in 0..3 {
            history.push_user(format!("question {turn} {}", "x".repeat(150)));
            history.push_assistant(format!("réponse {turn} {}", "y".repeat(150)));
        }

        let first = history.compact_to_budget(300, 0).unwrap();
        assert_eq!(first.removed, 6);
        assert_eq!(history.messages().len(), 2, "system + one summary");
        assert!(summary_text(&history).starts_with("[Mémoire compactée : 6 "));

        for turn in 3..5 {
            history.push_user(format!("question {turn} {}", "x".repeat(150)));
            history.push_assistant(format!("réponse {turn} {}", "y".repeat(150)));
        }

        let second = history.compact_to_budget(300, 0).unwrap();
        assert_eq!(
            second.removed, 4,
            "the previous summary is carried over, not counted as an original"
        );
        assert_eq!(history.messages().len(), 2, "still a single summary");
        // The header reports every original message the summary stands for.
        assert!(summary_text(&history).starts_with("[Mémoire compactée : 10 "));
        assert_eq!(
            summary_text(&history).matches("Mémoire compactée").count(),
            1,
            "a previous summary must not nest a second header"
        );
    }

    #[test]
    fn history_compaction_is_a_noop_when_the_recent_turns_cover_the_history() {
        // keep_recent_turns above the turn count: nothing may be folded.
        let mut history = seeded_history(2, 200);
        let before = history.messages().to_vec();
        assert!(history.compact_to_budget(10, 5).is_none());
        assert_eq!(history.messages(), before.as_slice());

        // System only: no compactable block at all.
        let mut history = SessionHistory::with_system_prompt("S".repeat(50));
        assert!(history.compact_to_budget(5, 2).is_none());
        assert_eq!(history.messages().len(), 1);

        // A single turn with keep_recent_turns = 2 is already fully protected.
        let mut history = seeded_history(1, 200);
        let before = history.messages().to_vec();
        assert!(history.compact_to_budget(10, 2).is_none());
        assert_eq!(history.messages(), before.as_slice());
    }

    #[test]
    fn history_compaction_with_zero_recent_turns_has_a_defined_behaviour() {
        let mut history = seeded_history(2, 100);
        let report = history
            .compact_to_budget(50, 0)
            .expect("every turn is compactable");

        assert_eq!(report.removed, 4);
        assert_eq!(history.messages().len(), 2, "system + summary");
        assert_eq!(history.messages()[0].role, ConversationRole::System);
        assert_eq!(history.messages()[1].role, ConversationRole::Assistant);
        assert!(!history.messages()[1].content.is_empty());
        assert!(summary_text(&history).starts_with("[Mémoire compactée : 4 "));
    }

    #[test]
    fn history_compaction_stops_when_the_protected_tail_exceeds_the_budget() {
        let mut history = seeded_history(3, 200);
        let original_tail = seeded_history(3, 200);
        let protected = original_tail.messages()[original_tail.messages().len() - 4..].to_vec();

        let report = history
            .compact_to_budget(20, 2)
            .expect("the oldest turn is compactable");
        assert_eq!(report.removed, 2);

        // The two protected turns are bigger than the budget: by design the history
        // stays above it, and a second pass must terminate without looping.
        assert!(history.total_chars() > 20);
        assert!(history.compact_to_budget(20, 2).is_none());
        assert_eq!(
            &history.messages()[history.messages().len() - 4..],
            protected.as_slice()
        );
    }

    #[test]
    fn history_compaction_treats_a_marker_prefixed_reply_as_an_original_message() {
        // An ordinary assistant reply that happens to start with the compaction
        // marker must not act as a block boundary: a false boundary would stop
        // every later pass and let the history grow without bound.
        let mut history = SessionHistory::with_system_prompt("S");
        history.push_user(format!("question 0 {}", "x".repeat(200)));
        history.push_assistant(format!(
            "[Mémoire compactée : pas un résumé] {}",
            "y".repeat(200)
        ));
        for turn in 1..7 {
            history.push_user(format!("question {turn} {}", "x".repeat(200)));
            history.push_assistant(format!("réponse {turn} {}", "y".repeat(200)));
        }

        let report = history
            .compact_to_budget(900, 2)
            .expect("the oldest turn is compactable");

        assert!(
            report.removed > 2,
            "the marker-prefixed reply must be folded too, not treated as a boundary"
        );
        assert_eq!(
            history.messages()[0].role,
            ConversationRole::System,
            "the system prompt stays untouched"
        );
        assert!(
            summary_text(&history)
                .starts_with(&format!("[Mémoire compactée : {} ", report.removed)),
            "the marker-prefixed reply counts as an original message"
        );

        // The protected tail keeps the history above the budget, but a second pass
        // must not be blocked by the false marker: it simply finds nothing left.
        let second = history.compact_to_budget(900, 2);
        assert!(
            second.is_none() || second.unwrap().removed > 0,
            "no false boundary may stop compaction"
        );
    }

    #[tokio::test]
    async fn engine_compacts_history_between_turns_and_reports_it() {
        let mut engine = TacetEngine::new(
            AlternatingProvider {
                step: Mutex::new(0),
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 2,
                tool_max_chars: 100,
                history_max_chars: 400,
                ..EngineConfig::default()
            },
        );

        let mut compaction_events = Vec::new();
        let mut last_turn_metrics = TurnMetrics::default();
        for turn in 0..6 {
            let input = format!("tour {turn} {}", "q".repeat(100));
            let (_, metrics) = engine
                .run_turn(&input, |event| {
                    if let crate::events::EngineEvent::HistoryCompacted { removed, kept } = event {
                        compaction_events.push((removed, kept));
                    }
                })
                .await
                .unwrap();
            last_turn_metrics = metrics;
        }

        assert!(
            !compaction_events.is_empty(),
            "a long session must compact its permanent history"
        );
        assert!(last_turn_metrics.history_compactions > 0);
        assert!(last_turn_metrics.history_compacted_chars > 0);
        assert_eq!(
            last_turn_metrics.estimated_history_tokens_saved(),
            last_turn_metrics.history_compacted_chars / 4
        );

        let history = engine.history();
        let messages = history.messages();
        assert_eq!(messages[0].content, "Tu es Tacet.");
        assert!(
            history.total_chars() < 6 * 115,
            "compaction must shrink the permanent history"
        );
        assert!(messages.len() < 13, "the oldest turns must be folded");
        // The last finished turn is still in the history, verbatim.
        assert!(messages[messages.len() - 2].content.starts_with("tour 5"));
        assert_eq!(messages[messages.len() - 1].content, "ok");
        // Compaction never leaks a tool trace into the permanent history.
        assert!(messages.iter().all(|message| matches!(
            message.role,
            ConversationRole::System | ConversationRole::User | ConversationRole::Assistant
        )));
    }

    /// Records the permanent history length seen at each provider call.
    struct HistoryLenRecorder {
        seen: Arc<Mutex<Vec<usize>>>,
        step: Mutex<usize>,
    }

    impl LlmProvider for HistoryLenRecorder {
        fn complete<'a>(
            &'a self,
            history: &'a SessionHistory,
            _current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            self.seen.lock().unwrap().push(history.messages().len());
            let step = {
                let mut guard = self.step.lock().unwrap();
                let current = *guard;
                *guard += 1;
                current
            };
            Box::pin(async move {
                if step % 2 == 0 {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                            id: format!("call_{step}"),
                            name: "huge_log".to_string(),
                            arguments_json: "{}".to_string(),
                        }]),
                        usage: TokenUsage::default(),
                    })
                } else {
                    Ok(LlmResponse {
                        output: LlmTurnOutput::FinalAnswer("ok".to_string()),
                        usage: TokenUsage::default(),
                    })
                }
            })
        }
    }

    #[tokio::test]
    async fn history_is_only_compacted_between_turns_never_mid_turn() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut engine = TacetEngine::new(
            HistoryLenRecorder {
                seen: Arc::clone(&seen),
                step: Mutex::new(0),
            },
            "Tu es Tacet.",
            vec![Box::new(HugeLogTool)],
            EngineConfig {
                max_steps: 2,
                tool_max_chars: 100,
                history_max_chars: 400,
                ..EngineConfig::default()
            },
        );

        for turn in 0..4 {
            let input = format!("tour {turn} {}", "q".repeat(100));
            engine.run_turn(&input, |_| {}).await.unwrap();
        }

        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            8,
            "each turn makes a tool step then a final answer"
        );
        // Both calls of one turn see the same history: compaction only happens after
        // the final answer, so the prompt prefix never mutates mid-turn.
        for pair in seen.chunks(2) {
            assert_eq!(pair[0], pair[1]);
        }
    }

    fn message(role: ConversationRole, content: &str) -> ConversationMessage {
        ConversationMessage {
            role,
            content: content.to_string(),
        }
    }

    #[test]
    fn restored_history_validation_accepts_only_one_leading_system() {
        let valid = vec![
            message(ConversationRole::System, "S"),
            message(ConversationRole::User, "U"),
            message(ConversationRole::Assistant, "A"),
        ];
        let history = SessionHistory::from_messages(valid.clone()).unwrap();
        assert_eq!(history.messages(), valid.as_slice());

        let system_only = vec![message(ConversationRole::System, "S")];
        assert_eq!(
            SessionHistory::from_messages(system_only.clone())
                .unwrap()
                .messages(),
            system_only.as_slice()
        );

        assert_eq!(
            SessionHistory::from_messages(Vec::new()).unwrap_err(),
            HistoryError::Empty
        );
        assert_eq!(
            SessionHistory::from_messages(vec![message(ConversationRole::User, "U")]).unwrap_err(),
            HistoryError::MissingLeadingSystem
        );
        assert_eq!(
            SessionHistory::from_messages(vec![
                message(ConversationRole::System, "S1"),
                message(ConversationRole::User, "U"),
                message(ConversationRole::System, "S2"),
            ])
            .unwrap_err(),
            HistoryError::UnexpectedSystem(2)
        );

        // Rejecting a copy of an existing history leaves the original untouched.
        let original = SessionHistory::from_messages(valid).unwrap();
        let before = original.messages().to_vec();
        let rejected = SessionHistory::from_messages(vec![before[0].clone(), before[0].clone()]);
        assert_eq!(rejected.unwrap_err(), HistoryError::UnexpectedSystem(1));
        assert_eq!(original.messages(), before.as_slice());
    }

    struct RestoredHistoryProvider {
        seen_history: Arc<Mutex<Vec<ConversationMessage>>>,
        seen_input: Arc<Mutex<String>>,
    }

    impl LlmProvider for RestoredHistoryProvider {
        fn complete<'a>(
            &'a self,
            history: &'a SessionHistory,
            current_user_input: &'a str,
            _scratchpad: &'a TurnScratchpad,
            _tools: &'a [ToolSpec],
            _nudge: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            *self.seen_history.lock().unwrap() = history.messages().to_vec();
            *self.seen_input.lock().unwrap() = current_user_input.to_string();
            Box::pin(async {
                Ok(LlmResponse {
                    output: LlmTurnOutput::FinalAnswer("nouvelle réponse".to_string()),
                    usage: TokenUsage::default(),
                })
            })
        }
    }

    #[tokio::test]
    async fn engine_with_history_sends_restored_history_on_next_turn() {
        let restored = vec![
            message(ConversationRole::System, "S"),
            message(ConversationRole::User, "ancienne question"),
            message(ConversationRole::Assistant, "ancienne réponse"),
        ];
        let history = SessionHistory::from_messages(restored.clone()).unwrap();
        let seen_history = Arc::new(Mutex::new(Vec::new()));
        let seen_input = Arc::new(Mutex::new(String::new()));
        let mut engine = TacetEngine::with_history(
            RestoredHistoryProvider {
                seen_history: Arc::clone(&seen_history),
                seen_input: Arc::clone(&seen_input),
            },
            history,
            Vec::new(),
            EngineConfig::default(),
        )
        .unwrap();

        let (answer, _) = engine.run_turn("nouvelle question", |_| {}).await.unwrap();
        assert_eq!(answer, "nouvelle réponse");
        assert_eq!(*seen_history.lock().unwrap(), restored);
        assert_eq!(*seen_input.lock().unwrap(), "nouvelle question");
        assert_eq!(engine.history().messages().len(), 5);
        assert_eq!(
            engine.history().messages()[3],
            message(ConversationRole::User, "nouvelle question")
        );
        assert_eq!(
            engine.history().messages()[4],
            message(ConversationRole::Assistant, "nouvelle réponse")
        );

        let invalid = SessionHistory::from_messages(vec![
            message(ConversationRole::System, "S1"),
            message(ConversationRole::System, "S2"),
        ])
        .unwrap_err();
        assert_eq!(invalid, HistoryError::UnexpectedSystem(1));
        let invalid_engine = TacetEngine::with_history(
            RestoredHistoryProvider {
                seen_history,
                seen_input,
            },
            SessionHistory::new(),
            Vec::new(),
            EngineConfig::default(),
        );
        assert_eq!(invalid_engine.err(), Some(HistoryError::Empty));
    }
}
