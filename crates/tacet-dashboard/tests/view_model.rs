use serde_json::json;
use tacet_dashboard::config::ApiConfig;
use tacet_dashboard::error::DashboardError;
use tacet_dashboard::models::{
    ArchivePage, ArchivedTurnDto, HealthSnapshot, MessageDto, MessageRole, MetricRowDto,
    MetricsPage, MetricsSummary, SchedulerHealth, SessionDetail, SessionMeta, SessionSummary,
    SessionsPage, StreamEnvelope,
};
use tacet_dashboard::sse::parse_stream_envelope;
use tacet_dashboard::view::{
    archive_page_view, config_view, format_duration_ms, format_number, format_timestamp,
    health_view, live_event_view, message_view, metrics_page_view, metrics_summary_view,
    session_detail_view, sessions_page_view, LiveUpdate, StreamStatus, TextContent, ARCHIVE_NOTICE,
    EMPTY_ARCHIVE_MESSAGE, EMPTY_MESSAGES_MESSAGE, EMPTY_METRICS_MESSAGE, EMPTY_SESSIONS_MESSAGE,
    MAX_ARCHIVE_ENTRIES_PER_TURN, MAX_ARCHIVE_TURNS_VIEW, MAX_METRICS_ROWS_VIEW, MAX_SESSIONS_VIEW,
    MAX_SESSION_MESSAGES_VIEW, MESSAGE_PREVIEW_CHARS, VAULT_EXPIRY_NOTE,
};

const XSS_PAYLOAD: &str = "<script>alert('xss')</script><img src=x onerror=alert(1)>";

fn sample_summary() -> MetricsSummary {
    MetricsSummary {
        prompt_tokens: 1234,
        completion_tokens: 56,
        cached_tokens: 100,
        total_tokens: 1290,
        tool_calls_count: 2,
        raw_tool_chars: 5000,
        sent_tool_chars: 1200,
        tool_rust_ms: 1500,
        llm_ms: 250,
        history_compactions: 1,
        history_compacted_chars: 400,
    }
}

#[test]
fn formats_numbers_durations_and_utc_timestamps_deterministically() {
    assert_eq!(format_number(0), "0");
    assert_eq!(format_number(999), "999");
    assert_eq!(format_number(1000), "1 000");
    assert_eq!(format_number(1234567), "1 234 567");
    assert_eq!(format_duration_ms(0), "0 ms");
    assert_eq!(format_duration_ms(999), "999 ms");
    assert_eq!(format_duration_ms(1000), "1,00 s");
    assert_eq!(format_duration_ms(1250), "1,25 s");
    assert_eq!(format_timestamp(0), "1970-01-01 00:00:00 UTC");
    assert_eq!(format_timestamp(1_700_000_000), "2023-11-14 22:13:20 UTC");
    assert_eq!(format_timestamp(951_782_400), "2000-02-29 00:00:00 UTC");
}

#[test]
fn text_previews_truncate_on_character_boundaries_and_keep_full_text() {
    let short = TextContent::from_text("bonjour", 10);
    assert!(!short.truncated);
    assert_eq!(short.preview, "bonjour");
    assert_eq!(short.full, "bonjour");
    assert_eq!(short.total_chars, 7);

    let long = format!("{}émoji😀fin", "a".repeat(20));
    let preview = TextContent::from_text(&long, 10);
    assert!(preview.truncated);
    assert_eq!(preview.total_chars, long.chars().count());
    assert_eq!(preview.preview.chars().count(), 10);
    assert!(preview.preview.ends_with('…'));
    assert_eq!(preview.full, long);
    assert_eq!(preview.preview.chars().count(), 10);
    assert!(preview.preview.is_char_boundary(preview.preview.len()));

    let zero = TextContent::from_text("abc", 0);
    assert!(zero.truncated);
    assert!(zero.preview.is_empty());
    assert_eq!(zero.full, "abc");
}

