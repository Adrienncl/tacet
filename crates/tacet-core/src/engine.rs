//! Core loop of the Tacet engine (`TacetEngine`).
//! Enforces the 4 Golden Rules:
//! - `TurnScratchpad` purged as soon as the final answer is produced.
//! - Every tool output goes through `enforce_output_budget` + `OutputVault`.
//! - Exact measurement of tokens and milliseconds in `TurnMetrics`.
//! - Interface-agnostic `EngineEvent` emission.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::cancellation::CancellationToken;
use crate::context::{
    estimate_tokens, tokens_to_chars, ContextBudget, DEFAULT_CONTEXT_TOKEN_BUDGET,
};
use crate::events::EngineEvent;
use crate::llm::{contains_tool_call_markup, LlmProvider, LlmTurnOutput};
use crate::memory::{
    ArchivedTurn, HistoryError, OutputVault, ScratchpadEntry, SessionHistory, TurnScratchpad,
    VaultId,
};
use crate::metrics::TurnMetrics;
use crate::permissions::{AllowAllGate, ToolPermissionDecision, ToolPermissionGate};
use crate::tool::{enforce_output_budget, BoundedOutput, Tool, ToolSpec};

/// Default number of finished turns kept out of context for audit/UI.
pub const DEFAULT_MAX_ARCHIVED_TURNS: usize = 32;
/// Default heap budget (bytes) of the out-of-context archive of finished turns.
pub const DEFAULT_MAX_ARCHIVED_BYTES: usize = 8 * 1024 * 1024;
/// Error string returned when a turn is stopped through its cancellation token.
pub const TURN_CANCELLED: &str = "turn cancelled";
/// Stable prefix of typed anti-loop budget failures returned by the engine.
pub const BUDGET_EXCEEDED_MARKER: &str = "TACET_BUDGET_EXCEEDED:";
/// Default per-turn wall-clock cap in seconds (`None` disables it).
pub const DEFAULT_MAX_TURN_SECS: u64 = 300;
/// Default maximum network tool calls per turn (`None` disables it).
pub const DEFAULT_MAX_NETWORK_CALLS: usize = 10;
/// Default maximum automatic retry/repair attempts (`0` disables retries).
pub const DEFAULT_MAX_RETRIES: usize = 1;

/// Anti-loop quota that stopped a turn with a typed failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetLimit {
    WallClock,
    NetworkCalls,
    Retries,
}

impl BudgetLimit {
    pub fn code(self) -> &'static str {
        match self {
            Self::WallClock => "wall_clock",
            Self::NetworkCalls => "network_calls",
            Self::Retries => "retries",
        }
    }

    /// Fixed, bounded, secret-free error text for this quota.
    pub fn error(self, limit: u64) -> String {
        format!(
            "{BUDGET_EXCEEDED_MARKER} {} limit reached (limit: {limit})",
            self.code()
        )
    }
}

/// Returns true when `err` is a typed anti-loop budget failure from the engine.
pub fn is_budget_exceeded_error(err: &str) -> bool {
    err.starts_with(BUDGET_EXCEEDED_MARKER)
}

enum LimitedAwait<T> {
    Completed(T),
    Cancelled,
    TimedOut,
}

/// Awaits `future` cooperatively against cancellation and the turn deadline.
async fn await_turn_future<T, F: Future<Output = T>>(
    cancellation: &CancellationToken,
    deadline: Option<tokio::time::Instant>,
    future: F,
) -> LimitedAwait<T> {
    match deadline {
        Some(deadline) => tokio::select! {
            biased;
            _ = cancellation.cancelled() => LimitedAwait::Cancelled,
            _ = tokio::time::sleep_until(deadline) => LimitedAwait::TimedOut,
            output = future => LimitedAwait::Completed(output),
        },
        None => match cancellation.run_until_cancelled(future).await {
            Some(output) => LimitedAwait::Completed(output),
            None => LimitedAwait::Cancelled,
        },
    }
}
/// Write-like tools whose executed arguments are replaced by a compact valid
/// JSON summary in the model-facing transcript (full arguments stay archived).
const WRITE_FILE_TOOL_NAME: &str = "write_file";
const EDIT_FILE_TOOL_NAME: &str = "edit_file";
/// Hard cap on the compact model-facing write arguments projection.
pub const MAX_WRITE_MODEL_ARGUMENTS_CHARS: usize = 512;
const MAX_WRITE_PATH_CHARS: usize = 120;
const MAX_WRITE_ERROR_CHARS: usize = 160;

fn is_write_like_tool(tool_name: &str) -> bool {
    matches!(tool_name, WRITE_FILE_TOOL_NAME | EDIT_FILE_TOOL_NAME)
}

fn bounded_write_path(arguments_json: &str) -> String {
    let path = serde_json::from_str::<Value>(arguments_json)
        .ok()
        .and_then(|value| value.get("path").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| "<unknown>".to_string());
    truncate_chars(path, MAX_WRITE_PATH_CHARS)
}

fn bounded_write_projection(tool_name: &str, path: &str, field: &str, message: &str) -> String {
    let serialized = serde_json::json!({
        "path": path,
        field: message,
    })
    .to_string();
    if serialized.chars().count() <= MAX_WRITE_MODEL_ARGUMENTS_CHARS {
        return serialized;
    }
    // Keep the serialized form valid JSON and bounded even with heavy escaping.
    let shorter = serde_json::json!({
        "path": truncate_chars(path.to_string(), 40),
        field: truncate_chars(message.to_string(), 200),
    })
    .to_string();
    if shorter.chars().count() <= MAX_WRITE_MODEL_ARGUMENTS_CHARS {
        shorter
    } else {
        serde_json::json!({
            "tool": tool_name,
            "summary": "write arguments summarized",
        })
        .to_string()
    }
}

/// Compact success projection for an executed write-like call:
/// `{"path":"...","summary":"wrote N bytes to ..."}` or
/// `{"path":"...","summary":"edited ... (N -> M bytes)"}`.
fn write_success_projection(tool_name: &str, arguments_json: &str) -> String {
    let value = serde_json::from_str::<Value>(arguments_json).ok();
    let path = bounded_write_path(arguments_json);
    let summary = if tool_name == EDIT_FILE_TOOL_NAME {
        let old_bytes = value
            .as_ref()
            .and_then(|v| v.get("old_text"))
            .and_then(Value::as_str)
            .map(str::len)
            .unwrap_or(0);
        let new_bytes = value
            .as_ref()
            .and_then(|v| v.get("new_text"))
            .and_then(Value::as_str)
            .map(str::len)
            .unwrap_or(0);
        format!("edited {path} ({old_bytes} -> {new_bytes} bytes)")
    } else {
        let bytes = value
            .as_ref()
            .and_then(|v| v.get("content"))
            .and_then(Value::as_str)
            .map(str::len)
            .unwrap_or(0);
        format!("wrote {bytes} bytes to {path}")
    };
    bounded_write_projection(tool_name, &path, "summary", &summary)
}

/// Compact failure projection for a failed write-like call. It never includes
/// the original content, only the bounded error-oriented summary.
fn write_failure_projection(tool_name: &str, arguments_json: &str, raw_output: &str) -> String {
    let path = bounded_write_path(arguments_json);
    let fallback = format!("{tool_name} failed");
    let first_line = raw_output.lines().next().unwrap_or(&fallback);
    let detail = truncate_chars(first_line.to_string(), MAX_WRITE_ERROR_CHARS);
    let summary = format!("{tool_name} failed: {detail}");
    bounded_write_projection(tool_name, &path, "error", &summary)
}

fn tool_output_is_error(raw_output: &str) -> bool {
    raw_output.starts_with("ERREUR OUTIL ") || raw_output.starts_with("ERREUR:")
}
/// Prepended to a `read_vault` answer that had to be clamped to the preview budget.
/// The text is constant so its length can be reserved before rendering the slice.
const READ_VAULT_CLAMP_NOTICE: &str =
    "[read_vault: request clamped to the preview budget; continue with start_line/offset_chars]\n";

/// Instruction attached only to the single forced-synthesis retry performed when
/// the provider answers the tool-less synthesis with raw tool-call markup. It is
/// sent as a one-off message and never written to `SessionHistory`.
pub(crate) const FORCED_SYNTHESIS_RETRY_INSTRUCTION: &str =
    "Réponds maintenant à l'utilisateur en texte brut, en te fondant sur les résultats déjà obtenus. N'appelle aucun outil et ne recopie aucun markup d'appel d'outil.";

/// Why the main loop stopped, so the failure path reports the real budget
/// instead of always blaming `max_steps`.
#[derive(Debug, Clone, Copy)]
enum BudgetStop {
    Steps { max_steps: usize },
    ToolCalls { used: usize },
}

impl BudgetStop {
    fn describe(self) -> String {
        match self {
            Self::Steps { max_steps } => format!("Budget de {max_steps} étapes épuisé"),
            Self::ToolCalls { used } => format!("Budget de {used} appels d'outil épuisé"),
        }
    }

    /// One-off instruction attached to the forced-synthesis completion. It states
    /// the exact budget reached and that no tool is available anymore, so the model
    /// answers from what it already gathered instead of claiming tools are down.
    /// Never written to `SessionHistory`.
    fn forced_synthesis_instruction(self) -> String {
        format!(
            "{} : aucun outil n'est plus disponible. Réponds maintenant à l'utilisateur en texte brut à partir des éléments déjà recueillis, sans appeler d'outil ni recopier de markup d'appel d'outil. Si la tâche n'est pas terminée, dis-le et résume ce qui reste à faire.",
            self.describe()
        )
    }
}

/// Short deterministic footer appended to each newly produced tool result so the
/// model sees the remaining budget without rewriting older scratchpad entries.
fn budget_footer(steps_remaining: usize, calls_remaining: Option<usize>) -> String {
    if calls_remaining == Some(0) {
        return "\n[tool budget: last call - no tools remain after this result; answer now with what you gathered]".to_string();
    }
    if steps_remaining == 0 {
        return "\n[tool budget: last step - no tools remain after this result; answer now with what you gathered]".to_string();
    }
    let step_word = if steps_remaining == 1 {
        "step"
    } else {
        "steps"
    };
    match calls_remaining {
        Some(calls) => {
            let call_word = if calls == 1 { "call" } else { "calls" };
            format!(
                "\n[tool budget: {steps_remaining} {step_word} left, {calls} tool {call_word} left]"
            )
        }
        None => format!("\n[tool budget: {steps_remaining} {step_word} left]"),
    }
}

