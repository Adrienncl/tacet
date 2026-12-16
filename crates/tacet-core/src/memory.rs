//! Physical separation of memory:
//! 1. `SessionHistory`: long-term memory sent to the LLM (never any tools inside).
//! 2. `TurnScratchpad`: throwaway draft for the duration of a task, destroyed at the end of the turn.
//! 3. `OutputVault`: out-of-context store keeping the full raw outputs on the Rust side.

use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Roles allowed in the permanent history.
/// Note: there is NO `Tool` variant. The Rust compiler physically forbids
/// inserting a tool result into `SessionHistory`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationRole {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationMessage {
    pub role: ConversationRole,
    pub content: String,
}

/// Why restored messages cannot form a valid permanent `SessionHistory`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryError {
    Empty,
    MissingLeadingSystem,
    UnexpectedSystem(usize),
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HistoryError::Empty => write!(f, "restored history is empty"),
            HistoryError::MissingLeadingSystem => {
                write!(f, "restored history must start with a system message")
            }
            HistoryError::UnexpectedSystem(index) => {
                write!(
                    f,
                    "restored history has an unexpected system message at index {index}"
                )
            }
        }
    }
}

impl std::error::Error for HistoryError {}

/// Default cap (in characters) on the permanent `SessionHistory`. At ~4 chars
/// per token this is ~10k tokens, leaving room for tools inside a usual context
/// window while stopping a 24/7 session from growing forever.
pub const DEFAULT_HISTORY_MAX_CHARS: usize = 40_000;
/// Most recent turns (a user message and its assistant answer) that history
/// compaction never touches.
pub const DEFAULT_HISTORY_KEEP_RECENT_TURNS: usize = 2;
/// Hard cap on the deterministic summary written in place of compacted messages.
const HISTORY_SUMMARY_MAX_CHARS: usize = 1_200;
/// Longest excerpt kept per compacted message inside the summary.
const HISTORY_SUMMARY_EXCERPT_CHARS: usize = 160;
/// Marker that identifies the assistant message produced by compaction, so a
/// later pass never folds the summary into itself or counts it as an original.
const HISTORY_SUMMARY_PREFIX: &str = "[Mémoire compactée :";

/// Outcome of one history compaction pass, reported to telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryCompaction {
    /// Original messages replaced by the summary (a previous summary is carried
    /// over and never counted here).
    pub removed: usize,
    /// Messages left in the history after compaction (summary included).
    pub kept: usize,
    pub chars_before: usize,
    pub chars_after: usize,
}

impl HistoryCompaction {
    /// Characters removed from the prompt by this pass.
    pub fn saved_chars(&self) -> usize {
        self.chars_before.saturating_sub(self.chars_after)
    }
}

/// Long-term memory of the conversation (ultra-light in tokens).
#[derive(Debug, Default, Clone)]
pub struct SessionHistory {
    messages: Vec<ConversationMessage>,
    /// Original messages already folded into the leading summary message.
    compacted_messages: usize,
}

