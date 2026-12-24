//! View-model formatting for the static French frontend.
//!
//! Every string here is plain text data. The frontend renders these fields with
//! DOM text nodes (`textContent`), never as HTML.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::{
    DEFAULT_ARCHIVE_LIMIT, DEFAULT_METRICS_LIMIT, DEFAULT_SESSIONS_LIMIT, MAX_ARCHIVE_LIMIT,
    MAX_METRICS_LIMIT, MAX_SESSIONS_LIMIT,
};
use crate::config::ApiConfig;
use crate::error::DashboardError;
use crate::models::{
    ArchivePage, ArchivedTurnDto, HealthSnapshot, MessageDto, MetricsPage, MetricsSummary,
    SchedulerHealth, SessionDetail, SessionsPage, StreamEnvelope,
};

/// Characters shown before a permanent message is collapsed.
pub const MESSAGE_PREVIEW_CHARS: usize = 600;
/// Characters shown before an archived entry body is collapsed.
pub const ARCHIVE_BODY_PREVIEW_CHARS: usize = 800;
/// Characters shown for an unrecognized archive payload fallback.
pub const ARCHIVE_FALLBACK_PREVIEW_CHARS: usize = 400;
/// Maximum archived entries rendered for one turn.
pub const MAX_ARCHIVE_ENTRIES_PER_TURN: usize = 100;
/// Maximum archived turns rendered in one page view.
pub const MAX_ARCHIVE_TURNS_VIEW: usize = 100;
/// Maximum permanent messages rendered in one session detail view.
pub const MAX_SESSION_MESSAGES_VIEW: usize = 1000;
/// Maximum sessions rendered in one list page view.
pub const MAX_SESSIONS_VIEW: usize = 200;
/// Maximum metric rows rendered in one metrics view.
pub const MAX_METRICS_ROWS_VIEW: usize = 200;
/// Maximum live events retained in memory / DOM by the dashboard.
pub const MAX_LIVE_EVENTS: usize = 500;
/// Recommended health refresh interval shown in the UI.
pub const HEALTH_REFRESH_HINT_SECS: u64 = 15;

pub const ARCHIVE_NOTICE: &str = "Les tours archivés sont des données d'audit hors contexte. Le contenu brut complet du vault peut avoir expiré ou être indisponible : seule la prévisualisation renvoyée par l'API est affichée.";
pub const VAULT_EXPIRY_NOTE: &str = "Le payload brut complet du vault peut être expiré ou indisponible ; seule la prévisualisation bornée est affichée.";
pub const EMPTY_SESSIONS_MESSAGE: &str = "Aucune session pour le moment.";
pub const EMPTY_MESSAGES_MESSAGE: &str = "Aucun message permanent dans cette session.";
pub const EMPTY_ARCHIVE_MESSAGE: &str = "Aucun tour archivé pour cette session.";
pub const EMPTY_METRICS_MESSAGE: &str = "Aucune métrique persistée pour cette session.";
pub const NO_SESSION_SELECTED_MESSAGE: &str =
    "Sélectionnez une session pour consulter ses messages, son archive et ses métriques.";

/// Plain text content with a collapsed preview and the full value for expand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextContent {
    pub full: String,
    pub preview: String,
    pub truncated: bool,
    pub total_chars: usize,
}

impl TextContent {
    pub fn from_text(text: &str, preview_limit: usize) -> Self {
        let total_chars = text.chars().count();
        let truncated = total_chars > preview_limit;
        let preview = if truncated {
            if preview_limit == 0 {
                String::new()
            } else {
                let mut short: String =
                    text.chars().take(preview_limit.saturating_sub(1)).collect();
                short.push('…');
                short
            }
        } else {
            text.to_string()
        };
        Self {
            full: text.to_string(),
            preview,
            truncated,
            total_chars,
        }
    }
}

// Formatting helpers shared by view builders and tests.

pub fn format_number(value: u64) -> String {
    let digits = value.to_string();
    let mut output = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            output.push(' ');
        }
        output.push(ch);
    }
    output
}