#[test]
fn messages_are_sorted_by_position_and_use_french_role_labels() {
    let detail = SessionDetail {
        session: SessionMeta {
            id: "demo".to_string(),
            created_at: 1_700_000_000,
            updated_at: 1_700_000_002,
            title: None,
        },
        messages: vec![
            MessageDto {
                position: 2,
                role: MessageRole::Assistant,
                content: "réponse".to_string(),
                agent: None,
                created_at: 1_700_000_002,
            },
            MessageDto {
                position: 0,
                role: MessageRole::System,
                content: "système".to_string(),
                agent: None,
                created_at: 1_700_000_000,
            },
            MessageDto {
                position: 1,
                role: MessageRole::User,
                content: "question".to_string(),
                agent: None,
                created_at: 1_700_000_001,
            },
        ],
    };
    let view = session_detail_view(&detail);
    let positions: Vec<u32> = view
        .messages
        .iter()
        .map(|message| message.position)
        .collect();
    assert_eq!(positions, vec![0, 1, 2]);
    assert_eq!(view.messages[0].role, "system");
    assert_eq!(view.messages[0].role_label, "Système");
    assert_eq!(view.messages[1].role_label, "Utilisateur");
    assert_eq!(view.messages[2].role_label, "Assistant");
    assert_eq!(view.messages[2].content.preview, "réponse");
    assert_eq!(view.created_at_label, "2023-11-14 22:13:20 UTC");
    assert!(view.empty_message.is_none());

    let empty = session_detail_view(&SessionDetail {
        session: detail.session.clone(),
        messages: Vec::new(),
    });
    assert_eq!(empty.count, 0);
    assert_eq!(empty.empty_message.as_deref(), Some(EMPTY_MESSAGES_MESSAGE));
}

#[test]
fn message_preview_bound_and_cap_keep_large_payloads_safe() {
    let long = "x".repeat(MESSAGE_PREVIEW_CHARS + 100);
    let view = message_view(&MessageDto {
        position: 0,
        role: MessageRole::User,
        content: long.clone(),
        agent: None,
        created_at: 0,
    });
    assert!(view.content.truncated);
    assert_eq!(view.content.full, long);
    assert_eq!(view.content.preview.chars().count(), MESSAGE_PREVIEW_CHARS);

    let many: Vec<MessageDto> = (0..(MAX_SESSION_MESSAGES_VIEW + 5) as u32)
        .map(|position| MessageDto {
            position,
            role: MessageRole::User,
            content: format!("message {position}"),
            agent: None,
            created_at: i64::from(position),
        })
        .collect();
    let view = session_detail_view(&SessionDetail {
        session: SessionMeta {
            id: "huge".to_string(),
            created_at: 0,
            updated_at: 0,
            title: None,
        },
        messages: many,
    });
    assert_eq!(view.messages.len(), MAX_SESSION_MESSAGES_VIEW);
    assert!(view.truncated);
    assert_eq!(view.total_messages, MAX_SESSION_MESSAGES_VIEW + 5);
}

#[test]
fn sessions_page_formats_counts_and_caps_rendered_rows() {
    let page = SessionsPage {
        limit: 50,
        next_before: Some("1700000000:demo".to_string()),
        sessions: vec![SessionSummary {
            id: "demo".to_string(),
            created_at: 1_700_000_000,
            updated_at: 1_700_000_001,
            message_count: 5,
            archived_count: 1,
            title: None,
        }],
    };
    let view = sessions_page_view(&page);
    assert_eq!(view.count, 1);
    assert!(view.has_more);
    assert!(view.empty_message.is_none());
    assert_eq!(view.sessions[0].message_count_label, "5 messages");
    assert_eq!(view.sessions[0].archived_count_label, "1 tour archivé");
    assert_eq!(
        view.sessions[0].summary_label,
        "5 messages · 1 tour archivé"
    );

    let empty = sessions_page_view(&SessionsPage {
        limit: 50,
        next_before: None,
        sessions: Vec::new(),
    });
    assert_eq!(empty.empty_message.as_deref(), Some(EMPTY_SESSIONS_MESSAGE));
    assert!(!empty.has_more);

    let many = SessionsPage {
        limit: 50,
        next_before: None,
        sessions: (0..(MAX_SESSIONS_VIEW + 3))
            .map(|index| SessionSummary {
                id: format!("s-{index}"),
                created_at: 0,
                updated_at: 0,
                message_count: 0,
                archived_count: 0,
                title: None,
            })
            .collect(),
    };
    let capped = sessions_page_view(&many);
    assert_eq!(capped.sessions.len(), MAX_SESSIONS_VIEW);
    assert!(capped.truncated);
    assert_eq!(capped.total_returned, MAX_SESSIONS_VIEW + 3);
}

