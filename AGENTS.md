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
   - Any change to prompts/instructions, context budgets/projection/compaction, memory or `SessionHistory` compaction, or tool schemas MUST run `tacet eval` before and after the change (same model, suite, mode, runs, temperature) and record the trace in the PR. A missing eval trace blocks merge; CI does not run `tacet eval`. Never commit eval logs or JSON reports.

## 2. Privacy, Secrets & Zero-PII Policy (Public-Ready Repository)
This repository is designed to be public. Coding agents MUST strictly prevent any personal or sensitive data from ever entering Git history, PRs, Issues, docs, or tests:
- **Zero Secrets**: NEVER commit, stage, print, or log `.env`, `.tacet/`, API keys, bot tokens, or credentials. Always use synthetic placeholders (`your_api_key_here`, `example.com`).
- **Zero Personal Paths**: NEVER write absolute local filesystem paths containing a username (e.g. user home directories on Windows/macOS/Linux) in code, tests, comments, docs, or PR descriptions. Always use relative paths or `std::env::temp_dir()`.
- **Zero PII**: NEVER include personal emails, real names, private IPs, hostnames, or local user data in fixtures, logs, or commits. Configure local commits with a GitHub `users.noreply.github.com` email.
- **Automated Enforcement**: The CI job `privacy-guard` automatically fails any PR containing tracked `.env` files, personal home paths, or leaked secret patterns.

## 3. Repository Workflow Rules (1 Issue = 1 Worktree = 1 PR)
- **Language**: Issues, Pull Requests, commit messages, and code/CI governance MUST be written in **English**, including every code comment, doc comment (`///`, `//!`) and module header. Keep `README.md` (EN) and `README.fr.md` (FR) in sync when user-facing features change; CLI output strings may stay French.
- **Always work in an isolated Git Worktree** — NEVER develop directly on `main`:
  ```bash
  # 1. Start from an open Issue #<N> and create an isolated worktree
  git worktree add ../tacet-worktrees/issue-<N>-<slug> -b <type>/issue-<N>-<slug> main

  # 2. Do all edits, tests, and commits inside that worktree, then push & open 1 PR
  # 3. After green CI & merge, clean up the worktree and update main
  git worktree remove ../tacet-worktrees/issue-<N>-<slug>
  git pull origin main
  ```
- **1 Issue = 1 PR**:
  - Every change MUST start from an open GitHub Issue describing a single, focused scope.
  - Every Pull Request MUST target `main` and link its Issue via `Closes #<issue-number>`.
  - Never bundle unrelated refactors or extra features into a PR.
  - **Focused PR budget**: one logical change, at most **400 changed lines** (additions + deletions) and at most **15 files**, excluding `Cargo.lock` (`git diff --shortstat origin/main...HEAD -- . ':(exclude)Cargo.lock'`). Split over-budget work into separate issues/PRs; if inherently atomic, justify it in the PR and treat it as a large diff.
- **Large diffs require independent review**:
  - A PR changing **more than 400 lines** or **more than 15 files** (same exclusions) is a large diff. It MUST NOT merge without an independent review approved for the current head commit.
  - The reviewer MUST NOT have authored or co-authored the PR. For agent-produced work, run the review in a separate review task/session with fresh context, never in the authoring session. The reviewer records `Independent review: approved` (or requests changes) in a PR comment/review with the reviewed commit SHA; substantive new commits require re-review. Prefer splitting over approving an unreviewable diff.
- **Standard Issue Structure**:
  - **Bug**: Current symptom → Targeted fix (affected files) → Test reproducing the bug.
  - **Improvement / Optimization**: Expected gain → Precise plan (affected files + guardrails / *Do Not*) → Test for the new behavior + non-regression (`cargo test`).
- **Never merge without all mandatory gates**:
  - Do NOT merge any PR unless all GitHub Actions checks (`privacy-guard`, `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test --workspace`) are green, any required independent review is approved for the head commit, and any required `tacet eval` trace (context, prompts, memory, tool schemas) is present in the PR. See [CONTRIBUTING.md](CONTRIBUTING.md) for the full procedure.

## 4. Verification Commands
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
sh scripts/privacy-guard.sh
```
For context, prompt, memory, or tool-schema changes, also run `cargo run -p tacet-cli -- eval` on the base commit and on the PR head and record the before/after measurements in the PR template.
