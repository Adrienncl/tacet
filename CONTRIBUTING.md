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
3. **Open one Pull Request per Issue** targeting `main`, referencing it with `Closes #<issue-number>`, and keep the change focused on that issue.
4. **Never merge without green CI**:
   - The `Privacy & Secrets Guard` job (`scripts/privacy-guard.sh`) and the `Rust fmt, clippy & test` job must pass before merging.
   - Never push directly to `main`, rewrite shared history, or create release tags without maintainer approval.
5. **Clean up your worktree** after merge:
   ```bash
   git worktree remove ../tacet-worktrees/issue-<N>-<short-name>
   ```

## Local checks before opening a PR

Prerequisites are stable Rust with the `rustfmt` and `clippy` components. Workspace-wide checks and the desktop dashboard also need the Tauri Linux libraries listed in the README (`libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libsoup-3.0-dev`, `libjavascriptcoregtk-4.1-dev`, `librsvg2-dev`); building the install script targets only `tacet-cli` and `tacet-daemon`.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
sh scripts/privacy-guard.sh
```

- The workspace tests start an embedded daemon for integration tests. If a local daemon already occupies `127.0.0.1:7878`, run the tests with `TACET_DAEMON_API_BIND=127.0.0.1:0`.
- The privacy guard scans tracked files and prints only paths and line numbers, never matched values. When you add an audit pattern, cover it with a synthetic fixture in `crates/tacet-cli/tests/privacy_guard.rs`, never with a real-looking secret in history.
- If your PR modifies the engine loop, prompts, or tools, also run `cargo run -p tacet-cli -- eval` and include the before/after token and accuracy summary in the PR description.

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

- The PR addresses one linked issue, developed in an isolated worktree.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `sh scripts/privacy-guard.sh` are green locally and in CI.
- No secrets, personal paths, personal emails, or local runtime artifacts are added; docs and README EN/FR are updated when behavior changes.
- The 4 Golden Rules above are respected, and any new audit pattern has a synthetic fixture test.