impl SessionHistory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_system_prompt(prompt: impl Into<String>) -> Self {
        let mut history = Self::new();
        history.push_system(prompt);
        history
    }

    /// Rebuilds a permanent history from restored messages.
    ///
    /// Only a leading `System` message followed by `User`/`Assistant` messages is
    /// accepted; the list is rejected unchanged otherwise.
    pub fn from_messages(messages: Vec<ConversationMessage>) -> Result<Self, HistoryError> {
        Self::validate_messages(&messages)?;
        let mut history = Self::new();
        history.messages = messages;
        Ok(history)
    }

    pub(crate) fn validate(&self) -> Result<(), HistoryError> {
        Self::validate_messages(&self.messages)
    }

    fn validate_messages(messages: &[ConversationMessage]) -> Result<(), HistoryError> {
        let Some(first) = messages.first() else {
            return Err(HistoryError::Empty);
        };
        if first.role != ConversationRole::System {
            return Err(HistoryError::MissingLeadingSystem);
        }
        if let Some((index, _)) = messages
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, message)| message.role == ConversationRole::System)
        {
            return Err(HistoryError::UnexpectedSystem(index));
        }
        Ok(())
    }

    pub fn push_system(&mut self, content: impl Into<String>) {
        self.messages.push(ConversationMessage {
            role: ConversationRole::System,
            content: content.into(),
        });
    }

    pub fn push_user(&mut self, content: impl Into<String>) {
        self.messages.push(ConversationMessage {
            role: ConversationRole::User,
            content: content.into(),
        });
    }

    pub fn push_assistant(&mut self, content: impl Into<String>) {
        self.messages.push(ConversationMessage {
            role: ConversationRole::Assistant,
            content: content.into(),
        });
    }

    pub fn messages(&self) -> &[ConversationMessage] {
        &self.messages
    }

    /// Total prompt characters held by the permanent history.
    pub fn total_chars(&self) -> usize {
        self.messages
            .iter()
            .map(|message| message.content.chars().count())
            .sum()
    }

    /// Folds the oldest compactable messages into one summary until the history
    /// fits `max_chars`. Meant to run **between two turns only**: the engine calls
    /// it once the finished turn's (user, assistant) pair is written.
    ///
    /// The system prompt, the leading summary and the last `keep_recent_turns`
    /// turns are never touched, and the replacement is a single deterministic
    /// assistant message built in Rust: no extra LLM call is spent on compaction.
    /// A pass leaves the history untouched (and returns `None`) when it cannot
    /// produce a non-empty summary that is strictly smaller than what it replaces.
    pub fn compact_to_budget(
        &mut self,
        max_chars: usize,
        keep_recent_turns: usize,
    ) -> Option<HistoryCompaction> {
        let chars_before = self.total_chars();
        if chars_before <= max_chars {
            return None;
        }

        let mut removed = 0usize;
        // Each pass removes at least one original message, so the message count
        // bounds the work and no loop can run forever.
        for _ in 0..self.messages.len() {
            if self.total_chars() <= max_chars {
                break;
            }
            let Some((start, end)) = self.oldest_compactable_block(keep_recent_turns) else {
                break;
            };
            let block: Vec<ConversationMessage> = self.messages[start..end].to_vec();
            let block_chars: usize = block
                .iter()
                .map(|message| message.content.chars().count())
                .sum();

            // The existing summary is carried over verbatim (never re-excerpted),
            // and its message is counted once, not once per pass.
            let (replace_start, previous, previous_chars) = match self.summary_index() {
                Some(idx) => (
                    idx,
                    Some(self.messages[idx].content.clone()),
                    self.messages[idx].content.chars().count(),
                ),
                None => (start, None, 0),
            };
            let replaced_chars = block_chars + previous_chars;
            // Keep the summary well below what it replaces, so every pass actually
            // shrinks the prompt; a tiny block then produces no room at all.
            let summary_budget = (replaced_chars / 2).min(HISTORY_SUMMARY_MAX_CHARS);
            let original_total = self.compacted_messages + block.len();
            let summary = build_compaction_summary(
                previous.as_deref(),
                &block,
                original_total,
                summary_budget,
            );

            // An OpenAI-compatible provider rejects an empty message, and a summary
            // that does not shrink the prompt would only burn tokens: stop instead.
            if summary.trim().is_empty() || summary.chars().count() >= replaced_chars {
                break;
            }

            self.messages.splice(
                replace_start..end,
                std::iter::once(ConversationMessage {
                    role: ConversationRole::Assistant,
                    content: summary,
                }),
            );
            self.compacted_messages = original_total;
            removed += block.len();
        }

        if removed == 0 {
            return None;
        }
        let chars_after = self.total_chars();
        Some(HistoryCompaction {
            removed,
            kept: self.messages.len(),
            chars_before,
            chars_after,
        })
    }

    /// Index of the compaction summary, which always sits right after the leading
    /// system prompts. `None` when no compaction happened yet.
    fn summary_index(&self) -> Option<usize> {
        let index = self
            .messages
            .iter()
            .take_while(|message| message.role == ConversationRole::System)
            .count();
        self.messages
            .get(index)
            .filter(|message| is_compaction_summary(message))
            .map(|_| index)
    }

    /// `(start, end)` of the oldest contiguous run of original User/Assistant
    /// messages that may be compacted. It starts after the leading system prompts
    /// and the summary, and stops before a system message, the summary or the
    /// protected recent turns.
    fn oldest_compactable_block(&self, keep_recent_turns: usize) -> Option<(usize, usize)> {
        let start = self.summary_index().map(|idx| idx + 1).unwrap_or_else(|| {
            self.messages
                .iter()
                .take_while(|message| message.role == ConversationRole::System)
                .count()
        });
        if start >= self.messages.len() {
            return None;
        }

        let boundary = if keep_recent_turns == 0 {
            self.messages.len()
        } else {
            let user_indices: Vec<usize> = self
                .messages
                .iter()
                .enumerate()
                .filter(|(_, message)| message.role == ConversationRole::User)
                .map(|(idx, _)| idx)
                .collect();
            if user_indices.len() <= keep_recent_turns {
                return None;
            }
            user_indices[user_indices.len() - keep_recent_turns]
        };

        // `start` always sits right after the real summary, so the summary itself
        // can never be inside this window. Only a system message ends the block:
        // testing the summary marker here would mistake an ordinary assistant
        // reply that happens to start with the marker for a boundary, and that
        // false boundary would then stop every later pass from compacting.
        let end = self.messages[start..]
            .iter()
            .position(|message| message.role == ConversationRole::System)
            .map(|offset| start + offset)
            .unwrap_or(self.messages.len())
            .min(boundary);

        (end > start).then_some((start, end))
    }
}

