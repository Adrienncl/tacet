# AGENTS.md — Strict Rules for Coding Agents

Read [ARCHITECTURE.md](ARCHITECTURE.md) before modifying any file in this repository.

## 1. Non-Negotiable Architectural Invariants
1. **Never leak tool calls or tool outputs into `SessionHistory`**:
   - `ConversationRole` MUST ONLY contain `System`, `User`, and `Assistant`.
   - `TurnScratchpad` MUST be consumed by value (`purge_into_archive(self)`) at the end of every turn.
2. **Never send unbounded raw tool outputs to the LLM**:
   - Every tool output MUST pass through `enforce_output_budget` and archive overflow in `OutputVault`.
   - Prefer native Rust filtering (e.g. HTML stripping, grouped search context) over dumping raw text.
3. **Never break headless separation**:
   - `tacet-core` MUST NOT depend on any UI framework (Tauri, web frontend, terminal I/O) or messaging SDK.
   - Communicate state transitions exclusively via `EngineEvent`.
4. **Always measure token & latency impact**:
   - Any change to `tacet-core` or `tacet-tools` MUST keep `cargo test --workspace` green with zero warnings.
   - Measure before/after impact with `tacet eval` when modifying prompts, tool schemas, or memory folding.

## 2. Repository Workflow Rules
- **Language**: Issues, Pull Requests, commit messages, and code/CI governance MUST be written in **English**. Keep `README.md` (EN) and `README.fr.md` (FR) in sync when user-facing features change.
- **1 Issue = 1 PR**:
  - Every change MUST start from an open GitHub Issue describing a single, focused scope.
  - Every Pull Request MUST target `main` from a feature/fix branch (`feat/<slug>`, `fix/<slug>`, `perf/<slug>`) and link its Issue via `Closes #<issue-number>`.
  - Never bundle unrelated refactors or extra features into a PR.
- **Never merge without green CI**:
  - Do NOT merge any PR unless all required GitHub Actions checks (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`) pass.
- **Never commit secrets**:
  - `.env` and `.tacet/` are strictly local and ignored by `.gitignore`. Never stage or log API keys.

## 3. Verification Commands
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