/// Number of already-served `read_vault` answers per vault that still carry the
/// detailed notice; later repeats get a terse constant notice.
const MAX_VAULT_REPEAT_NOTICES: usize = 3;
/// Upper bound (characters) of the per-result read metadata appended to `read_vault`.
const MAX_VAULT_METADATA_CHARS: usize = 220;
/// Served intervals listed explicitly before collapsing the rest into a count.
const MAX_DISPLAYED_RANGES: usize = 4;

/// Sorted, disjoint, half-open integer intervals; used only for the per-turn
/// read coverage state of the active turn.
#[derive(Debug, Default, Clone)]
struct RangeSet {
    ranges: Vec<(usize, usize)>,
}

impl RangeSet {
    fn add(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        self.ranges.push((start, end));
        self.ranges.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(self.ranges.len());
        for (s, e) in self.ranges.drain(..) {
            if let Some(last) = merged.last_mut() {
                if s <= last.1 {
                    last.1 = last.1.max(e);
                    continue;
                }
            }
            merged.push((s, e));
        }
        self.ranges = merged;
    }

    fn covers(&self, start: usize, end: usize) -> bool {
        start >= end || self.ranges.iter().any(|&(a, b)| a <= start && b >= end)
    }

    fn is_complete(&self, total: usize) -> bool {
        total > 0 && self.covers(0, total)
    }

    /// Portions of `[start, end)` not served yet, in ascending order.
    fn uncovered(&self, start: usize, end: usize) -> Vec<(usize, usize)> {
        if start >= end {
            return Vec::new();
        }
        let mut gaps = Vec::new();
        let mut cursor = start;
        for &(a, b) in &self.ranges {
            if b <= cursor {
                continue;
            }
            if a >= end {
                break;
            }
            if a > cursor {
                gaps.push((cursor, a.min(end)));
            }
            cursor = cursor.max(b);
            if cursor >= end {
                break;
            }
        }
        if cursor < end {
            gaps.push((cursor, end));
        }
        gaps
    }

    /// Portions of `[start, end)` already covered by this set.
    fn intersection(&self, start: usize, end: usize) -> Vec<(usize, usize)> {
        let mut hits = Vec::new();
        for &(a, b) in &self.ranges {
            let lo = a.max(start);
            let hi = b.min(end);
            if lo < hi {
                hits.push((lo, hi));
            }
        }
        hits
    }
}

/// Formats half-open intervals as inclusive ranges shifted by `offset` (1 for
/// 1-based lines, 0 for character offsets), listing a bounded number of them.
fn format_ranges(ranges: &[(usize, usize)], offset: usize) -> String {
    if ranges.is_empty() {
        return "none".to_string();
    }
    let mut parts: Vec<String> = ranges
        .iter()
        .take(MAX_DISPLAYED_RANGES)
        .map(|&(s, e)| format!("{}-{}", s + offset, e + offset - 1))
        .collect();
    if ranges.len() > MAX_DISPLAYED_RANGES {
        parts.push(format!("(+{} more)", ranges.len() - MAX_DISPLAYED_RANGES));
    }
    parts.join(",")
}

/// Source vault id requested by a `read_vault` call, if its arguments carry a
/// valid integer `vault_id`.
fn read_vault_source_id(arguments_json: &str) -> Option<VaultId> {
    let parsed: Value = serde_json::from_str(arguments_json).ok()?;
    parsed.get("vault_id").and_then(Value::as_u64).map(VaultId)
}

fn truncate_chars(text: String, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text;
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut truncated: String = text.chars().take(max_chars - 1).collect();
    truncated.push('…');
    truncated
}

fn sha256_prefix_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.chars().take(12).collect()
}

fn sha256_prefix(text: &str) -> String {
    sha256_prefix_bytes(text.as_bytes())
}

/// Splits the raw vault payload into one character span per `.lines()` line,
/// including the line terminator so full line coverage equals full content coverage.
fn line_char_spans(raw: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0usize;
    for segment in raw.split_inclusive('\n') {
        let end = start + segment.chars().count();
        spans.push((start, end));
        start = end;
    }
    spans
}

/// Per-vault coverage accumulated during the active turn only.
#[derive(Debug, Default, Clone)]
struct VaultTurnState {
    served_lines: RangeSet,
    served_chars: RangeSet,
    repeat_notices: usize,
}

/// Stable key of one observation inside a turn. File observations are keyed by
/// normalized path + file content hash + served range; every other output is
/// keyed by tool name + normalized arguments + digest of the served output.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ObservationKey {
    File {
        path: String,
        content_hash: String,
        range: String,
    },
    Output {
        tool_name: String,
        normalized_arguments: String,
        digest: String,
    },
}

/// Short reference label attached to a recorded observation.
#[derive(Debug, Clone)]
struct ObservationRecord {
    id: usize,
    call_id: String,
    call_number: usize,
    digest: String,
}

/// Turn-scoped observation registry. Lives in `ReadTurnState` inside `run_turn`
/// (dropped with the turn, never persisted or reused across turns).
#[derive(Debug, Default)]
struct ObservationRegistry {
    records: HashMap<ObservationKey, ObservationRecord>,
    next_id: usize,
    hits: u32,
    misses: u32,
}

impl ObservationRegistry {
    fn lookup(&self, key: &ObservationKey) -> Option<ObservationRecord> {
        self.records.get(key).cloned()
    }

    fn note_hit(&mut self) {
        self.hits += 1;
    }

    fn note_miss(&mut self) {
        self.misses += 1;
    }

    fn record(
        &mut self,
        key: ObservationKey,
        call_id: String,
        call_number: usize,
        digest: String,
    ) -> ObservationRecord {
        self.next_id += 1;
        let record = ObservationRecord {
            id: self.next_id,
            call_id,
            call_number,
            digest,
        };
        self.records.insert(key, record.clone());
        record
    }

    /// A successful write of `path` invalidates every file observation of its
    /// previous version, so the next read is served in full.
    fn invalidate_path(&mut self, path: &str) {
        self.records
            .retain(|key, _| !matches!(key, ObservationKey::File { path: p, .. } if p == path));
    }
}

/// Per-turn deduplication state: observation registry plus `read_vault` range
/// coverage. Created inside `run_turn`, so it is dropped with the turn and never
/// leaks into `SessionHistory` or a later turn.
#[derive(Debug, Default)]
struct ReadTurnState {
    observations: ObservationRegistry,
    vaults: HashMap<VaultId, VaultTurnState>,
}

/// Per-call context needed to detect observations and read vault pages.
struct ToolCallContext<'a> {
    read_state: &'a Mutex<ReadTurnState>,
    scratchpad: &'a TurnScratchpad,
    call_id: &'a str,
    call_number: usize,
}

fn normalize_path(raw_path: &str) -> String {
    std::fs::canonicalize(raw_path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| raw_path.to_string())
}

fn path_from_arguments(arguments_json: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(arguments_json).ok()?;
    let raw_path = parsed.get("path")?.as_str()?;
    Some(normalize_path(raw_path))
}

fn normalize_arguments(arguments_json: &str) -> String {
    serde_json::from_str::<Value>(arguments_json)
        .ok()
        .and_then(|value| serde_json::to_string(&value).ok())
        .unwrap_or_else(|| arguments_json.trim().to_string())
}

fn line_range_key(parsed: &Value) -> String {
    if let Some(tail) = parsed.get("tail_lines").and_then(Value::as_u64) {
        format!("tail:{tail}")
    } else {
        let start = parsed
            .get("start_line")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1);
        match parsed.get("max_lines").and_then(Value::as_u64) {
            Some(max) => format!("start:{start}:max:{max}"),
            None => format!("start:{start}:all"),
        }
    }
}

fn read_file_range_key(arguments_json: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(arguments_json).ok()?;
    Some(line_range_key(&parsed))
}

fn vault_range_key(arguments_json: &str, preview_budget: usize) -> Option<String> {
    let parsed: Value = serde_json::from_str(arguments_json).ok()?;
    if parsed.get("tail_lines").is_some()
        || parsed.get("start_line").is_some()
        || parsed.get("max_lines").is_some()
    {
        Some(line_range_key(&parsed))
    } else {
        let offset = parsed
            .get("offset_chars")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max = parsed
            .get("max_chars")
            .and_then(Value::as_u64)
            .unwrap_or(preview_budget as u64);
        Some(format!("chars:{offset}:max:{max}"))
    }
}

fn observation_hit_notice(tool_name: &str, record: &ObservationRecord) -> String {
    format!(
        "[{tool_name}: unchanged since observation {} (call {}, sha256 {}); already in context]",
        record.id, record.call_number, record.digest
    )
}

fn observation_vault_notice(
    tool_name: &str,
    record: &ObservationRecord,
    vault_id: VaultId,
    budget: usize,
) -> Option<String> {
    let hint = format!("read_vault(vault_id={})", vault_id.0);
    let full = format!(
        "[{tool_name}: unchanged since observation {} (call {}, sha256 {}); out of context ({vault_id}); {hint}]",
        record.id, record.call_number, record.digest
    );
    let truncated = truncate_chars(full, budget);
    if truncated.contains(&hint) {
        return Some(truncated);
    }
    let compact = format!("[{tool_name}: {vault_id}; {hint}]");
    (compact.chars().count() <= budget).then_some(compact)
}

/// How the observation's original result appears in the model-facing projection.
enum ObservationProjection {
    /// The full bounded preview is still visible to the model.
    InContext,
    /// The result was collapsed or omitted, but its vault entry is still usable.
    Vaulted(VaultId),
    /// The result left the model projection and cannot be retrieved from the vault.
    Unavailable,
}

/// Checks whether an observation's original result is still visible in the
/// projection actually sent to the model. An observation recorded in the same
/// parallel batch has no result entry yet: its full preview will be visible on
/// the next model step.
fn observation_projection(
    scratchpad: &TurnScratchpad,
    record: &ObservationRecord,
    vault: &OutputVault,
) -> ObservationProjection {
    for entry in scratchpad.entries() {
        if let ScratchpadEntry::BoundedToolResult {
            call_id,
            vault_id,
            model_reference,
            model_hidden,
            ..
        } = entry
        {
            if call_id == &record.call_id {
                if !*model_hidden && model_reference.is_none() {
                    return ObservationProjection::InContext;
                }
                return match vault_id.filter(|id| vault.raw_output(*id).is_some()) {
                    Some(id) => ObservationProjection::Vaulted(id),
                    None => ObservationProjection::Unavailable,
                };
            }
        }
    }
    ObservationProjection::InContext
}

