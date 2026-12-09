# Tacet

> 🇫🇷 **Lire en français** : [README.fr.md](README.fr.md)

**A silent-context, token-frugal autonomous agent harness written in Rust.**

*In music, "Tacet" means an instrument stays silent.*
Traditional AI agents append every tool schema, raw stdout, HTML dump, and intermediate step into the permanent chat history — burning tens of thousands of tokens over a 24/7 session. **Tacet** isolates tool execution outside permanent LLM memory at the Rust type-system level, executes native Rust filtering in milliseconds, and measures every single turn with built-in telemetry.

---

## Core Design

```mermaid
flowchart LR
    User["User / Trigger"] --> Engine["TacetEngine (Rust)"]
    Engine --> History["SessionHistory (System / User / Assistant ONLY)"]
    Engine --> Scratch["TurnScratchpad (Ephemeral, folded & purged after turn)"]
    Engine --> Tools["Native Rust Tools (0-5 ms)"]
    Tools --> Budget["Output Budget Filter"]
    Budget -->|Capped preview| Scratch
    Budget -->|Full raw output| Vault["OutputVault (Out-of-context)"]
    Scratch -->|End of turn: purge_into_archive| Archive["ArchivedTurn (Audit / SQLite / UI)"]
```

- **Zero Tool Pollution**: `ConversationRole` only allows `System | User | Assistant`. `TurnScratchpad` is consumed by value (`purge_into_archive(self)`) at the end of every turn.
- **Native Rust Speed & Filtering**: `list_files`, `read_file`, `search_text` (with grouped 2-line context), `http_fetch` (pure-Rust HTML -> clean text stripper), and `run_shell` (timeout + safety guard).
- **KV-Cache Friendly Folding & Head+Tail Vault**: `read_vault` stays statically declared so the tool prefix never mutates mid-turn; older tool results fold in batches only above a budget threshold, and oversized outputs keep both head (45%) and tail (55%) with line/tail pagination.
- **Headless Event Bus**: `tacet-core` emits `EngineEvent`s for CLI today, a 24/7 daemon next, and a Tauri dashboard later.

---

## Live Benchmark (`tacet eval --mode compare --temp 0` on `deepseek-v4.1-flash`)

Evaluated across 7 tasks (code search, doc synthesis, `Cargo.lock` extraction, 2-turn & 4-turn sessions, live HTML strip, and >12k-char log overflow) against a **Raw Baseline** (same model & tools, no vault, no folding, no inter-turn purge):

| Metric | Raw Baseline (7 tasks) | **Tacet (7 tasks)** | Delta |
|---|---:|---:|---:|
| **Task Accuracy** | 7/7 (100%) | **7/7 (100%)** | = |
| **KV-Cache Hit Rate** | 55.0% | **68.2%** | **+13.3 pt** |
| **Effective Prompt Tokens (0.1x cache)** | 20,946 | **13,902** | **-33.6%** |
| **Total Tokens** | 43,620 | **39,052** | **-10.5%** |
| **Rust Execution Time** | 68 ms | **81 ms** | *(incl. live HTTPS fetch + HTML strip)* |

---

## Quickstart

### 1. Configure `.env`
Copy `.env.example` to `.env` and add your OpenAI-compatible API key (e.g. OpenCode Go, OpenRouter, Ollama, xAI):

```bash
cp .env.example .env
```

```env
TACET_API_BASE_URL=https://opencode.ai/zen/go/v1
TACET_API_KEY=your_api_key_here
TACET_MODEL=deepseek-v4.1-flash
TACET_TOOL_MAX_CHARS=3000
```

### 2. Build & Run

```bash
# Run unit tests
cargo test --workspace

# List available models on your endpoint
cargo run -p tacet-cli -- models

# Interactive chat with live Telemetry Ticket
cargo run -p tacet-cli

# One-shot prompt
cargo run -p tacet-cli -- ask "List the project crates and summarize ARCHITECTURE.md"

# Run the realistic 15-task benchmark suite (isolated OrbitPay workspace)
cargo run -p tacet-cli -- eval --runs 3 --temp 0 --json-out .tacet/baseline.json

# Compare a new harness change against a saved baseline (pass@1, pass^k, median/P90 tokens)
cargo run -p tacet-cli -- eval --runs 3 --temp 0 --baseline .tacet/baseline.json

# Compare Tacet vs unoptimized Raw history runner, or filter by category/ID
cargo run -p tacet-cli -- eval --mode compare --filter vault

# List all available benchmark tasks offline (no API key required)
cargo run -p tacet-cli -- eval --list --suite all
```

---

## Workspace Layout

- `crates/tacet-core` — Engine loop, `SessionHistory`, `TurnScratchpad`, `OutputVault`, `TurnMetrics`, `EngineEvent`, OpenAI-compatible client.
- `crates/tacet-tools` — Async native Rust tools (`list_files`, `read_file`, `search_text`, `http_fetch`, `run_shell`).
- `crates/tacet-cli` — Terminal chat interface and `tacet eval` benchmark runner.

---

## Contributing & Governance

- Architecture contract: [ARCHITECTURE.md](ARCHITECTURE.md)
- Coding agent rules: [AGENTS.md](AGENTS.md)
- Workflow (**1 Issue = 1 PR**, never merge without green CI): [CONTRIBUTING.md](CONTRIBUTING.md)
- License: [MIT](LICENSE)