/// `true` for the single assistant message written by a previous compaction pass.
fn is_compaction_summary(message: &ConversationMessage) -> bool {
    message.role == ConversationRole::Assistant
        && message.content.starts_with(HISTORY_SUMMARY_PREFIX)
}

/// Deterministic, bounded summary of the messages a compaction pass folds.
///
/// The previous summary is carried over line by line, never re-excerpted, so the
/// details are not lost twice. `original_total` is the number of original messages
/// the summary now stands for, which is what the header reports. No timestamp or
/// random value ever enters the prompt.
fn build_compaction_summary(
    previous: Option<&str>,
    block: &[ConversationMessage],
    original_total: usize,
    max_chars: usize,
) -> String {
    let mut summary =
        format!("{HISTORY_SUMMARY_PREFIX} {original_total} message(s) antérieur(s) résumé(s)]\n");
    let mut omitted = 0usize;

    if let Some(previous) = previous {
        for line in previous.lines().skip(1) {
            if line.is_empty() || line.starts_with("[…") {
                continue;
            }
            if summary.chars().count() + line.chars().count() + 1 > max_chars {
                omitted += 1;
                continue;
            }
            summary.push_str(line);
            summary.push('\n');
        }
    }

    for message in block {
        let role = match message.role {
            ConversationRole::System => "System",
            ConversationRole::User => "User",
            ConversationRole::Assistant => "Assistant",
        };
        let excerpt = single_line_excerpt(&message.content, HISTORY_SUMMARY_EXCERPT_CHARS);
        if excerpt.is_empty() {
            continue;
        }
        let line = format!("- {role}: {excerpt}\n");
        if summary.chars().count() + line.chars().count() > max_chars {
            omitted += 1;
            continue;
        }
        summary.push_str(&line);
    }

    if omitted > 0 {
        summary.push_str(&format!(
            "[… {omitted} message(s) supplémentaire(s) omis pour tenir le budget]\n"
        ));
    }
    summary.chars().take(max_chars).collect()
}

/// Collapses a message to one line and caps it at `max_chars` (ellipsis included).
fn single_line_excerpt(content: &str, max_chars: usize) -> String {
    let flat = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        return flat;
    }
    let mut excerpt: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
    excerpt.push('…');
    excerpt
}

/// Short identifier of a raw output stored outside the LLM context (e.g. `vault#1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct VaultId(pub u64);

impl fmt::Display for VaultId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "vault#{}", self.0)
    }
}

#[derive(Debug, Clone)]
pub struct VaultEntry {
    pub id: VaultId,
    pub tool_name: String,
    pub raw_output: String,
}

/// Default number of entries kept by an `OutputVault` before FIFO eviction.
pub const DEFAULT_MAX_VAULT_ENTRIES: usize = 64;
/// Default heap budget (bytes) kept by an `OutputVault` before FIFO eviction.
pub const DEFAULT_MAX_VAULT_BYTES: usize = 8 * 1024 * 1024;

/// Out-of-context store: keeps the complete tool outputs on the Rust side
/// without ever sending them whole into the LLM prompt.
///
/// Retention is bounded so a long CLI session or a 24/7 daemon cannot grow
/// forever: the oldest entries are evicted first (FIFO) once a cap is reached.
#[derive(Debug)]
pub struct OutputVault {
    next_id: u64,
    entries: HashMap<VaultId, VaultEntry>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for OutputVault {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputVault {
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_VAULT_ENTRIES, DEFAULT_MAX_VAULT_BYTES)
    }

