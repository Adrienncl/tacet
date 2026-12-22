# `tacet eval` — Benchmark and Green Thresholds

`tacet eval` is the deterministic benchmark harness for Tacet. The harness
measures task outcomes, consumed tokens/quota and wall-clock duration; it never
asks a model to grade its own work. Thresholds live in the versioned file
[`config/eval-thresholds.json`](../config/eval-thresholds.json), outside the
model loop, and are compared mechanically after every run.

## Context / token suite

`--suite context` selects four small, focused tasks on the isolated OrbitPay
workspace:

| Task ID | Subject | What the benchmark asserts |
| --- | --- | --- |
| `X01_large_input_vault` | Large input / OutputVault | `read_file` on a 45 KB log stays bounded, `read_vault` is called at least twice, and both buried checkpoints + shard are recovered (preview decoys fail). |
| `X02_history_compaction` | History compaction | An 8-turn session exceeds the history budget; compaction must actually fire, the system prompt + protected tail must stay verbatim, and the early claim reference + recent anomaly must be recovered. |
| `X03_repeat_read_dedup` | Observation dedup | Three files are read twice in one turn; the in-turn dedup hit counter must be non-zero and the exact facts must be returned. |
| `X04_tool_budget_cap` | Tool budget / forced synthesis | The per-turn tool-call cap is set to 1; the first read executes, forced synthesis fires, the turn still returns the answer from the first read, and tool calls stay within the cap. |

Each task uses deterministic exact-value checkers (no LLM-as-judge).

```bash
tacet eval --list --suite context
tacet eval --suite context --runs 3 --temp 0 --json-out .tacet/eval-context.json
```

## Metrics collected

For every run the JSON report (`--json-out`) and summary print:

- **Success rate**: `pass@1` (suite and per task), `pass^k` for multi-run campaigns.
- **Quota / tokens consumed per task**: median and P90 prompt + completion tokens
  (`median_total_tokens`, `p90_total_tokens`), cache hit rate, and effective
  prompt tokens. On subscription/API drivers, consumed tokens are the quota proxy
  recorded per task.
- **Duration per task**: wall-clock task duration (`median_duration_ms`,
  `p95_duration_ms` per task; `median_task_duration_ms`, `p95_task_duration_ms`
  at suite level), alongside LLM latency and Rust tool time.
- **Route counters**: tool calls, `read_vault` calls, history compaction passes
  and characters removed, observation dedup hits/misses.

## Threshold configuration

The versioned config file is `config/eval-thresholds.json`. Each profile is
selected by `driver + model + suite + mode` and carries its own numeric limits:

```json
{
  "schema_version": 1,
  "description": "...",
  "profiles": [
    {
      "driver": "api",
      "model": "deepseek-v4.1-flash",
      "suite": "context",
      "mode": "tacet",
      "min_pass_rate": 0.75,
      "max_tokens_per_task": 25000,
      "max_duration_ms_per_task": 120000,
      "tasks": {
        "X02_history_compaction": {
          "max_tokens_per_task": 60000,
          "max_duration_ms_per_task": 180000
        }
      }
    }
  ]
}
```

- `min_pass_rate` is the minimum suite `pass@1` (`0.0..=1.0`).
- `max_tokens_per_task` is the default cap on each task's median consumed tokens
  (prompt + completion); `tasks.<id>` can override it or set a per-task
  `min_pass_rate` / `max_duration_ms_per_task`.
- `max_duration_ms_per_task` is the default cap on each task's median wall-clock
  duration; per-task overrides work the same way.
- The file ships profiles for the measured driver/model pairs (`api/deepseek-v4.1-flash`,
  `opencode/deepseek-v4`, `agy/gemini-2.5-pro`, `claude/claude-sonnet`). The
  current eval runner executes the `api` driver; profiles for subscription
  drivers are ready for the driver-eval wiring in Lot K. Add a profile for any
  new driver/model pair instead of weakening another one.
- Thresholds are green ceilings, not targets to game: update them only from a
  recorded eval run with the same suite/mode/runs/temperature, and never commit
  eval logs or JSON reports.

## CLI options and exit codes

```bash
tacet eval --suite context --model deepseek-v4.1-flash
tacet eval --suite context --thresholds path/to/eval-thresholds.json
```

- `--thresholds <path>` overrides the built-in `config/eval-thresholds.json`.
- `--model <name>` overrides the model used for the run and the profile lookup.
- `--driver <name>` selects the driver profile (default `api`; only `api` is
  wired into the current eval runner).
- Exit codes: `0` when all checks pass (or no profile matches the default
  config for an unrelated suite), `1` when any threshold is missed, `2` on
  invalid options/config or a supplied thresholds file with no matching profile.

Example output:

```text
================ THRESHOLDS [api/deepseek-v4.1-flash | suite=context | mode=tacet] ================
  [PASS] suite pass@1                     observed 100.0% (4/4)         threshold >= 75.0%
  [PASS] X01_large_input_vault tokens/task observed 8120 tok             threshold <= 25000 tok
  [FAIL] X04_tool_budget_cap tokens/task  observed 31000 tok            threshold <= 15000 tok
  Verdict: [FAIL] (1/13 check(s) missed)
================================================================================
```
