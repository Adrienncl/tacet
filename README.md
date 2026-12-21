# Tacet

> 🇫🇷 **Lire en français** : [README.fr.md](README.fr.md)

**A quota-frugal, silent-context autonomous agent orchestrator written in Rust — built on top of your existing LLM subscriptions and CLIs.**

*In music, "Tacet" means an instrument stays silent.*
Most users already pay for AI subscriptions (Claude Max, Gemini, ChatGPT, opencode Go) and use their preferred CLIs (`claude`, `codex`, `agy`, `opencode`) — they don't need to buy separate API keys or learn a new LLM engine. **Tacet** is the controlled autonomy layer on top: it runs deterministic work in native Rust outside the LLM (git worktrees, checks, log filtering, scheduling, SQLite audit), isolates each step into short runs so bloated context never burns your quota, and lets multiple agents on different models collaborate under human approval.

> **Product direction**: See [ROADMAP.md](ROADMAP.md). Subscription CLI drivers (`claude -p`, `codex exec`, `agy -p`, `opencode run`) are the primary direction (Lot 0, in progress). The built-in Rust engine (`tacet-core`) ships today and remains available as the optional `api` driver for 24/7 API-key workloads.

---

## Core Design

```mermaid
flowchart LR
    User["User / Web Panel / Cron"] --> Orch["Tacet Orchestrator (Daemon + Store + Sandbox)"]
    Orch --> Rust["Deterministic Rust Prep & Checks (0 tokens)"]
    Orch --> Drivers["Drivers: CLI Subscriptions (claude, codex, agy, opencode) | Built-in API Engine"]
    Drivers -->|Compact artifacts & diffs| Orch
    Orch --> Audit["SQLite Audit / PR (Human Approval)"]
```

- **Your subscription, your CLI**: Drive already-authenticated CLIs (`claude`, `codex`, `agy`, `opencode`) in headless mode with streaming JSON events, clean cancellation, and quota-aware stops — or fall back to the built-in `api` driver with an OpenAI-compatible key.
- **Silent-context orchestration (quota-frugal by design)**: Deterministic steps (worktree isolation, `cargo fmt`/`clippy`/`test`, error filtering, GitHub issue reads) run in native Rust at zero token cost. Intermediate noise is archived in SQLite and purged between steps so each agent run receives only compact, relevant context.
- **Controlled autonomy**: Bounded `tacet task` execution in isolated branches/worktrees (never `main`, never force-push, never auto-merge), `bwrap` sandboxing, emergency stop, daily caps, and a local loopback web control panel.
- **Multi-model collaboration**: Run agents on different subscriptions side by side (for example, one model writes the patch and another reviews it) without colliding on worktrees or polluting each other's context.

### Built-in `api` Engine (`tacet-core`)

For API-key workloads, Tacet also includes a silent-context Rust engine:

- **Zero Tool Pollution**: `ConversationRole` only allows `System | User | Assistant`. `TurnScratchpad` is consumed by value (`purge_into_archive(self)`) at the end of every turn.
- **Native Rust Speed & Filtering**: `list_files`, `read_file`, `write_file`, `edit_file`, `search_text` (with grouped 2-line context), `http_fetch` (pure-Rust HTML -> clean text stripper), `run_shell` (timeout + safety guard + env allowlist + Linux `bwrap` sandbox via `TACET_SHELL_SANDBOX=auto|strict|off`), `git` (bounded worktree, commit, status; never on `main`), and `github` (bounded `gh` issue/PR/comment actions, repository allowlisted). `run_subagent` delegates a focused sub-task to a bounded, non-recursive child engine with its own purged scratchpad and returns only its final summary; stdio MCP servers declared in `.tacet/mcp.json` expose their tools as `mcp__<server>__<tool>` through the same output budget.
- **Token-Budgeted Working Context**: one deterministic local budget (`TACET_CONTEXT_TOKEN_BUDGET`, 8,192 tokens by default, ~4 chars/token, no network or tokenizer call) is split between the system prompt (10%), compacted history (45%), current-turn working context (35%) and answer headroom (10%). A tool result is sent in full to the step that consumes it, then collapses to a compact reference (tool, call id, size, vault entry) on every later step; the full text is vaulted before collapsing and stays readable through `read_vault`. References are never sliced: when the working share is exceeded, whole oldest request/result pairs leave the model projection while the archive keeps every full entry, and a collapsed `read_vault` result keeps pointing at its source vault instead of creating a nested one. Oversized outputs keep head (45%) + tail (55%) under a hard per-result safety cap, and `read_vault` stays statically declared so the tool prefix never mutates mid-turn.
- **Turn Observation Dedup**: within a turn, successful tool observations are keyed by file version (normalized path, content hash, served range) or by tool name + normalized arguments + output digest for other outputs. Repeating an unchanged observation returns a short reference instead of the content and does not vault it again; a successful `write_file` invalidates that path so the new version is served in full. The registry is dropped at turn end and never enters `SessionHistory`.
- **Bounded Session History**: between two turns, the oldest `User`/`Assistant` messages fold into one deterministic summary once the history exceeds its share of the context budget (or `TACET_HISTORY_MAX_CHARS`, whichever is smaller), so a 24/7 session never overflows the model context window.
- **Headless Event Bus**: `tacet-core` emits `EngineEvent`s consumed today by `tacet-cli`, `tacet-daemon` (with its scheduler and Telegram/Discord gateways), and the read-only Tauri desktop dashboard.

---

## Long Sessions (History Compaction)

A 24/7 harness must not grow its prompt forever. `SessionHistory` therefore has a character cap, `TACET_HISTORY_MAX_CHARS` (40,000 by default), and is also bounded by the 45% history share of `TACET_CONTEXT_TOKEN_BUDGET` (~14,744 characters at the default 8,192-token budget):

- **Between turns only**: compaction runs once a turn's final answer is written, never in the middle of a turn, so the prompt prefix stays stable.
- **Deterministic summary**: the oldest contiguous block of `User`/`Assistant` messages is replaced by a single `Assistant` summary built in Rust from short excerpts of those messages. No extra LLM call is billed.
- **Protected prefix and tail**: the system prompt and the last `TACET_HISTORY_KEEP_RECENT_TURNS` turns (2 by default) are never touched. An earlier summary is carried over as-is and its messages are counted once.
- **Observable**: every pass emits `EngineEvent::HistoryCompacted { removed, kept }` and adds `history_compactions` / `history_compacted_chars` (plus a token estimate) to `TurnMetrics`.

When the protected tail alone is larger than the budget, the history stays above it by design: the engine keeps correctness and stops compacting instead of looping.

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

Both arms pass every task, so accuracy does not separate them — cost does. The aggregate is carried by the 6-turn session, where the raw baseline re-sends a 40 KB log on every turn (193,971 tokens vs 20,648). That is a single pass and carries no error bar; per-task figures come from `--json-out`. The +305 % regression this table was known for (`R13`) is gone: the route is capped and asserted since v0.4 (see next paragraph).

Since v0.4 the harness announces, enforces and asserts the *route*, not only the answer: `R13` is capped at 4 tool calls (`max_tool_calls`), and an exhausted budget closes the turn with a synthesis of what was gathered instead of an error; `R08` must actually exercise the `OutputVault` (Tacet arm only). The table above is the pre-assertion baseline. Measured at k=3 on the capped engine: `R13` holds 4 calls and 4,506 median tokens, against 25,977 in the table (−82.7%) and 6,412 for the raw baseline (−29.7%).

The bound applies to **both** arms: the raw baseline is asserted but never capped, so the two are compared on the same criterion. `R07` is capped at 3 calls, the raw arm's observed maximum over 9 passes. At 2, a correct raw answer was failed (`3 appels > budget 2`) and a Tacet turn was forced to synthesise at the cap: raw read 35/36. At 3, the raw arm reads 36/36 in two independent k=9 runs. The Tacet arm still loses one pass in nine to a forced-synthesis defect (the provider returns tool-call markup with no tools offered), tracked separately; the harness now reports it as an error instead of accepting it. A bound has to be calibrated on the route the model actually takes, not on the shortest one observed once.