fn sync_observation_metrics(read_state: &Mutex<ReadTurnState>, metrics: &mut TurnMetrics) {
    let state = read_state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    metrics.observation_hits = state.observations.hits;
    metrics.observation_misses = state.observations.misses;
}

/// Applies served ranges to a copy of the vault state (for building metadata
/// before committing the actual call coverage).
fn state_with_served(
    base: &VaultTurnState,
    is_line_mode: bool,
    served: &[(usize, usize)],
    line_spans: &[(usize, usize)],
) -> VaultTurnState {
    let mut next = base.clone();
    for &(s, e) in served {
        if is_line_mode {
            next.served_lines.add(s, e);
            for &(cs, ce) in line_spans.iter().take(e).skip(s) {
                next.served_chars.add(cs, ce);
            }
        } else {
            next.served_chars.add(s, e);
            for (idx, &(cs, ce)) in line_spans.iter().enumerate() {
                if next.served_chars.covers(cs, ce) {
                    next.served_lines.add(idx, idx + 1);
                }
            }
        }
    }
    next
}

fn commit_served(
    state: &mut VaultTurnState,
    is_line_mode: bool,
    served: &[(usize, usize)],
    line_spans: &[(usize, usize)],
) {
    let updated = state_with_served(state, is_line_mode, served, line_spans);
    state.served_lines = updated.served_lines;
    state.served_chars = updated.served_chars;
}

fn build_served_metadata(
    id: VaultId,
    is_line_mode: bool,
    already_served: &[(usize, usize)],
    served_new: &[(usize, usize)],
    state_after: &VaultTurnState,
    full_after: bool,
) -> String {
    let (label, offset) = if is_line_mode {
        ("lines", 1usize)
    } else {
        ("chars", 0usize)
    };
    let request_status = if already_served.is_empty() {
        "new".to_string()
    } else {
        format!(
            "overlap (already served {label} {})",
            format_ranges(already_served, offset)
        )
    };
    let all_served = if is_line_mode {
        state_after.served_lines.ranges.as_slice()
    } else {
        state_after.served_chars.ranges.as_slice()
    };
    let coverage = format_ranges(all_served, offset);
    let full_suffix = if full_after {
        "; all content served; do not read again"
    } else {
        ""
    };
    format!(
        "[vault#{id_num} served: {label} {coverage}; request {request_status}; call served {label} {}{full_suffix}]",
        format_ranges(served_new, offset),
        id_num = id.0
    )
}

fn already_served_notice(
    id: VaultId,
    is_line_mode: bool,
    state: &VaultTurnState,
    terse: bool,
) -> String {
    if terse {
        return format!(
            "[read_vault: {id} already served; repeat cap reached - do not read again]"
        );
    }
    let (label, offset, ranges) = if is_line_mode {
        ("lines", 1, state.served_lines.ranges.as_slice())
    } else {
        ("chars", 0, state.served_chars.ranges.as_slice())
    };
    format!(
        "[read_vault: already served - {id}; {label} {} already in context; do not read again]",
        format_ranges(ranges, offset)
    )
}

const READ_VAULT_SPEC: ToolSpec = ToolSpec {
    name: "read_vault",
    short_description: "Read slice or lines of vaulted output (vault#N).",
    parameters_json_schema: r#"{"type":"object","properties":{"vault_id":{"type":"integer"},"start_line":{"type":"integer"},"max_lines":{"type":"integer"},"tail_lines":{"type":"integer"},"offset_chars":{"type":"integer"},"max_chars":{"type":"integer"}},"required":["vault_id"]}"#,
};

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub max_steps: usize,
    /// Hard cap on tool calls per turn (parallel calls within one step each count).
    /// `None`: only `max_steps` bounds the turn.
    pub max_tool_calls: Option<usize>,
    /// Per-turn wall-clock cap in seconds. `None` (or `Some(0)`) disables it.
    pub max_turn_secs: Option<u64>,
    /// Maximum network tool calls per turn (`http_fetch` and network-enabled
    /// MCP tools). `None` (or `Some(0)`) disables it.
    pub max_network_calls: Option<usize>,
    /// Maximum automatic retry/repair attempts (`0` disables retries).
    pub max_retries: usize,
    /// Total context budget in estimated tokens (deterministic local estimate,
    /// ~4 chars/token). Split into system, history, working-context and answer
    /// shares by `crate::context::ContextBudget`.
    pub context_token_budget: usize,
    /// `OutputVault` retention: oldest entries are evicted first (FIFO).
    pub max_vault_entries: usize,
    pub max_vault_bytes: usize,
    /// Archive retention: the oldest finished turns are evicted first (FIFO).
    pub max_archived_turns: usize,
    pub max_archived_bytes: usize,
    /// Budget (chars) of the permanent `SessionHistory`. Between two turns, the
    /// oldest messages are folded into one summary while the history exceeds it.
    pub history_max_chars: usize,
    /// Most recent turns (user + assistant) that history compaction never touches.
    pub history_keep_recent_turns: usize,
}

impl EngineConfig {
    /// Default context split for this configuration, assuming the system prompt
    /// fits its reserved share. `TacetEngine::context_budget` uses the actual
    /// system prompt size.
    pub fn context_budget(&self) -> ContextBudget {
        ContextBudget::new(self.context_token_budget, 0)
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_steps: 25,
            max_tool_calls: None,
            max_turn_secs: Some(DEFAULT_MAX_TURN_SECS),
            max_network_calls: Some(DEFAULT_MAX_NETWORK_CALLS),
            max_retries: DEFAULT_MAX_RETRIES,
            context_token_budget: DEFAULT_CONTEXT_TOKEN_BUDGET,
            max_vault_entries: crate::memory::DEFAULT_MAX_VAULT_ENTRIES,
            max_vault_bytes: crate::memory::DEFAULT_MAX_VAULT_BYTES,
            max_archived_turns: DEFAULT_MAX_ARCHIVED_TURNS,
            max_archived_bytes: DEFAULT_MAX_ARCHIVED_BYTES,
            history_max_chars: crate::memory::DEFAULT_HISTORY_MAX_CHARS,
            history_keep_recent_turns: crate::memory::DEFAULT_HISTORY_KEEP_RECENT_TURNS,
        }
    }
}

pub struct TacetEngine<P: LlmProvider> {
    provider: P,
    history: SessionHistory,
    vault: OutputVault,
    tools: Vec<Box<dyn Tool>>,
    config: EngineConfig,
    permission_gate: Arc<dyn ToolPermissionGate>,
    archived_turns: Vec<ArchivedTurn>,
    archived_bytes: usize,
}

impl<P: LlmProvider> TacetEngine<P> {
    pub fn new(
        provider: P,
        system_prompt: impl Into<String>,
        tools: Vec<Box<dyn Tool>>,
        config: EngineConfig,
    ) -> Self {
        Self::from_parts(
            provider,
            SessionHistory::with_system_prompt(system_prompt),
            tools,
            config,
        )
    }

    /// Builds an engine from a restored permanent history.
    ///
    /// The history must start with exactly one `System` message followed by
    /// `User`/`Assistant` messages; malformed histories are rejected instead of
    /// prepending a second system prompt.
    pub fn with_history(
        provider: P,
        history: SessionHistory,
        tools: Vec<Box<dyn Tool>>,
        config: EngineConfig,
    ) -> Result<Self, HistoryError> {
        history.validate()?;
        Ok(Self::from_parts(provider, history, tools, config))
    }

    fn from_parts(
        provider: P,
        history: SessionHistory,
        tools: Vec<Box<dyn Tool>>,
        config: EngineConfig,
    ) -> Self {
        Self {
            provider,
            history,
            vault: OutputVault::with_limits(config.max_vault_entries, config.max_vault_bytes),
            tools,
            config,
            permission_gate: Arc::new(AllowAllGate),
            archived_turns: Vec::new(),
            archived_bytes: 0,
        }
    }

    /// Installs a custom headless permission gate checked before every tool call.
    pub fn with_permission_gate(mut self, gate: Arc<dyn ToolPermissionGate>) -> Self {
        self.permission_gate = gate;
        self
    }

    pub fn history(&self) -> &SessionHistory {
        &self.history
    }

    pub fn archived_turns(&self) -> &[ArchivedTurn] {
        &self.archived_turns
    }

    /// Heap bytes currently held by the out-of-context archive.
    pub fn archived_bytes(&self) -> usize {
        self.archived_bytes
    }

    pub fn vault_entries_count(&self) -> usize {
        self.vault.total_entries()
    }

    /// Heap bytes currently held by the `OutputVault`.
    pub fn vault_bytes(&self) -> usize {
        self.vault.total_bytes()
    }

    /// Runs a full task and returns the final answer plus its `TurnMetrics` ticket.
    pub async fn run_turn<F>(
        &mut self,
        user_input: &str,
        on_event: F,
    ) -> Result<(String, TurnMetrics), String>
    where
        F: FnMut(EngineEvent) + Send,
    {
        self.run_turn_with_cancellation(user_input, CancellationToken::new(), on_event)
            .await
    }

