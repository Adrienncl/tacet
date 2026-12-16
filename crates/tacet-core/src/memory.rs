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

    /// Deterministic token estimate of the leading system prompt, if any.
    pub fn system_prompt_tokens(&self) -> usize {
        self.messages
            .first()
            .filter(|message| message.role == ConversationRole::System)
            .map(|message| crate::context::estimate_tokens(&message.content))
            .unwrap_or(0)
    }

    /// Character count of the leading system prompt, if any.
    pub fn system_prompt_chars(&self) -> usize {
        self.messages
            .first()
            .filter(|message| message.role == ConversationRole::System)
            .map(|message| message.content.chars().count())
            .unwrap_or(0)
    }

    /// Deterministic token estimate of the permanent history after the leading
    /// system prompt (the part bounded by the history share of the budget).
    pub fn non_system_tokens(&self) -> usize {
        self.messages
            .iter()
            .skip_while(|message| message.role == ConversationRole::System)
            .map(|message| crate::context::estimate_tokens(&message.content))
            .sum()
    }

    /// Characters held by the permanent history after the leading system prompt.
    pub fn non_system_chars(&self) -> usize {
        self.messages
            .iter()
            .skip_while(|message| message.role == ConversationRole::System)
            .map(|message| message.content.chars().count())
            .sum()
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
    /// Normalized source path when the vaulted output came from a file read.
    pub source_path: Option<String>,
    /// Content hash of that source file at read time, used to key vault pages
    /// as file observations without re-hashing every page.
    pub source_hash: Option<String>,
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
        self.store_with_source(tool_name, raw_output, None, None)
    }

    fn store_with_source(
        &mut self,
        tool_name: impl Into<String>,
        raw_output: String,
        source_path: Option<String>,
        source_hash: Option<String>,
    ) -> VaultId {
        self.next_id += 1;
        let id = VaultId(self.next_id);
        let entry = VaultEntry {
            id,
            tool_name: tool_name.into(),
            raw_output,
            source_path,
            source_hash,
        };
        self.total_bytes += vault_entry_bytes(&entry);
        self.entries.insert(id, entry);
        self.evict_to_fit(id);
        id
    }

    /// Tags a vaulted entry as coming from a specific file version so later
    /// `read_vault` pages can be keyed as file observations.
    pub(crate) fn set_source(&mut self, id: VaultId, source_path: String, source_hash: String) {
        if let Some(entry) = self.entries.get_mut(&id) {
            let old_bytes = vault_entry_bytes(entry);
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
            entry.source_path = Some(source_path);
            entry.source_hash = Some(source_hash);
            let new_bytes = vault_entry_bytes(entry);
            self.total_bytes += new_bytes;
        }
        self.evict_to_fit(id);
    }

    /// Normalized source path and content hash for a file-backed vault entry.
    pub(crate) fn source_of(&self, id: VaultId) -> Option<(&str, &str)> {
        let entry = self.entries.get(&id)?;
        Some((entry.source_path.as_deref()?, entry.source_hash.as_deref()?))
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
    entry.tool_name.len()
        + entry.raw_output.len()
        + entry.source_path.as_deref().map_or(0, str::len)
        + entry.source_hash.as_deref().map_or(0, str::len)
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
///
/// `ToolRequest::arguments_json` and `BoundedToolResult::preview_for_llm` are
/// the complete archive data. `BoundedToolResult::model_reference` is the
/// model-facing projection once a later step has consumed the full result: the
/// archive still keeps the full preview, while the LLM sees only this compact
/// reference (the full text stays retrievable through `read_vault`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ScratchpadEntry {
    ToolRequest {
        call_id: String,
        tool_name: String,
        arguments_json: String,
        /// Compact model-facing projection used by `openai::build_messages`
        /// (e.g. a post-execution `write_file` summary). The full arguments stay
        /// in `arguments_json` for the audit archive; this field is never
        /// serialized into `ArchivedTurn`.
        #[serde(skip)]
        model_arguments_json: Option<String>,
        /// Omitted from the model projection to keep the working context within
        /// its token budget. Never serialized into the audit archive.
        #[serde(skip)]
        model_hidden: bool,
    },
    BoundedToolResult {
        call_id: String,
        tool_name: String,
        preview_for_llm: String,
        vault_id: Option<VaultId>,
        /// Compact reference shown to the LLM after the consuming step. Never
        /// serialized into the audit archive, which keeps full entries.
        #[serde(skip)]
        model_reference: Option<String>,
        /// Omitted from the model projection together with its request pair.
        #[serde(skip)]
        model_hidden: bool,
        /// Normalized file source metadata for a vaulted/collapsed `read_file`
        /// result; never serialized into the audit archive.
        #[serde(skip)]
        source_path: Option<String>,
        #[serde(skip)]
        source_hash: Option<String>,
    },
}

