## Linked Issue
Closes #<issue-number>

## Summary
Brief description of the single focused change implemented in this PR.

## Checklist (Mandatory before merge)
- [ ] **1 Issue = 1 Worktree = 1 PR**: Developed in an isolated Git worktree and addresses only the linked issue.
- [ ] **CI Green**: `privacy-guard`, `cargo fmt --check`, `cargo clippy -- -D warnings`, and `cargo test --workspace` all pass.
- [ ] **Privacy / Zero-PII**: No local home paths, personal emails, real names, `.env`, or API keys in code, docs, or tests.
- [ ] **Architecture**: Respects all 4 Golden Rules in `ARCHITECTURE.md` (zero tool leakage into `SessionHistory`, bounded Rust tool outputs, headless `tacet-core`).

## Eval / Benchmark Impact (if engine or tools changed)
| Metric | Before | After |
|---|---:|---:|
| Score (`tacet eval`) | | |
| Total Tokens | | |
| Tool Calls | | |
