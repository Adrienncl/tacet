## Linked Issue
Closes #<issue-number>

## Summary
Brief description of the single focused change implemented in this PR.

## Checklist (Mandatory before merge)
- [ ] **1 Issue = 1 PR**: This PR addresses only the linked issue.
- [ ] **CI Green**: `cargo fmt --check`, `cargo clippy -- -D warnings`, and `cargo test --workspace` all pass.
- [ ] **Architecture**: Respects all 4 Golden Rules in `ARCHITECTURE.md` (zero tool leakage into `SessionHistory`, bounded Rust tool outputs, headless `tacet-core`).
- [ ] **No Secrets**: Confirmed `.env` and `.tacet/` are not included.

## Eval / Benchmark Impact (if engine or tools changed)
| Metric | Before | After |
|---|---:|---:|
| Score (`tacet eval`) | | |
| Total Tokens | | |
| Tool Calls | | |