pub fn format_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.2} s", ms as f64 / 1000.0).replace('.', ",")
    }
}

pub fn format_timestamp(timestamp: i64) -> String {
    let days = timestamp.div_euclid(86_400);
    let seconds = timestamp.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

/// Howard Hinnant's civil-from-days conversion, valid for negative days too.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days.saturating_add(719_468);
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut short: String = text
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>();
    short.push('…');
    short
}

fn optional_timestamp(value: Option<i64>, missing: &str) -> String {
    value
        .map(format_timestamp)
        .unwrap_or_else(|| missing.to_string())
}

fn french_count(count: u64, singular: &str, plural: &str) -> String {
    if count <= 1 {
        format!("{} {}", format_number(count), singular)
    } else {
        format!("{} {}", format_number(count), plural)
    }
}

/// Configuration banner shown in the header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardConfigView {
    pub api_url: Option<String>,
    pub default_api_url: String,
    pub env_var: String,
    pub error: Option<String>,
}

pub fn config_view(config: Result<&ApiConfig, &DashboardError>) -> DashboardConfigView {
    let default_api_url = crate::config::DEFAULT_API_URL.to_string();
    let env_var = crate::config::API_URL_ENV.to_string();
    match config {
        Ok(config) => DashboardConfigView {
            api_url: Some(config.base_url().to_string()),
            default_api_url,
            env_var,
            error: None,
        },
        Err(error) => DashboardConfigView {
            api_url: None,
            default_api_url,
            env_var,
            error: Some(error.message.clone()),
        },
    }
}

/// Health panel view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerHealthView {
    pub enabled_jobs: usize,
    pub enabled_jobs_label: String,
    pub next_due_at: Option<i64>,
    pub next_due_at_label: String,
    pub last_run_at: Option<i64>,
    pub last_run_at_label: String,
    pub last_run_job_id: String,
    pub last_run_outcome: String,
    pub last_run_tokens: u64,
    pub last_run_tokens_label: String,
    pub max_turns_per_day: u64,
    pub max_turns_per_day_label: String,
    pub max_tokens_per_day: u64,
    pub max_tokens_per_day_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthView {
    pub state: String,
    pub state_label: String,
    pub pid: u32,
    pub started_at: i64,
    pub started_at_label: String,
    pub turns_completed: u64,
    pub turns_completed_label: String,
    pub turns_failed: u64,
    pub turns_failed_label: String,
    pub last_turn_at: Option<i64>,
    pub last_turn_at_label: String,
    pub scheduler: SchedulerHealthView,
    pub refresh_hint_seconds: u64,
}

pub fn health_state_label(state: &str) -> String {
    match state {
        "starting" => "Démarrage".to_string(),
        "ready" => "Prêt".to_string(),
        "busy" => "Occupé".to_string(),
        "shutting_down" => "Arrêt en cours".to_string(),
        "stopped" => "Arrêté".to_string(),
        other => format!("Inconnu ({})", truncate_label(other, 32)),
    }
}

fn scheduler_health_view(scheduler: &SchedulerHealth) -> SchedulerHealthView {
    SchedulerHealthView {
        enabled_jobs: scheduler.enabled_jobs,
        enabled_jobs_label: french_count(scheduler.enabled_jobs as u64, "job actif", "jobs actifs"),
        next_due_at: scheduler.next_due_at,
        next_due_at_label: optional_timestamp(scheduler.next_due_at, "aucune"),
        last_run_at: scheduler.last_run_at,
        last_run_at_label: optional_timestamp(scheduler.last_run_at, "jamais"),
        last_run_job_id: scheduler
            .last_run_job_id
            .as_deref()
            .map(|value| truncate_label(value, 80))
            .unwrap_or_else(|| "aucun".to_string()),
        last_run_outcome: scheduler
            .last_run_outcome
            .as_deref()
            .map(|value| truncate_label(value, 80))
            .unwrap_or_else(|| "aucun".to_string()),
        last_run_tokens: scheduler.last_run_tokens,
        last_run_tokens_label: format!("{} tokens", format_number(scheduler.last_run_tokens)),
        max_turns_per_day: scheduler.max_turns_per_day,
        max_turns_per_day_label: format!("{} tours", format_number(scheduler.max_turns_per_day)),
        max_tokens_per_day: scheduler.max_tokens_per_day,
        max_tokens_per_day_label: format!("{} tokens", format_number(scheduler.max_tokens_per_day)),
    }
}

