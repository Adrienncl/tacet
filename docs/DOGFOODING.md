# Dogfooding Tacet

Dogfooding runs `tacet task` on Tacet's own repository inside a disposable, isolated git worktree so you can measure end-to-end autonomy, retries, and token efficiency without touching your working tree or `main`.

## Prerequisites

- `TACET_API_KEY` set in your environment (or in `.env` at the repository root).
- A clean or committed `HEAD` in the repository.

## Quick Start

Run `scripts/dogfood.sh` with a task prompt or GitHub issue reference:

```sh
sh scripts/dogfood.sh "Add a unit test for empty input in crates/tacet-cli/src/task.rs"
```

You can also target a GitHub issue number:

```sh
sh scripts/dogfood.sh "#126"
```

By default, the script:
1. Creates a temporary git worktree and branch from `HEAD`.
2. Runs `cargo run -p tacet-cli -- task` with `--max-retries 2`, `--check`, and `--json-report`.
3. Prints the path to the generated JSON telemetry report.
4. Removes the temporary worktree and branch automatically on exit (via `trap`).

To choose a custom report path, set `TACET_DOGFOOD_REPORT`:

```sh
TACET_DOGFOOD_REPORT=/tmp/my-dogfood-report.json sh scripts/dogfood.sh "Fix clippy warning"
```

## JSON Telemetry Report (`--json-report <path>`)

Any `tacet task` invocation can write a compact JSON telemetry report with `--json-report <path>`:

```sh
cargo run -p tacet-cli -- task --max-retries 2 --json-report /tmp/task-report.json "Fix typo"
```

Example report:

```json
{
  "passed": true,
  "attempts": 1,
  "prompt_tokens": 1200,
  "completion_tokens": 300,
  "cached_tokens": 800,
  "tool_rust_ms": 15,
  "llm_ms": 850,
  "raw_chars": 10000,
  "sent_chars": 2000
}
```

The report contains only aggregate numeric counters and pass/fail status — no secrets, environment variables, or local filesystem paths. Never commit generated report files.
