# Contributing to Tacet

Thank you for your interest in contributing to **Tacet**! Tacet is a local-first, token-frugal autonomous agent harness written in Rust, built around a headless core and a workspace of small crates.

## Project layout

| Crate | Role |
| --- | --- |
| `crates/tacet-core` | Headless engine loop, `SessionHistory`, `TurnScratchpad`, `OutputVault`, `TurnMetrics`, `EngineEvent`, and the OpenAI-compatible client. Declares `read_vault`. |
| `crates/tacet-tools` | Async native Rust tools: `list_files`, `read_file`, `write_file`, `search_text`, `http_fetch`, `run_shell`, `git`, and `github`. |
| `crates/tacet-cli` | Terminal chat with persisted/resumable sessions, `tacet init` environment check and dry-run config, non-interactive `tacet task`, and `tacet eval`. |
| `crates/tacet-store` | Synchronous SQLite persistence for sessions, messages, archives, metrics, task runs, audit events, and non-secret settings. |
| `crates/tacet-daemon` | Headless daemon over a Unix socket and loopback HTTP/SSE API, request scheduler, embedded local web panel, and graceful shutdown. |
| `crates/tacet-telegram` | Telegram long-polling gateway over the daemon Unix socket for allowlisted users. |
| `crates/tacet-discord` | Discord Gateway v10 WebSocket gateway over the daemon Unix socket for allowlisted users. |
| `crates/tacet-dashboard` | Read-only Tauri 2 desktop dashboard with a headless Rust library and a committed static French frontend (no Node/npm required). |

For installation, the Linux install script (`scripts/install.sh`), and the systemd user unit (`deploy/tacet-daemon.service`), see [docs/INSTALL.md](docs/INSTALL.md). For service deployment, logs, health checks, SQLite backup, and troubleshooting, see [docs/OPERATIONS.md](docs/OPERATIONS.md). The daemon also serves the local web control panel on loopback (`http://127.0.0.1:7878/` by default). The user-facing overview is in [README.md](README.md) and [README.fr.md](README.fr.md).

## Core workflow: 1 Issue = 1 Worktree = 1 PR

To keep `main` clean, reviewable, and safe for parallel development:

1. **Open or claim an Issue first** (in English) using the Bug Report or Feature Request template. For a security vulnerability, do **not** open a public issue; follow [SECURITY.md](SECURITY.md) and report it privately through GitHub Security Advisories.
2. **Create one isolated Git worktree per Issue** (never develop directly on `main`):
   ```bash
   git worktree add ../tacet-worktrees/issue-<N>-<short-name> -b <type>/issue-<N>-<short-name> origin/main
   ```
   Branch prefixes: `feat/`, `fix/`, `perf/`, `chore/`, `docs/`.
3. **Open one focused Pull Request per Issue** targeting `main`, referencing it with `Closes #<issue-number>`, and meeting the focused-PR criteria below.
4. **Never merge without green CI and required reviews**:
   - The `Privacy & Secrets Guard` job (`scripts/privacy-guard.sh`) and the `Rust fmt, clippy & test` job must pass before merging.
   - Large diffs require an independent review approved before merge (see below).
   - Context, prompt, and memory changes require a `tacet eval` trace in the PR before merge (see below).
   - Never push directly to `main`, rewrite shared history, or create release tags without maintainer approval.
5. **Clean up your worktree** after merge:
   ```bash
   git worktree remove ../tacet-worktrees/issue-<N>-<short-name>
   ```

## Focused pull requests

Keep every PR small, single-purpose, and reviewable in one sitting:

- **One logical change**: it implements only the linked issue. Do not bundle unrelated refactors, formatting-only churn, dependency bumps, or extra fixes. Required tests and docs belong in the same PR.
- **Size guideline**: aim for roughly **800 changed production lines** (additions + deletions) and **15 changed files**, excluding `Cargo.lock`, tests (`tests/**`, `*_test.rs`), and docs (`*.md`). This is a soft guideline, not a hard cap — **never drop tests, error handling, or readability** just to stay under a line count. Measure it with:
  ```bash
  git diff --shortstat origin/main...HEAD -- . ':(exclude)Cargo.lock' ':(exclude,glob)**/tests/**' ':(exclude,glob)**/*_test.rs' ':(exclude,glob)**/*.md'
  ```
- **Split when over guideline**: split unrelated work into separate issues and PRs instead of growing one PR. If the linked issue is inherently atomic (for example a single schema migration), explain why in the PR description and treat it as a large diff subject to independent review.

## Independent review for large diffs

A PR is a **large diff** when it changes **more than 800 production lines** (additions + deletions, excluding `Cargo.lock`, tests, and docs) **or more than 15 files**, using the command above.

Large diffs MUST receive an independent review before merge, even when CI is green:

1. The author reports the diff size and marks the PR as a large diff in the PR template, with the reason it cannot be split.
2. The reviewer must be independent: they did not author or co-author any commit in the PR. For agent-produced work, the review must run in a separate review task or session with fresh context, not by the agent session that implemented the change. An author or authoring agent cannot approve its own PR.
3. The reviewer inspects the full diff against the linked issue, checks the 4 Golden Rules, tests, privacy/zero-PII rules, scope creep, and the required eval trace when applicable.
4. The reviewer records the verdict in a PR comment or GitHub review addressed to the reviewed head commit SHA: `Independent review: approved` or a request for changes. Any substantive commit pushed after approval requires a new review.
5. The PR cannot merge until the approval for the current head commit is recorded. If the diff is too large to review reliably, the reviewer asks for a split instead of approving.