pub fn health_view(snapshot: &HealthSnapshot) -> HealthView {
    HealthView {
        state: truncate_label(&snapshot.state, 40),
        state_label: health_state_label(&snapshot.state),
        pid: snapshot.pid,
        started_at: snapshot.started_at,
        started_at_label: format_timestamp(snapshot.started_at),
        turns_completed: snapshot.turns_completed,
        turns_completed_label: format_number(snapshot.turns_completed),
        turns_failed: snapshot.turns_failed,
        turns_failed_label: format_number(snapshot.turns_failed),
        last_turn_at: snapshot.last_turn_at,
        last_turn_at_label: optional_timestamp(snapshot.last_turn_at, "jamais"),
        scheduler: scheduler_health_view(&snapshot.scheduler),
        refresh_hint_seconds: HEALTH_REFRESH_HINT_SECS,
    }
}

/// Session list views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRowView {
    pub id: String,
    pub id_label: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub created_at_label: String,
    pub updated_at_label: String,
    pub message_count: u64,
    pub archived_count: u64,
    pub message_count_label: String,
    pub archived_count_label: String,
    pub summary_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionsPageView {
    pub limit: usize,
    pub next_before: Option<String>,
    pub sessions: Vec<SessionRowView>,
    pub count: usize,
    pub total_returned: usize,
    pub truncated: bool,
    pub has_more: bool,
    pub empty_message: Option<String>,
}

pub fn sessions_page_view(page: &SessionsPage) -> SessionsPageView {
    let total_returned = page.sessions.len();
    let limit = page.limit.min(MAX_SESSIONS_LIMIT);
    let truncated = total_returned > MAX_SESSIONS_VIEW;
    let sessions: Vec<SessionRowView> = page
        .sessions
        .iter()
        .take(MAX_SESSIONS_VIEW)
        .map(|session| {
            let message_label = french_count(session.message_count, "message", "messages");
            let archived_label =
                french_count(session.archived_count, "tour archivé", "tours archivés");
            SessionRowView {
                id: session.id.clone(),
                id_label: truncate_label(&session.id, 200),
                title: session.title.clone(),
                created_at: session.created_at,
                updated_at: session.updated_at,
                created_at_label: format_timestamp(session.created_at),
                updated_at_label: format_timestamp(session.updated_at),
                message_count: session.message_count,
                archived_count: session.archived_count,
                message_count_label: message_label.clone(),
                archived_count_label: archived_label.clone(),
                summary_label: format!("{message_label} · {archived_label}"),
            }
        })
        .collect();
    let count = sessions.len();
    SessionsPageView {
        limit,
        next_before: page.next_before.clone(),
        sessions,
        count,
        total_returned,
        truncated,
        has_more: page.next_before.is_some(),
        empty_message: if count == 0 {
            Some(EMPTY_SESSIONS_MESSAGE.to_string())
        } else {
            None
        },
    }
}

/// Session detail views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageView {
    pub position: u32,
    pub role: String,
    pub role_label: String,
    pub agent: Option<String>,
    pub created_at: i64,
    pub created_at_label: String,
    pub content: TextContent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDetailView {
    pub session_id: String,
    pub title: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub created_at_label: String,
    pub updated_at_label: String,
    pub messages: Vec<MessageView>,
    pub count: usize,
    pub total_messages: usize,
    pub truncated: bool,
    pub empty_message: Option<String>,
}

pub fn message_view(message: &MessageDto) -> MessageView {
    MessageView {
        position: message.position,
        role: message.role.as_str().to_string(),
        role_label: message.role.label_fr().to_string(),
        agent: message.agent.clone(),
        created_at: message.created_at,
        created_at_label: format_timestamp(message.created_at),
        content: TextContent::from_text(&message.content, MESSAGE_PREVIEW_CHARS),
    }
}

