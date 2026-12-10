//! Physical separation of memory:
//! 1. `SessionHistory`: long-term memory sent to the LLM (never any tools inside).
//! 2. `TurnScratchpad`: throwaway draft for the duration of a task, destroyed at the end of the turn.
//! 3. `OutputVault`: out-of-context store keeping the full raw outputs on the Rust side.

use std::collections::HashMap;
use std::fmt;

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

/// Long-term memory of the conversation (ultra-light in tokens).
#[derive(Debug, Default, Clone)]
pub struct SessionHistory {
    messages: Vec<ConversationMessage>,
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
}

/// Short identifier of a raw output stored outside the LLM context (e.g. `vault#1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
#[derive(Debug, Clone)]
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
#[derive(Debug, Clone)]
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