## Mandatory `tacet eval` for context, prompt, and memory changes

Any PR that changes the runtime behavior of context, prompts, or memory MUST include a `tacet eval` trace in its PR description before it can merge. This covers:

- system or user prompts and instructions;
- context assembly, token budgets, tool-result projection, folding, or compaction inside a turn;
- `SessionHistory` history/memory compaction or summaries;
- tool schemas or descriptions (as required by `AGENTS.md`).

Procedure:

1. Run `tacet eval` on the base commit (`origin/main`) and on the PR head with the **same model, provider, suite, mode, runs, and temperature**, for example:
   ```bash
   # On the base commit
   cargo run -p tacet-cli -- eval --runs 3 --temp 0 --json-out .tacet/eval-before.json

   # On the PR branch
   cargo run -p tacet-cli -- eval --runs 3 --temp 0 --baseline .tacet/eval-before.json
   ```
2. Fill the **Eval / Benchmark Impact** table in the PR template with the command, model, commit SHAs, runs/temperature, `pass@1`, `pass^k`, median total tokens, tool calls, and relevant route counters (for example `read_vault` calls or history compactions). Explain any quality or token regression.
3. A missing eval trace blocks merge: CI does not run `tacet eval` because it needs provider credentials. If credentials are unavailable, report that in the PR and wait for a maintainer or an environment that can supply the measurement; the PR is not exempt.
4. Never commit `.env`, `.tacet/`, eval JSON reports, or eval logs (`eval.log` and runtime artifacts are gitignored and blocked by the privacy guard). Paste only the measured summary table into the PR.

## Local checks before opening a PR

Prerequisites are stable Rust with the `rustfmt` and `clippy` components. Workspace-wide checks and the desktop dashboard also need the Tauri Linux libraries listed in the README (`libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libsoup-3.0-dev`, `libjavascriptcoregtk-4.1-dev`, `librsvg2-dev`); building the install script targets only `tacet-cli` and `tacet-daemon`. For a native Windows local build (rustup/MSVC Build Tools, Node.js 22 for the UI assets, Tauri CLI, and `scripts/dev-windows.ps1`), see [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
sh scripts/privacy-guard.sh
```

- The workspace tests start an embedded daemon for integration tests. If a local daemon already occupies `127.0.0.1:7878`, run the tests with `TACET_DAEMON_API_BIND=127.0.0.1:0`.
- The privacy guard scans tracked files and prints only paths and line numbers, never matched values. When you add an audit pattern, cover it with a synthetic fixture in `crates/tacet-cli/tests/privacy_guard.rs`, never with a real-looking secret in history.
- If your PR changes context, prompts, or memory (including tool schemas), `cargo run -p tacet-cli -- eval` is mandatory before merge: include the before/after accuracy and token summary in the PR description as described above. A missing trace blocks merge.

## Language

Issues, Pull Requests, commit messages, and all code comments (`//`, `///`, `//!`) are written in **English**. User-facing CLI strings and the French docs (`README.fr.md`, `docs/ARCHITECTURE.fr.md`, `docs/INSTALL.fr.md`) stay French. Keep `README.md` and `README.fr.md` in sync when user-facing behavior changes.

## Privacy and zero-PII rules

- Never commit `.env`, `.tacet/`, SQLite databases, eval logs, API keys, bot tokens, personal emails, private IPs, or hardcoded local home paths.
- Use relative paths, `std::env::temp_dir()`, and synthetic placeholders (`your_api_key_here`, `example.com`) in all tests, fixtures, and docs. See [SECURITY.md](SECURITY.md) for the full guarantee and audit.
- Report only counts and file paths when discussing a privacy scan; never paste a suspected secret or personal value into an issue, PR, log, or chat.

## Architectural rules

Every contribution must respect the 4 Golden Rules in [ARCHITECTURE.md](ARCHITECTURE.md):

- Zero tool traces in `SessionHistory` (`TurnScratchpad` is purged after every turn).
- All tool outputs are bounded in Rust and overflow is stored in `OutputVault`.
- Telemetry is preserved in `TurnMetrics`.
- `tacet-core` remains strictly headless.

## Pull request checklist

- The PR addresses one linked issue, developed in an isolated worktree, and meets the focused-PR size guideline (aiming for roughly 800 changed production lines and 15 files, excluding `Cargo.lock`, tests, and docs) or explains why it is a large diff.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `sh scripts/privacy-guard.sh` are green locally and in CI.
- If the PR is a large diff (more than 800 production lines or more than 15 files), an independent reviewer recorded `Independent review: approved` for the current head commit.
- If the PR changes context, prompts, or memory (including tool schemas), the `tacet eval` before/after trace is filled in the PR description; eval artifacts and logs are not committed.
- No secrets, personal paths, personal emails, or local runtime artifacts are added; docs and README EN/FR are updated when behavior changes.
- The 4 Golden Rules above are respected, and any new audit pattern has a synthetic fixture test.