    /// Runs a turn that can be stopped cooperatively through `cancellation`.
    /// On cancellation the scratchpad is purged into the archive, `TurnCancelled`
    /// is emitted, and `SessionHistory` is left untouched.
    pub async fn run_turn_with_cancellation<F>(
        &mut self,
        user_input: &str,
        cancellation: CancellationToken,
        mut on_event: F,
    ) -> Result<(String, TurnMetrics), String>
    where
        F: FnMut(EngineEvent) + Send,
    {
        on_event(EngineEvent::TurnStarted {
            user_input: user_input.to_string(),
        });

        let mut scratchpad = TurnScratchpad::new();
        let mut metrics = TurnMetrics {
            context_token_budget: self.config.context_token_budget,
            ..TurnMetrics::default()
        };
        // A restored or older history may exceed the token-derived history share;
        // compact it before the first prompt so the whole prompt fits the budget.
        self.compact_history(&mut metrics, &mut on_event);
        let working_token_budget = self.working_token_budget();
        let mut budget_stop: Option<BudgetStop> = None;
        // Ephemeral per-turn read dedup state: dropped when this turn returns.
        let read_state = Mutex::new(ReadTurnState::default());
        let turn_limit_secs = self.config.max_turn_secs.filter(|&secs| secs > 0);
        let turn_deadline =
            turn_limit_secs.map(|secs| tokio::time::Instant::now() + Duration::from_secs(secs));
        let network_cap = self.config.max_network_calls.filter(|&cap| cap > 0);
        let mut network_calls_used = 0usize;
        let deadline_passed = |deadline: Option<tokio::time::Instant>| {
            deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
        };
        if cancellation.is_cancelled() {
            return self.cancel_turn(scratchpad, metrics, &read_state, &mut on_event);
        }
        if deadline_passed(turn_deadline) {
            return self.fail_turn_budget(
                scratchpad,
                metrics,
                &read_state,
                BudgetLimit::WallClock,
                turn_limit_secs.unwrap_or(0),
                &mut on_event,
            );
        }

        for step_index in 0..self.config.max_steps {
            if cancellation.is_cancelled() {
                return self.cancel_turn(scratchpad, metrics, &read_state, &mut on_event);
            }
            if deadline_passed(turn_deadline) {
                return self.fail_turn_budget(
                    scratchpad,
                    metrics,
                    &read_state,
                    BudgetLimit::WallClock,
                    turn_limit_secs.unwrap_or(0),
                    &mut on_event,
                );
            }
            if let Some(cap) = network_cap {
                if network_calls_used >= cap {
                    return self.fail_turn_budget(
                        scratchpad,
                        metrics,
                        &read_state,
                        BudgetLimit::NetworkCalls,
                        cap as u64,
                        &mut on_event,
                    );
                }
            }
            // Single token-budgeted working context: older results are already
            // compact references, the latest step's results stay full.
            scratchpad.fit_working_budget(working_token_budget, user_input, None, &mut self.vault);
            metrics.peak_working_context_tokens = metrics
                .peak_working_context_tokens
                .max(scratchpad.estimate_model_tokens(user_input, None));

            // Tool array stable from step 0 so the KV-cache prefix is never invalidated
            let specs = self.active_tool_specs();

            let llm_start = Instant::now();
            let response = {
                let mut delta_cb = |delta: &str| {
                    on_event(EngineEvent::AnswerDelta {
                        delta: delta.to_string(),
                    });
                };
                let streamed = await_turn_future(
                    &cancellation,
                    turn_deadline,
                    self.provider.complete_streaming(
                        &self.history,
                        user_input,
                        &scratchpad,
                        &specs,
                        None,
                        Some(&mut delta_cb),
                    ),
                )
                .await;
                match streamed {
                    LimitedAwait::Completed(response) => response?,
                    LimitedAwait::Cancelled => {
                        return self.cancel_turn(scratchpad, metrics, &read_state, &mut on_event);
                    }
                    LimitedAwait::TimedOut => {
                        return self.fail_turn_budget(
                            scratchpad,
                            metrics,
                            &read_state,
                            BudgetLimit::WallClock,
                            turn_limit_secs.unwrap_or(0),
                            &mut on_event,
                        );
                    }
                }
            };
            metrics.llm_ms += llm_start.elapsed().as_millis() as u64;
            metrics.prompt_tokens += response.usage.prompt_tokens;
            metrics.completion_tokens += response.usage.completion_tokens;
            metrics.cached_tokens += response.usage.cached_tokens;

            match response.output {
                LlmTurnOutput::FinalAnswer(answer) => {
                    sync_observation_metrics(&read_state, &mut metrics);
                    return Ok(self.finish_turn(
                        user_input,
                        answer,
                        scratchpad,
                        metrics,
                        &mut on_event,
                    ));
                }
                LlmTurnOutput::ToolCalls(calls) => {
                    // The step that just answered consumed every result currently
                    // in the scratchpad: collapse them to compact references while
                    // keeping the archive and vault data intact.
                    scratchpad.collapse_consumed_results(&mut self.vault);
                    // Call budget: one step may request several tools in parallel, so bounding
                    // steps does not bound calls. The request is truncated to what remains, and the
                    // turn is closed with a synthesis as soon as the budget is spent.
                    let calls = match self.config.max_tool_calls {
                        Some(cap) => {
                            let remaining = cap.saturating_sub(metrics.tool_calls_count as usize);
                            if remaining == 0 {
                                budget_stop = Some(BudgetStop::ToolCalls {
                                    used: metrics.tool_calls_count as usize,
                                });
                                break;
                            }
                            if calls.len() > remaining {
                                calls[..remaining].to_vec()
                            } else {
                                calls
                            }
                        }
                        None => calls,
                    };
                    // Network quota: keep only calls up to the remaining budget,
                    // stop at the first network call over it and fail the turn
                    // right after this batch without another model round-trip.
                    let mut network_cap_truncated = false;
                    let calls = match network_cap {
                        Some(cap) => {
                            let remaining = cap.saturating_sub(network_calls_used);
                            let mut kept = Vec::with_capacity(calls.len());
                            let mut network_kept = 0usize;
                            for call in calls {
                                if self.is_network_tool_name(&call.name) {
                                    if network_kept >= remaining {
                                        network_cap_truncated = true;
                                        break;
                                    }
                                    network_kept += 1;
                                }
                                kept.push(call);
                            }
                            kept
                        }
                        None => calls,
                    };
                    let budget_exhausted_after_step = self
                        .config
                        .max_tool_calls
                        .is_some_and(|cap| metrics.tool_calls_count as usize + calls.len() >= cap);

                    // Records every tool request of this step first. Write-like
                    // tools get a compact provisional model projection so their
                    // large content never consumes the working-context budget;
                    // the result loop replaces it with the final success/failure
                    // projection once the tool has executed.
                    for call in &calls {
                        scratchpad.record_request(&call.id, &call.name, &call.arguments_json);
                        if is_write_like_tool(&call.name) {
                            scratchpad.set_model_arguments(
                                &call.id,
                                write_success_projection(&call.name, &call.arguments_json),
                            );
                        }
                    }

                    // Split the working-context share left after existing entries
                    // across this step's calls, so each result fits its share and
                    // the rendered prompt stays inside the token budget.
                    let fixed_tokens = scratchpad.estimate_model_tokens(user_input, None);
                    let available_tokens = working_token_budget.saturating_sub(fixed_tokens);
                    let per_call_share_tokens = available_tokens / calls.len().max(1);
                    let calls_before_step = metrics.tool_calls_count as usize;
                    let steps_remaining = self.config.max_steps.saturating_sub(step_index + 1);
                    let footers_and_budgets: Vec<(String, usize)> = calls
                        .iter()
                        .enumerate()
                        .map(|(offset, call)| {
                            let calls_after = calls_before_step + offset + 1;
                            let calls_remaining = self
                                .config
                                .max_tool_calls
                                .map(|cap| cap.saturating_sub(calls_after));
                            let footer = budget_footer(steps_remaining, calls_remaining);
                            let result_tokens =
                                per_call_share_tokens.saturating_sub(estimate_tokens(&call.id));
                            let result_chars = tokens_to_chars(result_tokens);
                            let footer = if footer.chars().count() <= result_chars {
                                footer
                            } else {
                                String::new()
                            };
                            let content_budget =
                                result_chars.saturating_sub(footer.chars().count());
                            (footer, content_budget)
                        })
                        .collect();

                    // Check permissions sequentially so interactive gates prompt cleanly,
                    // then emit ToolStarted for allowed calls and ToolPermissionDenied for blocked ones.
                    let mut decisions: Vec<ToolPermissionDecision> =
                        Vec::with_capacity(calls.len());
                    for call in &calls {
                        let outcome = await_turn_future(
                            &cancellation,
                            turn_deadline,
                            self.permission_gate.check(&call.name, &call.arguments_json),
                        )
                        .await;
                        let decision = match outcome {
                            LimitedAwait::Completed(decision) => decision,
                            LimitedAwait::Cancelled => {
                                return self.cancel_turn(
                                    scratchpad,
                                    metrics,
                                    &read_state,
                                    &mut on_event,
                                );
                            }
                            LimitedAwait::TimedOut => {
                                return self.fail_turn_budget(
                                    scratchpad,
                                    metrics,
                                    &read_state,
                                    BudgetLimit::WallClock,
                                    turn_limit_secs.unwrap_or(0),
                                    &mut on_event,
                                );
                            }
                        };
                        match &decision {
                            ToolPermissionDecision::Allow => {
                                on_event(EngineEvent::ToolStarted {
                                    tool_name: call.name.clone(),
                                    arguments_json: call.arguments_json.clone(),
                                });
                            }
                            ToolPermissionDecision::Deny(reason) => {
                                on_event(EngineEvent::ToolPermissionDenied {
                                    tool_name: call.name.clone(),
                                    reason: reason.clone(),
                                });
                            }
                        }
                        decisions.push(decision);
                    }

                    let step_network_calls = calls
                        .iter()
                        .zip(decisions.iter())
                        .filter(|(call, decision)| {
                            matches!(decision, ToolPermissionDecision::Allow)
                                && self.is_network_tool_name(&call.name)
                        })
                        .count();
                    network_calls_used = network_calls_used.saturating_add(step_network_calls);

                    let step_start = Instant::now();
                    let raw_results: Vec<(String, u64)> = if calls.len() == 1 {
                        let c = &calls[0];
                        let out = match &decisions[0] {
                            ToolPermissionDecision::Deny(reason) => (
                                format!(
                                    "ERREUR: permission denied for tool `{}`: {reason}",
                                    c.name
                                ),
                                0,
                            ),
                            ToolPermissionDecision::Allow => {
                                let t0 = Instant::now();
                                let outcome = await_turn_future(
                                    &cancellation,
                                    turn_deadline,
                                    self.execute_tool(
                                        &c.name,
                                        &c.arguments_json,
                                        footers_and_budgets[0].1,
                                        ToolCallContext {
                                            read_state: &read_state,
                                            scratchpad: &scratchpad,
                                            call_id: &c.id,
                                            call_number: calls_before_step + 1,
                                        },
                                    ),
                                )
                                .await;
                                let res = match outcome {
                                    LimitedAwait::Completed(res) => res,
                                    LimitedAwait::Cancelled => {
                                        return self.cancel_turn(
                                            scratchpad,
                                            metrics,
                                            &read_state,
                                            &mut on_event,
                                        );
                                    }
                                    LimitedAwait::TimedOut => {
                                        return self.fail_turn_budget(
                                            scratchpad,
                                            metrics,
                                            &read_state,
                                            BudgetLimit::WallClock,
                                            turn_limit_secs.unwrap_or(0),
                                            &mut on_event,
                                        );
                                    }
                                };
                                (res, t0.elapsed().as_millis() as u64)
                            }
                        };
                        vec![out]
                    } else {
                        let engine_ref: &Self = &*self;
                        let read_state_ref = &read_state;
                        let futs: Vec<_> = calls
                            .iter()
                            .zip(decisions.iter())
                            .enumerate()
                            .map(|(offset, (c, decision))| {
                                let name = c.name.as_str();
                                let args = c.arguments_json.as_str();
                                let call_id = c.id.as_str();
                                let content_budget = footers_and_budgets[offset].1;
                                let call_number = calls_before_step + offset + 1;
                                let scratchpad_ref = &scratchpad;
                                let denied_reason = match decision {
                                    ToolPermissionDecision::Deny(r) => Some(r.clone()),
                                    ToolPermissionDecision::Allow => None,
                                };
                                Box::pin(async move {
                                    if let Some(reason) = denied_reason {
                                        return (
                                            format!("ERREUR: permission denied for tool `{name}`: {reason}"),
                                            0,
                                        );
                                    }
                                    let t0 = Instant::now();
                                    let out = engine_ref
                                        .execute_tool(
                                            name,
                                            args,
                                            content_budget,
                                            ToolCallContext {
                                                read_state: read_state_ref,
                                                scratchpad: scratchpad_ref,
                                                call_id,
                                                call_number,
                                            },
                                        )
                                        .await;
                                    (out, t0.elapsed().as_millis() as u64)
                                })
                                    as Pin<Box<dyn Future<Output = (String, u64)> + Send + '_>>
                            })
                            .collect();
                        let outcome =
                            await_turn_future(&cancellation, turn_deadline, join_all_ordered(futs))
                                .await;
                        match outcome {
                            LimitedAwait::Completed(raw_results) => raw_results,
                            LimitedAwait::Cancelled => {
                                return self.cancel_turn(
                                    scratchpad,
                                    metrics,
                                    &read_state,
                                    &mut on_event,
                                );
                            }
                            LimitedAwait::TimedOut => {
                                return self.fail_turn_budget(
                                    scratchpad,
                                    metrics,
                                    &read_state,
                                    BudgetLimit::WallClock,
                                    turn_limit_secs.unwrap_or(0),
                                    &mut on_event,
                                );
                            }
                        }
                    };
                    metrics.tool_rust_ms += step_start.elapsed().as_millis() as u64;

                    for (((call, decision), (raw_output, duration_ms)), (footer, content_budget)) in
                        calls
                            .into_iter()
                            .zip(decisions)
                            .zip(raw_results)
                            .zip(footers_and_budgets)
                    {
                        metrics.tool_calls_count += 1;
                        let call_number = metrics.tool_calls_count as usize;

                        // Right after a write-like tool finishes, replace its
                        // model-facing arguments with a compact valid JSON summary
                        // (success or bounded error). Full arguments stay archived.
                        let write_like = is_write_like_tool(&call.name);
                        let write_failed = write_like && tool_output_is_error(&raw_output);
                        if write_like {
                            let projection = if write_failed {
                                write_failure_projection(
                                    &call.name,
                                    &call.arguments_json,
                                    &raw_output,
                                )
                            } else {
                                write_success_projection(&call.name, &call.arguments_json)
                            };
                            scratchpad.set_model_arguments(&call.id, projection);
                        }

                        // Turn-scoped observation registry: a successful write
                        // invalidates that path's old observations; every other
                        // non-error call is keyed by content and, on a hit, the
                        // content is replaced by a short reference before any
                        // vaulting can happen. `read_vault` keeps its dedicated
                        // range-coverage path below (with file-page keys inside).
                        let mut read_file_source: Option<(String, String)> = None;
                        let mut observation_notice: Option<String> = None;
                        {
                            let mut state = read_state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if write_like {
                                if !write_failed {
                                    if let Some(path) = path_from_arguments(&call.arguments_json) {
                                        state.observations.invalidate_path(&path);
                                    }
                                }
                            } else if call.name != READ_VAULT_SPEC.name
                                && !raw_output.starts_with("ERREUR")
                            {
                                let observation_key = if call.name == "read_file" {
                                    match (
                                        path_from_arguments(&call.arguments_json),
                                        read_file_range_key(&call.arguments_json),
                                    ) {
                                        (Some(path), Some(range)) => {
                                            // Hash the content actually served by
                                            // this read, never re-read the disk:
                                            // a parallel write may already have
                                            // changed the file after the read.
                                            let content_hash = sha256_prefix(&raw_output);
                                            read_file_source =
                                                Some((path.clone(), content_hash.clone()));
                                            Some((
                                                ObservationKey::File {
                                                    path,
                                                    content_hash: content_hash.clone(),
                                                    range,
                                                },
                                                content_hash,
                                            ))
                                        }
                                        _ => None,
                                    }
                                } else {
                                    let digest = sha256_prefix(&raw_output);
                                    Some((
                                        ObservationKey::Output {
                                            tool_name: call.name.clone(),
                                            normalized_arguments: normalize_arguments(
                                                &call.arguments_json,
                                            ),
                                            digest: digest.clone(),
                                        },
                                        digest,
                                    ))
                                };
                                if let Some((key, digest)) = observation_key {
                                    let mut deduplicated = false;
                                    if let Some(record) = state.observations.lookup(&key) {
                                        let notice = match observation_projection(
                                            &scratchpad,
                                            &record,
                                            &self.vault,
                                        ) {
                                            ObservationProjection::InContext => {
                                                Some(truncate_chars(
                                                    observation_hit_notice(&call.name, &record),
                                                    content_budget,
                                                ))
                                            }
                                            ObservationProjection::Vaulted(vault_id) => {
                                                observation_vault_notice(
                                                    &call.name,
                                                    &record,
                                                    vault_id,
                                                    content_budget,
                                                )
                                            }
                                            ObservationProjection::Unavailable => None,
                                        };
                                        if let Some(notice) = notice {
                                            state.observations.note_hit();
                                            observation_notice = Some(notice);
                                            deduplicated = true;
                                        }
                                    }
                                    if !deduplicated {
                                        state.observations.note_miss();
                                        state.observations.record(
                                            key,
                                            call.id.clone(),
                                            call_number,
                                            digest,
                                        );
                                    }
                                }
                            }
                        }
                        let (raw_output, suppressed_raw_chars) =
                            if let Some(notice) = observation_notice {
                                read_file_source = None;
                                let original_chars = raw_output.chars().count();
                                (notice, Some(original_chars))
                            } else {
                                (raw_output, None)
                            };

                        let mut bounded = if call.name == READ_VAULT_SPEC.name {
                            // `read_vault` output is already clamped to the
                            // preview budget and belongs to its source vault:
                            // never vault it again (no nested `vault#N`).
                            let raw_chars = raw_output.chars().count();
                            let preview_for_llm = truncate_chars(raw_output, content_budget);
                            let sent_chars = preview_for_llm.chars().count();
                            BoundedOutput {
                                preview_for_llm,
                                raw_chars,
                                sent_chars,
                                vault_id: None,
                            }
                        } else {
                            enforce_output_budget(
                                &call.name,
                                raw_output,
                                content_budget,
                                &mut self.vault,
                            )
                        };
                        if let Some(original_chars) = suppressed_raw_chars {
                            bounded.raw_chars = original_chars;
                        }
                        if !footer.is_empty() {
                            bounded.preview_for_llm.push_str(&footer);
                            bounded.sent_chars = bounded.preview_for_llm.chars().count();
                        }

                        metrics.raw_tool_chars += bounded.raw_chars;
                        metrics.sent_tool_chars += bounded.sent_chars;

                        if let (Some((path, hash)), Some(vault_id)) =
                            (&read_file_source, bounded.vault_id)
                        {
                            self.vault.set_source(vault_id, path.clone(), hash.clone());
                        }

                        // A collapsed `read_vault` result keeps pointing at its
                        // source vault instead of creating a nested entry.
                        let result_vault_id = if call.name == READ_VAULT_SPEC.name {
                            read_vault_source_id(&call.arguments_json)
                        } else {
                            bounded.vault_id
                        };
                        scratchpad.record_result(
                            call.id.clone(),
                            call.name.clone(),
                            bounded.preview_for_llm,
                            result_vault_id,
                        );
                        if let Some((path, hash)) = read_file_source {
                            scratchpad.set_result_source(&call.id, path, hash);
                        }

                        if matches!(decision, ToolPermissionDecision::Allow) {
                            on_event(EngineEvent::ToolCompleted {
                                tool_name: call.name,
                                duration_ms,
                                raw_chars: bounded.raw_chars,
                                sent_chars: bounded.sent_chars,
                                vault_id: bounded.vault_id,
                            });
                        }
                    }

                    if let Some(cap) = network_cap {
                        if network_cap_truncated || network_calls_used >= cap {
                            return self.fail_turn_budget(
                                scratchpad,
                                metrics,
                                &read_state,
                                BudgetLimit::NetworkCalls,
                                cap as u64,
                                &mut on_event,
                            );
                        }
                    }

                    if budget_exhausted_after_step {
                        budget_stop = Some(BudgetStop::ToolCalls {
                            used: metrics.tool_calls_count as usize,
                        });
                        break;
                    }
                }
            }
        }

        if cancellation.is_cancelled() {
            return self.cancel_turn(scratchpad, metrics, &read_state, &mut on_event);
        }
        if deadline_passed(turn_deadline) {
            return self.fail_turn_budget(
                scratchpad,
                metrics,
                &read_state,
                BudgetLimit::WallClock,
                turn_limit_secs.unwrap_or(0),
                &mut on_event,
            );
        }
        sync_observation_metrics(&read_state, &mut metrics);
        // Budget exhausted: the turn does not die with an error. Tools are withdrawn and the
        // engine forces a synthesis of what was gathered — a run that holds evidence must be able
        // to answer, and without tools the KV-cache prefix stays stable.
        on_event(EngineEvent::ToolBudgetExhausted {
            calls_used: metrics.tool_calls_count as usize,
        });

        let budget_stop = budget_stop.unwrap_or(BudgetStop::Steps {
            max_steps: self.config.max_steps,
        });
        let budget_label = budget_stop.describe();

        let forced_nudge = budget_stop.forced_synthesis_instruction();
        scratchpad.fit_working_budget(
            working_token_budget,
            user_input,
            Some(&forced_nudge),
            &mut self.vault,
        );
        metrics.peak_working_context_tokens = metrics
            .peak_working_context_tokens
            .max(scratchpad.estimate_model_tokens(user_input, Some(&forced_nudge)));
        let llm_start = Instant::now();
        let outcome = await_turn_future(
            &cancellation,
            turn_deadline,
            self.provider.complete(
                &self.history,
                user_input,
                &scratchpad,
                &[],
                Some(&forced_nudge),
            ),
        )
        .await;
        let forced = match outcome {
            LimitedAwait::Completed(forced) => forced?,
            LimitedAwait::Cancelled => {
                return self.cancel_turn(scratchpad, metrics, &read_state, &mut on_event);
            }
            LimitedAwait::TimedOut => {
                return self.fail_turn_budget(
                    scratchpad,
                    metrics,
                    &read_state,
                    BudgetLimit::WallClock,
                    turn_limit_secs.unwrap_or(0),
                    &mut on_event,
                );
            }
        };
        metrics.llm_ms += llm_start.elapsed().as_millis() as u64;
        metrics.prompt_tokens += forced.usage.prompt_tokens;
        metrics.completion_tokens += forced.usage.completion_tokens;
        metrics.cached_tokens += forced.usage.cached_tokens;

        let answer = match forced.output {
            LlmTurnOutput::FinalAnswer(answer) if contains_tool_call_markup(&answer) => {
                // Some providers emit their tool-call template instead of prose on the first
                // tool-less synthesis. Retry with an explicit plain-text instruction, tools
                // still withdrawn, up to the configured retry cap; a persistent offense is a
                // typed budget failure and must not be turned into a fake answer.
                let max_retries = self.config.max_retries;
                let mut accepted: Option<String> = None;
                for attempt in 0..max_retries {
                    scratchpad.fit_working_budget(
                        working_token_budget,
                        user_input,
                        Some(FORCED_SYNTHESIS_RETRY_INSTRUCTION),
                        &mut self.vault,
                    );
                    metrics.peak_working_context_tokens =
                        metrics
                            .peak_working_context_tokens
                            .max(scratchpad.estimate_model_tokens(
                                user_input,
                                Some(FORCED_SYNTHESIS_RETRY_INSTRUCTION),
                            ));
                    let retry_start = Instant::now();
                    let outcome = await_turn_future(
                        &cancellation,
                        turn_deadline,
                        self.provider.complete(
                            &self.history,
                            user_input,
                            &scratchpad,
                            &[],
                            Some(FORCED_SYNTHESIS_RETRY_INSTRUCTION),
                        ),
                    )
                    .await;
                    let retried = match outcome {
                        LimitedAwait::Completed(retried) => retried?,
                        LimitedAwait::Cancelled => {
                            return self.cancel_turn(
                                scratchpad,
                                metrics,
                                &read_state,
                                &mut on_event,
                            );
                        }
                        LimitedAwait::TimedOut => {
                            return self.fail_turn_budget(
                                scratchpad,
                                metrics,
                                &read_state,
                                BudgetLimit::WallClock,
                                turn_limit_secs.unwrap_or(0),
                                &mut on_event,
                            );
                        }
                    };
                    metrics.llm_ms += retry_start.elapsed().as_millis() as u64;
                    metrics.prompt_tokens += retried.usage.prompt_tokens;
                    metrics.completion_tokens += retried.usage.completion_tokens;
                    metrics.cached_tokens += retried.usage.cached_tokens;

                    match retried.output {
                        LlmTurnOutput::FinalAnswer(answer)
                            if contains_tool_call_markup(&answer) =>
                        {
                            if attempt + 1 >= max_retries {
                                break;
                            }
                        }
                        LlmTurnOutput::FinalAnswer(answer) => {
                            accepted = Some(answer);
                            break;
                        }
                        LlmTurnOutput::ToolCalls(calls) => {
                            return Err(format!(
                                "{budget_label} : le fournisseur demande encore {} outil(s) alors qu'aucun ne lui est proposé.",
                                calls.len()
                            ));
                        }
                    }
                }
                match accepted {
                    Some(answer) => answer,
                    None => {
                        let message = format!(
                            "{BUDGET_EXCEEDED_MARKER} retries limit reached (limit: {max_retries}) : {budget_label} : le fournisseur renvoie encore du markup d'appel d'outil à la place d'une réponse finale, alors qu'aucun outil ne lui est proposé."
                        );
                        return self.fail_turn_with(
                            scratchpad,
                            metrics,
                            &read_state,
                            message,
                            &mut on_event,
                        );
                    }
                }
            }
            LlmTurnOutput::FinalAnswer(answer) => answer,
            LlmTurnOutput::ToolCalls(calls) => {
                return Err(format!(
                    "{budget_label} : le fournisseur demande encore {} outil(s) alors qu'aucun ne lui est proposé.",
                    calls.len()
                ));
            }
        };

        Ok(self.finish_turn(user_input, answer, scratchpad, metrics, &mut on_event))
    }

