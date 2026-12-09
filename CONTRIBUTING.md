# Contributing to Tacet

Thank you for your interest in contributing to **Tacet**!

## Core Workflow: 1 Issue = 1 PR

To keep the repository clean, reviewable, and free of scope creep:

1. **Open or claim an Issue first** (in English) using our Bug Report or Feature Request template.
2. **Create one focused branch per Issue**:
   - `feat/<short-name>` for new features
   - `fix/<short-name>` for bug fixes
   - `perf/<short-name>` for token or latency optimizations
3. **Open one Pull Request per Issue** referencing it with `Closes #<issue-number>`.
4. **Never merge without green CI**:
   - All GitHub Actions checks (`fmt`, `clippy`, `test`) MUST pass before merging into `main`.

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