impl ScratchpadEntry {
    /// Model-facing result projection: the compact reference once collapsed,
    /// otherwise the full bounded preview. `None` for tool requests and for
    /// entries omitted from the model projection to respect the budget.
    pub fn model_content(&self) -> Option<&str> {
        match self {
            Self::ToolRequest { .. } => None,
            Self::BoundedToolResult {
                preview_for_llm,
                model_reference,
                model_hidden,
                ..
            } if !*model_hidden => Some(model_reference.as_deref().unwrap_or(preview_for_llm)),
            Self::BoundedToolResult { .. } => None,
        }
    }

    /// Model-facing arguments projection for a tool request: the compact
    /// rewrite once executed (for write-like tools), otherwise the raw arguments.
    /// `None` for results.
    pub fn model_arguments(&self) -> Option<&str> {
        match self {
            Self::ToolRequest {
                arguments_json,
                model_arguments_json,
                ..
            } => Some(model_arguments_json.as_deref().unwrap_or(arguments_json)),
            Self::BoundedToolResult { .. } => None,
        }
    }
}

/// Out-of-context archive of a finished draft (used later for SQLite logs and Tauri).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchivedTurn {
    pub entries: Vec<ScratchpadEntry>,
}

/// Compact model-facing reference for a collapsed tool result. It names the
/// tool, call id, original size and vault entry so the model can fetch the full
/// text through `read_vault` if it really needs it.
pub fn collapsed_result_reference(
    tool_name: &str,
    call_id: &str,
    original_chars: usize,
    vault_id: VaultId,
) -> String {
    format!(
        "[result ref: {tool_name} {call_id}, {original_chars} chars, {vault_id}; read_vault(vault_id={})]",
        vault_id.0
    )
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
            model_arguments_json: None,
            model_hidden: false,
        });
    }

    /// Replaces the model-facing arguments of a recorded request (the archived
    /// `arguments_json` stays untouched). Returns `true` when the call exists.
    pub fn set_model_arguments(&mut self, call_id: &str, projection: impl Into<String>) -> bool {
        let projection = projection.into();
        for entry in &mut self.entries {
            if let ScratchpadEntry::ToolRequest {
                call_id: entry_call_id,
                model_arguments_json,
                ..
            } = entry
            {
                if entry_call_id == call_id {
                    *model_arguments_json = Some(projection);
                    return true;
                }
            }
        }
        false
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
            model_reference: None,
            model_hidden: false,
            source_path: None,
            source_hash: None,
        });
    }

    /// Associates a `read_file` result with its normalized source path and file
    /// content hash so an unvaulted result keeps that metadata when collapsed.
    pub fn set_result_source(
        &mut self,
        call_id: &str,
        source_path: impl Into<String>,
        source_hash: impl Into<String>,
    ) -> bool {
        let source_path = source_path.into();
        let source_hash = source_hash.into();
        for entry in &mut self.entries {
            if let ScratchpadEntry::BoundedToolResult {
                call_id: entry_call_id,
                source_path: entry_path,
                source_hash: entry_hash,
                ..
            } = entry
            {
                if entry_call_id == call_id {
                    *entry_path = Some(source_path);
                    *entry_hash = Some(source_hash);
                    return true;
                }
            }
        }
        false
    }

    pub fn entries(&self) -> &[ScratchpadEntry] {
        &self.entries
    }

    /// Collapses all results already consumed by the step that just answered
    /// (every result currently in the scratchpad).
    pub fn collapse_consumed_results(&mut self, vault: &mut OutputVault) -> usize {
        self.collapse_older_results(0, vault)
    }

    /// Replaces all but the last `keep_recent_results` results with a compact
    /// reference line. Collapsing is reversible: a result is vaulted before its
    /// model projection becomes a reference, so `read_vault` can still return
    /// the original text byte-for-byte even when the result fit in context whole.
    /// The archived full preview is never modified.
    pub fn collapse_older_results(
        &mut self,
        keep_recent_results: usize,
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
        let mut collapsed_count = 0;

        for &idx in &result_indices[..cutoff] {
            if let ScratchpadEntry::BoundedToolResult {
                call_id,
                tool_name,
                preview_for_llm,
                vault_id,
                model_reference,
                model_hidden,
                source_path,
                source_hash,
            } = &mut self.entries[idx]
            {
                if *model_hidden || model_reference.is_some() {
                    continue;
                }
                let preview_chars = preview_for_llm.chars().count();
                // Golden Rule #2: never destroy a result that the vault cannot
                // return. A normal result under the output budget has no
                // `vault_id` yet, so store its full preview now before the model
                // only sees a ref. A `read_vault` result already points at its
                // source vault: it must never be vaulted again (no nested vault).
                let orig_chars;
                let id = if tool_name == "read_vault" {
                    match *vault_id {
                        Some(source_id) => {
                            orig_chars = preview_chars;
                            source_id
                        }
                        None => {
                            *model_reference = Some(format!(
                                "[result ref: {tool_name} {call_id}, {preview_chars} chars]"
                            ));
                            collapsed_count += 1;
                            continue;
                        }
                    }
                } else {
                    let id = *vault_id.get_or_insert_with(|| {
                        vault.store_with_source(
                            tool_name.clone(),
                            preview_for_llm.clone(),
                            source_path.clone(),
                            source_hash.clone(),
                        )
                    });
                    orig_chars = vault
                        .raw_output(id)
                        .map(|raw| raw.chars().count())
                        .unwrap_or(preview_chars);
                    id
                };
                *model_reference = Some(collapsed_result_reference(
                    tool_name, call_id, orig_chars, id,
                ));
                collapsed_count += 1;
            }
        }

        collapsed_count
    }

    /// Local deterministic token estimate of everything the current-turn
    /// working context contributes to the prompt: user input, optional forced
    /// nudge, visible tool requests and model-facing (full or reference) tool
    /// results.
    pub fn estimate_model_tokens(&self, user_input: &str, nudge: Option<&str>) -> usize {
        let mut total = crate::context::estimate_tokens(user_input);
        if let Some(nudge) = nudge {
            total = total.saturating_add(crate::context::estimate_tokens(nudge));
        }
        for entry in &self.entries {
            match entry {
                ScratchpadEntry::ToolRequest {
                    call_id,
                    tool_name,
                    arguments_json,
                    model_arguments_json,
                    model_hidden,
                } if !*model_hidden => {
                    let projected_arguments =
                        model_arguments_json.as_deref().unwrap_or(arguments_json);
                    total = total
                        .saturating_add(crate::context::estimate_tokens(projected_arguments))
                        .saturating_add(crate::context::estimate_tokens(tool_name))
                        .saturating_add(crate::context::estimate_tokens(call_id));
                }
                ScratchpadEntry::BoundedToolResult {
                    call_id,
                    preview_for_llm,
                    model_reference,
                    model_hidden,
                    ..
                } if !*model_hidden => {
                    let content = model_reference.as_deref().unwrap_or(preview_for_llm);
                    total = total
                        .saturating_add(crate::context::estimate_tokens(call_id))
                        .saturating_add(crate::context::estimate_tokens(content));
                }
                _ => {}
            }
        }
        total
    }

    /// Fits the model-facing working context into `working_token_budget`.
    /// Older references are dropped whole first (request and result pair), so a
    /// kept reference is never truncated and always keeps its `read_vault` link;
    /// the latest step's full results stay intact as long as the budget allows.
    /// When needed, remaining full results are collapsed and whole oldest pairs
    /// are omitted from the model projection (the archive keeps them) until the
    /// projected context fits or only the fixed user input/nudge remains.
    pub fn fit_working_budget(
        &mut self,
        working_token_budget: usize,
        user_input: &str,
        nudge: Option<&str>,
        vault: &mut OutputVault,
    ) {
        let mut used = self.estimate_model_tokens(user_input, nudge);
        if used <= working_token_budget {
            return;
        }

        // Drop already-collapsed older pairs whole instead of slicing their
        // reference line, which would lose the vault link.
        while used > working_token_budget {
            let Some(call_id) = self.oldest_visible_collapsed_pair() else {
                break;
            };
            self.hide_pair(&call_id);
            used = self.estimate_model_tokens(user_input, nudge);
        }
        if used <= working_token_budget {
            return;
        }

        // References alone cannot absorb the excess: collapse any remaining
        // full result, then omit whole oldest pairs oldest first if still over.
        self.collapse_older_results(0, vault);
        used = self.estimate_model_tokens(user_input, nudge);
        while used > working_token_budget {
            let Some(call_id) = self.oldest_visible_pair() else {
                break;
            };
            self.hide_pair(&call_id);
            used = self.estimate_model_tokens(user_input, nudge);
        }
    }

    fn oldest_visible_collapsed_pair(&self) -> Option<String> {
        self.entries.iter().find_map(|entry| match entry {
            ScratchpadEntry::BoundedToolResult {
                call_id,
                model_reference: Some(_),
                model_hidden: false,
                ..
            } => Some(call_id.clone()),
            _ => None,
        })
    }

    fn oldest_visible_pair(&self) -> Option<String> {
        self.entries.iter().find_map(|entry| match entry {
            ScratchpadEntry::ToolRequest {
                call_id,
                model_hidden: false,
                ..
            }
            | ScratchpadEntry::BoundedToolResult {
                call_id,
                model_hidden: false,
                ..
            } => Some(call_id.clone()),
            _ => None,
        })
    }

    fn hide_pair(&mut self, call_id: &str) {
        for entry in &mut self.entries {
            match entry {
                ScratchpadEntry::ToolRequest {
                    call_id: id,
                    model_hidden,
                    ..
                }
                | ScratchpadEntry::BoundedToolResult {
                    call_id: id,
                    model_hidden,
                    ..
                } if id == call_id => *model_hidden = true,
                _ => {}
            }
        }
    }

    /// Consumes (`self` by value) the draft at the end of the turn:
    /// in Rust this guarantees at compile time that the draft can never be reused.
    pub fn purge_into_archive(self) -> ArchivedTurn {
        ArchivedTurn {
            entries: self.entries,
        }
    }
}
