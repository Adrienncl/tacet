//! Contrat des outils Rust et plafonnement automatique des sorties.

use std::future::Future;
use std::pin::Pin;

use crate::memory::{OutputVault, VaultId};

/// Définition compacte d'un outil (on évite les descriptions verbeuses qui brûlent des tokens).
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub short_description: &'static str,
    pub parameters_json_schema: &'static str,
}

/// Résultat d'un outil après passage par le filtre de budget Rust.
#[derive(Debug, Clone)]
pub struct BoundedOutput {
    pub preview_for_llm: String,
    pub raw_chars: usize,
    pub sent_chars: usize,
    pub vault_id: Option<VaultId>,
}

/// Contrat asynchrone que chaque outil Rust de `tacet-tools` implémente.
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;
}

/// Applique la Règle d'Or #2 : aucune sortie brute ne dépasse `max_preview_chars`.
/// Le surplus est rangé dans l'`OutputVault` hors du contexte LLM.
pub fn enforce_output_budget(
    tool_name: &str,
    raw_output: String,
    max_preview_chars: usize,
    vault: &mut OutputVault,
) -> BoundedOutput {
    let raw_chars = raw_output.chars().count();

    if raw_chars <= max_preview_chars {
        return BoundedOutput {
            preview_for_llm: raw_output,
            raw_chars,
            sent_chars: raw_chars,
            vault_id: None,
        };
    }

    let head: String = raw_output.chars().take(max_preview_chars).collect();
    let hidden_chars = raw_chars.saturating_sub(max_preview_chars);
    let vault_id = vault.store(tool_name, raw_output);

    let preview_for_llm = format!(
        "{head}\n...[TACET: tronqué à {max_preview_chars}/{raw_chars} chars ({hidden_chars} masqués -> {vault_id}). Suite: read_vault(vault_id={}, offset_chars={max_preview_chars})]",
        vault_id.0
    );
    let sent_chars = preview_for_llm.chars().count();

    BoundedOutput {
        preview_for_llm,
        raw_chars,
        sent_chars,
        vault_id: Some(vault_id),
    }
}