Five `context_loss` tasks (`R16`–`R20`) make quality loss observable rather than only cost: two audit checkpoints at 25 % and 75 % of a 45 KB log (both only reachable through `read_vault`), a two-turn follow-up whose detail is absent from turn 1's answer, a 34 KB JSON whose middle rows change the aggregate, a manifest seal absent from the preview, and a long-horizon session over the default `SessionHistory` history share that must recover an early claim reference from the compacted summary alongside a recent anomaly. They are run and reported with the route (`read_vault` calls, history compactions and compacted characters) next to `pass@1`, `pass^k`, tokens per success and p95 latency: `--filter context_loss`.

`R21_repeat_read_dedup` is a compact 3-file read-heavy turn where each small file is read twice in the same turn, used to compare repeated calls and tokens (`--filter read_dedup`).

Fresh measurements for the working-context and observation-dedup changes (#88, #95, #97, #99) on commit `7c98a1b` (`deepseek-v4.1-flash`, Tacet mode, temperature 0, 8,192-token context budget, max 25 steps):

- `cargo run -p tacet-cli -- eval --filter read_dedup` (1 task, 1 pass): `R21_repeat_read_dedup` passed with **19,459** total tokens, 17 tool calls, 9 `read_vault` calls, 59% KV-cache hit, ~8,473 effective prompt tokens, ~891 raw tokens avoided and no history compaction. An earlier single pass of the same command on the same commit routed differently and used 32,519 tokens with 19 tool calls, so one R21 pass is a point estimate rather than a stable score.
- `cargo run -p tacet-cli -- eval --filter vault --runs 3` selects **5** tasks (`R05`–`R08` plus `R19_vault_only_seal`, because the filter matches both category and task id): pass@1 **13/15 (86.7%)**, pass^k **60.0%**, median **82,012** total tokens per pass (p90 135,292; 292,647 across the 15 task runs), median effective prompt ~42,332 (p90 ~58,710, average 53.8% cache hit), 101 tool calls and 37 `read_vault` calls across the 3 passes, median Rust 367 ms / LLM 53,159 ms. Per-task medians: `R05` 13,199, `R06` 39,802, `R07` 4,944, `R08` 9,536, `R19` 16,554 tokens. Two passes failed at the tool-call cap: `R06` pass 1 (27 calls, forced synthesis missed the owner team) and `R07` pass 3 (3 calls, forced synthesis returned no answer). No raw-baseline arm was run in this measurement, so no current percentage delta is quoted.
- No eval task isolates the replayed `write_file` argument summary (#97); its behavior is covered by unit/integration tests, not a token benchmark claim.

Historical reference (2026-12-09, commit `84cb6e9`, before the token-budgeted working context and observation dedup): one pass is a point estimate, not an error bar, and even k=9 is not a fixed number. Two independent k=9 runs of the four vault tasks then selected by `--filter vault --runs 9 --temp 0` (bound at 3) put Tacet at **27,304** and **27,856** median tokens per pass against **61,889** and **73,532** for the raw baseline (**−55.9%** to **−62.1%**), effective prompt 10,395–11,142 vs 53,276–56,559 (**−80.3%/−80.5%**), KV-cache hit 61–62% vs 19–23%. No task reversed in either run then: `R05` −42.8%/−68.0%, `R06` −69.1%/−70.1%, `R07` −13.5%/−14.4%, `R08` −72.2%/−72.4%. Tacet paid in tool calls (102–115 vs 80–88); median latency was a wash (23.3–26.8 s vs 20.5–27.0 s). The per-task reversals quoted earlier (`R05` +32.1%, `R07` +29.5%) were single-pass artefacts: the raw arm's total swings with cache luck, and one earlier k=3 pass on this same subset read −60%. A subset total from one pass is not a measurement.

---

## Quickstart

### Prerequisites

- **Rust toolchain**: stable Rust with Cargo (`rustfmt` and `clippy` components for the repository checks, as in CI). No Node/npm toolchain is needed: the dashboard frontend is a committed static HTML/CSS/JS bundle.
- **Linux desktop dashboard (and workspace-wide CI checks)**: `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libsoup-3.0-dev`, `libjavascriptcoregtk-4.1-dev` and `librsvg2-dev`, the same packages installed by the CI check job, for example `sudo apt-get install -y --no-install-recommends libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev librsvg2-dev`. The window needs a graphical session; headless environments can build the shell and run library/integration tests without a display server.
- **macOS desktop dashboard**: upstream Tauri 2 lists Xcode Command Line Tools (`xcode-select --install`). This repository's CI is Linux-only, so macOS GUI prerequisites have not been verified here.
- **Windows desktop dashboard**: upstream Tauri 2 lists Microsoft C++ Build Tools and the WebView2 runtime. This repository's CI is Linux-only, so Windows GUI prerequisites have not been verified here.

To launch the dashboard, start the daemon first and then run `cargo run -p tacet-dashboard` in a graphical terminal, as shown in [Tacet desktop dashboard](#tacet-desktop-dashboard).

### 1. Configure `.env`
Copy `.env.example` to `.env` and add your OpenAI-compatible API key (e.g. OpenCode Go, OpenRouter, Ollama, xAI):

```bash
cp .env.example .env
```

```env
TACET_API_BASE_URL=https://opencode.ai/zen/go/v1
TACET_API_KEY=your_api_key_here
TACET_MODEL=deepseek-v4.1-flash
TACET_CONTEXT_TOKEN_BUDGET=8192
TACET_HISTORY_MAX_CHARS=40000
TACET_HISTORY_KEEP_RECENT_TURNS=2
TACET_DB_PATH=.tacet/tacet.sqlite
TACET_DAEMON_SOCKET=.tacet/daemon.sock
TACET_DAEMON_HEALTH=.tacet/daemon-health.json
TACET_DAEMON_API_BIND=127.0.0.1:7878
TACET_DAEMON_SHUTDOWN_GRACE_SECS=10
```

`TACET_DB_PATH` is optional and defaults to `.tacet/tacet.sqlite`. Interactive chat, `tacet resume` and the daemon open the session database.

`TACET_CONTEXT_TOKEN_BUDGET` defaults to 8,192 estimated tokens. The estimator is local and deterministic (~4 characters per token, partial tokens rounded up; no network call or tokenizer). The budget is split into four shares: system prompt 10% (~819 tokens), compacted `SessionHistory` 45% (~3,686 tokens), current-turn working context 35% (~2,867 tokens) and answer headroom 10% (~819 tokens). The current user input is counted in the working share.

When starting interactive chat, `tacet ask`, or `tacet task` (from the task worktree root), Tacet automatically loads repository instructions from `AGENTS.md` (falling back to `.tacet/instructions.md` when `AGENTS.md` is absent). Symlinks are rejected, and loaded instructions are deterministically truncated with a `[truncated to system budget]` notice so the composed system prompt stays within the 10% system share of `TACET_CONTEXT_TOKEN_BUDGET`. Workspace skills in `.tacet/skills/*.md` are discovered with their name and one-line summary (from frontmatter or the first heading/paragraph) listed compactly in the system prompt; their full markdown is loaded on demand via `read_skill(name)` and flows through the same `OutputVault` budget cap, and symlinked skill directories or files are ignored.

Interactive chat and `tacet resume` load optional workspace permission rules from `.tacet/permissions.json` when present. Each `allow` or `deny` rule has an exact `tool` name and an optional `prefix` matched against top-level string argument values (for example `{"tool":"run_shell","prefix":"cargo test"}`). `deny` always takes precedence over `allow`; unmatched calls fall through to the active gate (`--confirm-writes` prompt or allow-all). Passing `--confirm-writes` to `tacet` or `tacet resume` prompts `[y/N/a]` before `write_file`, `edit_file`, `run_shell` and `git_commit` (`a` allows the rest of the session). A malformed file fails closed at startup.

Interactive chat, `tacet ask` and `tacet resume` also load optional stdio MCP servers from `.tacet/mcp.json`:

```json
{
  "mcpServers": {
    "example": {
      "command": "mcp-server-example",
      "args": [],
      "timeout_ms": 10000
    }
  }
}
```

A missing file means no MCP tools. Each server is spawned over stdio with JSON-RPC 2.0 (`initialize`, then `tools/list`) and its tools are registered as `mcp__<server>__<tool>`, with results going through the same `OutputVault` budget. `timeout_ms` defaults to `10000` (`0` uses the default). A config parse error or failed server is reported as a non-fatal `[mcp]` warning on stderr and skipped.

Interactive chat and `tacet resume` handle local zero-token slash commands before sending input to the LLM: `/help` lists commands, `/cost` prints cumulative session token and timing telemetry, `/skills` lists discovered `.tacet/skills/*.md` skills, `/permissions` shows the active permission mode and workspace rules, and `/clear` starts a fresh session with the same system prompt and removes the previous transcript.

At startup, `tacet` (interactive banner, `ask`, `task`) and `tacet-daemon` (an `effective_config` JSON log line on stderr) show a compact summary of the effective `model`, `context_token_budget`, `history_max_chars`, `history_keep_recent_turns`, `max_steps` and `max_tool_calls` (`unset` when no call cap is configured), each marked `(default)` or with the environment variable name that overrides it. Recognized Tacet overrides loaded from `.env` are also listed by name when they differ from defaults, never values or secrets; `tacet task --json` keeps its JSON report on stdout and writes the summary to stderr. Tool-result budget footers always show remaining steps, add remaining tool calls only when `TACET_MAX_TOOL_CALLS` is set, and use explicit `last step` / `last call` wording when the allowance reaches zero.

Within a turn, a tool result is sent in full to the step that consumes it, then replaced in the model-facing scratchpad by a compact reference naming the tool, call id, size and vault entry; the archived turn keeps the full entries. Executed `write_file` requests are summarized in the model-facing context after execution: the replayed tool call keeps its id and name but carries only a compact valid JSON summary (`{"path":"...","summary":"wrote N bytes to ..."}`, or a bounded error summary on failure); the full arguments stay in the archived turn for audit/UI and are never replayed to the model. Before collapsing, an unvaulted result is stored in the `OutputVault`, so `read_vault` remains the only way to fetch the full text again. References are never sliced: when the working share is exceeded, whole oldest request/result pairs leave the model projection while the archive keeps every full entry, and a collapsed `read_vault` result keeps pointing at its source vault instead of creating a nested one. A hard per-result safety cap applies `enforce_output_budget` within the result's share of the working context: larger outputs keep head (45%) + tail (55%) and are vaulted, never nested. A turn-scoped observation registry records successful observations by file version (normalized path, content hash, served range) or by tool name + normalized arguments + output digest for other outputs; an exact repeat returns a short `unchanged since observation N (call M, sha256 ...)` reference within budget without vaulting again, a successful `write_file` invalidates that path, and a changed output or new turn is always served in full. `TACET_HISTORY_MAX_CHARS` (40,000 by default) remains a secondary character cap on history compaction alongside the 45% token share (~14,744 characters at the default budget).

### 2. Build & Run

```bash
# Run unit tests
cargo test --workspace

# List available models on your endpoint
cargo run -p tacet-cli -- models

# Headless daemon on a local Unix socket (SIGTERM/SIGINT for graceful shutdown)
cargo run -p tacet-daemon

# Interactive chat with live Telemetry Ticket (persists the session and prints its id)
cargo run -p tacet-cli

# Resume a persisted session
cargo run -p tacet-cli -- resume <session-id>

# One-shot prompt
cargo run -p tacet-cli -- ask "List the project crates and summarize ARCHITECTURE.md"

# Environment check and local config (.tacet/config.json + .gitignore, offline)
cargo run -p tacet-cli -- init

# Read-only check for CI/agents (writes nothing), or JSON report
cargo run -p tacet-cli -- init --check --json

# Non-interactive task in an isolated branch/worktree (no push or PR by default)
cargo run -p tacet-cli -- task "Fix the failing parser test"

# JSON report, opt-in push and PR linked to an issue (never merges)
cargo run -p tacet-cli -- task --json --pr "#73"

# Run the realistic 21-task benchmark suite (isolated OrbitPay workspace)
cargo run -p tacet-cli -- eval --runs 3 --temp 0 --json-out .tacet/baseline.json

# Compare a new harness change against a saved baseline (pass@1, pass^k, median/P90 tokens)
cargo run -p tacet-cli -- eval --runs 3 --temp 0 --baseline .tacet/baseline.json

# Compare Tacet vs unoptimized Raw history runner, or filter by category/ID
cargo run -p tacet-cli -- eval --mode compare --filter vault

# List all available benchmark tasks offline (no API key required)
cargo run -p tacet-cli -- eval --list --suite all

# Run the 4 coding-agent scenarios (surgical edit, vault paging, subagent)
cargo run -p tacet-cli -- eval --suite coding --runs 1 --temp 0
```

Interactive chat and `tacet ask` print answer tokens live as `EngineEvent::AnswerDelta` events arrive from the provider's SSE stream (falling back to the final answer if no delta arrived). In interactive chat (including `tacet resume`), `Ctrl+C` during a turn requests cancellation via a `CancellationToken`: the turn stops, nothing is persisted for it, and the prompt returns.

Interactive chats persist only the clean `system`/`user`/`assistant` messages in `messages`, and store finished tool archives separately in `archived_turns` with bounded FIFO retention. Each turn's messages and optional archive are committed in one transaction; a persistence error stops the session instead of continuing out of sync. Resuming loads only stored messages into `SessionHistory`, reapplies the configured history compaction budget before the first prompt, and never feeds archived tool traces to the LLM. The in-memory `OutputVault` is not persisted, so raw vaulted outputs do not survive a process restart.

### Environment check (`tacet init`)

`tacet init` is an offline readiness check and local configuration bootstrap. It never calls the LLM provider, never prints secrets or full environment values, and only writes inside `.tacet/` and `.gitignore`:

- **Subscription CLIs (primary)**: probes `PATH` for `claude`, `codex`, `agy` and `opencode`, then runs each CLI's non-interactive auth status command (output discarded, only the exit code is read) without leaking credentials or reading SSH/GitHub files. Authenticated CLIs are listed first; when one is detected, a missing `TACET_API_KEY` is only a warning because the API key is the secondary path.
- **LLM configuration (secondary)**: reports whether `TACET_API_KEY` is present (including `.env` loading) and shows the configured base URL and model without printing the key; only the URL's scheme, host and path are shown (userinfo, query and fragment are stripped), and missing or placeholder keys are a failure only when no authenticated subscription CLI is detected.
- **GitHub CLI**: runs `gh auth status` when `gh` is available; absent or unauthenticated `gh` is a warning, not a hard failure, because local tasks do not need GitHub.
- **Local config**: creates `.tacet/` and `.tacet/config.json` (`{"schema_version":1,"dry_run":true}` by default) and ensures `.gitignore` covers `.tacet/` (including the local API token file `.tacet/api-token`), `.env`, and any custom relative token path set with `TACET_DAEMON_API_TOKEN_PATH` (a token path outside the repository is reported as a warning). Rules are evaluated in order, so a later negation such as `!.env` is detected as not ignored. Existing `.gitignore` entries and existing config values (including an optional `checks` array for non-Cargo `tacet task` projects, see [Non-interactive task](#non-interactive-task-tacet-task)) are preserved and updates are idempotent; a non-empty invalid config is never overwritten without `--force`.
- **Repository and paths**: reports whether the current directory is in a git repository (warning outside git) and prints the resolved local store/task database, config, token, socket and health paths.

Every check reports `OK`, `WARNING` or `FAILURE` with an actionable one-line fix; the command exits non-zero when a required check (such as the LLM key) fails. Options: `--check` runs the checks without writing any file; `--json` prints a stable JSON report (`schema_version`, `status`, `check_only`, `dry_run`, `writes`, `checks`, `paths`, `error`) with no secret values, and keeps the same schema for option or working-directory errors; `--dry-run` / `--no-dry-run` persist the dry-run setting; `--force` explicitly resets an existing non-empty config.

Dry-run is enabled by default (including when `.tacet/config.json` is missing, empty or has `dry_run: true`). While active, `tacet task --push` and `tacet task --pr` are refused during preflight with a clear message before any LLM call or session store write. Opt out explicitly with `tacet init --no-dry-run` (persisted) or `--no-dry-run` on one `tacet task` invocation. A malformed `.tacet/config.json` fails closed.

### Non-interactive task (`tacet task`)

Run one autonomous code task without an interactive prompt from an isolated branch or worktree (the command refuses `main` and detached HEAD). The input can be a free-form prompt, `#<issue>` or a GitHub issue URL (read-only via `gh`). The agent uses the existing bounded tools and `EngineConfig` budgets (`TACET_MAX_STEPS`, `TACET_MAX_TOOL_CALLS`), then the command resolves project checks before the turn and reports them in preflight:

- **Cargo repositories** (a `Cargo.toml` at the repository/worktree root): the built-in Rust checks `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` run unchanged.
- **Other repositories**: optional structured checks can be configured in `.tacet/config.json` under `checks` as an array of `{"name":"...","program":"...","args":["..."]}` objects, or passed as a repeatable `--check '<JSON>'` flag (the flag overrides the file). Each program runs directly with its argument array, without a shell; empty programs, shell wrappers/metacharacters, unsafe paths and invalid config are rejected during preflight. Checks keep the same per-check timeout and bounded output capture.
- **No configured checks on a non-Cargo repository**: preflight does not fail. Checks are marked `skipped` with an explicit reason in the text report, the JSON report (`checks_skipped_reason` plus the `checks` step status) and the task web view; the agent turn still runs and the local commit is created if files changed.

Only when all checks pass (or are explicitly skipped) does it create a local commit containing only the files changed during the turn; `.env`, `.tacet/` and secret-like content are refused, and pre-existing unrelated changes are left untouched. Check order stays strict: after the turn and before the commit; any failing configured check blocks the commit. When a check fails, `tacet task` can run a bounded auto-fix repair turn on the same engine (default `--max-retries 1`, configurable in `0..=3`, with `retries_used` and `max_retries` recorded in the report).

By default nothing touches the remote. While the `.tacet/config.json` dry-run setting is active (the default, see [`tacet init`](#environment-check-tacet-init)), `--push` and `--pr` are refused with a clear preflight error; opt out with `tacet init --no-dry-run` or the one-shot `--no-dry-run` flag. `--push` pushes the branch to `origin`; `--pr` also opens a PR to `main` (implies `--push`) and never merges. `--json` prints only a stable JSON report with status, steps, tokens, duration, changed files and diff summary, check results, commit/PR references and the failing step/error on failure. Any failed step exits non-zero. Task state (session id, status, steps and checks) is stored in the `task_runs` table of the session SQLite database; `tacet resume <session-id>` continues the persisted conversation.

`--json-report <path>` additionally writes a compact telemetry JSON file (pass/fail, attempts, prompt/completion tokens, Rust/LLM durations and raw/sent characters) containing no secrets, environment variables or local paths; never commit generated reports. For dogfooding Tacet on its own repository, `sh scripts/dogfood.sh "<prompt or #issue>"` creates a disposable worktree and branch from `HEAD`, runs `tacet task` with `--max-retries 2`, a `cargo test --workspace` check and `--json-report` (path overridable via `TACET_DOGFOOD_REPORT`), prints the report path, and removes the worktree and branch on exit; see [docs/DOGFOODING.md](docs/DOGFOODING.md).

### Headless daemon (Unix socket)

`tacet-daemon` exposes the same engine behind a local Unix socket with newline-delimited JSON requests. It uses owner-only socket permissions (`0600`), persists sessions in SQLite with the default bounded retention, and never loads archived tool traces into the LLM history.

Environment variables: existing `TACET_API_KEY`, `TACET_API_BASE_URL`, `TACET_MODEL`, `TACET_DB_PATH` and engine budget variables, plus `TACET_DAEMON_SOCKET` (default `.tacet/daemon.sock`), `TACET_DAEMON_HEALTH` (default `.tacet/daemon-health.json`), `TACET_DAEMON_API_BIND` (default `127.0.0.1:7878`), `TACET_DAEMON_SHUTDOWN_GRACE_SECS` (default `10`), `TACET_SCHEDULES_PATH` (default `.tacet/schedules.json`), `TACET_SESSION_MAX_TURNS_PER_DAY` (default `100`), `TACET_SESSION_MAX_TOKENS_PER_DAY` (default `1000000`), `TACET_TASK_MAX_RUNS_PER_DAY` (default `50`) and `TACET_TASK_MAX_TOKENS_PER_DAY` (default `2000000`).

```bash
# Run the daemon (logs are structured JSON on stderr)
cargo run -p tacet-daemon

# Example requests, one JSON object per line, with any Unix-socket client such as socat
printf '%s\n' '{"op":"health"}' | socat - UNIX-CONNECT:.tacet/daemon.sock
printf '%s\n' '{"op":"turn","session_id":"demo","prompt":"Hello"}' | socat - UNIX-CONNECT:.tacet/daemon.sock
```

For a step-by-step Linux install (install script, systemd user service and local web panel), see the [Installation guide](docs/INSTALL.md). For deployment as a service (systemd unit, logs, health checks, online SQLite backup/restore and troubleshooting), see the [Operations guide](docs/OPERATIONS.md).

### Scheduled jobs and daily limits

The daemon loads `TACET_SCHEDULES_PATH` at startup (a missing file means no scheduled jobs). The JSON document is either `{"schedules": [...]}` or a top-level array:

```json
{
  "schedules": [
    {
      "id": "weekday-summary",
      "schedule": "0 8 * * 1-5",
      "session_id": "summary",
      "prompt": "Summarize the project state.",
      "enabled": true
    }
  ]
}
```

Each job has a unique `id`, a 5-field UTC cron `schedule` (`minute hour day-of-month month day-of-week`, supporting lists, ranges, steps and `JAN`-`DEC` / `SUN`-`SAT` names; when neither day field starts with `*`, either day field may match; otherwise both must match), a `session_id`, a `prompt` and an optional `enabled` flag (default `true`). Malformed JSON, invalid cron expressions, empty required fields or duplicate ids fail startup with a clear log error and a non-zero exit. Disabled jobs are skipped. Due jobs run through the same turn pipeline as socket requests (history restore and compaction, engine, atomic persistence of messages, archive and usage), never concurrently for the same job or session.

Daily caps apply per session and UTC day to both socket and scheduled turns before they start. `TACET_SESSION_MAX_TURNS_PER_DAY` limits completed turns and `TACET_SESSION_MAX_TOKENS_PER_DAY` limits completed prompt + completion tokens; `0` disables that cap. Counters are persisted in `daily_session_usage`, survive restarts, count only completed turns, are independent per session and reset at UTC midnight. A refused turn returns a structured `session_limit_exceeded` error (or records a failed scheduled run) identifying the turn or token cap.

Task runs also share a persisted UTC-day budget across direct CLI runs and API-launched runs (`daily_task_usage`): `TACET_TASK_MAX_RUNS_PER_DAY` caps launches and `TACET_TASK_MAX_TOKENS_PER_DAY` caps consumed prompt + completion tokens (`0` disables a cap). Each model response's tokens are persisted before its tool calls run, so a task killed by timeout, emergency stop or crash still counts its consumed tokens; the counter is checked before launch and before each model call, never resets at restart or between CLI and daemon, and returns a structured `task_budget_exceeded` error (`429` on the API, `error_code: "task_budget_exceeded"` in the task report) instead of starting a runaway task. Current UTC-day usage and limits appear in `GET /v1/health` under `task_budget` and in the web panel.

Every sensitive action leaves a bounded, redacted audit row in SQLite (`audit_events`, migration v5: session create, turn submit/finish/fail, task launch/finish/fail/interrupt, git commit/push/PR, emergency stop/reset, config/dry-run changes). Summaries are truncated to 200 characters and secret-like values are redacted before persistence; API keys, tokens, prompts and raw tool output are never stored. Retention is FIFO with 1,000 events / 512 KiB defaults.

Scheduler job state, bounded run history (FIFO capped at 256 entries and 64 KiB) and daily usage live in additive SQLite schema v2, preserved by the current schema v3, which adds persisted `turn_metrics` (described under [Read-only local HTTP API](#read-only-local-http-api)). Each job stores its next due time and outcome. On restart, an overdue enabled job catches up at most once, then advances to the next occurrence after the current time; missed backlog periods are skipped, and an already completed period is never executed twice. A failed job records its failure and advances like a successful one without blocking other jobs; no partial messages, archive or usage are written on failure. Failed and successful scheduled runs are logged as structured JSON on stderr with job id, session id, outcome, tokens and error code, never prompts or secrets.

The health snapshot is written atomically (temporary file then rename) with `pid`, `started_at`, `state` (`starting`, `ready`, `busy`, `shutting_down`, `stopped`), `turns_completed`, `turns_failed`, `last_turn_at` and a `scheduler` summary (`enabled_jobs`, `next_due_at`, `last_run_at`, `last_run_job_id`, `last_run_outcome`, `last_run_tokens`, `max_turns_per_day`, `max_tokens_per_day`), and is also returned by `{"op":"health"}`. It never contains prompts or API keys. `SIGTERM` and `SIGINT` stop accepting connections and scheduling new runs, wait for in-flight turns to finish and be persisted within the grace period, write `stopped`, remove the socket and exit with code `0`; a second signal or an expired grace period forces exit without pretending the turn was persisted. Malformed JSON and unknown operations return a structured error while the daemon keeps running. Request lines are capped at 1 MiB; an oversized line returns a structured `request_too_large` error and is discarded without affecting other requests. A new session's system prompt, first turn and archive are committed in one store transaction, so a failed turn never evicts an existing session.

### Local HTTP API

`tacet-daemon` also serves a JSON/SSE API on a loopback TCP listener in parallel with the Unix socket. `TACET_DAEMON_API_BIND` defaults to `127.0.0.1:7878`; non-loopback addresses (anything other than `127.0.0.0/8` or `::1`) are refused at startup with a structured `non_loopback_api_bind` error, an invalid address fails with `invalid_api_bind`, and a bind failure exits non-zero (`api_bind_failed`) without leaving the Unix socket behind. There is no TLS and no remote access: keep it on loopback. Requests must carry a single `Host` header naming `localhost`, a `127.0.0.0/8` address or `[::1]`; any other or missing `Host` returns a structured `403` (`forbidden_host`). HTTP/1 request heads (start line plus headers) are capped at 32 KiB and 64 header fields, rejecting oversized requests with `431` or closing the connection. Read routes (`GET`) stay read-only and unauthenticated, using a read-only SQLite connection; unknown routes return structured JSON `404`.

Write routes (`POST`) require the local bearer token in `Authorization: Bearer <token>`, read from `TACET_DAEMON_API_TOKEN` or from a token file (default `.tacet/api-token`, override with `TACET_DAEMON_API_TOKEN_PATH`). When no env token is set and the file is missing, the daemon generates a random 32-byte token in an owner-only (`0600`) file on startup; an existing file readable by group or others fails startup. Tokens are compared in constant time, never logged, and never accepted in a URL or query string (`400 query_not_allowed`). Missing or wrong tokens return `401 unauthorized` before route or session lookup, so they never reveal whether a session exists. If an `Origin` header is present it must be a loopback `http://` or `https://` origin (`403 forbidden_origin` otherwise). Write requests must declare `Content-Type: application/json` (`415` otherwise) and a single `Content-Length` (`411` if absent, `413` if over 64 KiB); bodies must be JSON objects. Only `GET` routes and the `POST` write routes below are accepted; other methods return structured `405` without touching state.

| Endpoint | Behavior | Bounds |
|---|---|---|
| `GET /v1/health` | Existing secret-free `HealthSnapshot`. | ≤ 16 KiB |
| `GET /v1/sessions?limit=&before=` | Session summaries newest `updated_at` first (ties by ascending `id`) with `message_count` and `archived_count`, plus an optional additive `title` when set; never prompts or tool payloads. | default 50, max 200; `before` accepts the `next_before` cursor or a Unix timestamp |
| `GET /v1/sessions/{id}` | Session metadata (optional additive `title`) plus permanent `messages` (`position`, `role`, `content`, `created_at`), only `system`/`user`/`assistant`; structured `404` if unknown. | 1,000 messages / 512 KiB content / 4 MiB response, otherwise structured `413` |
| `GET /v1/sessions/{id}/archive?limit=&before=` | Archived tool turns (`turn_index`, `payload`, `created_at`) newest `turn_index` first, separate from `messages`; `before` is an exclusive `turn_index`. | default 20, max 100; 256 KiB per payload, 1 MiB per page |
| `GET /v1/sessions/{id}/metrics?limit=` | Persisted safe `TurnMetrics` summaries newest `turn_index` first (each under `summary`, same fields as socket turn `metrics`); structured empty list when none, `404` if unknown. | default 50, max 200; 1 MiB page |
| `GET /v1/events` | SSE `text/event-stream` of live socket/scheduled/API turns, interruptions, session creation, task status changes, scheduler outcomes and `emergency_stop_changed` events (envelope `session_id: "system"`), plus `: keepalive` comments when idle. | bounded per-subscriber queue (256 events); lagging subscribers get an `event: error` (`subscriber_lagged`) and disconnect; free-text strings truncated to 16 KiB; event JSON ≤ 64 KiB |
| `POST /v1/sessions` | Create a session (optional `{"title":"..."}`), persist its title and initial system message; returns `201` with `{"session":{"id","created_at","updated_at","title"?}}`. | title ≤ 256 bytes |
| `POST /v1/sessions/{id}/turns` | Submit `{"prompt":"..."}` to an existing or newly created session; returns `200` with `{"ok":true,"session_id","answer","metrics","events"}`. Uses the same `EngineConfig` budgets, daily limits, persistence and metrics as socket turns. | prompt ≤ 32 KiB; active turns capped (default 4), excess `429 too_many_active_turns`; one active turn per session (`409 turn_in_progress`); `409 interrupted` if cancelled |
| `POST /v1/sessions/{id}/interrupt` | Cancel the active turn of that session (`{"ok":true,"session_id","interrupted":true}` or `false`); interrupting an idle session is a safe no-op with `interrupted:false`; unknown session `404 session_not_found`. | |
| `POST /v1/tasks` | Launch bounded `tacet task --json` in its own process group with `{"input":"#75", "push":false, "pr":false}` (input is an issue reference or a free prompt); returns `202` with `{"task":{...}}`. All descendants are killed on timeout, daemon shutdown, emergency stop or exit. No shell is involved, git safety rules stay enforced (never commits on `main`; push/PR only with the explicit booleans), and task metadata is persisted in SQLite. | input ≤ 32 KiB; default max 2 concurrent processes (`429 too_many_task_runs`); daily task caps (`429 task_budget_exceeded`); `409 emergency_stop_active`; default 15-minute wall timeout, stdout capped at 512 KiB |
| `GET /v1/tasks?limit=` | Persisted task runs newest `updated_at` first with `task_id`, `session_id`, `status`, timestamps and `report`; survives daemon restarts. Running rows orphaned by a restart are marked failed on startup; emergency-stopped tasks are persisted as `interrupted`. | default 50, max 200 |
| `GET /v1/tasks/{id}` | One persisted task run status and report; `404 task_not_found` if unknown. | |
| `GET /v1/audit?limit=&before=` | Append-only, redacted audit events newest first (`id`, `timestamp`, `actor`, `action`, `session_id`, `task_id`, `outcome`, `summary`); `before` is an exclusive event id. Never stores keys, tokens, prompts or raw tool output; summaries are truncated to 200 characters. FIFO retention keeps the newest 1,000 events within 512 KiB. | default 50, max 200; 1 MiB page |
| `POST /v1/emergency-stop` | Authenticated loopback write; body accepts optional `{"source":"ui"}` (or `api`/`cli`). Cancels every active turn and kills every active task process group (descendants included), persists the stopped state in SQLite across restarts, marks stopped tasks `interrupted`, emits `emergency_stop_changed` on SSE and audits the action. While stopped, new turns and tasks return `409 emergency_stop_active`, and direct CLI tasks fail preflight with `error_code: "emergency_stop_active"` without starting work. | bearer token + loopback `Host`/`Origin` required (`401` otherwise); bounded body 64 KiB |
| `POST /v1/emergency-stop/reset` | Authenticated loopback write; clears the persisted emergency stop only when explicitly requested, audits `emergency_stop_reset`, emits `emergency_stop_changed` with `stopped: false`, and re-enables turns and tasks. | bearer token + loopback `Host`/`Origin` required (`401` otherwise) |
| `POST /v1/prs/{number}/validate` | Explicit human PR validation gate (never automatic): records a `pr_validate` audit entry (`actor: "ui"`) and, only when `TACET_MERGE_CMD` is configured, runs that merge executable with the PR number as its single argument; returns `200` with `ok`, `number`, `audited`, `merged` and `merge_status` (`success` or `not_configured`), or `502 merge_failed` / `504 merge_timeout` after auditing. | bearer token + loopback `Host`/`Origin` required (`401` otherwise); positive numeric PR number; JSON object body ≤ 64 KiB |

Write limits are configurable with `TACET_DAEMON_API_MAX_ACTIVE_TURNS` (default `4`), `TACET_DAEMON_API_MAX_TASK_PROCESSES` (default `2`) and `TACET_DAEMON_TASK_TIMEOUT_SECS` (default `900`); `TACET_CLI_BIN` can point to the `tacet` binary used for task runs (default: sibling `tacet` next to `tacet-daemon`, then `PATH`), and `TACET_MERGE_CMD` names the optional merge executable invoked only by an authenticated human validation. Active turn limits, daily session caps, daily task caps, step/tool budgets and task output/timeout bounds reject excess with structured errors (`429` for concurrency/daily limits, `413` for oversized payloads) and never bypass the existing store transactions. Emergency stop blocks new turns/tasks with `409 emergency_stop_active` until the authenticated reset route is called, including after a daemon or CLI restart. API-launched tasks inherit the daemon's working directory, so their `--push`/`--pr` requests are also refused while the dry-run setting in that directory's `.tacet/config.json` is active (the default); disable it explicitly with `tacet init --no-dry-run` in the daemon's working directory before allowing remote mutations.

Limits above the maximum are capped (`limit` in the response is the applied value); zero or non-numeric limits and malformed percent-encoding return structured `400` errors. JSON responses use `Cache-Control: no-store`, SSE streams use `Cache-Control: no-cache`, and errors have the shape `{"error":{"code":"...","message":"..."}}`. Open SSE streams close cleanly on `SIGTERM`/`SIGINT` within the shutdown grace period.

Every successful socket, scheduled or HTTP turn writes its `user`/`assistant` messages, optional archive, daily usage/scheduler state and one safe `TurnMetrics` summary in a single SQLite transaction (migration v3 `turn_metrics`, cascading with the session). Failed, interrupted or non-persisted turns write nothing. Metrics retention is FIFO per session and bounded in `RetentionPolicy`: 200 entries and 1 MiB by default, with zero limits rejected. For service deployment, token setup, health checks, online SQLite backup/restore and retention details, see the [Operations guide](docs/OPERATIONS.md).

Each SSE `data:` line is a JSON envelope with stable fields `schema_version` (`1`), `cursor` (strictly increasing), `timestamp` (Unix seconds), `session_id` and `type`, plus the sanitized event fields: `turn_started` (no prompt), `tool_started` (`tool_name`, `arguments_json`), `tool_completed` (`tool_name`, `duration_ms`, `raw_chars`, `sent_chars`, `vault_id`), `scratchpad_purged` (`entries_cleared`), `history_compacted` (`removed`, `kept`), `tool_budget_exhausted` (`calls_used`), `turn_completed` (`final_answer`, `metrics` = `MetricsSummary`), `scheduler_run_finished` (`job_id`, `outcome`, `tokens`, `error_code`, `next_run_at`), `session_created` (optional `title`), `turn_interrupted` and `task_status_changed` (`task_id`, `status`, optional `error_code`). Events never include system prompts, tokens or secrets, and `turn_completed` is published only after persistence succeeded.

```bash
curl -s http://127.0.0.1:7878/v1/health
curl -s 'http://127.0.0.1:7878/v1/sessions?limit=10'
curl -s http://127.0.0.1:7878/v1/sessions/demo
curl -s 'http://127.0.0.1:7878/v1/sessions/demo/archive?limit=5'
curl -s 'http://127.0.0.1:7878/v1/sessions/demo/metrics?limit=10'
curl -N -H 'Accept: text/event-stream' http://127.0.0.1:7878/v1/events
TOKEN=$(cat .tacet/api-token)
curl -s -X POST http://127.0.0.1:7878/v1/sessions \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"title":"Demo session"}'
curl -s -X POST http://127.0.0.1:7878/v1/sessions/demo/turns \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"prompt":"Summarize the repository."}'
curl -s -X POST http://127.0.0.1:7878/v1/tasks \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"input":"#75"}'
curl -s 'http://127.0.0.1:7878/v1/tasks?limit=10'
```

### Local web control panel

`tacet-daemon` also serves a browser-based local control panel from the same loopback listener: open `http://127.0.0.1:7878/` (or `/app/`, with assets under `/app/styles.css` and `/app/app.js`; adjust the port if `TACET_DAEMON_API_BIND` differs). The frontend is plain HTML/CSS/JavaScript embedded into the daemon binary: no Node/npm, build step, external CDN, font, analytics or network load. It uses the loopback write API and SSE stream from the previous section; the Tauri desktop dashboard remains available and unchanged.

- **Token setup**: the panel asks for the local write token once via its “Jeton d'API” button. Use the value from `TACET_DAEMON_API_TOKEN` or the owner-only `.tacet/api-token` file (default path, see `TACET_DAEMON_API_TOKEN_PATH`). The page keeps it only in `sessionStorage` for the current tab and sends it only as `Authorization: Bearer` on `POST` requests; it is never embedded in served HTML/JS, logged, or accepted in a URL. Read-only views (sessions, messages, archives, metrics, health, tasks) work without a token. A missing or rejected token shows a clear message and keeps the write in the UI, without hiding the `401 unauthorized` cause.
- **Chat & sessions**: list and create sessions, open permanent messages, send a prompt with `POST /v1/sessions/{id}/turns`, follow live `GET /v1/events` SSE updates (turn status, tool calls, scratchpad/compaction notices, final answer and metrics), and use **Arrêter** to call `POST /v1/sessions/{id}/interrupt` with immediate UI feedback. Each session also has read tabs for archived turns (`GET /v1/sessions/{id}/archive`) and persisted metrics (`GET /v1/sessions/{id}/metrics`).
- **Tasks**: launch `tacet task` from an issue reference or free prompt via `POST /v1/tasks` with explicit push/PR checkboxes, list persisted runs, follow `task_status_changed` events, and inspect steps, checks, diff summary, commit and safe `http(s)` PR links. Failed runs show the failing step and error; API limits and errors (for example `429 too_many_task_runs`, `413`, `401`, `404`) are displayed verbatim rather than hidden.
- **PWA & human PR validation**: the panel ships `/manifest.webmanifest`, `/icon.svg` and `/sw.js` (dark `display: standalone` shell cache only; `/v1/*` API and SSE responses are never intercepted or cached) and registers the service worker from the HTML shell. The Tasks view has an explicit **Valider une PR** form (positive PR number, confirmation, Bearer token) that calls `POST /v1/prs/{number}/validate`; merge runs only through that user action.
- **Health & activity**: read the daemon health snapshot (including UTC-day task budget usage and emergency-stop state) and the last 100 SSE events.
- **Emergency stop & audit**: the Health view has a clearly labeled **Arrêt d'urgence (confirmation requise)** button that asks for confirmation, sends the authenticated `POST /v1/emergency-stop` request with `source: "ui"`, shows the stopped state and interrupted counts, and refuses new work until **Réinitialiser l'arrêt d'urgence** calls the authenticated reset route. The compact **Journal d'audit** section loads `GET /v1/audit?limit=50` and renders every field as inert text.

Static responses carry a strict same-origin Content Security Policy, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `X-Frame-Options: DENY`, `Cache-Control` headers, and correct MIME types. Unknown assets return structured JSON `404`; traversal attempts such as `/app/%2e%2e/...` return `400 invalid_path`; non-`GET` methods on assets return `405`. All LLM, tool, session and task content is rendered with DOM text nodes (`textContent`), never as HTML, and PR links are only clickable for `http`/`https` URLs. The panel is responsive down to phone width and uses semantic labels, keyboard submission (Enter in chat, Ctrl/Cmd+Enter for tasks), and visible focus outlines.

Manual browser check performed during development: headless Chromium loaded the embedded panel from a real local daemon (temporary test database, synthetic local token, no external network) and verified rendering, read views, session creation, scripted chat streaming and the Stop flow, task launch with fake `tacet` CLI output, and that malicious session/answer markup stayed inert text. Automated coverage lives in `crates/tacet-daemon/tests/web.rs`. In production, keep the listener on loopback; there is no TLS or remote access.

### Tacet desktop dashboard

`crates/tacet-dashboard` is a read-only Tauri 2 desktop window over the daemon's loopback HTTP/SSE API. It is a pure API client: all HTTP and SSE calls run in the Rust backend via workspace `reqwest`/`tokio`, and the thin Tauri shell exposes them through commands/events. The frontend is a committed static HTML/CSS/JS bundle rendered in French, so no Node/npm toolchain is needed. The dashboard never reads `.env`, SQLite, engine files, API keys or gateway tokens, never writes to the daemon, and never starts or stops it.

Prerequisites are listed under [Prerequisites](#prerequisites). In the headless verification environment, the compiled shell was only smoke-started under a virtual X display without visual inspection; behavior is covered by headless tests and a real-daemon probe.

`TACET_DASHBOARD_API_URL`, read from the process environment, sets the daemon API base URL (default `http://127.0.0.1:7878`, matching `TACET_DAEMON_API_BIND`). Only loopback `http://` origins are accepted: `localhost`, `127.0.0.0/8` or `[::1]`. Non-loopback or malformed values are refused with a clear French error; credentials, paths, queries and fragments are rejected.

```bash
# 1. Start the daemon (loopback API on 127.0.0.1:7878 by default)
cargo run -p tacet-daemon

# 2. In a graphical terminal, open the dashboard (reads TACET_DASHBOARD_API_URL)
cargo run -p tacet-dashboard

# Headless library, client, SSE, security and demo tests (no display required)
cargo test -p tacet-dashboard
```

Features:

- **Health panel**: daemon state, completed/failed turns, last turn time and scheduler summary from `GET /v1/health`, with manual refresh and bounded periodic refresh every 15 seconds.
- **Sessions browser**: paginated session list (`GET /v1/sessions`, default 50, server cap 200) showing ids, timestamps and safe counts only. Selecting a session renders permanent `system`/`user`/`assistant` messages in position order with role badges, timestamps and collapse/expand for long content; large lists and pages stay bounded.
- **Archive and vaulted outputs**: separate paginated archived turns (`GET /v1/sessions/{id}/archive`, default 20, server cap 100) with tool requests (name/arguments), bounded result previews and `vault_id` references. A clear notice explains that archived turns are out-of-context audit data and that the full raw vaulted payload may have expired or be unavailable: only what the API archive returns is shown. Malformed payloads fall back to bounded plain-text rendering, and every daemon-provided string is rendered with `textContent`, never HTML.
- **Metrics**: recent persisted `TurnMetrics` per session (`GET /v1/sessions/{id}/metrics`, default 50, server cap 200), newest first, with prompt/completion/cached/total tokens, tool calls, raw/sent/saved characters, Rust/LLM durations and history compaction fields.
- **Live telemetry**: Rust backend subscribes to `GET /v1/events`, parses SSE frames and emits ordered events with session id, timestamp/cursor, event type and metric summaries. Pause/resume keeps receiving into a bounded FIFO buffer (500 events max) and replays in order on resume. Reconnects use bounded exponential backoff capped at 5 seconds and at most 5 consecutive attempts, and the stream closes cleanly on stop or window close. The frontend also bounds its DOM to the last 500 live rows.
- **Security**: strict CSP allowing only bundled local assets and Tauri IPC; capabilities limited to `core:event:default` and `core:window:default`; no shell, filesystem, HTTP or process plugins, no CDN/fonts/analytics, no outbound calls other than the configured loopback daemon. The UI is French and shows readable error states for offline daemon, timeouts, `403 forbidden_host`, `404`, `405`, `5xx`, oversized or malformed responses. Known limits: read-only, no authentication, no TLS, loopback only, and raw vault payloads may be expired.

### Telegram gateway

`tacet-telegram` forwards text messages from allowed Telegram users to the running daemon over its Unix socket. It contains no engine, database or Telegram SDK; the daemon keeps sole ownership of sessions, SQLite persistence, compaction and daily limits.

Environment variables: `TACET_TELEGRAM_BOT_TOKEN` (required bot token from BotFather; empty, placeholder or malformed values fail startup), `TACET_TELEGRAM_ALLOWED_USER_IDS` (required comma-separated numeric sender ids, fail closed when empty or invalid), `TACET_DAEMON_SOCKET` (default `.tacet/daemon.sock`), `TACET_TELEGRAM_API_BASE_URL` (default `https://api.telegram.org`), `TACET_TELEGRAM_STATE_PATH` (default `.tacet/telegram-state.json`), `TACET_TELEGRAM_POLL_TIMEOUT_SECS` (default `30`), `TACET_TELEGRAM_RETRY_BACKOFF_MS` (default `500`, between 1 and 30000 ms, exponential capped at 30 s) and `TACET_TELEGRAM_SHUTDOWN_GRACE_SECS` (default `10`). The allowed ids are the numeric `from.id` values returned by Telegram for the users who may talk to the bot.

```bash
# 1. Fill the TACET_TELEGRAM_* variables in .env with a synthetic placeholder replaced by your bot token
# 2. Run the daemon first, then the gateway (both log structured JSON to stderr)
cargo run -p tacet-daemon
cargo run -p tacet-telegram
```

Only plain text messages from allowlisted sender ids are processed; edits, commands, photos, voice, files and other non-text updates are ignored, and unknown senders never trigger a daemon turn or a reply. Each chat uses the deterministic session `telegram-<chat_id>`. Answers are sent as plain text (no Markdown parse mode), split into ordered chunks of at most 4096 UTF-16 code units (Telegram's limit) without breaking characters; empty answers skip the reply. Daemon errors such as `session_limit_exceeded` become short user-safe notices, and malformed or oversized daemon responses (over 1 MiB) or socket failures produce a generic notice while the poller keeps running. If Telegram permanently rejects a reply (non-429 4xx) or bounded delivery retries are exhausted, the failure is logged, the update is marked handled without replaying the turn, and later messages continue. The gateway persists only the last handled Telegram update id atomically (owner-only file, temp file then rename) and resumes polling after it on restart, so completed messages are not re-executed. A crash between a daemon turn and the offset write may retry that message (at-least-once); daemon sessions and archives stay in SQLite. `SIGTERM` and `SIGINT` stop polling, let the current turn/reply finish within the grace period, flush state and exit `0`; a second signal exits promptly. Logs never contain the bot token, API URLs, prompts or answers.

### Discord gateway

`tacet-discord` connects to the Discord Gateway (WebSocket v10) and forwards plain-text messages from allowlisted users to the running daemon over its Unix socket. It contains no engine, database or Discord SDK; the daemon keeps sole ownership of sessions, SQLite persistence, compaction and daily limits.

Environment variables: `TACET_DISCORD_BOT_TOKEN` (required bot token from the Discord Developer Portal; empty, placeholder or malformed values fail startup), `TACET_DISCORD_ALLOWED_USER_IDS` (required comma-separated numeric Discord user ids, fail closed when empty or invalid), `TACET_DAEMON_SOCKET` (default `.tacet/daemon.sock`), `TACET_DISCORD_API_BASE_URL` (default `https://discord.com/api/v10`), `TACET_DISCORD_GATEWAY_URL` (optional explicit `ws://` or `wss://` Gateway URL; by default discovered from `GET /gateway/bot`), `TACET_DISCORD_STATE_PATH` (default `.tacet/discord-state.json`), `TACET_DISCORD_RETRY_BACKOFF_MS` (default `500`, between 1 and 30000 ms, exponential capped at 30 s) and `TACET_DISCORD_SHUTDOWN_GRACE_SECS` (default `10`). The allowed ids are numeric Discord user ids: enable Developer Mode in Discord, then right-click a user and choose Copy User ID.

In the Discord Developer Portal, create a bot, enable **Message Content Intent** under its Bot settings (required to read message text), and invite it with View Channels, Read Message History and Send Messages permissions. The gateway requests only the `GUILD_MESSAGES`, `DIRECT_MESSAGES` and `MESSAGE_CONTENT` intents.

```bash
# 1. Fill the TACET_DISCORD_* variables in .env with a synthetic placeholder replaced by your bot token
# 2. Run the daemon first, then the gateway (both log structured JSON to stderr)
cargo run -p tacet-daemon
cargo run -p tacet-discord
```

Only plain-text `MESSAGE_CREATE` events from allowlisted authors are processed; edits, reactions, attachments-only, embeds-only, system messages and empty content are ignored, and other users, bots, webhooks and the bot itself never trigger a daemon turn or a reply. Each channel uses the deterministic session `discord-<channel_id>`, and events are processed sequentially. Answers are posted to the same channel as plain text with `allowed_mentions` set to `{"parse": []}` so replies never ping users or roles, split into ordered chunks of at most 2000 UTF-16 code units (Discord's limit) without breaking characters; empty answers skip the reply. Daemon errors such as `session_limit_exceeded` become short user-safe notices, and malformed or oversized daemon responses (over 1 MiB) or socket failures produce a generic notice while the gateway keeps running. Discord REST `429` responses honour `retry_after` with bounded retries, transient `5xx` or network errors get bounded backoff retries, and non-429 `4xx` responses are permanent and never retried. Exhausted or permanent delivery failures and daemon failures are logged and advance the handled state (dead letter) without replaying the daemon turn; later messages continue. The Gateway WebSocket handles `HELLO`/heartbeat with `HEARTBEAT_ACK` tracking, `IDENTIFY`/`READY`, `RESUME` with the stored session id, sequence and resume URL, and falls back to a fresh `IDENTIFY` on invalid sessions or non-resumable close codes, with bounded exponential backoff capped at 30 s. Events are processed sequentially from a bounded queue; if the queue fills during a slow turn, the gateway reconnects with `RESUME` without advancing the sequence so Discord replays unhandled events instead of dropping them. The gateway persists only processed message ids per channel in a bounded structure (owner-only atomic temp-file then rename write) after a terminal outcome, so gateway reconnects or restarts do not trigger a second turn for the same message; a crash between a daemon turn and the state write may replay that message (at-least-once), while sessions and archives stay in SQLite and a follow-up message continues the same daemon session after a gateway or daemon restart. `SIGTERM` and `SIGINT` stop accepting new events, drain already queued events and let the current turn/reply finish within the grace period, flush state, send a clean WebSocket close when possible and exit `0`; a second signal exits promptly. Logs never contain the bot token, authorization headers, gateway URLs, prompts or answers.

---

## Workspace Layout

- `crates/tacet-core` — Engine loop, `SessionHistory`, `TurnScratchpad`, `OutputVault`, `TurnMetrics`, `EngineEvent`, OpenAI-compatible client.
- `crates/tacet-tools` — Async native Rust tools (`list_files`, `read_file`, `write_file`, `edit_file`, `search_text`, `http_fetch`, `run_shell`, `git`, `github`) plus the stdio MCP JSON-RPC client; `read_vault` and `run_subagent` (bounded, non-recursive child delegation with its own purged scratchpad) are declared by `tacet-core`.
- `crates/tacet-cli` — Terminal chat interface with persisted/resumable sessions, `tacet init` environment check and dry-run config, non-interactive `tacet task` runner and `tacet eval` benchmark runner.
- `crates/tacet-daemon` — Headless local daemon over a Unix socket and loopback HTTP/SSE API with read-only routes and authenticated bounded writes, durable sessions and task runs, atomic health snapshots and SIGTERM/SIGINT graceful shutdown.
- `crates/tacet-telegram` — Telegram long-polling gateway for allowlisted chats over the daemon Unix socket, with atomic update offset and graceful shutdown.
- `crates/tacet-discord` — Discord Gateway v10 WebSocket gateway for allowlisted users over the daemon Unix socket, with REST replies, atomic handled-message state and graceful shutdown.
- `crates/tacet-dashboard` — Read-only Tauri 2 desktop dashboard with a pure Rust library (loopback HTTP/SSE client, view-model, bounded event buffer) and a committed French static frontend, no Node/npm required.
- `crates/tacet-store` — Synchronous SQLite persistence layer for sessions, messages, archived turns, safe turn metrics, task run states and non-secret settings, with bounded FIFO retention by entry count and byte cap and ordered transactional migrations (v3 adds `turn_metrics`, v4 adds `task_runs`; used by the interactive CLI, `tacet task` and the daemon, not by `tacet-core`).

---

## Known limits

- **Dashboard is read-only**: the Tauri window only reads the daemon API; it cannot send prompts, edit sessions, clear archives, or start/stop the daemon.
- **Loopback API without TLS**: `tacet-daemon` rejects non-loopback binds and checks `Host` (plus `Origin` on writes), and write routes require the local bearer token, but read routes stay unauthenticated and any local client that can reach the loopback port and read the token file can write; do not expose it through a proxy or tunnel.
- **Expired or missing vaulted payloads**: `OutputVault` is bounded and in memory only, so full raw payloads may expire or be lost on restart; the archive view shows only what the read-only API still returns.
- **Platform GUI prerequisites not fully verified**: Linux packages are installed in CI and the shell was smoke-started headlessly under a virtual X display; macOS and Windows Tauri prerequisites are upstream expectations and the desktop window has not been verified there.

---

## Contributing & Governance

- Architecture contract: [ARCHITECTURE.md](ARCHITECTURE.md)
- Coding agent rules: [AGENTS.md](AGENTS.md)
- Workflow (**1 Issue = 1 PR**, focused PRs, independent review for large diffs, mandatory `tacet eval` for context/prompt/memory changes, never merge without green CI): [CONTRIBUTING.md](CONTRIBUTING.md)
- Security policy and private vulnerability reporting: [SECURITY.md](SECURITY.md)
- License: [Apache-2.0](LICENSE)
