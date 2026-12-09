---
name: Feature Request
about: Propose a focused improvement or new tool for Tacet
title: "[feat]: "
labels: enhancement
---

## Problem / Motivation
What problem does this solve?

## Proposed Solution
Describe the concise, focused change (remember: **1 Issue = 1 PR**).

## Impact on the 4 Golden Rules
- [ ] Does NOT leak tool calls or raw outputs into `SessionHistory`
- [ ] Bounds all outputs in Rust (`OutputVault` overflow)
- [ ] Preserves headless architecture (`tacet-core` stays UI-agnostic)
- [ ] Expected token / latency impact described (if applicable)