#[test]
fn session_row_keeps_raw_id_for_selection_and_truncates_display_label() {
    let long_id = "s".repeat(2048);
    let page = SessionsPage {
        limit: 50,
        next_before: None,
        sessions: vec![SessionSummary {
            id: long_id.clone(),
            created_at: 0,
            updated_at: 0,
            message_count: 1,
            archived_count: 0,
            title: None,
        }],
    };
    let view = sessions_page_view(&page);
    assert_eq!(view.sessions[0].id, long_id);
    assert_eq!(view.sessions[0].id_label.chars().count(), 200);
    assert!(view.sessions[0].id_label.ends_with('…'));
}

#[test]
fn archive_view_renders_requests_results_vault_and_expiry_notice_as_text() {
    let page = ArchivePage {
        session_id: "demo".to_string(),
        limit: 20,
        next_before: Some(3),
        archived_turns: vec![ArchivedTurnDto {
            turn_index: 3,
            created_at: 1_700_000_000,
            payload: json!({
                "entries": [
                    {"ToolRequest": {
                        "call_id": "call_1",
                        "tool_name": "list_files",
                        "arguments_json": XSS_PAYLOAD
                    }},
                    {"BoundedToolResult": {
                        "call_id": "call_1",
                        "tool_name": "list_files",
                        "preview_for_llm": format!("{} {}", "z".repeat(900), XSS_PAYLOAD),
                        "vault_id": 1
                    }}
                ]
            }),
        }],
    };
    let view = archive_page_view(&page);
    assert_eq!(view.notice, ARCHIVE_NOTICE);
    assert!(view.notice.contains("hors contexte"));
    assert!(view.notice.contains("expiré"));
    assert!(view.has_more);
    assert_eq!(view.turns.len(), 1);
    let turn = &view.turns[0];
    assert!(!turn.malformed);
    assert_eq!(turn.entries.len(), 2);
    assert_eq!(turn.entries[0].kind, "request");
    assert_eq!(turn.entries[0].kind_label, "Demande d'outil");
    assert_eq!(turn.entries[0].tool_name, "list_files");
    assert_eq!(turn.entries[0].call_id, "call_1");
    assert_eq!(turn.entries[0].body.full, XSS_PAYLOAD);
    assert_eq!(turn.entries[0].vault_ref, None);
    assert_eq!(turn.entries[1].kind, "result");
    assert_eq!(turn.entries[1].kind_label, "Résultat borné");
    assert_eq!(turn.entries[1].vault_ref.as_deref(), Some("vault#1"));
    assert_eq!(turn.entries[1].vault_id.as_deref(), Some("1"));
    assert_eq!(turn.entries[1].note.as_deref(), Some(VAULT_EXPIRY_NOTE));
    assert!(turn.entries[1].body.truncated);
    assert!(turn.entries[1].body.preview.starts_with("zzzz"));
    assert!(!turn.entries[1].body.preview.contains("<script>"));
    assert!(turn.entries[1].body.full.contains(XSS_PAYLOAD));
}