    /// Builds a vault with an explicit retention policy. The entry that is being
    /// stored is always kept, even when it alone exceeds `max_bytes`, so `store`
    /// never hands out an id that is already unreadable.
    pub fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            next_id: 0,
            entries: HashMap::new(),
            total_bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    pub fn store(&mut self, tool_name: impl Into<String>, raw_output: String) -> VaultId {
        self.next_id += 1;
        let id = VaultId(self.next_id);
        let entry = VaultEntry {
            id,
            tool_name: tool_name.into(),
            raw_output,
        };
        self.total_bytes += vault_entry_bytes(&entry);
        self.entries.insert(id, entry);
        self.evict_to_fit(id);
        id
    }

    /// FIFO eviction: the lowest ids (stored first) leave first. The fresh entry
    /// is never evicted by the `store` call that created it.
    fn evict_to_fit(&mut self, fresh: VaultId) {
        while self.entries.len() > self.max_entries
            || (self.total_bytes > self.max_bytes && self.entries.len() > 1)
        {
            let Some(oldest) = self.entries.keys().copied().filter(|id| *id != fresh).min() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(vault_entry_bytes(&removed));
            }
        }
    }

    /// `true` when this id was issued by `store` and its entry has since been evicted.
    pub fn is_expired(&self, id: VaultId) -> bool {
        id.0 >= 1 && id.0 <= self.next_id && !self.entries.contains_key(&id)
    }

    /// Raw payload still held for `id`, used by the engine to track which
    /// character/line ranges were already served during the active turn.
    pub(crate) fn raw_output(&self, id: VaultId) -> Option<&str> {
        self.entries.get(&id).map(|entry| entry.raw_output.as_str())
    }

    /// Lets you inspect an exact slice (in UTF-8 characters) of an archived output.
    pub fn read_slice(&self, id: VaultId, offset_chars: usize, max_chars: usize) -> Option<String> {
        let entry = self.entries.get(&id)?;
        let slice: String = entry
            .raw_output
            .chars()
            .skip(offset_chars)
            .take(max_chars)
            .collect();
        Some(slice)
    }

    /// Lets you inspect a numbered line range (1-based) of an archived output.
    pub fn read_lines(&self, id: VaultId, start_line: usize, max_lines: usize) -> Option<String> {
        self.read_lines_bounded(id, start_line, max_lines, usize::MAX)
            .map(|(content, _)| content)
    }

    /// Renders a numbered line range like `read_lines`, but stops before the
    /// rendered text (header included) exceeds `max_chars`. The `bool` is `true`
    /// when the budget, not the requested range, ended the read; the header then
    /// shows the range actually returned so every displayed number stays true.
    pub fn read_lines_bounded(
        &self,
        id: VaultId,
        start_line: usize,
        max_lines: usize,
        max_chars: usize,
    ) -> Option<(String, bool)> {
        let entry = self.entries.get(&id)?;
        let skip = start_line.saturating_sub(1);
        let total_lines = entry.raw_output.lines().count();
        let first = skip + 1;

        let mut rendered: Vec<String> = Vec::new();
        let mut body_chars = 0usize;
        let mut complete = true;

        for (idx, line) in entry
            .raw_output
            .lines()
            .enumerate()
            .skip(skip)
            .take(max_lines)
        {
            let numbered = format!("{}:{line}", idx + 1);
            let sep = usize::from(!rendered.is_empty());
            let header_chars = format!("[lines {first}..{} / {total_lines}]\n", idx + 1)
                .chars()
                .count();
            let used = header_chars
                .saturating_add(body_chars)
                .saturating_add(sep)
                .saturating_add(numbered.chars().count());
            if used > max_chars {
                complete = false;
                break;
            }
            body_chars += sep + numbered.chars().count();
            rendered.push(numbered);
        }

        if rendered.is_empty() {
            let message = if max_lines == 0 || skip >= total_lines {
                format!("[lines empty; total_lines={total_lines}, start_line={start_line}]")
            } else {
                format!(
                    "[line {start_line} does not fit the {max_chars}-char budget; total_lines={total_lines}]"
                )
            };
            return Some((truncate_to_chars(message, max_chars), false));
        }

        let last = skip + rendered.len();
        Some((
            format!(
                "[lines {first}..{last} / {total_lines}]\n{}",
                rendered.join("\n")
            ),
            !complete,
        ))
    }

    /// Lets you inspect the last `tail_lines` numbered lines of an archived output.
    pub fn read_tail_lines(&self, id: VaultId, tail_lines: usize) -> Option<String> {
        self.read_tail_lines_bounded(id, tail_lines, usize::MAX)
            .map(|(content, _)| content)
    }

    /// Budget-bounded variant of `read_tail_lines`; see `read_lines_bounded`.
    ///
    /// When the budget cannot hold the whole tail window, the end of the window is
    /// kept rather than its beginning: a tail read exists to surface the last lines
    /// (final error, stack trace), so dropping them would defeat its purpose.
    pub fn read_tail_lines_bounded(
        &self,
        id: VaultId,
        tail_lines: usize,
        max_chars: usize,
    ) -> Option<(String, bool)> {
        let entry = self.entries.get(&id)?;
        let total_lines = entry.raw_output.lines().count();
        if total_lines == 0 || tail_lines == 0 {
            return Some((format!("[lines empty; total_lines={total_lines}]"), false));
        }
        let start_line = total_lines.saturating_sub(tail_lines) + 1;
        if let Some((content, false)) =
            self.read_lines_bounded(id, start_line, tail_lines, max_chars)
        {
            return Some((content, false));
        }

        // The whole window does not fit: render it backwards from the last line so
        // the retained slice is the true end of the output.
        let window: Vec<&str> = entry.raw_output.lines().skip(start_line - 1).collect();
        let mut rendered: Vec<String> = Vec::new();
        let mut body_chars = 0usize;
        let mut first_line = total_lines;

        for (offset, line) in window.iter().enumerate().rev() {
            let number = start_line + offset;
            let numbered = format!("{number}:{line}");
            let sep = usize::from(!rendered.is_empty());
            let header_chars = format!("[lines {number}..{total_lines} / {total_lines}]\n")
                .chars()
                .count();
            let used = header_chars
                .saturating_add(body_chars)
                .saturating_add(sep)
                .saturating_add(numbered.chars().count());
            if used > max_chars {
                break;
            }
            body_chars += sep + numbered.chars().count();
            rendered.push(numbered);
            first_line = number;
        }

        if rendered.is_empty() {
            return Some((
                truncate_to_chars(
                    format!(
                        "[line {total_lines} does not fit the {max_chars}-char budget; total_lines={total_lines}]"
                    ),
                    max_chars,
                ),
                false,
            ));
        }

        let clamped = rendered.len() < window.len();
        rendered.reverse();
        Some((
            format!(
                "[lines {first_line}..{total_lines} / {total_lines}]\n{}",
                rendered.join("\n")
            ),
            clamped,
        ))
    }

    pub fn total_entries(&self) -> usize {
        self.entries.len()
    }

    /// Heap bytes currently held by the vault (tool names + raw outputs).
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