pub fn session_detail_view(detail: &SessionDetail) -> SessionDetailView {
    let mut messages: Vec<&MessageDto> = detail.messages.iter().collect();
    messages.sort_by_key(|message| message.position);
    let total_messages = messages.len();
    let truncated = total_messages > MAX_SESSION_MESSAGES_VIEW;
    let rendered: Vec<MessageView> = messages
        .into_iter()
        .take(MAX_SESSION_MESSAGES_VIEW)
        .map(message_view)
        .collect();
    let count = rendered.len();
    SessionDetailView {
        session_id: truncate_label(&detail.session.id, 200),
        title: detail.session.title.clone(),
        created_at: detail.session.created_at,
        updated_at: detail.session.updated_at,
        created_at_label: format_timestamp(detail.session.created_at),
        updated_at_label: format_timestamp(detail.session.updated_at),
        messages: rendered,
        count,
        total_messages,
        truncated,
        empty_message: if count == 0 {
            Some(EMPTY_MESSAGES_MESSAGE.to_string())
        } else {
            None
        },
    }
}

/// Archive and vaulted output views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveEntryView {
    pub index: usize,
    pub kind: String,
    pub kind_label: String,
    pub tool_name: String,
    pub call_id: String,
    pub body: TextContent,
    pub vault_id: Option<String>,
    pub vault_ref: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedTurnView {
    pub turn_index: u32,
    pub created_at: i64,
    pub created_at_label: String,
    pub entries: Vec<ArchiveEntryView>,
    pub total_entries: usize,
    pub entries_truncated: bool,
    pub malformed: bool,
    pub fallback: Option<TextContent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivePageView {
    pub session_id: String,
    pub limit: usize,
    pub next_before: Option<u32>,
    pub turns: Vec<ArchivedTurnView>,
    pub count: usize,
    pub total_turns: usize,
    pub truncated: bool,
    pub has_more: bool,
    pub notice: String,
    pub empty_message: Option<String>,
}

fn compact_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| "Contenu illisible".to_string())
}

