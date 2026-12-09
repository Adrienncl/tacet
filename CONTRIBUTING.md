# Contributing to Tacet

Thank you for your interest in contributing to **Tacet**!

## Core Workflow: 1 Issue = 1 Worktree = 1 PR

To keep `main` clean, reviewable, and safe for parallel development:

1. **Open or claim an Issue first** (in English) using our Bug Report or Feature Request template.
2. **Create one isolated Git worktree per Issue** (never develop directly on `main`):
   ```bash
   git worktree add ../tacet-worktrees/issue-<N>-<short-name> -b feat/issue-<N>-<short-name> main
   ```
   Branch prefixes: `feat/`, `fix/`, `perf/`, `chore/`, `docs/`.
3. **Open one Pull Request per Issue** referencing it with `Closes #<issue-number>`.
4. **Never merge without green CI**:
   - All GitHub Actions checks (`privacy-guard`, `fmt`, `clippy`, `test`) MUST pass before merging into `main`.
5. **Clean up your worktree** after merge:
   ```bash
   git worktree remove ../tacet-worktrees/issue-<N>-<short-name>
   ```

## Language
Issues, Pull Requests, commit messages, and all code comments (`//`, `///`, `//!`) are written in **English**. User-facing CLI strings and the French docs (`README.fr.md`, `docs/ARCHITECTURE.fr.md`) stay French.

## Privacy & Zero-PII Rules
- Never commit `.env`, `.tacet/`, API keys, personal emails, or hardcoded local home paths.
- Use relative paths, `std::env::temp_dir()`, and synthetic placeholders (`your_api_key_here`, `example.com`) in all tests and docs.

## Architectural Rules

Every contribution must respect the 4 Golden Rules in [ARCHITECTURE.md](ARCHITECTURE.md):
- Zero tool traces in `SessionHistory` (`TurnScratchpad` is purged after every turn).
- All tool outputs bounded in Rust and overflowed to `OutputVault`.
- Telemetry preserved in `TurnMetrics`.
- `tacet-core` remains strictly headless.

## Local Checks Before Opening a PR

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

If your PR modifies the engine loop, prompts, or tools, also run `cargo run -p tacet-cli -- eval` and include the before/after token & accuracy summary in your PR description.