fn vault_entry_bytes(entry: &VaultEntry) -> usize {
    entry.tool_name.len() + entry.raw_output.len()
}

/// Last-resort guard: no rendered read may exceed the preview budget in characters.
fn truncate_to_chars(text: String, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text;
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

/// Intermediate step stored only in the draft of the active turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ScratchpadEntry {
    ToolRequest {
        call_id: String,
        tool_name: String,
        arguments_json: String,
    },
    BoundedToolResult {
        call_id: String,
        tool_name: String,
        preview_for_llm: String,
        vault_id: Option<VaultId>,
    },
}

/// Out-of-context archive of a finished draft (used later for SQLite logs and Tauri).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchivedTurn {
    pub entries: Vec<ScratchpadEntry>,
}

/// Throwaway draft: lives only for the duration of a task.
#[derive(Debug, Default)]
pub struct TurnScratchpad {
    entries: Vec<ScratchpadEntry>,
}

impl TurnScratchpad {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_request(
        &mut self,
        call_id: impl Into<String>,
        tool_name: impl Into<String>,
        arguments_json: impl Into<String>,
    ) {
        self.entries.push(ScratchpadEntry::ToolRequest {
            call_id: call_id.into(),
            tool_name: tool_name.into(),
            arguments_json: arguments_json.into(),
        });
    }