fn string_field(object: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    match object.get(key) {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

fn vault_reference(value: Option<&Value>) -> Option<(String, String)> {
    match value {
        Some(Value::Number(number)) => number
            .as_u64()
            .map(|id| (id.to_string(), format!("vault#{id}"))),
        Some(Value::String(text)) if !text.is_empty() => {
            let short = truncate_label(text, 80);
            (short.clone(), format!("vault#{short}")).into()
        }
        _ => None,
    }
}

fn unknown_archive_entry(index: usize, entry: &Value) -> ArchiveEntryView {
    let body = compact_json(entry);
    ArchiveEntryView {
        index,
        kind: "unknown".to_string(),
        kind_label: "Entrée non reconnue".to_string(),
        tool_name: String::new(),
        call_id: String::new(),
        body: TextContent::from_text(&body, ARCHIVE_BODY_PREVIEW_CHARS),
        vault_id: None,
        vault_ref: None,
        note: Some("Structure d'entrée non reconnue ; contenu affiché en texte brut.".to_string()),
    }
}

fn archive_entry_view(index: usize, entry: &Value) -> ArchiveEntryView {
    let Some(object) = entry.as_object() else {
        return unknown_archive_entry(index, entry);
    };
    if let Some(Value::Object(request)) = object.get("ToolRequest") {
        let tool_name = truncate_label(
            &string_field(request, "tool_name").unwrap_or_else(|| "(outil inconnu)".to_string()),
            120,
        );
        let call_id = truncate_label(&string_field(request, "call_id").unwrap_or_default(), 120);
        let arguments = string_field(request, "arguments_json")
            .unwrap_or_else(|| "(arguments absents)".to_string());
        return ArchiveEntryView {
            index,
            kind: "request".to_string(),
            kind_label: "Demande d'outil".to_string(),
            tool_name,
            call_id,
            body: TextContent::from_text(&arguments, ARCHIVE_BODY_PREVIEW_CHARS),
            vault_id: None,
            vault_ref: None,
            note: None,
        };
    }
    if let Some(Value::Object(result)) = object.get("BoundedToolResult") {
        let tool_name = truncate_label(
            &string_field(result, "tool_name").unwrap_or_else(|| "(outil inconnu)".to_string()),
            120,
        );
        let call_id = truncate_label(&string_field(result, "call_id").unwrap_or_default(), 120);
        let preview = string_field(result, "preview_for_llm")
            .unwrap_or_else(|| "(aperçu absent)".to_string());
        let vault = vault_reference(result.get("vault_id"));
        let (vault_id, vault_ref) = match vault {
            Some((raw, reference)) => (Some(truncate_label(&raw, 80)), Some(reference)),
            None => (None, None),
        };
        let note = if vault_ref.is_some() {
            Some(VAULT_EXPIRY_NOTE.to_string())
        } else {
            None
        };
        return ArchiveEntryView {
            index,
            kind: "result".to_string(),
            kind_label: "Résultat borné".to_string(),
            tool_name,
            call_id,
            body: TextContent::from_text(&preview, ARCHIVE_BODY_PREVIEW_CHARS),
            vault_id,
            vault_ref,
            note,
        };
    }
    unknown_archive_entry(index, entry)
}

fn archived_turn_view(turn: &ArchivedTurnDto) -> ArchivedTurnView {
    let created_at_label = format_timestamp(turn.created_at);
    let entries_value = turn.payload.get("entries").and_then(Value::as_array);
    let Some(entries_value) = entries_value else {
        let fallback =
            TextContent::from_text(&compact_json(&turn.payload), ARCHIVE_FALLBACK_PREVIEW_CHARS);
        return ArchivedTurnView {
            turn_index: turn.turn_index,
            created_at: turn.created_at,
            created_at_label,
            entries: Vec::new(),
            total_entries: 0,
            entries_truncated: false,
            malformed: true,
            fallback: Some(fallback),
        };
    };
    let total_entries = entries_value.len();
    let entries: Vec<ArchiveEntryView> = entries_value
        .iter()
        .take(MAX_ARCHIVE_ENTRIES_PER_TURN)
        .enumerate()
        .map(|(index, entry)| archive_entry_view(index, entry))
        .collect();
    ArchivedTurnView {
        turn_index: turn.turn_index,
        created_at: turn.created_at,
        created_at_label,
        entries_truncated: total_entries > entries.len(),
        entries,
        total_entries,
        malformed: false,
        fallback: None,
    }
}

pub fn archive_page_view(page: &ArchivePage) -> ArchivePageView {
    let total_turns = page.archived_turns.len();
    let turns: Vec<ArchivedTurnView> = page
        .archived_turns
        .iter()
        .take(MAX_ARCHIVE_TURNS_VIEW)
        .map(archived_turn_view)
        .collect();
    let count = turns.len();
    ArchivePageView {
        session_id: truncate_label(&page.session_id, 200),
        limit: page.limit.min(MAX_ARCHIVE_LIMIT),
        next_before: page.next_before,
        turns,
        count,
        total_turns,
        truncated: total_turns > count,
        has_more: page.next_before.is_some(),
        notice: ARCHIVE_NOTICE.to_string(),
        empty_message: if count == 0 {
            Some(EMPTY_ARCHIVE_MESSAGE.to_string())
        } else {
            None
        },
    }
}

/// Metrics views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricRowView {
    pub turn_index: u32,
    pub created_at: i64,
    pub created_at_label: String,
    pub prompt_tokens: u32,
    pub prompt_tokens_label: String,
    pub completion_tokens: u32,
    pub completion_tokens_label: String,
    pub cached_tokens: u32,
    pub cached_tokens_label: String,
    pub total_tokens: u32,
    pub total_tokens_label: String,
    pub tool_calls_count: u32,
    pub tool_calls_label: String,
    pub raw_tool_chars: usize,
    pub raw_tool_chars_label: String,
    pub sent_tool_chars: usize,
    pub sent_tool_chars_label: String,
    pub saved_tool_chars: usize,
    pub saved_tool_chars_label: String,
    pub tool_rust_ms: u64,
    pub tool_rust_ms_label: String,
    pub llm_ms: u64,
    pub llm_ms_label: String,
    pub history_compactions: u32,
    pub history_compactions_label: String,
    pub history_compacted_chars: usize,
    pub history_compacted_chars_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricsPageView {
    pub session_id: String,
    pub limit: usize,
    pub rows: Vec<MetricRowView>,
    pub count: usize,
    pub total_rows: usize,
    pub truncated: bool,
    pub empty_message: Option<String>,
}

pub fn metric_row_view(row: &crate::models::MetricRowDto) -> MetricRowView {
    let summary = &row.summary;
    let saved_tool_chars = summary
        .raw_tool_chars
        .saturating_sub(summary.sent_tool_chars);
    MetricRowView {
        turn_index: row.turn_index,
        created_at: row.created_at,
        created_at_label: format_timestamp(row.created_at),
        prompt_tokens: summary.prompt_tokens,
        prompt_tokens_label: format_number(u64::from(summary.prompt_tokens)),
        completion_tokens: summary.completion_tokens,
        completion_tokens_label: format_number(u64::from(summary.completion_tokens)),
        cached_tokens: summary.cached_tokens,
        cached_tokens_label: format_number(u64::from(summary.cached_tokens)),
        total_tokens: summary.total_tokens,
        total_tokens_label: format_number(u64::from(summary.total_tokens)),
        tool_calls_count: summary.tool_calls_count,
        tool_calls_label: format_number(u64::from(summary.tool_calls_count)),
        raw_tool_chars: summary.raw_tool_chars,
        raw_tool_chars_label: format_number(summary.raw_tool_chars as u64),
        sent_tool_chars: summary.sent_tool_chars,
        sent_tool_chars_label: format_number(summary.sent_tool_chars as u64),
        saved_tool_chars,
        saved_tool_chars_label: format_number(saved_tool_chars as u64),
        tool_rust_ms: summary.tool_rust_ms,
        tool_rust_ms_label: format_duration_ms(summary.tool_rust_ms),
        llm_ms: summary.llm_ms,
        llm_ms_label: format_duration_ms(summary.llm_ms),
        history_compactions: summary.history_compactions,
        history_compactions_label: format_number(u64::from(summary.history_compactions)),
        history_compacted_chars: summary.history_compacted_chars,
        history_compacted_chars_label: format_number(summary.history_compacted_chars as u64),
    }
}

pub fn metrics_page_view(page: &MetricsPage) -> MetricsPageView {
    let mut rows: Vec<&crate::models::MetricRowDto> = page.metrics.iter().collect();
    rows.sort_by(|left, right| {
        right
            .turn_index
            .cmp(&left.turn_index)
            .then_with(|| right.created_at.cmp(&left.created_at))
    });
    let total_rows = rows.len();
    let rows: Vec<MetricRowView> = rows
        .into_iter()
        .take(MAX_METRICS_ROWS_VIEW)
        .map(metric_row_view)
        .collect();
    let count = rows.len();
    MetricsPageView {
        session_id: truncate_label(&page.session_id, 200),
        limit: page.limit.min(MAX_METRICS_LIMIT),
        rows,
        count,
        total_rows,
        truncated: total_rows > count,
        empty_message: if count == 0 {
            Some(EMPTY_METRICS_MESSAGE.to_string())
        } else {
            None
        },
    }
}

/// Live stream status badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamStatus {
    Connecting,
    Live,
    Reconnecting,
    Stopped,
}

impl StreamStatus {
    pub fn label_fr(self) -> &'static str {
        match self {
            Self::Connecting => "Connexion…",
            Self::Live => "En direct",
            Self::Reconnecting => "Reconnexion…",
            Self::Stopped => "Arrêté",
        }
    }
}

