//! Rust tool contract and automatic output capping.

use std::future::Future;
use std::pin::Pin;

use crate::memory::{OutputVault, VaultId};

/// Compact tool definition (verbose descriptions that burn tokens are avoided).
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub short_description: &'static str,
    pub parameters_json_schema: &'static str,
}

/// A tool result after passing through the Rust budget filter.
#[derive(Debug, Clone)]
pub struct BoundedOutput {
    pub preview_for_llm: String,
    pub raw_chars: usize,
    pub sent_chars: usize,
    pub vault_id: Option<VaultId>,
}

/// Async contract implemented by every Rust tool in `tacet-tools`.
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    /// Whether a call performs external network access and must count against
    /// the per-turn network-call quota (`http_fetch`, network-enabled MCP).
    fn is_network_tool(&self) -> bool {
        false
    }
    fn execute_raw<'a>(
        &'a self,
        arguments_json: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;
}

/// Applies Golden Rule #2: no raw output exceeds `max_preview_chars`.
/// The overflow is stored in the `OutputVault`, outside the LLM context. The
/// returned preview (marker included) never exceeds `max_preview_chars`; when
/// the cap is too small even for the truncation marker, the marker itself is
/// clamped, and a zero cap yields an empty vaulted preview.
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

    let total_lines = raw_output.lines().count();
    let vault_id = vault.store(tool_name, raw_output);

    if max_preview_chars == 0 {
        return BoundedOutput {
            preview_for_llm: String::new(),
            raw_chars,
            sent_chars: 0,
            vault_id: Some(vault_id),
        };
    }

    // Reserve the marker length inside the cap so head + marker + tail fits.
    // The hidden character count is at most `raw_chars`, so its digit width is
    // an upper bound for the final marker (which may have fewer digits).
    let marker = |hidden_chars: usize| {
        format!(
            "...[truncated {hidden_chars} middle chars ({total_lines} lines total) in {vault_id}. More: read_vault(vault_id={}, start_line=..., max_lines=80) or tail_lines=...]...",
            vault_id.0
        )
    };
    let max_marker_chars = marker(raw_chars).chars().count();
    let reserve = max_marker_chars.saturating_add(2);
    if max_preview_chars <= reserve {
        let clamped = truncate_to_preview_chars(marker(raw_chars), max_preview_chars);
        let sent_chars = clamped.chars().count();
        return BoundedOutput {
            preview_for_llm: clamped,
            raw_chars,
            sent_chars,
            vault_id: Some(vault_id),
        };
    }

    // Head (45%) + tail (55%) truncation to preserve stack traces and end-of-log errors.
    let body_budget = max_preview_chars - reserve;
    let head_budget = (body_budget * 45) / 100;
    let tail_budget = body_budget.saturating_sub(head_budget);
    let head: String = raw_output_slice(vault, vault_id, 0, head_budget);
    let tail_start = raw_chars.saturating_sub(tail_budget);
    let tail: String = raw_output_slice(vault, vault_id, tail_start, tail_budget);
    let hidden_chars = raw_chars.saturating_sub(head_budget + tail_budget);

    let preview_for_llm = format!("{head}\n{}\n{tail}", marker(hidden_chars));
    debug_assert!(preview_for_llm.chars().count() <= max_preview_chars);
    let sent_chars = preview_for_llm.chars().count();

    BoundedOutput {
        preview_for_llm,
        raw_chars,
        sent_chars,
        vault_id: Some(vault_id),
    }
}

fn raw_output_slice(
    vault: &OutputVault,
    id: VaultId,
    offset_chars: usize,
    max_chars: usize,
) -> String {
    if max_chars == 0 {
        return String::new();
    }
    vault
        .read_slice(id, offset_chars, max_chars)
        .unwrap_or_default()
}

fn truncate_to_preview_chars(text: String, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text;
    }
    text.chars().take(max_chars).collect()
}