    pub fn record_result(
        &mut self,
        call_id: impl Into<String>,
        tool_name: impl Into<String>,
        preview_for_llm: impl Into<String>,
        vault_id: Option<VaultId>,
    ) {
        self.entries.push(ScratchpadEntry::BoundedToolResult {
            call_id: call_id.into(),
            tool_name: tool_name.into(),
            preview_for_llm: preview_for_llm.into(),
            vault_id,
        });
    }

    pub fn entries(&self) -> &[ScratchpadEntry] {
        &self.entries
    }

    /// Opti #3 (intra-turn Scratchpad Folding):
    /// Compresses the tool results of *previous* steps (already read by the LLM)
    /// while keeping the last `keep_recent_results` results intact.
    ///
    /// Folding is always reversible: a result is vaulted before its preview is
    /// replaced by a stub, so `read_vault` can still return the original text
    /// byte-for-byte even when the result stayed below the `OutputVault` cap.
    pub fn fold_older_results(
        &mut self,
        keep_recent_results: usize,
        max_folded_chars: usize,
        vault: &mut OutputVault,
    ) -> usize {
        let result_indices: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| {
                matches!(e, ScratchpadEntry::BoundedToolResult { .. }).then_some(idx)
            })
            .collect();

        if result_indices.len() <= keep_recent_results {
            return 0;
        }

        let cutoff = result_indices.len() - keep_recent_results;
        let mut folded_count = 0;

        for &idx in &result_indices[..cutoff] {
            if let ScratchpadEntry::BoundedToolResult {
                tool_name,
                preview_for_llm,
                vault_id,
                ..
            } = &mut self.entries[idx]
            {
                let orig_chars = preview_for_llm.chars().count();
                if orig_chars > max_folded_chars {
                    // Golden Rule #2: never destroy a result that the vault cannot
                    // return. A result under `tool_max_chars` has no `vault_id` yet,
                    // so store its full preview now, before folding shrinks it.
                    let id = *vault_id.get_or_insert_with(|| {
                        vault.store(tool_name.clone(), preview_for_llm.clone())
                    });
                    let snippet: String = preview_for_llm
                        .replace('\n', " ")
                        .chars()
                        .take(max_folded_chars.saturating_sub(50))
                        .collect();
                    *preview_for_llm =
                        format!("[déjà lu: {snippet}... ({orig_chars} chars -> {id})]");
                    folded_count += 1;
                }
            }
        }

        folded_count
    }

    /// Threshold-based folding (KV-cache friendly):
    /// Touches no entry while the total scratchpad volume stays under `trigger_chars`
    /// or while the potential gain is below `min_savings_chars`, so the prefix stays
    /// strictly append-only for as long as possible.
    pub fn fold_if_over_budget(
        &mut self,
        trigger_chars: usize,
        min_savings_chars: usize,
        keep_recent_results: usize,
        max_folded_chars: usize,
        vault: &mut OutputVault,
    ) -> usize {
        let result_indices: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| {
                matches!(e, ScratchpadEntry::BoundedToolResult { .. }).then_some(idx)
            })
            .collect();

        if result_indices.len() <= keep_recent_results {
            return 0;
        }

        let total_chars: usize = result_indices
            .iter()
            .map(|&idx| match &self.entries[idx] {
                ScratchpadEntry::BoundedToolResult {
                    preview_for_llm, ..
                } => preview_for_llm.chars().count(),
                _ => 0,
            })
            .sum();

        if total_chars < trigger_chars {
            return 0;
        }

        let cutoff = result_indices.len() - keep_recent_results;
        let potential_savings: usize = result_indices[..cutoff]
            .iter()
            .map(|&idx| match &self.entries[idx] {
                ScratchpadEntry::BoundedToolResult {
                    preview_for_llm, ..
                } => preview_for_llm
                    .chars()
                    .count()
                    .saturating_sub(max_folded_chars),
                _ => 0,
            })
            .sum();

        if potential_savings < min_savings_chars {
            return 0;
        }

        self.fold_older_results(keep_recent_results, max_folded_chars, vault)
    }

    /// Consumes (`self` by value) the draft at the end of the turn:
    /// in Rust this guarantees at compile time that the draft can never be reused.
    pub fn purge_into_archive(self) -> ArchivedTurn {
        ArchivedTurn {
            entries: self.entries,
        }
    }
}