#[test]
fn archive_view_survives_malformed_payloads_and_enforces_display_caps() {
    let malformed = archive_page_view(&ArchivePage {
        session_id: "demo".to_string(),
        limit: 20,
        next_before: None,
        archived_turns: vec![
            ArchivedTurnDto {
                turn_index: 1,
                created_at: 0,
                payload: json!(format!("pas un objet {XSS_PAYLOAD}")),
            },
            ArchivedTurnDto {
                turn_index: 0,
                created_at: 0,
                payload: json!({"entries": "not-an-array"}),
            },
        ],
    });
    assert_eq!(malformed.turns.len(), 2);
    for turn in &malformed.turns {
        assert!(turn.malformed);
        assert!(turn.entries.is_empty());
        assert!(turn.fallback.is_some());
    }
    assert!(malformed.turns[0]
        .fallback
        .as_ref()
        .unwrap()
        .full
        .contains(XSS_PAYLOAD));

    let many_entries = json!({
        "entries": (0..(MAX_ARCHIVE_ENTRIES_PER_TURN + 5))
            .map(|index| json!({"ToolRequest": {
                "call_id": format!("c-{index}"),
                "tool_name": "read_file",
                "arguments_json": "{}"
            }}))
            .collect::<Vec<_>>()
    });
    let turns: Vec<ArchivedTurnDto> = (0..(MAX_ARCHIVE_TURNS_VIEW + 2))
        .map(|index| ArchivedTurnDto {
            turn_index: index as u32,
            created_at: 0,
            payload: many_entries.clone(),
        })
        .collect();
    let capped = archive_page_view(&ArchivePage {
        session_id: "demo".to_string(),
        limit: 20,
        next_before: None,
        archived_turns: turns,
    });
    assert_eq!(capped.turns.len(), MAX_ARCHIVE_TURNS_VIEW);
    assert!(capped.truncated);
    assert_eq!(capped.turns[0].entries.len(), MAX_ARCHIVE_ENTRIES_PER_TURN);
    assert!(capped.turns[0].entries_truncated);

    let unknown = archive_page_view(&ArchivePage {
        session_id: "demo".to_string(),
        limit: 20,
        next_before: None,
        archived_turns: vec![ArchivedTurnDto {
            turn_index: 0,
            created_at: 0,
            payload: json!({"entries": [{"Mystery": {"x": XSS_PAYLOAD}}]}),
        }],
    });
    assert_eq!(unknown.turns[0].entries[0].kind, "unknown");
    assert_eq!(
        unknown.turns[0].entries[0].kind_label,
        "Entrée non reconnue"
    );
    assert!(unknown.turns[0].entries[0].body.full.contains(XSS_PAYLOAD));

    let empty = archive_page_view(&ArchivePage {
        session_id: "demo".to_string(),
        limit: 20,
        next_before: None,
        archived_turns: Vec::new(),
    });
    assert_eq!(empty.empty_message.as_deref(), Some(EMPTY_ARCHIVE_MESSAGE));
}

#[test]
fn metrics_view_is_newest_first_with_readable_labels_and_caps() {
    let rows = vec![
        MetricRowDto {
            turn_index: 0,
            created_at: 1_700_000_000,
            summary: sample_summary(),
        },
        MetricRowDto {
            turn_index: 2,
            created_at: 1_700_000_002,
            summary: MetricsSummary {
                total_tokens: 999,
                ..sample_summary()
            },
        },
        MetricRowDto {
            turn_index: 1,
            created_at: 1_700_000_001,
            summary: MetricsSummary {
                total_tokens: 500,
                ..sample_summary()
            },
        },
    ];
    let view = metrics_page_view(&MetricsPage {
        session_id: "demo".to_string(),
        limit: 50,
        metrics: rows,
    });
    let order: Vec<u32> = view.rows.iter().map(|row| row.turn_index).collect();
    assert_eq!(order, vec![2, 1, 0]);
    let first = &view.rows[0];
    assert_eq!(first.total_tokens_label, "999");
    assert_eq!(first.prompt_tokens_label, "1 234");
    assert_eq!(first.completion_tokens_label, "56");
    assert_eq!(first.cached_tokens_label, "100");
    assert_eq!(first.tool_calls_label, "2");
    assert_eq!(first.raw_tool_chars_label, "5 000");
    assert_eq!(first.sent_tool_chars_label, "1 200");
    assert_eq!(first.saved_tool_chars, 3800);
    assert_eq!(first.saved_tool_chars_label, "3 800");
    assert_eq!(first.tool_rust_ms_label, "1,50 s");
    assert_eq!(first.llm_ms_label, "250 ms");
    assert_eq!(first.history_compactions_label, "1");
    assert_eq!(first.history_compacted_chars_label, "400");
    assert!(view.empty_message.is_none());

    let many = MetricsPage {
        session_id: "demo".to_string(),
        limit: 50,
        metrics: (0..(MAX_METRICS_ROWS_VIEW + 4))
            .map(|index| MetricRowDto {
                turn_index: index as u32,
                created_at: index as i64,
                summary: sample_summary(),
            })
            .collect(),
    };
    let capped = metrics_page_view(&many);
    assert_eq!(capped.rows.len(), MAX_METRICS_ROWS_VIEW);
    assert!(capped.truncated);
    assert_eq!(
        capped.rows[0].turn_index,
        (MAX_METRICS_ROWS_VIEW + 3) as u32
    );

    let empty = metrics_page_view(&MetricsPage {
        session_id: "demo".to_string(),
        limit: 50,
        metrics: Vec::new(),
    });
    assert_eq!(empty.empty_message.as_deref(), Some(EMPTY_METRICS_MESSAGE));
}