    /// Closes a failed budget-exceeded turn without touching `SessionHistory`:
    /// the scratchpad is archived and a fixed, bounded, secret-free typed error
    /// is returned (no forced synthesis and no further model/tool call).
    fn fail_turn_budget<F>(
        &mut self,
        scratchpad: TurnScratchpad,
        metrics: TurnMetrics,
        read_state: &Mutex<ReadTurnState>,
        limit: BudgetLimit,
        value: u64,
        on_event: &mut F,
    ) -> Result<(String, TurnMetrics), String>
    where
        F: FnMut(EngineEvent),
    {
        self.fail_turn_with(
            scratchpad,
            metrics,
            read_state,
            limit.error(value),
            on_event,
        )
    }

    fn fail_turn_with<F>(
        &mut self,
        scratchpad: TurnScratchpad,
        mut metrics: TurnMetrics,
        read_state: &Mutex<ReadTurnState>,
        error: String,
        _on_event: &mut F,
    ) -> Result<(String, TurnMetrics), String>
    where
        F: FnMut(EngineEvent),
    {
        // Like the other failed-turn paths, the ephemeral scratchpad is dropped
        // rather than archived or written to `SessionHistory`.
        drop(scratchpad);
        sync_observation_metrics(read_state, &mut metrics);
        Err(error)
    }

