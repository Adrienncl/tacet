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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

/// Out-of-context store: keeps the complete tool outputs on the Rust side
/// without ever sending them whole into the LLM prompt.
#[derive(Debug, Default)]
pub struct OutputVault {
    next_id: u64,
    entries: HashMap<VaultId, VaultEntry>,
}

impl OutputVault {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn store(&mut self, tool_name: impl Into<String>, raw_output: String) -> VaultId {
        self.next_id += 1;
        let id = VaultId(self.next_id);
        self.entries.insert(
            id,
            VaultEntry {
                id,
                tool_name: tool_name.into(),
                raw_output,
            },
        );
        id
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
        let entry = self.entries.get(&id)?;
        let skip = start_line.saturating_sub(1);
        let total_lines = entry.raw_output.lines().count();
        let lines: Vec<String> = entry
            .raw_output
            .lines()
            .enumerate()
            .skip(skip)
            .take(max_lines)
            .map(|(idx, line)| format!("{}:{line}", idx + 1))
            .collect();
        if lines.is_empty() {
            return Some(format!(
                "[lines empty; total_lines={total_lines}, start_line={start_line}]"
            ));
        }
        let first = skip + 1;
        let last = skip + lines.len();
        Some(format!(
            "[lines {first}..{last} / {total_lines}]\n{}",
            lines.join("\n")
        ))
    }

    /// Lets you inspect the last `tail_lines` numbered lines of an archived output.
    pub fn read_tail_lines(&self, id: VaultId, tail_lines: usize) -> Option<String> {
        let entry = self.entries.get(&id)?;
        let all_lines: Vec<&str> = entry.raw_output.lines().collect();
        let total = all_lines.len();
        if total == 0 || tail_lines == 0 {
            return Some(format!("[lines empty; total_lines={total}]"));
        }
        let start_idx = total.saturating_sub(tail_lines);
        let rendered: Vec<String> = all_lines[start_idx..]
            .iter()
            .enumerate()
            .map(|(offset, line)| format!("{}:{line}", start_idx + offset + 1))
            .collect();
        Some(format!(
            "[lines {}..{total} / {total}]\n{}",
            start_idx + 1,
            rendered.join("\n")
        ))
    }

    pub fn total_entries(&self) -> usize {
        self.entries.len()
    }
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