/// Formatted metric summary used in cards and in the live feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricsSummaryView {
    pub total_tokens: u32,
    pub total_tokens_label: String,
    pub prompt_completion_label: String,
    pub cached_label: String,
    pub tools_label: String,
    pub chars_label: String,
    pub durations_label: String,
    pub history_label: String,
}

pub fn metrics_summary_view(summary: &MetricsSummary) -> MetricsSummaryView {
    let saved = summary
        .raw_tool_chars
        .saturating_sub(summary.sent_tool_chars);
    let tool_word = if summary.tool_calls_count <= 1 {
        "outil"
    } else {
        "outils"
    };
    let history_label = if summary.history_compactions == 0 {
        "0 compaction".to_string()
    } else {
        format!(
            "{} compaction(s), {} car. réduits",
            format_number(u64::from(summary.history_compactions)),
            format_number(summary.history_compacted_chars as u64)
        )
    };
    MetricsSummaryView {
        total_tokens: summary.total_tokens,
        total_tokens_label: format!("{} tokens", format_number(u64::from(summary.total_tokens))),
        prompt_completion_label: format!(
            "{} prompt / {} complétion",
            format_number(u64::from(summary.prompt_tokens)),
            format_number(u64::from(summary.completion_tokens))
        ),
        cached_label: format!(
            "{} en cache",
            format_number(u64::from(summary.cached_tokens))
        ),
        tools_label: format!(
            "{} {tool_word}",
            format_number(u64::from(summary.tool_calls_count))
        ),
        chars_label: format!(
            "{} → {} caractères ({} économisés)",
            format_number(summary.raw_tool_chars as u64),
            format_number(summary.sent_tool_chars as u64),
            format_number(saved as u64)
        ),
        durations_label: format!(
            "Rust {} · LLM {}",
            format_duration_ms(summary.tool_rust_ms),
            format_duration_ms(summary.llm_ms)
        ),
        history_label,
    }
}

