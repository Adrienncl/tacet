# Tacet

> 🇫🇷 **Lire en français** : [README.fr.md](README.fr.md)

[![Status: Active Development](https://img.shields.io/badge/Status-Active%20Development%20(pre--v1.0)-yellow.svg)](ROADMAP.md)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](Cargo.toml)

**A quota-frugal, silent-context autonomous agent orchestrator written in Rust — built on top of your existing LLM subscriptions and CLIs.**

> **Work in progress (pre-v1.0):** Tacet is under active development and not yet production-ready. Core building blocks are implemented and tested (CLI, daemon, web panel, SQLite store, sandboxed tools, subscription CLI drivers, interactive tool approvals, dual-binary releases). The remaining v1.0 work is real-device/VPS validation and the final release tag. Follow progress in [ROADMAP.md](ROADMAP.md).

*In music, "Tacet" tells an instrument to remain silent.*  
Most developers already pay for AI subscriptions (Claude Max, Gemini, ChatGPT, opencode Go) and use their preferred CLIs (`claude`, `codex`, `agy`, `opencode`). **Tacet** is the controlled autonomy layer on top: it runs deterministic work in native Rust at zero token cost (git worktrees, lint/test checks, log filtering, scheduling, SQLite audit), isolates each step so bloated context never burns your quota, and lets multiple agents on different models collaborate under human approval.

---

## Why Tacet?

- **Your subscriptions, your CLIs**: Drive already-authenticated CLIs (`claude`, `codex`, `agy`, `opencode`) in headless mode with streaming JSON events, whole-process-tree cancellation, and quota-aware stops — no separate API keys required. An optional `api` driver (same `run`/events/cancel contract, selectable with `TACET_DRIVER=api` or a driver profile) covers 24/7 use without subscription quotas.
- **Multi-model collaboration**: Run agents on different subscriptions side by side (for example, one model writes a patch and another reviews it) using structured artifacts and isolated worktrees, without polluting each other's context.
- **Controlled autonomy by default**: Every task runs in an isolated git branch/worktree (never `main`, never force-push, never auto-merge), behind Linux `bwrap` sandboxing (including `--unshare-net` during checks), dry-run defaults, daily caps, an emergency stop, and a redacted SQLite audit log.
- **Silent-context orchestration**: Deterministic prep and verification (`cargo fmt`, `clippy`, `test`, issue reads, output filtering) happen in Rust outside the LLM. Intermediate noise is archived and purged between turns.
- **Unified local Web Panel & PWA**: Embedded React/Vite control panel (shared with the Tauri desktop app) served on loopback (`127.0.0.1:7878`) with SSE streaming, task tracking, quota view, audit log, emergency stop, and human PR validation — no Node/npm required at runtime.

---

## Architecture

```mermaid
flowchart LR
    User["CLI / Web Panel (PWA) / Cron / GitHub Poller"] --> Daemon["Tacet Orchestrator (Daemon + SQLite + Sandbox)"]
    Daemon --> Rust["Deterministic Rust Prep & Checks (0 tokens)"]
    Daemon --> Drivers["CLI Drivers: claude, codex, agy, opencode"]
    Drivers -->|Compact artifacts & diffs| Daemon
    Daemon --> Audit["Redacted SQLite Audit / PR (Human Approval)"]
```

See [ARCHITECTURE.md](ARCHITECTURE.md) for the architectural contract and [ROADMAP.md](ROADMAP.md) for the product roadmap.

---

## Quickstart

### Prerequisites

- **Rust toolchain** (stable, with `rustfmt` and `clippy`). No Node/npm toolchain is required.
- **At least one authenticated LLM CLI** on `PATH` (`claude`, `codex`, `agy`, or `opencode`).
- **Optional**: `gh` (GitHub CLI) for reading issues and opening PRs; `bwrap` (bubblewrap) on Linux for sandboxed execution.

### 1. Check your environment (`tacet init`)

`tacet init` runs offline, detects your already-authenticated subscription CLIs first, initializes `.tacet/config.json` (with `dry_run: true` by default), and ensures `.gitignore` protects `.tacet/` and `.env`:

```bash
cargo run -p tacet-cli -- init
```

### 2. Run a task or start the daemon

```bash
# Run an autonomous task in an isolated branch/worktree (local commit only by default)
cargo run -p tacet-cli -- task "Fix the failing parser test"

# Run a task from a GitHub issue and open a PR (requires dry-run disabled)
cargo run -p tacet-cli -- task --no-dry-run --pr "#73"

# Start the headless daemon (Unix socket + loopback HTTP/SSE API + Web Panel at http://127.0.0.1:7878)
cargo run -p tacet-daemon

# Start an interactive chat session (persisted in SQLite)
cargo run -p tacet-cli

# Resume a persisted session
cargo run -p tacet-cli -- resume <session-id>

# One-shot prompt
cargo run -p tacet-cli -- ask "Summarize ARCHITECTURE.md"

# Poll GitHub events and inspect or run the bounded trigger queue
cargo run -p tacet-cli -- triggers poll --repo example/repo
cargo run -p tacet-cli -- triggers run --dry-run

# Search archived turns or summarize a session (reads TACET_DB_PATH; no API key needed)
cargo run -p tacet-cli -- archive search "cargo test" --limit 10
cargo run -p tacet-cli -- archive summary <session-id> --json

# Restore a verified SQLite backup (stop the daemon first)
cargo run -p tacet-cli -- restore --backup backup.sqlite --database .tacet/tacet.sqlite
```

### 3. Optional API driver and `.env` location

`tacet-daemon` prefers a detected authenticated subscription CLI even when `TACET_API_KEY` is set. To force the built-in OpenAI-compatible `api` driver, add `TACET_DRIVER=api` together with `TACET_API_KEY` (and optional `TACET_API_BASE_URL` / `TACET_MODEL`) to a `.env` file. The daemon reads `.env` files in this order: `./.env` (current working directory), `../../.env` (legacy repository fallback), then the user-home `.env` (`%USERPROFILE%\.env` on Windows, `$HOME/.env` on Unix). Explicit process environment variables win over every file, and the first definition of each key wins. The Tacet desktop app starts the daemon from your home directory, so place desktop-daemon configuration in `%USERPROFILE%\.env` / `~/.env`. Keep the file owner-only and never commit it.

### 4. Linux VPS / systemd installation

For a full Linux setup (install script, `systemd` user service, `tacet update` with rollback, and Tailscale Serve remote access), see:
- [Installation Guide](docs/INSTALL.md) (includes Windows via WSL2)
- [Operations Guide](docs/OPERATIONS.md) (includes the automated health-check timer)

Tagged releases publish `tacet` and `tacet-daemon` archives for Linux `x86_64` and `aarch64` with `SHA256SUMS`; `tacet update` verifies the archive for the current architecture, atomically replaces both binaries, and `tacet update --rollback` restores both previous binaries.

---

## Key Capabilities

### Autonomous Tasks (`tacet task`)
- Refuses `main` and detached `HEAD`; runs on an isolated branch/worktree.
- Accepts a free-form prompt, `#<issue>`, or a GitHub issue URL.
- Runs project checks automatically (`cargo fmt`, `cargo clippy`, `cargo test` for Cargo repos, or custom structured `checks` in `.tacet/config.json`) with bounded auto-fix retries (`--max-retries`).
- Commits only files changed during the turn; blocks `.env`, `.tacet/`, and secret-like content.
- Serializes concurrent runs per branch with an OS lock (`.tacet/locks/`), and gives Cargo checks a shared target directory (`.tacet/cargo-target`, override with `TACET_SHARED_TARGET_DIR`) with build jobs capped by default (`TACET_MAX_BUILD_JOBS`, default `min(CPU, 2)`).
- Bounds every run with an explicit per-task token cap (`TACET_TASK_MAX_TOKENS_PER_TASK`, default `250000`, `0` disables) in addition to the daily task caps (`TACET_TASK_MAX_RUNS_PER_DAY`, `TACET_TASK_MAX_TOKENS_PER_DAY`); crossing it fails with `task_budget_exceeded` before further tool calls run.
- Never pushes or opens a PR unless explicitly requested (`--push` / `--pr`) with dry-run disabled, and **never auto-merges**.

### Local Web Control Panel & PWA
Served directly by `tacet-daemon` on `http://127.0.0.1:7878/` (loopback-only, strict CSP, no external assets) using the unified React/Vite interface shared with the Tauri desktop app — 4 everyday views (**Chat**, **Tasks & Routines**, **Memory & Tools**, **Settings**) plus an opt-in **Developer Mode** (Team, Audit integrity, Permissions, Emergency Stop):
- **Live chat & sessions** over SSE (`GET /v1/events`), with instant turn interruption.
- **Interactive tool approvals**: mutating daemon tools (`write_file`, `edit_file`, `run_shell`, `git`, `github`) wait in a bounded pending queue (`GET /v1/approvals`, max 32, redacted arguments) and appear in the panel's **Approbations d'outils** area with expiry countdown and **Approuver / Refuser** buttons; decisions require a paired session cookie (bearer-only rejected), default to deny on timeout/interrupt/shutdown, and are audited (`tool_approval_requested|approved|denied|expired`) with SSE updates (`tool_approval_requested|resolved`). Timeout is `TACET_DAEMON_APPROVAL_TIMEOUT_SECS` (default 120 s, max 3600, `0` disables).
- **Session pairing & revocation**: panel writes use a short-lived single-use pairing code exchanged in Settings for an `HttpOnly; SameSite=Strict` session cookie (marked `Secure` behind HTTPS `TACET_DAEMON_API_PUBLIC_URL`), never the static token in browser storage, with logout in Settings; listing active sessions and revoking one or all sessions remain available via the daemon `/v1/auth/sessions` and `/v1/auth/sessions/revoke` API endpoints.
- **Opt-in isolated browser side panel**: each agent can run a bounded browser workspace with its own owner-only profile directory (`TACET_BROWSER_PROFILES_DIR`, default `.tacet/browser-profiles`), live preview frames/state over SSE (`GET /v1/events` and `GET /v1/browser/sessions/{agent}/events`), tabs with explicit per-tab agent permission (denied by default), and a prominent **Prendre la main / Rendre la main** takeover control that blocks agent actions while a human is in control. Navigation and downloads follow `.tacet/browser-network.json` / `TACET_BROWSER_NETWORK_POLICY`, browser actions are audited, and teardown, emergency stop or shutdown removes the isolated profile cleanly (`/v1/browser/sessions*`). Human-only browser controls (human actions, takeover/handback, per-tab permission changes) require a paired panel session cookie and reject the static bearer token alone.
- **Tasks & Routines + PR validation**: launch tasks, inspect diffs/checks, create and edit **guided routines** (`/v1/routines`) with ordered steps, trigger configuration (manual/cron/event), optional target teammate, and explicit human-approval checkpoints that pause in the existing approval queue (deny-by-default on timeout/denial), run them in the background with run history (`/v1/routines/{id}/runs`), review UTC cron schedules (`GET /v1/planning`), and trigger explicit human PR validation (`POST /v1/prs/{number}/validate`).
- **Memory, tools & settings**: manage long-term memory (`/v1/memory`), inspect detected subscription CLIs and quotas (`/v1/drivers`), view effective settings (`GET /v1/settings`, no secrets or paths), and see why the active driver was chosen in Settings (“CLI détecté”, “Forcé par TACET_DRIVER=api”, configured profile, or saved choice); switching between detected CLIs and `api` persists as the reserved driver profile and applies to subsequent turns. Settings also offers a per-provider default model selected from auto-detected CLI models (with a curated fallback, `PUT /v1/settings/drivers/{kind}/default-model`); resolution is explicit agent model > provider default > CLI automatic, and undetected CLIs show an install hint instead of an unknown quota. Guided everyday connectors (`/v1/connectors`) activate Email, Calendar, Local Files, or custom MCP servers per agent with isolated `0600` credential files, secret-free status checks, audit redaction and one-click revocation.
- **Connector guardrails**: guided activations bind one connector to one agent at a time; per-agent MCP configs under `.tacet/connectors/agents/` are loaded only for that agent, custom `env` credentials stay off API/SSE/audit responses, and revoking deletes both metadata and the isolated file.
- **Everyday generalist teammates & group threads (`@mention`)**: from **Chat**, create and manage generalist teammates (`research`, `inbox`, `monitor`, `synthesis`, `ops`, or `generalist`) with a description, dedicated `memory_scope`, quota cap and scoped `permissions`; profiles stay backward-compatible with `dev`/`reviewer`/`ops` in `.tacet/agents/*.json`. Mention teammates with `@name` in a shared session to route a turn to that teammate, persist structured handoff artifacts (`from_agent`, `to_agent`, artifacts, bounded report) visible via `GET /v1/sessions/{id}/handoffs`, and show which teammate answered. Profile CRUD is exposed at `GET|POST /v1/agents`, `GET|PUT|DELETE /v1/agents/{name}` and presets at `GET /v1/agents/presets`; memory entries can be isolated with `scope` (`GET /v1/memory?scope=...`, optional `scope` on create/update/purge).
- **1-click AI bot templates & simplified profile**: the **Bots IA** view offers a responsive two-column gallery and a one-click creation sheet with four everyday templates (Notes & Meetings, Travel & Admin, Web Research, Code Assistant), optional custom name/mission, and detected CLI subscriptions first (no API key prompt). Each bot has a plain-language profile for editable instructions, everyday app permissions (Mail, Calendar, Web, Notes, Files), scoped long-term memory with add/delete/purge, plus a collapsed **Advanced options** drawer for hot-swapping the subscription driver, quota fallback status and local isolation status; creation degrades gracefully offline or when the agent endpoint is unavailable.
- **Developer Mode (Team, Audit, Permissions & Emergency Stop)**: inspect `.tacet/agents/*.json` profiles (`dev`/`reviewer`/`ops` plus generalist roles) and per-agent daily consumption (`GET /v1/team`), stop one agent (`POST /v1/agents/{name}/stop`) or the whole team (`POST /v1/team/stop`), edit `.tacet/permissions.json` (`PUT /v1/permissions`), browse redacted SQLite audit events and verify the SHA-256 hash chain (`GET /v1/audit/integrity`), and trigger/reset the persistent emergency stop. Reviewers must use a different driver and model than the author, and `.tacet/permissions.json` (or profile-embedded `permissions`) supports strict per-agent/per-role tool allowlists that deny explicitly when undefined.
- **API & CLI audit export, archive tools and triggers**: deterministic audit JSON export (`GET /v1/audit/export`), bounded archive search (`GET /v1/archive/search`), deterministic session summaries (`GET /v1/sessions/{id}/summary`), and read-only trigger sources/status (`GET /v1/triggers`) remain available via the daemon `/v1/*` API and CLI (`tacet archive search|summary`, `tacet triggers status|poll|run`), returning bounded snippets/counts only and never raw archived tool payloads.
- **Rich inline chat cards & Files library**: assistant messages show inline file/artifact cards with preview and download, live progress cards for running turns and tasks, calm inline approval cards with expiry countdown (human decision required, never auto-approved), a compact workflow stepper above the composer during multi-step work, raw tool events collapsed behind a details toggle, and a dedicated **Files** view aggregating handoff artifacts, session summaries, archive entries and bot notes with search and type filters.
- **Installable PWA & mobile entry**: manifest with PNG/maskable/apple-touch icons, `display: standalone`, neutral light/dark theme (Auto/Light/Dark) with a slim icon rail, searchable sidebar and mobile bottom tab bar, offline app-shell service worker (`tacet-shell-v4`) that never caches `/v1/*` or SSE, safe-area/touch-friendly responsive layout, and the `/?action=new-task` PWA shortcut that opens the Tasks view directly; installable on iOS/Android over a private Tailnet (`Tailscale Serve`), where pending tool approvals can be approved or denied from the phone behind the paired session.

### Triggers & Tool Guardrails
- **Multi-source trigger wakeups** (`tacet triggers status|poll|run`): poll GitHub `ready` issues, PR comments and failing CI via `gh` (or an offline snapshot) plus polling/local-event sources defined under `sources` in `.tacet/triggers.json` — incoming email snapshots, upcoming calendar events, watched local file changes and web-page change watch (`--source github|email|calendar|local_files|web_watch`, local snapshots or bounded HTTP polling, no webhook listener). Deduplicate into a bounded queue, apply per-source rules/action policies and budgets, route wakeups through matching `.tacet/agents/*.json` profiles (`--agent` name, driver/model/role) and optional deterministic `session_id` (legacy default launch is recorded in audit when no profile matches), expose read-only source/status summary via `tacet triggers status` and daemon `GET /v1/triggers`, record outcomes in redacted state `.tacet/triggers-state.json` and SQLite audit, and drain FIFO with per-step timeouts, process-group cleanup and retained remaining triggers.
- **Archive search & session summary** (`tacet archive search|summary`): search archived turns by literal text, session and Unix date range with clamped limits/snippets, or print a deterministic bounded summary of one session's permanent messages (`--json` supported); no raw archived payloads or model calls.
- **Network restrictions & per-call limits**: `http_fetch` allows public addresses only by default (loopback, private, link-local/metadata, multicast and reserved ranges are denied), configurable with `.tacet/tool-network.json` or `TACET_TOOL_NETWORK_POLICY`, with a 10-second timeout, 5 redirects and a 256 KiB response cap. MCP servers in `.tacet/mcp.json` default to `network: "none"` under `bwrap --unshare-net` and enforce `timeout_ms` and `max_response_bytes` (256 KiB default, max 4 MiB).
- **Anti-loop quotas & automatic cutoff**: enforced per-turn caps bound wall-clock time (`TACET_MAX_TURN_SECS`, default 300), network calls (`TACET_MAX_NETWORK_CALLS`, counting `http_fetch` and `network: "host"` MCP tools, default 10) and automatic retries (`TACET_MAX_RETRIES`, default 1; `0` disables turn/network caps as documented). Hitting a cap cancels in-flight work cooperatively, stops issuing tool/model calls, records the `TACET_BUDGET_EXCEEDED` marker in the daemon audit log and CLI task audit entries, and fails with a bounded typed `budget_exceeded` error instead of looping. The effective caps are shown in the non-secret startup config summary and `GET /v1/settings`.

### Gateways & Desktop Dashboard
- **Tauri 2 desktop dashboard** (`tacet-dashboard`): read-only desktop client over the daemon's loopback HTTP/SSE API.
- **Telegram & Discord gateways** (`tacet-telegram`, `tacet-discord`): allowlisted **read-only** messaging bridges over the daemon Unix socket. Allowed text messages receive a short bounded read-only notice and a read-only daemon health check; bots never create sessions, turns, tasks or PRs, need no daemon API write token, and keep atomic offset/message state persistence. Every write goes through the web panel behind its paired session (or an explicit API bearer token).

---

## Security & Safety Guarantees

Security guarantees are enforced in Rust and at the OS level, never left to the LLM:

- **Sandboxing**: Linux `bwrap` isolation with environment allowlisting and `--unshare-net` during test execution; MCP stdio servers are network-isolated by default.
- **Network & tool limits**: `http_fetch` denies restricted address ranges (loopback, private, link-local/metadata, multicast, reserved) unless explicitly allowed, caps responses and redirects, and validates every resolved address.
- **Git & GitHub guardrails**: Hard refusals on `main` commits, force-pushes, and unrequested remote mutations. Dry-run is enabled by default.
- **Loopback-only API**: `tacet-daemon` refuses non-loopback binds, validates `Host`/`Origin` headers (loopback or the configured public URL), protects write endpoints with a constant-time Bearer token (`0600` file) for API/CLI clients, and pairs the web panel through single-use codes exchanged for `HttpOnly; SameSite=Strict` session cookies with individual/all-session revocation and failed-attempt lockout. Interactive tool-approval decisions accept only the paired session cookie, never the bearer token alone.
- **Zero-secret persistence & tamper-evident audit**: Audit logs, health snapshots, SSE events, and JSON reports redact secrets and never store API keys or tokens; the audit log is a SHA-256 hash chain verifiable via `GET /v1/audit/integrity` and exportable deterministically via `GET /v1/audit/export`.
- **Automated privacy guard**: `sh scripts/privacy-guard.sh` runs in CI to block tracked `.env` files, personal paths, private IPs, leaked token/key patterns, hardcoded Bearer credentials and session-cookie values (rotation steps are documented in [docs/OPERATIONS.md](docs/OPERATIONS.md)).

See [SECURITY.md](SECURITY.md) for the full security policy and vulnerability reporting.

---

## Workspace Layout

| Crate | Description |
|---|---|
| `crates/tacet-drivers` | Driver trait and implementations (`claude`, `codex`, `agy`, `opencode`, optional `api`), quotas, and multi-agent profiles. |
| `crates/tacet-core` | Core domain types, session history, turn metrics, and headless `EngineEvent` bus. |
| `crates/tacet-tools` | Native Rust tools (`read_file`, `write_file`, `edit_file`, `list_files`, `search_text`, `http_fetch`, `run_shell`, `git`, `github`) and stdio MCP client. |
| `crates/tacet-cli` | CLI binary: `init`, `task`, `queue`, `triggers`, `archive`, `ask`, `resume`, `models`, `eval`, `update`, `restore`, and interactive chat. |
| `crates/tacet-daemon` | Headless daemon: Unix socket, loopback HTTP/SSE API, embedded Web Panel/PWA, UTC cron scheduler, GitHub poller, and emergency stop. |
| `crates/tacet-store` | Synchronous SQLite persistence for sessions, messages, archives, metrics, task runs, checkpoints, long-term memory, audit events, verified pre-migration backups, and atomic restore. |
| `crates/tacet-dashboard` | Read-only Tauri 2 desktop dashboard over the daemon's loopback HTTP/SSE API. |
| `crates/tacet-telegram` | Allowlisted read-only Telegram long-polling gateway over the daemon Unix socket. |
| `crates/tacet-discord` | Allowlisted read-only Discord Gateway v10 WebSocket bridge over the daemon Unix socket. |

---

## Verification

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
TACET_DAEMON_API_BIND=127.0.0.1:0 cargo test --workspace
TACET_REQUIRE_BWRAP_PROBE=1 cargo test -p tacet-tools --test attack_bench -- --nocapture
sh scripts/privacy-guard.sh
```

---

## Documentation & Contributing

- **Architecture contract**: [ARCHITECTURE.md](ARCHITECTURE.md) ([FR](docs/ARCHITECTURE.fr.md))
- **Product roadmap**: [ROADMAP.md](ROADMAP.md)
- **Installation & operations**: [docs/INSTALL.md](docs/INSTALL.md) ([FR](docs/INSTALL.fr.md)) · [docs/OPERATIONS.md](docs/OPERATIONS.md) · [docs/DOGFOODING.md](docs/DOGFOODING.md) · [docs/EVAL.md](docs/EVAL.md)
- **Contributing & workflow**: [CONTRIBUTING.md](CONTRIBUTING.md) · [AGENTS.md](AGENTS.md)
- **Security policy**: [SECURITY.md](SECURITY.md)
- **License**: [Apache-2.0](LICENSE)