#[test]
fn health_view_formats_state_counts_and_scheduler_summary() {
    let snapshot = HealthSnapshot {
        pid: 4321,
        started_at: 1_700_000_000,
        state: "ready".to_string(),
        turns_completed: 1200,
        turns_failed: 3,
        last_turn_at: Some(1_700_000_010),
        scheduler: SchedulerHealth {
            enabled_jobs: 2,
            next_due_at: Some(1_700_000_020),
            last_run_at: Some(1_700_000_005),
            last_run_job_id: Some("daily-summary".to_string()),
            last_run_outcome: Some("success".to_string()),
            last_run_tokens: 1500,
            max_turns_per_day: 100,
            max_tokens_per_day: 1_000_000,
        },
    };
    let view = health_view(&snapshot);
    assert_eq!(view.state_label, "Prêt");
    assert_eq!(view.turns_completed_label, "1 200");
    assert_eq!(view.turns_failed_label, "3");
    assert_eq!(view.last_turn_at_label, "2023-11-14 22:13:30 UTC");
    assert_eq!(view.scheduler.enabled_jobs_label, "2 jobs actifs");
    assert_eq!(view.scheduler.next_due_at_label, "2023-11-14 22:13:40 UTC");
    assert_eq!(view.scheduler.last_run_job_id, "daily-summary");
    assert_eq!(view.scheduler.last_run_tokens_label, "1 500 tokens");
    assert_eq!(view.scheduler.max_tokens_per_day_label, "1 000 000 tokens");

    let never = HealthSnapshot {
        state: "busy".to_string(),
        last_turn_at: None,
        scheduler: SchedulerHealth {
            last_run_job_id: None,
            last_run_outcome: None,
            next_due_at: None,
            last_run_at: None,
            enabled_jobs: 0,
            last_run_tokens: 0,
            max_turns_per_day: 0,
            max_tokens_per_day: 0,
        },
        ..snapshot
    };
    let never_view = health_view(&never);
    assert_eq!(never_view.state_label, "Occupé");
    assert_eq!(never_view.last_turn_at_label, "jamais");
    assert_eq!(never_view.scheduler.next_due_at_label, "aucune");
    assert_eq!(never_view.scheduler.last_run_job_id, "aucun");
    assert_eq!(never_view.scheduler.enabled_jobs_label, "0 job actif");
}

