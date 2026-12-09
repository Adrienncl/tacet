---
name: Bug Report
about: Report a bug in Tacet (engine, tools, CLI, or telemetry)
title: "[bug]: "
labels: bug
---

## 1. Current Symptom
Describe the observed bug clearly and concisely.
- Command run (e.g., `tacet ask "..."` or `tacet eval`):
- Observed error or unexpected behavior:
- Relevant logs / telemetry (no API keys or personal paths):

## 2. Targeted Fix
List the affected files and the focused fix (remember: **1 Issue = 1 PR**).
- Affected files:
  - `path/to/file.rs`
- Planned change:

## 3. Reproducing Test
Describe the test that reproduces the bug (fails before the fix, passes after):
- [ ] New test reproducing the bug
- [ ] `cargo test --workspace` passes with zero warnings