    /// Closes a cancelled turn without modifying `SessionHistory`: the scratchpad
    /// is consumed into the archive, `TurnCancelled` is emitted, and the turn
    /// returns the cancellation error so callers never persist a partial answer.
    fn cancel_turn<F>(
        &mut self,
        scratchpad: TurnScratchpad,
        mut metrics: TurnMetrics,
        read_state: &Mutex<ReadTurnState>,
        on_event: &mut F,
    ) -> Result<(String, TurnMetrics), String>
    where
        F: FnMut(EngineEvent),
    {
        let entries_cleared = scratchpad.entries().len();
        let archived = scratchpad.purge_into_archive();
        if entries_cleared > 0 {
            self.archive_turn(archived);
            on_event(EngineEvent::ScratchpadPurged { entries_cleared });
        }
        sync_observation_metrics(read_state, &mut metrics);
        on_event(EngineEvent::TurnCancelled);
        Err(TURN_CANCELLED.to_string())
    }

    /// Closes a turn: purges the scratchpad, archives the traces, writes the clean
    /// (user, assistant) pair into the permanent history and emits `TurnCompleted`.
    fn finish_turn<F>(
        &mut self,
        user_input: &str,
        answer: String,
        scratchpad: TurnScratchpad,
        mut metrics: TurnMetrics,
        on_event: &mut F,
    ) -> (String, TurnMetrics)
    where
        F: FnMut(EngineEvent),
    {
        let entries_cleared = scratchpad.entries().len();
        let archived = scratchpad.purge_into_archive();
        if entries_cleared > 0 {
            self.archive_turn(archived);
            on_event(EngineEvent::ScratchpadPurged { entries_cleared });
        }

        // Golden Rule #1: only clean messages enter SessionHistory.
        self.history.push_user(user_input);
        self.history.push_assistant(&answer);

        // Between two turns only: the finished pair is written first, then the
        // oldest turns are folded if the permanent history is over budget.
        self.compact_history(&mut metrics, on_event);

        on_event(EngineEvent::TurnCompleted {
            final_answer: answer.clone(),
            metrics: metrics.clone(),
        });
        (answer, metrics)
    }

    /// Folds the oldest turns of the permanent history when it exceeds
    /// `history_max_chars`, and reports the pass in the metrics and as an event.
    fn compact_history<F>(&mut self, metrics: &mut TurnMetrics, on_event: &mut F)
    where
        F: FnMut(EngineEvent),
    {
        let context_budget = self.context_budget();
        // The history share covers the compacted conversation; the system prompt
        // has its own share and is excluded from the history payload cap.
        let history_payload_max_chars = context_budget
            .history_max_chars()
            .saturating_add(self.history.system_prompt_chars());
        let history_max_chars = self.config.history_max_chars.min(history_payload_max_chars);
        let Some(report) = self
            .history
            .compact_to_budget(history_max_chars, self.config.history_keep_recent_turns)
        else {
            return;
        };

        metrics.history_compactions += 1;
        metrics.history_compacted_chars += report.saved_chars();
        on_event(EngineEvent::HistoryCompacted {
            removed: report.removed,
            kept: report.kept,
        });
    }

    /// FIFO retention for the audit archive, so a long session cannot grow forever.
    fn archive_turn(&mut self, archived: ArchivedTurn) {
        self.archived_bytes += archived_turn_bytes(&archived);
        self.archived_turns.push(archived);

        while self.archived_turns.len() > self.config.max_archived_turns
            || self.archived_bytes > self.config.max_archived_bytes
        {
            let removed = self.archived_turns.remove(0);
            self.archived_bytes = self
                .archived_bytes
                .saturating_sub(archived_turn_bytes(&removed));
            if self.archived_turns.is_empty() {
                break;
            }
        }
    }

    /// Token shares derived from the configured total budget and the current
    /// system prompt size.
    pub fn context_budget(&self) -> ContextBudget {
        ContextBudget::new(
            self.config.context_token_budget,
            self.history.system_prompt_tokens(),
        )
    }

    /// Working-context allowance after accounting for history that could not
    /// be compacted below its share (e.g. protected recent turns), so the
    /// rendered prompt still targets the configured total budget.
    fn working_token_budget(&self) -> usize {
        let budget = self.context_budget();
        let history_overage = self
            .history
            .non_system_tokens()
            .saturating_sub(budget.history_tokens);
        budget.working_tokens.saturating_sub(history_overage)
    }

