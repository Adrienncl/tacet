//! Séparation physique de la mémoire :
//! 1. `SessionHistory` : mémoire long terme envoyée au LLM (jamais d'outils dedans).
//! 2. `TurnScratchpad` : brouillon jetable le temps d'une tâche, détruit à la fin du tour.
//! 3. `OutputVault` : coffre hors-contexte qui garde les sorties brutes complètes côté Rust.

use std::collections::HashMap;
use std::fmt;

/// Rôles autorisés dans l'historique permanent.
/// Note : Il n'y a PAS de variante `Tool`. Le compilateur Rust interdit
/// physiquement d'insérer un résultat d'outil dans `SessionHistory`.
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

/// Mémoire long terme de la conversation (ultra-légère en tokens).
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

/// Identifiant court d'une sortie brute stockée hors du contexte LLM (ex: `vault#1`).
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

/// Coffre hors-contexte : conserve les sorties complètes des outils côté Rust
/// sans jamais les envoyer entières dans le prompt du LLM.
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

    /// Permet d'inspecter une tranche précise (en caractères UTF-8) d'une sortie archivée.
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

    /// Permet d'inspecter une plage de lignes numérotées (1-based) d'une sortie archivée.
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

    /// Permet d'inspecter les `tail_lines` dernières lignes numérotées d'une sortie archivée.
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

/// Étape intermédiaire stockée uniquement dans le brouillon du tour en cours.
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

/// Archive hors-contexte d'un brouillon terminé (servira pour les logs SQLite et Tauri).
#[derive(Debug, Clone)]
pub struct ArchivedTurn {
    pub entries: Vec<ScratchpadEntry>,
}

/// Brouillon jetable : vit uniquement pendant l'exécution d'une tâche.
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

    /// Opti #3 (Scratchpad Folding intra-tour) :
    /// Compresse les résultats d'outils des étapes *précédentes* (déjà lus par le LLM)
    /// tout en gardant intacts les `keep_recent_results` derniers résultats.
    pub fn fold_older_results(
        &mut self,
        keep_recent_results: usize,
        max_folded_chars: usize,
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
                preview_for_llm,
                vault_id,
                ..
            } = &mut self.entries[idx]
            {
                let orig_chars = preview_for_llm.chars().count();
                if orig_chars > max_folded_chars {
                    let snippet: String = preview_for_llm
                        .replace('\n', " ")
                        .chars()
                        .take(max_folded_chars.saturating_sub(50))
                        .collect();
                    let vault_note = vault_id.map(|id| format!(" -> {id}")).unwrap_or_default();
                    *preview_for_llm =
                        format!("[déjà lu: {snippet}... ({orig_chars} chars{vault_note})]");
                    folded_count += 1;
                }
            }
        }

        folded_count
    }

    /// Folding par paliers (KV-cache friendly) :
    /// Ne modifie aucune entrée tant que le volume total du scratchpad reste sous `trigger_chars`
    /// ou que le gain potentiel est inférieur à `min_savings_chars`, afin de garder le préfixe
    /// strictement append-only le plus longtemps possible.
    pub fn fold_if_over_budget(
        &mut self,
        trigger_chars: usize,
        min_savings_chars: usize,
        keep_recent_results: usize,
        max_folded_chars: usize,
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

        self.fold_older_results(keep_recent_results, max_folded_chars)
    }

    /// Consomme (`self` par valeur) le brouillon à la fin du tour :
    /// En Rust, cela garantit à la compilation que ce brouillon ne peut plus être réutilisé.
    pub fn purge_into_archive(self) -> ArchivedTurn {
        ArchivedTurn {
            entries: self.entries,
        }
    }
}
