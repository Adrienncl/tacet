# TACET — Architectural Constitution

> 🇫🇷 **Version française** : [docs/ARCHITECTURE.fr.md](docs/ARCHITECTURE.fr.md)

> *In music, "Tacet" tells an instrument to remain silent.*
> In this autonomous Rust agent harness, **tools work silently outside the LLM's permanent context** so your agent never burns tokens on stale tool traces — even when running 24/7.

This document is a strict contract. No feature or coding agent may violate the 4 Golden Rules below.

---

## The 4 Golden Rules of the Engine

### 1. Type-Level Separation: `SessionHistory` vs `TurnScratchpad`
- **`SessionHistory` (Long-term memory)**: contains **ONLY** `System`, `User`, and final `Assistant` messages.
- The Rust compiler **physically forbids** inserting tool calls or tool outputs into `SessionHistory` (`ConversationRole` has no `Tool` variant).
- **`TurnScratchpad` (Ephemeral working memory)**: holds intermediate `ToolCall` and `BoundedToolResult` steps **only during the active turn**. Once the final answer is produced, `TurnScratchpad` is archived out-of-context (for audit/UI) and **consumed by value** (`purge_into_archive(self)`), guaranteeing zero leakage into subsequent prompts.
- During multi-step turns, the whole prompt is bounded by a deterministic token budget split between the system prompt, the compacted history and the current-turn working context. A tool result stays in full for the step that consumes it, then collapses to a compact reference line (tool, call id, size, vault entry) for later steps; the reference is never sliced and whole older request/result pairs may be omitted from the model projection when the working share is exceeded (the archive keeps every full entry). A result is vaulted before collapsing, so `read_vault` can still return it byte-for-byte even when it stayed below the output cap, and a collapsed `read_vault` result keeps pointing at its original vault instead of creating a nested one.

### 2. Strict Output Budget & `OutputVault` in Rust
- No tool may inject an unbounded raw payload into the LLM prompt.
- Rust executes, filters (e.g., native HTML -> clean text stripping), and caps outputs at native speed (0 tokens).
- If an output exceeds `max_preview_chars`, the full payload is stored in `OutputVault` under a short ID (e.g. `vault#1`), and the LLM receives only a capped preview with the exact `read_vault` parameters needed to inspect more. `read_vault` is kept statically declared in the tool list so the KV-cache tool prefix never mutates mid-turn.
- `read_vault` ranges (chars, lines, tail) are clamped to the current preview budget, so paging can never exceed it or create a nested `vault#N`. Both the vault and the out-of-context archive of finished turns have a bounded retention policy (FIFO eviction by entry and byte caps); an evicted `vault#N` answers with a tombstone (`vault#N expired; re-read the source`).

### 3. Mandatory Telemetry (`TurnMetrics`)
You can only optimize what you measure. Every turn emits exact metrics:
- Consumed tokens (`prompt_tokens`, `completion_tokens`).
- Raw tool characters vs characters actually sent to the LLM (direct estimate of tokens saved).
- Native Rust execution time (`tool_rust_ms`) vs LLM network latency (`llm_ms`).

### 4. Headless Event-Driven Engine (`EngineEvent`)
- `tacet-core` has zero UI dependencies (no terminal, no Tauri, no Telegram).
- It emits `EngineEvent` values consumed today by `tacet-cli`, the 24/7 `tacet-daemon` (with its scheduler and Telegram/Discord gateways), and the read-only Tauri desktop dashboard.

## Turn budgets

A turn always ends with an answer, never with a budget error:
- `max_steps` bounds the number of LLM round-trips; `max_tool_calls` (optional) bounds the number of tool calls, counting each call of a parallel batch.
- When a budget is exhausted, the engine drops the tool list for one final completion call and forces the synthesis of what was gathered (`ToolBudgetExhausted` event). The turn is then closed like any other: scratchpad purged, archived, clean `(user, assistant)` pair in `SessionHistory`.
- If that forced synthesis returns raw tool-call markup instead of prose, the engine retries it exactly once with an explicit plain-text instruction, tools still withdrawn; the instruction is never written to `SessionHistory`.
- A provider that still asks for tools while none are offered, or that keeps emitting tool-call markup after that single retry, is the only remaining error case.

---

## Roadmap

- [x] **Step 0**: Cargo workspace skeleton + Rust type contracts + Memory isolation unit tests.
- [x] **Step 1**: OpenAI-compatible / OpenCode Go HTTP client + Native Rust tools + Interactive CLI with live telemetry ticket.
- [x] **Step 1.5**: Automated benchmark suite (`tacet eval`, measured results in [README](README.md)) + Async tools (`http_fetch` with Rust HTML stripper, guarded `run_shell`).
- [x] **Step 2**: SQLite persistence + 24/7 daemon mode (Cron/Timers, Telegram/Discord gateways).
- [x] **Step 3**: Tauri dashboard client connected to the daemon.