    fn active_tool_specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self.tools.iter().map(|t| t.spec()).collect();
        specs.push(READ_VAULT_SPEC);
        specs
    }

    fn is_network_tool_name(&self, name: &str) -> bool {
        self.tools
            .iter()
            .any(|tool| tool.spec().name == name && tool.is_network_tool())
    }

    async fn execute_tool(
        &self,
        name: &str,
        arguments_json: &str,
        preview_budget: usize,
        context: ToolCallContext<'_>,
    ) -> String {
        if name == READ_VAULT_SPEC.name {
            let mut state = context
                .read_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            return self.execute_read_vault(
                arguments_json,
                preview_budget,
                &mut state,
                context.scratchpad,
                context.call_id,
                context.call_number,
            );
        }

        match self.tools.iter().find(|t| t.spec().name == name) {
            Some(tool) => match tool.execute_raw(arguments_json).await {
                Ok(out) => out,
                Err(err) => format!("ERREUR OUTIL {name}: {err}"),
            },
            None => format!("ERREUR: outil inconnu '{name}'"),
        }
    }

    fn execute_read_vault(
        &self,
        arguments_json: &str,
        preview_budget: usize,
        read_state: &mut ReadTurnState,
        scratchpad: &TurnScratchpad,
        call_id: &str,
        call_number: usize,
    ) -> String {
        let parsed: Value = match serde_json::from_str(arguments_json) {
            Ok(v) => v,
            Err(e) => return format!("ERREUR JSON read_vault: {e}"),
        };
        let Some(id_num) = parsed.get("vault_id").and_then(|v| v.as_u64()) else {
            return "ERREUR read_vault: paramètre 'vault_id' (entier) requis.".to_string();
        };
        let id = VaultId(id_num);
        let Some(raw) = self.vault.raw_output(id) else {
            return self.vault_missing_message(id);
        };
        if preview_budget == 0 {
            return String::new();
        }

        let total_chars = raw.chars().count();
        let total_lines = raw.lines().count();
        let line_spans = line_char_spans(raw);

        let is_line_mode;
        let is_tail_request;
        let req_start;
        let req_end;
        if let Some(tail_lines) = parsed.get("tail_lines").and_then(|v| v.as_u64()) {
            is_line_mode = true;
            is_tail_request = true;
            let tail_lines = tail_lines as usize;
            if tail_lines == 0 || total_lines == 0 {
                return truncate_chars(
                    format!("[lines empty; total_lines={total_lines}]"),
                    preview_budget,
                );
            }
            req_start = total_lines.saturating_sub(tail_lines);
            req_end = total_lines;
        } else if parsed.get("start_line").is_some() || parsed.get("max_lines").is_some() {
            is_line_mode = true;
            is_tail_request = false;
            let start_line = parsed
                .get("start_line")
                .and_then(|v| v.as_u64())
                .unwrap_or(1) as usize;
            let max_lines = parsed
                .get("max_lines")
                .and_then(|v| v.as_u64())
                .unwrap_or(80) as usize;
            let normalized_start = start_line.max(1);
            if max_lines == 0 || total_lines == 0 || normalized_start > total_lines {
                return truncate_chars(
                    format!("[lines empty; total_lines={total_lines}, start_line={start_line}]"),
                    preview_budget,
                );
            }
            req_start = normalized_start - 1;
            req_end = req_start.saturating_add(max_lines).min(total_lines);
        } else {
            is_line_mode = false;
            is_tail_request = false;
            let offset = parsed
                .get("offset_chars")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let max_chars = parsed
                .get("max_chars")
                .and_then(|v| v.as_u64())
                .unwrap_or(preview_budget as u64) as usize;
            if max_chars == 0 || total_chars == 0 || offset >= total_chars {
                return String::new();
            }
            req_start = offset;
            req_end = offset.saturating_add(max_chars).min(total_chars);
        }

        let source = self
            .vault
            .source_of(id)
            .map(|(path, hash)| (path.to_string(), hash.to_string()));
        if let (Some((path, content_hash)), Some(range)) =
            (&source, vault_range_key(arguments_json, preview_budget))
        {
            let key = ObservationKey::File {
                path: path.clone(),
                content_hash: content_hash.clone(),
                range,
            };
            if let Some(record) = read_state.observations.lookup(&key) {
                let notice = match observation_projection(scratchpad, &record, &self.vault) {
                    ObservationProjection::InContext => Some(truncate_chars(
                        observation_hit_notice("read_vault", &record),
                        preview_budget,
                    )),
                    ObservationProjection::Vaulted(vault_id) => {
                        observation_vault_notice("read_vault", &record, vault_id, preview_budget)
                    }
                    ObservationProjection::Unavailable => None,
                };
                if let Some(notice) = notice {
                    read_state.observations.note_hit();
                    return notice;
                }
            }
        }
        let state = read_state.vaults.entry(id).or_default();

        // Once every line and character of the vault were served, no request for
        // this vault may resend a slice: answer with the explicit all-served notice.
        if state.served_lines.is_complete(total_lines)
            && state.served_chars.is_complete(total_chars)
        {
            read_state.observations.note_hit();
            state.repeat_notices += 1;
            let notice = if state.repeat_notices > MAX_VAULT_REPEAT_NOTICES {
                format!("[read_vault: {id} already served; repeat cap reached - do not read again]")
            } else {
                format!("[read_vault: all content served; do not read again - {id}]")
            };
            return truncate_chars(notice, preview_budget);
        }

        let already_covered = if is_line_mode {
            state.served_lines.covers(req_start, req_end)
        } else {
            state.served_chars.covers(req_start, req_end)
        };
        if already_covered {
            read_state.observations.note_hit();
            state.repeat_notices += 1;
            let terse = state.repeat_notices > MAX_VAULT_REPEAT_NOTICES;
            let notice = already_served_notice(id, is_line_mode, state, terse);
            return truncate_chars(notice, preview_budget);
        }

        let (gaps, already_served_ranges) = if is_line_mode {
            (
                state.served_lines.uncovered(req_start, req_end),
                state.served_lines.intersection(req_start, req_end),
            )
        } else {
            (
                state.served_chars.uncovered(req_start, req_end),
                state.served_chars.intersection(req_start, req_end),
            )
        };
        let tail_anchored =
            is_line_mode && is_tail_request && gaps.len() == 1 && gaps[0] == (req_start, req_end);

        // Build content + bounded metadata together within the preview budget.
        // If metadata shrinks the room left for content, re-render until both fit.
        let base_state = state.clone();
        let meta_cap = MAX_VAULT_METADATA_CHARS.min((preview_budget * 2) / 3);
        let mut meta_budget = 0usize;
        let mut chosen_served: Vec<(usize, usize)> = Vec::new();
        let mut final_result: Option<String> = None;
        for _ in 0..8 {
            let content_budget = preview_budget.saturating_sub(meta_budget);
            let (content, served) = if is_line_mode {
                let (content, served, _clamped) =
                    self.render_line_gaps(id, &gaps, tail_anchored, content_budget);
                (content, served)
            } else {
                let (content, served, _clamped) = self.render_char_gaps(id, &gaps, content_budget);
                (content, served)
            };
            chosen_served = served.clone();
            let simulated = state_with_served(&base_state, is_line_mode, &served, &line_spans);
            let full_after = simulated.served_lines.is_complete(total_lines)
                && simulated.served_chars.is_complete(total_chars);
            let meta = truncate_chars(
                build_served_metadata(
                    id,
                    is_line_mode,
                    &already_served_ranges,
                    &served,
                    &simulated,
                    full_after,
                ),
                meta_cap,
            );
            let content_len = content.chars().count();
            let meta_len = meta.chars().count();
            if content_len + meta_len <= preview_budget {
                let combined = if meta.is_empty() {
                    content
                } else {
                    format!("{content}\n{meta}")
                };
                final_result = Some(truncate_chars(combined, preview_budget));
                break;
            }
            let overflow = content_len + meta_len - preview_budget;
            meta_budget = meta_budget.saturating_add(overflow).max(meta_len);
            if meta_budget > preview_budget {
                meta_budget = preview_budget;
            }
        }

        let result = final_result.unwrap_or_else(|| {
            let simulated =
                state_with_served(&base_state, is_line_mode, &chosen_served, &line_spans);
            let full_after = simulated.served_lines.is_complete(total_lines)
                && simulated.served_chars.is_complete(total_chars);
            truncate_chars(
                build_served_metadata(
                    id,
                    is_line_mode,
                    &already_served_ranges,
                    &chosen_served,
                    &simulated,
                    full_after,
                ),
                preview_budget,
            )
        });
        commit_served(state, is_line_mode, &chosen_served, &line_spans);
        let covered_after = if is_line_mode {
            state.served_lines.covers(req_start, req_end)
        } else {
            state.served_chars.covers(req_start, req_end)
        };
        read_state.observations.note_miss();
        if let Some((path, content_hash)) = source {
            if covered_after {
                if let Some(range) = vault_range_key(arguments_json, preview_budget) {
                    let key = ObservationKey::File {
                        path,
                        content_hash: content_hash.clone(),
                        range,
                    };
                    read_state.observations.record(
                        key,
                        call_id.to_string(),
                        call_number,
                        content_hash,
                    );
                }
            }
        } else {
            let digest = sha256_prefix(&result);
            let key = ObservationKey::Output {
                tool_name: "read_vault".to_string(),
                normalized_arguments: normalize_arguments(arguments_json),
                digest: digest.clone(),
            };
            read_state
                .observations
                .record(key, call_id.to_string(), call_number, digest);
        }
        result
    }

    /// Renders the unserved line gaps, applying the existing clamp notice and
    /// keeping the total (content + notice) within `budget`.
    fn render_line_gaps(
        &self,
        id: VaultId,
        gaps: &[(usize, usize)],
        tail_anchored: bool,
        budget: usize,
    ) -> (String, Vec<(usize, usize)>, bool) {
        let (content, served, clamped) = self.render_line_gaps_raw(id, gaps, tail_anchored, budget);
        if !clamped {
            return (content, served, clamped);
        }
        let (content_budget, notice) = Self::clamp_budget(budget);
        if notice.is_empty() {
            return (content, served, clamped);
        }
        let (raw, served, clamped) =
            self.render_line_gaps_raw(id, gaps, tail_anchored, content_budget);
        (format!("{notice}{raw}"), served, clamped)
    }

    fn render_line_gaps_raw(
        &self,
        id: VaultId,
        gaps: &[(usize, usize)],
        tail_anchored: bool,
        budget: usize,
    ) -> (String, Vec<(usize, usize)>, bool) {
        let mut out = String::new();
        let mut served = Vec::new();
        let mut remaining = budget;
        let mut clamped = false;
        for (idx, &(start_idx, end_idx)) in gaps.iter().enumerate() {
            let sep = usize::from(!out.is_empty());
            if remaining <= sep {
                clamped = true;
                break;
            }
            let available = remaining - sep;
            let start_line = start_idx + 1;
            let count = end_idx - start_idx;
            let rendered = if tail_anchored && idx == 0 {
                self.vault.read_tail_lines_bounded(id, count, available)
            } else {
                self.vault
                    .read_lines_bounded(id, start_line, count, available)
            };
            let Some((content, gap_clamped)) = rendered else {
                clamped = true;
                break;
            };
            let chars = content.chars().count();
            if chars > available {
                clamped = true;
                break;
            }
            let Some((first_line, last_line)) = rendered_line_span(&content) else {
                // Empty / does-not-fit message: nothing was served for this gap.
                if sep == 1 {
                    out.push('\n');
                }
                out.push_str(&content);
                clamped = true;
                break;
            };
            if sep == 1 {
                out.push('\n');
            }
            out.push_str(&content);
            served.push((first_line - 1, last_line));
            remaining = remaining.saturating_sub(sep + chars);
            if gap_clamped {
                clamped = true;
                break;
            }
        }
        if served.len() < gaps.len() {
            clamped = true;
        }
        (out, served, clamped)
    }

    /// Renders the unserved character gaps, applying the existing clamp notice
    /// and keeping the total (content + notice) within `budget`.
    fn render_char_gaps(
        &self,
        id: VaultId,
        gaps: &[(usize, usize)],
        budget: usize,
    ) -> (String, Vec<(usize, usize)>, bool) {
        let (content, served, clamped) = self.render_char_gaps_raw(id, gaps, budget);
        if !clamped {
            return (content, served, clamped);
        }
        let (content_budget, notice) = Self::clamp_budget(budget);
        if notice.is_empty() {
            return (content, served, clamped);
        }
        let (raw, served, clamped) = self.render_char_gaps_raw(id, gaps, content_budget);
        (format!("{notice}{raw}"), served, clamped)
    }

    fn render_char_gaps_raw(
        &self,
        id: VaultId,
        gaps: &[(usize, usize)],
        budget: usize,
    ) -> (String, Vec<(usize, usize)>, bool) {
        let mut out = String::new();
        let mut served = Vec::new();
        let mut remaining = budget;
        let mut clamped = false;
        for &(start, end) in gaps {
            let want = end - start;
            if want == 0 {
                continue;
            }
            if remaining == 0 {
                clamped = true;
                break;
            }
            let take = want.min(remaining);
            let Some(slice) = self.vault.read_slice(id, start, take) else {
                clamped = true;
                break;
            };
            let got = slice.chars().count();
            if got == 0 {
                clamped = true;
                break;
            }
            out.push_str(&slice);
            served.push((start, start + got));
            remaining = remaining.saturating_sub(got);
            if got < want {
                clamped = true;
                break;
            }
        }
        if served.len() < gaps.len() {
            clamped = true;
        }
        (out, served, clamped)
    }

    /// Leaves room for the clamp notice so the final answer stays within the budget.
    /// When the budget is smaller than the notice itself, the notice is dropped.
    fn clamp_budget(budget: usize) -> (usize, &'static str) {
        let notice_chars = READ_VAULT_CLAMP_NOTICE.chars().count();
        if budget > notice_chars {
            (budget - notice_chars, READ_VAULT_CLAMP_NOTICE)
        } else {
            (budget, "")
        }
    }

    /// A missing id was either never issued or evicted by vault retention. Both
    /// cases are distinct so the model knows it must re-read the source.
    fn vault_missing_message(&self, id: VaultId) -> String {
        if self.vault.is_expired(id) {
            format!("{id} expired; re-read the source")
        } else {
            format!("ERREUR read_vault: {id} introuvable.")
        }
    }
}

