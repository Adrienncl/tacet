---
name: Improvement / Optimization
about: Propose a focused improvement, feature, or optimization for Tacet
title: "[feat]: "
labels: enhancement
---

## 1. Expected Gain
What measurable improvement does this bring (tokens, latency, reliability, UX)?

## 2. Precise Plan
Describe the focused change (remember: **1 Issue = 1 PR**).
- Affected files:
  - `path/to/file.rs`
- Guardrails / *Do Not*:
  - What must NOT be changed or refactored out of scope:
- Impact on the 4 Golden Rules:
  - [ ] Does NOT leak tool calls or raw outputs into `SessionHistory`
  - [ ] Bounds all outputs in Rust (`OutputVault` overflow)
  - [ ] Preserves headless architecture (`tacet-core` stays UI-agnostic)
  - [ ] Token / latency impact measured or described (if applicable)

## 3. Verification & Non-Regression
- [ ] New test(s) covering the new behavior
- [ ] Non-regression: `cargo test --workspace` passes with zero warnings
