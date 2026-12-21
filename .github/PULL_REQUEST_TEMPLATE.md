## Linked Issue
Closes #<issue-number>

## Summary
Brief description of the single focused change implemented in this PR.

## PR Size & Independent Review
Measure with `git diff --shortstat origin/main...HEAD -- . ':(exclude)Cargo.lock' ':(exclude,glob)**/tests/**' ':(exclude,glob)**/*_test.rs' ':(exclude,glob)**/*.md'`:
- Changed files: `<N>`
- Changed production lines (additions + deletions, excluding `Cargo.lock`, tests, and docs): `<N>`

- [ ] **Focused PR**: aims for roughly 800 changed production lines and at most 15 changed files (soft guideline, not a hard cap).
- [ ] **Large diff** (more than 800 production lines or more than 15 files): reason it cannot be split: `<reason>`
- [ ] **Independent review** (mandatory for a large diff): `<reviewer> — Independent review: approved — commit <SHA>` (paste the PR comment/review link; the reviewer must not be an author or the authoring agent session).

## Eval / Benchmark Impact (mandatory for context, prompt, or memory changes)
Applies to changes to prompts/instructions, context budgets/projection/compaction, memory or `SessionHistory` compaction, and tool schemas.
- [ ] **Not applicable**: no context, prompt, memory, or tool-schema runtime change.
- [ ] **Trace included below** (a missing trace blocks merge; CI does not run `tacet eval`; never commit `.env`, `.tacet/`, eval JSON reports, or eval logs).

Command:
Base commit: `<base-sha>` | Head commit: `<head-sha>`
Model / suite / mode / runs / temperature: `<model> / <suite> / <mode> / <runs> / <temp>`

| Metric | Before (base) | After (PR head) |
|---|---:|---:|
| `pass@1` | | |
| `pass^k` | | |
| Median total tokens | | |
| Tool calls | | |
| Route counters (`read_vault`, history compactions, etc.) | | |

Notes on token, latency, or quality delta:

## Checklist (Mandatory before merge)
- [ ] **1 Issue = 1 Worktree = 1 PR**: Developed in an isolated Git worktree and addresses only the linked issue.
- [ ] **Focused scope**: Sized/justified above; no unrelated refactors, formatting-only churn, or extra fixes.
- [ ] **CI Green**: `privacy-guard`, `cargo fmt --check`, `cargo clippy -- -D warnings`, and `cargo test --workspace` all pass.
- [ ] **Large diff review**: If over the size threshold, an independent reviewer recorded `Independent review: approved` for the current head commit.
- [ ] **Eval trace**: If context, prompts, memory, or tool schemas changed, the before/after measurements above are complete and committed files contain no eval artifacts.
- [ ] **Privacy / Zero-PII**: No local home paths, personal emails, real names, `.env`, or API keys in code, docs, or tests.
- [ ] **Architecture**: Respects all 4 Golden Rules in `ARCHITECTURE.md` (zero tool leakage into `SessionHistory`, bounded Rust tool outputs, headless `tacet-core`).