/// Extracts `[lines A..B / total]` from a rendered vault window.
fn rendered_line_span(content: &str) -> Option<(usize, usize)> {
    let rest = content.strip_prefix("[lines ")?;
    let (first, rest) = rest.split_once("..")?;
    let (last, _) = rest.split_once(" / ")?;
    Some((first.parse().ok()?, last.parse().ok()?))
}

/// Approximate heap footprint of one archived turn, used to bound the archive.
fn archived_turn_bytes(turn: &ArchivedTurn) -> usize {
    turn.entries
        .iter()
        .map(|entry| match entry {
            ScratchpadEntry::ToolRequest {
                call_id,
                tool_name,
                arguments_json,
                ..
            } => {
                std::mem::size_of::<ScratchpadEntry>()
                    + call_id.len()
                    + tool_name.len()
                    + arguments_json.len()
            }
            ScratchpadEntry::BoundedToolResult {
                call_id,
                tool_name,
                preview_for_llm,
                ..
            } => {
                std::mem::size_of::<ScratchpadEntry>()
                    + call_id.len()
                    + tool_name.len()
                    + preview_for_llm.len()
            }
        })
        .sum()
}

/// Runs a set of futures in parallel while preserving the order of the results.
struct JoinAllOrdered<F: Future + ?Sized> {
    futs: Vec<Option<Pin<Box<F>>>>,
    results: Vec<Option<F::Output>>,
}

impl<F: Future + ?Sized> Unpin for JoinAllOrdered<F> {}

impl<F: Future + ?Sized> Future for JoinAllOrdered<F> {
    type Output = Vec<F::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut all_done = true;

        for (slot, res) in this.futs.iter_mut().zip(this.results.iter_mut()) {
            if let Some(fut) = slot.as_mut() {
                match fut.as_mut().poll(cx) {
                    Poll::Ready(val) => {
                        *res = Some(val);
                        *slot = None;
                    }
                    Poll::Pending => {
                        all_done = false;
                    }
                }
            }
        }

        if all_done {
            let out = this
                .results
                .iter_mut()
                .map(|r| r.take().expect("all futures completed"))
                .collect();
            Poll::Ready(out)
        } else {
            Poll::Pending
        }
    }
}

fn join_all_ordered<F: Future + ?Sized>(futs: Vec<Pin<Box<F>>>) -> JoinAllOrdered<F> {
    let len = futs.len();
    JoinAllOrdered {
        futs: futs.into_iter().map(Some).collect(),
        results: (0..len).map(|_| None).collect(),
    }
}

#[cfg(test)]
mod streaming_tests {
    use super::*;
    use crate::llm::{LlmResponse, TokenUsage, ToolCall};

    struct StreamingMockProvider;

    impl LlmProvider for StreamingMockProvider {
        fn complete<'a>(
            &'a self,
            _: &'a SessionHistory,
            _: &'a str,
            _: &'a TurnScratchpad,
            _: &'a [ToolSpec],
            _: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            Box::pin(async { Err("unexpected non-streaming call".to_string()) })
        }

        fn complete_streaming<'a>(
            &'a self,
            _: &'a SessionHistory,
            _: &'a str,
            _: &'a TurnScratchpad,
            _: &'a [ToolSpec],
            _: Option<&'a str>,
            mut on_delta: Option<&'a mut (dyn FnMut(&str) + Send)>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            Box::pin(async move {
                if let Some(cb) = on_delta.as_deref_mut() {
                    cb("Hello ");
                    cb("streaming!");
                }
                Ok(LlmResponse {
                    output: LlmTurnOutput::FinalAnswer("Hello streaming!".to_string()),
                    usage: TokenUsage::default(),
                })
            })
        }
    }

    #[tokio::test]
    async fn engine_emits_answer_deltas_before_turn_completed() {
        let mut engine = TacetEngine::new(
            StreamingMockProvider,
            "sys",
            vec![],
            EngineConfig::default(),
        );
        let mut events = Vec::new();
        let (answer, _) = engine.run_turn("hi", |ev| events.push(ev)).await.unwrap();
        assert_eq!(answer, "Hello streaming!");
        let done = events
            .iter()
            .position(|e| matches!(e, EngineEvent::TurnCompleted { .. }))
            .unwrap();
        assert_eq!(
            events[..done]
                .iter()
                .filter(|e| matches!(e, EngineEvent::AnswerDelta { .. }))
                .count(),
            2
        );
    }

    struct SlowCancelledTool {
        started: Arc<tokio::sync::Notify>,
    }
    impl Tool for SlowCancelledTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "slow_cancel_tool",
                short_description: "Sleeps until cancelled.",
                parameters_json_schema: r#"{"type":"object","properties":{}}"#,
            }
        }
        fn execute_raw<'a>(
            &'a self,
            _: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
            Box::pin(async move {
                self.started.notify_one();
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                Ok("never".to_string())
            })
        }
    }

    struct OneToolCallProvider;
    impl LlmProvider for OneToolCallProvider {
        fn complete<'a>(
            &'a self,
            _: &'a SessionHistory,
            _: &'a str,
            _: &'a TurnScratchpad,
            _: &'a [ToolSpec],
            _: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<LlmResponse, String>> + Send + 'a>> {
            Box::pin(async {
                Ok(LlmResponse {
                    output: LlmTurnOutput::ToolCalls(vec![ToolCall {
                        id: "call_cancel".to_string(),
                        name: "slow_cancel_tool".to_string(),
                        arguments_json: "{}".to_string(),
                    }]),
                    usage: TokenUsage::default(),
                })
            })
        }
    }

    #[tokio::test]
    async fn cancelling_mid_tool_purges_scratchpad_and_emits_turn_cancelled() {
        let started = Arc::new(tokio::sync::Notify::new());
        let mut engine = TacetEngine::new(
            OneToolCallProvider,
            "Tu es Tacet.",
            vec![Box::new(SlowCancelledTool {
                started: Arc::clone(&started),
            })],
            EngineConfig::default(),
        );
        let token = CancellationToken::new();
        let cancel = token.clone();
        let canceller = tokio::spawn(async move {
            started.notified().await;
            cancel.cancel();
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&events);
        let result = engine
            .run_turn_with_cancellation("lis", token, move |ev| {
                recorded.lock().unwrap().push(ev);
            })
            .await;
        canceller.await.unwrap();
        assert_eq!(result.unwrap_err(), TURN_CANCELLED);
        let events = events.lock().unwrap();
        assert!(events
            .iter()
            .any(|ev| matches!(ev, EngineEvent::TurnCancelled)));
        assert!(events
            .iter()
            .any(|ev| matches!(ev, EngineEvent::ScratchpadPurged { entries_cleared: 1 })));
        assert_eq!(engine.history().messages().len(), 1);
        assert!(engine
            .history()
            .messages()
            .iter()
            .all(|m| matches!(m.role, crate::memory::ConversationRole::System)));
        assert_eq!(engine.archived_turns().len(), 1);
        assert_eq!(engine.archived_turns()[0].entries.len(), 1);
    }
}
