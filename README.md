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

## Live Benchmark (`tacet eval --mode compare --runs 1 --temp 0` on `deepseek-v4.1-flash`)

Evaluated across 15 realistic tasks in an isolated workspace (bug diagnosis, security audit, 40 KB log with vault overflow, 250-row CSV aggregation, missing-file recovery, 4-turn and 6-turn sessions) against a **Raw Baseline** (same model & tools, no truncation, no vault, no folding, no inter-turn purge), single pass at temperature 0 (`9eba255`):

| Metric | Raw Baseline (15 tasks) | **Tacet (15 tasks)** | Delta |
|---|---:|---:|---:|
| **Task Accuracy** | 15/15 (100%) | **15/15 (100%)** | = |
| **KV-Cache Hit Rate** | 65.8% | **71.3%** | **+5.4 pt** |
| **Effective Prompt Tokens (0.1x cache)** | 137,621 | **40,835** | **-70.3%** |
| **Total Tokens** | 345,685 | **124,393** | **-64.0%** |
| **Tool Calls** | 39 | **57** | +18 |

Both arms pass every task, so accuracy does not separate them — cost does. The aggregate is carried by the 6-turn session, where the raw baseline re-sends a 40 KB log on every turn (193,971 tokens vs 20,648). That is a single pass and carries no error bar, so the number to quote is the k=3 vault subset below: −29.6 % median per pass, with two tasks where the delta reverses. Per-task figures come from `--json-out`. The +305 % regression this table was known for (`R13`) is gone: the route is capped and asserted since v0.4 (see next paragraph).

Since v0.4 the harness announces, enforces and asserts the *route*, not only the answer: `R13` is capped at 4 tool calls (`max_tool_calls`), and an exhausted budget closes the turn with a synthesis of what was gathered instead of an error; `R08` must actually exercise the `OutputVault` (Tacet arm only). The table above is the pre-assertion baseline. Measured at k=3 on the capped engine: `R13` holds 4 calls and 4,506 median tokens, against 25,977 in the table (−82.7%) and 6,412 for the raw baseline (−29.7%).

The bound now applies to **both** arms: the raw baseline is asserted but never capped, so the two are compared on the same criterion. `R07` is capped at 2 calls, and the announcement alone is what changes the route — Tacet drops from 3.5 to 2.0 tool calls and from **+29.5 %** (worse than raw) to **−21 %** (5,964 vs 7,547 median tokens, k=3, 3/3 passes on both arms). A regression that was measured but unasserted is now enforced.

One pass is a point estimate, not an error bar. The four vault tasks re-measured at k=3 (`--filter vault --runs 3 --temp 0`, same model and commit): Tacet **42,288** median tokens per pass against **60,044** for the raw baseline (**−29.6%**), effective prompt 16,464 vs 52,927 (**−68.9%**), `pass^k` 100% in both arms. The gain is uneven, not uniform: it comes from the two tasks where the raw arm re-sends a 40 KB log (`R06` −70.3%, `R08` −71.7%) and reverses on the two where a single direct read is the cheaper route (`R05` +32.1%, `R07` +29.5%). On `R05` the raw arm alone spans 4,591–24,533 tokens across three passes (5.3×), while Tacet stays within 1.05–2.96× per task; a subset total taken from a single pass therefore swings by tens of percent, and one earlier single pass on this same subset read −60%.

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