#[test]
fn live_event_views_prefer_metrics_and_bound_untrusted_labels() {
    let envelope: StreamEnvelope = parse_stream_envelope(
        &json!({
            "schema_version": 1,
            "cursor": 42,
            "timestamp": 1_700_000_000,
            "session_id": format!("demo-{XSS_PAYLOAD}-{}", "x".repeat(250)),
            "type": "turn_completed",
            "final_answer": XSS_PAYLOAD,
            "metrics": sample_summary()
        })
        .to_string(),
    )
    .unwrap();
    let view = live_event_view(&envelope);
    assert_eq!(view.event_label, "Tour terminé");
    assert_eq!(view.cursor_label, "curseur 42");
    assert_eq!(view.time_label, "2023-11-14 22:13:20 UTC");
    assert_eq!(view.session_id.chars().count(), 200);
    assert!(view.metrics.is_some());
    assert!(view.summary.contains("1 290 tokens"));
    let metrics = metrics_summary_view(&sample_summary());
    assert_eq!(metrics.total_tokens_label, "1 290 tokens");
    assert_eq!(
        metrics.prompt_completion_label,
        "1 234 prompt / 56 complétion"
    );
    assert_eq!(metrics.cached_label, "100 en cache");
    assert_eq!(metrics.tools_label, "2 outils");
    assert_eq!(
        metrics.chars_label,
        "5 000 → 1 200 caractères (3 800 économisés)"
    );
    assert_eq!(metrics.durations_label, "Rust 1,50 s · LLM 250 ms");
    assert_eq!(metrics.history_label, "1 compaction(s), 400 car. réduits");

    let tool_event = live_event_view(
        &parse_stream_envelope(
            &json!({
                "schema_version": 1,
                "cursor": 2,
                "timestamp": 0,
                "session_id": "demo",
                "type": "tool_completed",
                "tool_name": format!("list_files{XSS_PAYLOAD}"),
                "duration_ms": 12,
                "raw_chars": 500,
                "sent_chars": 100,
                "vault_id": 3
            })
            .to_string(),
        )
        .unwrap(),
    );
    assert_eq!(tool_event.event_label, "Outil terminé");
    let detail = tool_event.detail.unwrap();
    assert!(detail.contains("list_files"));
    assert!(detail.contains("vault#3"));
    assert!(detail.contains("500 → 100 car."));
    assert_eq!(tool_event.summary, detail);

    let unknown = live_event_view(
        &parse_stream_envelope(
            &json!({
                "schema_version": 1,
                "cursor": 3,
                "timestamp": 0,
                "session_id": "demo",
                "type": format!("custom_{}", "x".repeat(100))
            })
            .to_string(),
        )
        .unwrap(),
    );
    assert!(unknown.event_label.starts_with("Événement custom_"));
    assert!(unknown.event_label.chars().count() <= 60);
}

#[test]
fn live_update_serialization_matches_frontend_contract() {
    let status = LiveUpdate::Status {
        status: StreamStatus::Live,
        label: "En direct".to_string(),
        paused: false,
        buffered: 0,
        detail: None,
    };
    let value = serde_json::to_value(&status).unwrap();
    assert_eq!(value["kind"], "status");
    assert_eq!(value["status"], "live");
    assert_eq!(value["label"], "En direct");
    assert_eq!(value["paused"], false);

    let notice = LiveUpdate::Notice {
        level: "error".to_string(),
        message: "Erreur française".to_string(),
        buffered: 2,
    };
    let value = serde_json::to_value(&notice).unwrap();
    assert_eq!(value["kind"], "notice");
    assert_eq!(value["level"], "error");
}

#[test]
fn config_view_surfaces_clear_french_error_or_url() {
    let config = ApiConfig::parse("http://127.0.0.1:7878").unwrap();
    let ok = config_view(Ok(&config));
    assert_eq!(ok.api_url.as_deref(), Some("http://127.0.0.1:7878"));
    assert_eq!(ok.env_var, "TACET_DASHBOARD_API_URL");
    assert_eq!(ok.default_api_url, "http://127.0.0.1:7878");
    assert!(ok.error.is_none());

    let error = DashboardError::invalid_config("Adresse API refusée");
    let err = config_view(Err(&error));
    assert!(err.api_url.is_none());
    assert_eq!(err.error.as_deref(), Some("Adresse API refusée"));
}