/// Event type label in French.
pub fn event_label_fr(event_type: &str) -> String {
    match event_type {
        "turn_started" => "Tour démarré".to_string(),
        "tool_started" => "Outil lancé".to_string(),
        "tool_completed" => "Outil terminé".to_string(),
        "scratchpad_purged" => "Brouillon purgé".to_string(),
        "history_compacted" => "Historique compacté".to_string(),
        "tool_budget_exhausted" => "Budget d'outils épuisé".to_string(),
        "answer_delta" => "Réponse en cours".to_string(),
        "turn_completed" => "Tour terminé".to_string(),
        "scheduler_run_finished" => "Job planifié terminé".to_string(),
        "browser_state_changed" => "Navigateur : état".to_string(),
        "browser_frame" => "Navigateur : aperçu".to_string(),
        other => format!("Événement {}", truncate_label(other, 48)),
    }
}

fn payload_str<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(Value::as_str)
}

fn payload_u64(payload: &Value, key: &str) -> Option<u64> {
    payload.get(key).and_then(Value::as_u64)
}

fn event_detail(payload: &Value, event_type: &str) -> Option<String> {
    match event_type {
        "tool_started" => payload_str(payload, "tool_name")
            .map(|name| format!("Outil : {}", truncate_label(name, 80))),
        "tool_completed" => {
            let name = payload_str(payload, "tool_name")
                .map(|name| truncate_label(name, 80))
                .unwrap_or_else(|| "(outil inconnu)".to_string());
            let duration = payload_u64(payload, "duration_ms").unwrap_or(0);
            let raw = payload_u64(payload, "raw_chars").unwrap_or(0);
            let sent = payload_u64(payload, "sent_chars").unwrap_or(0);
            let vault = payload
                .get("vault_id")
                .and_then(|value| vault_reference(Some(value)))
                .map(|(_, reference)| format!(" · {reference}"))
                .unwrap_or_default();
            Some(format!(
                "Outil : {name} · {} · {} → {} car.{vault}",
                format_duration_ms(duration),
                format_number(raw),
                format_number(sent)
            ))
        }
        "scratchpad_purged" => payload_u64(payload, "entries_cleared")
            .map(|entries| format!("{} entrée(s) libérée(s)", format_number(entries))),
        "history_compacted" => {
            let removed = payload_u64(payload, "removed").unwrap_or(0);
            let kept = payload_u64(payload, "kept").unwrap_or(0);
            Some(format!(
                "{} message(s) retiré(s), {} conservé(s)",
                format_number(removed),
                format_number(kept)
            ))
        }
        "tool_budget_exhausted" => payload_u64(payload, "calls_used")
            .map(|calls| format!("{} appel(s) utilisé(s)", format_number(calls))),
        "answer_delta" => payload_str(payload, "delta").map(str::to_string),
        "scheduler_run_finished" => {
            let job = payload_str(payload, "job_id")
                .map(|job| truncate_label(job, 80))
                .unwrap_or_else(|| "(job inconnu)".to_string());
            let outcome = payload_str(payload, "outcome")
                .map(|outcome| truncate_label(outcome, 40))
                .unwrap_or_else(|| "inconnu".to_string());
            let tokens = payload_u64(payload, "tokens").unwrap_or(0);
            let error = payload_str(payload, "error_code")
                .map(|code| format!(" · erreur {}", truncate_label(code, 48)))
                .unwrap_or_default();
            Some(format!(
                "Job {job} · {outcome} · {} tokens{error}",
                format_number(tokens)
            ))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveEventView {
    pub schema_version: u32,
    pub cursor: u64,
    pub cursor_label: String,
    pub timestamp: i64,
    pub time_label: String,
    pub session_id: String,
    pub event_type: String,
    pub event_label: String,
    pub detail: Option<String>,
    pub metrics: Option<MetricsSummaryView>,
    pub summary: String,
}

pub fn live_event_view(envelope: &StreamEnvelope) -> LiveEventView {
    let event_label = event_label_fr(&envelope.event_type);
    let detail = event_detail(&envelope.payload, &envelope.event_type);
    let metrics = envelope.metrics.as_ref().map(metrics_summary_view);
    let summary = metrics
        .as_ref()
        .map(|metrics| {
            format!(
                "{} · {} · {} · {}",
                metrics.total_tokens_label,
                metrics.prompt_completion_label,
                metrics.tools_label,
                metrics.durations_label
            )
        })
        .or_else(|| detail.clone())
        .unwrap_or_default();
    LiveEventView {
        schema_version: envelope.schema_version,
        cursor: envelope.cursor,
        cursor_label: format!("curseur {}", envelope.cursor),
        timestamp: envelope.timestamp,
        time_label: format_timestamp(envelope.timestamp),
        session_id: truncate_label(&envelope.session_id, 200),
        event_type: truncate_label(&envelope.event_type, 80),
        event_label,
        detail,
        metrics,
        summary,
    }
}

/// Event payload emitted by the Tauri shell to the frontend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LiveUpdate {
    Status {
        status: StreamStatus,
        label: String,
        paused: bool,
        buffered: usize,
        detail: Option<String>,
    },
    Event {
        event: Box<LiveEventView>,
        paused: bool,
        buffered: usize,
    },
    Notice {
        level: String,
        message: String,
        buffered: usize,
    },
}

/// Snapshot returned by `live_status` and pause/resume/stop commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveStatusView {
    pub status: StreamStatus,
    pub label: String,
    pub paused: bool,
    pub buffered: usize,
    pub last_error: Option<String>,
    pub running: bool,
}

impl Default for LiveStatusView {
    fn default() -> Self {
        Self {
            status: StreamStatus::Stopped,
            label: StreamStatus::Stopped.label_fr().to_string(),
            paused: false,
            buffered: 0,
            last_error: None,
            running: false,
        }
    }
}

/// Default page sizes exposed for the shell/tests.
pub fn default_page_sizes() -> (usize, usize, usize) {
    (
        DEFAULT_SESSIONS_LIMIT,
        DEFAULT_ARCHIVE_LIMIT,
        DEFAULT_METRICS_LIMIT,
    )
}
