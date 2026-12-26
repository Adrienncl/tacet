# Tacet Operations Guide

This guide covers running `tacet-daemon` as a long-lived local service: configuration, system launch, logs, health checks, online SQLite backup and restore, retention, and troubleshooting. The examples use Linux paths such as `/var/lib/tacet` and `/run/tacet` as placeholders; adapt them to your host.

For a first-time Linux install from a checkout (install script, systemd user service and local web panel), start with the [Installation guide](INSTALL.md).

Examples are templates. They were smoke-tested locally with temporary directories and a local stub provider, without real API keys or external network calls.

## 1. Configuration

### Build the release binary

```bash
cargo build --release -p tacet-daemon
install -m 0755 target/release/tacet-daemon /usr/local/bin/tacet-daemon
```

The daemon is `tacet-daemon`. Optional messaging gateways are separate binaries: `tacet-telegram` and `tacet-discord`.

### Prebuilt release archives and updates

Tagged releases publish `tacet-x86_64-unknown-linux-gnu.tar.gz` and `tacet-aarch64-unknown-linux-gnu.tar.gz`; each archive contains both `tacet` and `tacet-daemon`, and a single `SHA256SUMS` covers both archives. Checkout installs with `scripts/install.sh` still build locally.

`tacet update --check` queries the latest GitHub release without writing anything. `tacet update` selects the archive for the current architecture (`x86_64` or `aarch64`; other architectures fail with a clear error), verifies the archive digest against `SHA256SUMS`, extracts both binaries, atomically replaces the running `tacet` and its sibling `tacet-daemon`, and keeps the previous binaries as `tacet.bak` and `tacet-daemon.bak`. `tacet update --rollback` restores both backups together. Updates never touch `.env`, `~/.tacet/` data, or the SQLite database. Restart the daemon afterwards (`systemctl restart tacet-daemon` for the system unit, or `systemctl --user restart tacet-daemon` for the user unit) so it loads the new `tacet-daemon`.

### Environment variables

The daemon reads configuration from its process environment, then from candidate `.env` files in decreasing precedence order: `./.env` in the current working directory, `../../.env` (legacy repository fallback), and the user-home `.env` (`%USERPROFILE%\.env` on Windows, `$HOME/.env` on Unix). Every present file is read in that order; existing process environment variables always win, and the first definition of each key wins. The Tacet desktop app starts the daemon with its working directory set to the user's home directory, so place desktop-daemon configuration such as `TACET_DRIVER=api` in `%USERPROFILE%\.env` or `~/.env` (a repository `.env` is only read when the daemon runs from that repository). The `.env` parser accepts plain `KEY=VALUE` lines, ignores blank lines and lines starting with `#`, and strips matching surrounding quotes. It does not expand variables or accept `export KEY=VALUE`.

Keep `.env` owner-only (`0600`) and never commit it. `.env` and `.tacet/` are already ignored by Git. Copy the template only as a starting point:

```bash
cp .env.example .env
chmod 600 .env
```

Replace the placeholder key in `.env` with your real OpenAI-compatible key if you use the optional `api` driver; the daemon prefers a detected authenticated subscription CLI driver first. To force the built-in `api` driver even when a subscription CLI is installed, add `TACET_DRIVER=api` to the same `.env` and restart the daemon. Never paste keys into logs, issues, or support transcripts; rotate a key at the provider if it leaks.

#### Daemon and engine variables

| Variable | Default | Purpose |
| --- | --- | --- |
| `TACET_API_KEY` | required for `api` driver | API key for the optional OpenAI-compatible `api` driver. The daemon prefers a detected authenticated subscription CLI driver (or `TACET_DRIVER`); this key is used only when it falls back to the API path. Empty, whitespace-only, or placeholder values containing `colle_ta_cle` or `your_api_key_here` fail fallback startup with `missing_driver`. Never logged and never stored in SQLite. |
| `TACET_DRIVER` | auto-detect | Explicit driver selection (`claude`, `codex`, `agy`, `opencode`, or `api`). Explicit `api` always selects the built-in API driver when `TACET_API_KEY` is configured, even if subscription CLIs are installed; without it the daemon prefers the `active` profile, configured subscription profiles, then authenticated CLIs on `PATH`, then falls back to `api`. A Settings selection persisted as the reserved `tacet-settings-selected` profile is overridden by this variable. |
| `TACET_DRIVERS_CONFIG` | `.tacet/drivers.json` | Optional JSON driver profiles; profiles may be subscription CLIs or an `api` profile with optional `env` overrides. An optional top-level `active` names the profile to select first. Subscription profiles are preferred in automatic selection; an explicit profile name or `TACET_DRIVER=api` selects `api`. `PUT /v1/settings/driver` writes the reserved `tacet-settings-selected` profile and points `active` at it, preserving other profiles. Optional top-level `default_models` maps a driver kind (`claude`, `codex`, `agy`, `opencode`, `api`) to its default model, persisted by `PUT /v1/settings/drivers/{kind}/default-model`; explicit agent models and `TACET_MODEL` take precedence over the provider default. |
| `TACET_API_BASE_URL` | `https://opencode.ai/zen/go/v1` | Provider base URL; the client posts to `<base>/chat/completions`. |
| `TACET_MODEL` | `deepseek-v4.1-flash` | Model name sent to the provider. |
| `TACET_DB_PATH` | `.tacet/tacet.sqlite` | SQLite database path for daemon sessions, archives, scheduler state, and daily usage (session, task, and per-agent counters). |
| `TACET_DAEMON_SOCKET` | `.tacet/daemon.sock` | Local Unix socket path. Created with mode `0600`; an existing stale socket is replaced on startup. |
| `TACET_DAEMON_HEALTH` | `.tacet/daemon-health.json` | Atomic health snapshot path. Written with mode `0600`. |
| `TACET_DAEMON_API_BIND` | `127.0.0.1:7878` | Loopback TCP address for the local HTTP/SSE API. Non-loopback or invalid addresses fail startup. |
| `TACET_DAEMON_API_PUBLIC_URL` | unset | Optional public exact origin allowed in `Host`/`Origin` (for example `https://tacet.example.com` for `Tailscale Serve` HTTPS). Must be `http://` or `https://` with a host and optional port, no path; invalid values fail startup. The listener remains loopback-only. When HTTPS, panel session cookies include `Secure`. |
| `TACET_DAEMON_API_TOKEN` | unset | Static local bearer token accepted on write routes (API/CLI clients) alongside a paired panel session cookie. When unset or empty, `tacet-daemon` reads or generates `TACET_DAEMON_API_TOKEN_PATH`. Never logged, never accepted in URLs or query strings. |
| `TACET_DAEMON_API_TOKEN_PATH` | `.tacet/api-token` | Owner-only (`0600`) token file used when `TACET_DAEMON_API_TOKEN` is unset. Missing files are generated with a random 32-byte token; files readable by group or others fail startup. |
| `TACET_DAEMON_API_PAIRING_TTL_SECS` | `600` | Lifetime in seconds for an in-memory single-use panel pairing code. Must be positive; values above `3600` are clamped to `3600`. Invalid or zero values fall back to `600`. |
| `TACET_DAEMON_API_PAIRING_MAX_OUTSTANDING` | `16` | Maximum number of unexpired in-memory pairing codes held at once; minting beyond the bound returns `429 too_many_pairing_codes`. Values above `64` are clamped to `64`; zero or invalid values fall back to `16`. |
| `TACET_DAEMON_API_MAX_ACTIVE_TURNS` | `4` | Maximum concurrent active turns across the daemon; excess turn requests are refused with `429 too_many_active_turns`. Zero or invalid values fail/revert per parsing rules. |
| `TACET_DAEMON_API_MAX_TASK_PROCESSES` | `2` | Maximum concurrent API-launched `tacet task` child processes; excess requests are refused with `429 too_many_task_runs`. |
| `TACET_DAEMON_TASK_TIMEOUT_SECS` | `900` | Wall-clock timeout for one API-launched task before its whole process group is killed and the run is marked failed (`timeout`). Zero or invalid values fall back to `900`. |
| `TACET_DAEMON_APPROVAL_TIMEOUT_SECS` | `120` | Interactive daemon tool-approval timeout in seconds for mutating tools (`write_file`, `edit_file`, `run_shell`, `git`, `github`). Values are clamped to `3600`; `0` disables interactive approvals for automation/tests; absent or invalid values fall back to `120`. On timeout, turn interrupt, daemon shutdown or dropped waiter, the tool call is denied by default. Decisions require a paired panel session cookie (bearer-only is rejected). Exposed read-only in `GET /v1/settings` as `timeouts.tool_approval_timeout_secs`. |
| `TACET_BROWSER_PROFILES_DIR` | `.tacet/browser-profiles` | Root directory for isolated per-agent browser profiles. Each session creates an owner-only (`0700`) subdirectory keyed by a hex-encoded agent name; teardown, emergency stop and shutdown remove it. |
| `TACET_BROWSER_NETWORK_POLICY` | `.tacet/browser-network.json` | Allow/deny network policy for isolated browser navigation and downloads (same JSON schema as the tool network policy). Non-HTTP(S) schemes, embedded credentials, restricted addresses and denied hosts are refused; an invalid policy fails closed. |
| `TACET_CLI_BIN` | unset | Optional path to the `tacet` binary used for API-launched task runs. Defaults to the sibling `tacet` next to `tacet-daemon`, then `tacet` on `PATH`. |
| `TACET_DAEMON_SHUTDOWN_GRACE_SECS` | `10` | Seconds to wait for in-flight turns to finish and persist on `SIGTERM` or `SIGINT`. Zero or invalid values fall back to `10`. |
| `TACET_SCHEDULES_PATH` | `.tacet/schedules.json` | Cron schedule file. A missing file means no scheduled jobs; malformed or invalid content fails startup. |
| `TACET_SESSION_MAX_TURNS_PER_DAY` | `100` | Maximum completed turns per session and UTC day. `0` disables the turn cap. Invalid values fall back to the default. |
| `TACET_SESSION_MAX_TOKENS_PER_DAY` | `1000000` | Maximum completed prompt plus completion tokens per session and UTC day. `0` disables the token cap. Invalid values fall back to the default. |
| `TACET_TASK_MAX_RUNS_PER_DAY` | `50` | Maximum `tacet task` launches per UTC day, shared by direct CLI runs and API-launched runs in SQLite (`daily_task_usage`). `0` disables the cap. |
| `TACET_TASK_MAX_TOKENS_PER_DAY` | `2000000` | Maximum `tacet task` prompt plus completion tokens per UTC day, shared by CLI and API-launched runs. `0` disables the cap. |
| `TACET_TASK_MAX_TOKENS_PER_TASK` | `250000` | Explicit maximum prompt plus completion tokens for one `tacet task` run, independent of the daily counter and propagated by the daemon to API-launched tasks. `0` disables the cap. Crossing it fails with `task_budget_exceeded` before further tool calls run; already consumed tokens remain counted for the day. |
| `TACET_TOOL_NETWORK_POLICY` | unset | Optional path to the JSON network policy for `http_fetch`. When set, the file must exist and parse or fetches fail closed; when unset, `.tacet/tool-network.json` is used if present, otherwise the default public-only policy applies. See "Tool network policy, MCP limits, and task build concurrency". |
| `TACET_SHARED_TARGET_DIR` | `.tacet/cargo-target` | Shared `CARGO_TARGET_DIR` passed to Cargo checks in `tacet task`. It takes precedence over an inherited `CARGO_TARGET_DIR`; `.tacet` artifacts are never committed. |
| `TACET_MAX_BUILD_JOBS` | `min(CPU, 2)` | Cap for `CARGO_BUILD_JOBS` on Cargo checks when the caller did not set `CARGO_BUILD_JOBS`. Only positive integers are accepted; invalid or zero values fall back to the computed default. |
| `TACET_TRIGGERS_GH_TIMEOUT_SECS` | `30` | Timeout in seconds for each `gh` subprocess in `tacet triggers poll` and comment fetch/post. Absent, zero or invalid values fall back to `30`. |
| `TACET_TRIGGERS_TASK_TIMEOUT_SECS` | `900` | Timeout in seconds for a `tacet task` launched by `tacet triggers run`. Absent, zero or invalid values fall back to `900`. |
| `TACET_TRIGGERS_COMMENT_TIMEOUT_SECS` | `120` | Timeout in seconds for `tacet ask` used to draft a PR comment reply in `tacet triggers run`. Absent, zero or invalid values fall back to `120`. |
| `TACET_CONTEXT_TOKEN_BUDGET` | `8192` | Total context budget in estimated tokens (local deterministic estimator: ~4 characters per token, partial tokens rounded up; no network call or tokenizer). Split into 10% system prompt, 45% compacted `SessionHistory`, 35% current-turn working context (current user input included) and 10% answer headroom. Within a turn a tool result is sent in full to the step that consumes it, then collapses to a compact reference (tool, call id, size, vault entry) on later steps; the full result is vaulted before collapsing and stays readable through `read_vault`. References are never sliced (whole oldest request/result pairs are omitted from the model projection when the working share is exceeded, while the archive keeps them), and a collapsed `read_vault` result keeps its source vault. Oversized results are head/tail capped and vaulted within the result's share of the working context. Zero or invalid values fall back to `8192`. |
| `TACET_MAX_STEPS` | `25` | Maximum LLM round trips per turn. Zero or invalid values fall back to the default. |
| `TACET_MAX_TOOL_CALLS` | unset | Optional cap on tool calls per turn, counting each call in a parallel batch. Unset means only `TACET_MAX_STEPS` bounds the turn; `0` allows no tool calls. Tool-result budget footers add the remaining tool calls line only when this variable is set (otherwise they show remaining steps, with explicit `last step` / `last call` wording at the end). |
| `TACET_MAX_TURN_SECS` | `300` | Per-turn wall-clock cap in seconds. `0` disables the cap; invalid values fall back to the default. When reached, in-flight model/tool work is cancelled cooperatively (including the shell process group), no further model or tool call is issued, and the turn fails with the typed `TACET_BUDGET_EXCEEDED: wall_clock limit reached` error. |
| `TACET_MAX_NETWORK_CALLS` | `10` | Maximum network tool calls per turn, counting `http_fetch` and MCP tools from servers configured with `network: "host"` (including each call of a parallel batch). `0` disables the cap; invalid values fall back to the default. Calls beyond the cap are never executed and the turn fails with `TACET_BUDGET_EXCEEDED: network_calls limit reached`. |
| `TACET_MAX_RETRIES` | `1` | Maximum automatic retry/attempt rounds (`0` means no automatic retry; invalid values fall back to the default). Bounds the engine's plain-text forced-synthesis retry and the default `tacet task` check-repair retry cap (clamped to `3`; an explicit `--max-retries` wins). Exhausting the cap stops the loop and returns a typed `budget_exceeded` / `TACET_BUDGET_EXCEEDED` failure instead of retrying further. |
| `TACET_HISTORY_MAX_CHARS` | `40000` | Permanent session history cap in characters. Older turns are compacted between turns above this threshold or above the 45% history share of `TACET_CONTEXT_TOKEN_BUDGET` (~14,744 characters at the default 8,192-token budget), whichever is smaller. |
| `TACET_HISTORY_KEEP_RECENT_TURNS` | `2` | Number of recent turns never compacted out of the history budget. Zero or invalid values fall back to the default. |

At startup, the CLI interactive banner, `ask`/`task` stderr and the daemon's `effective_config` JSON stderr log line print the effective `model`, `context_token_budget`, `history_max_chars`, `history_keep_recent_turns`, `max_steps`, `max_tool_calls` (`unset` when unset), `max_turn_secs`, `max_network_calls` (`disabled` when `0`/unset) and `max_retries`, each marked `(default)` or with the overriding env variable name (`TACET_MODEL`, `TACET_CONTEXT_TOKEN_BUDGET`, `TACET_HISTORY_MAX_CHARS`, `TACET_HISTORY_KEEP_RECENT_TURNS`, `TACET_MAX_STEPS`, `TACET_MAX_TOOL_CALLS`, `TACET_MAX_TURN_SECS`, `TACET_MAX_NETWORK_CALLS`, `TACET_MAX_RETRIES`). Recognized overrides actually loaded from `.env` that differ from defaults are also listed by variable name only; secret values are never printed, and `tacet task --json` keeps stdout as the JSON report.

The daemon does not currently expose environment variables for retention limits or backup counts; the fixed defaults (including the newest 5 pre-migration and pre-restore backups per database) are described in section 4.

#### Schedule file and daily limits

`TACET_SCHEDULES_PATH` is loaded once at startup. The file is either a top-level array or an object with a `schedules` array:

```json
{
  "schedules": [
    {
      "id": "weekday-summary",
      "schedule": "0 8 * * 1-5",
      "session_id": "summary",
      "prompt": "Summarize the project state.",
      "enabled": true
    }
  ]
}
```

Each job needs a unique `id`, a 5-field UTC cron `schedule` (`minute hour day-of-month month day-of-week`), a `session_id`, and a `prompt`; `enabled` defaults to `true`. Disabled jobs are skipped. Missing files mean zero jobs. Invalid JSON, invalid cron expressions, empty required fields, or duplicate ids log `daemon_failed` with code `invalid_schedule_config` and a `reason`, then exit `1`.

Due jobs run through the same turn pipeline as socket requests. Daily caps apply per session and UTC day to both socket and scheduled turns, are checked before a turn starts, count only completed turns, persist in SQLite across restarts, and reset at UTC midnight. A refused turn returns `session_limit_exceeded`; a refused scheduled run is recorded as failed. On restart an overdue enabled job catches up at most once, then advances to the next occurrence after the current time; missed periods are skipped, and an already completed period is not executed twice.

#### Tool network policy, MCP limits, and task build concurrency

**`http_fetch` network policy.** Native tool packs load the policy once when tools are built. If `TACET_TOOL_NETWORK_POLICY` is non-empty, that JSON file must exist and parse; otherwise `http_fetch` returns an error (fail closed). When the variable is unset, `.tacet/tool-network.json` is loaded if present, and a missing file means the default policy, which denies restricted address ranges. The policy accepts only `allow_hosts`, `allow_cidrs`, `deny_hosts` and `deny_cidrs` (unknown fields are rejected; each list is capped at 128 entries). Hosts are normalized lowercase hostnames or IP literals; CIDRs use `address/prefix`, with an omitted prefix meaning a single host. Deny entries always win. Loopback, private, link-local/metadata, multicast, unspecified, broadcast, carrier-grade NAT, benchmark, reserved and IPv6 unique-local/link-local ranges are denied unless the host or a resolved IP is explicitly listed in `allow_hosts`/`allow_cidrs`; every DNS-resolved address of a URL must be authorized. Each call accepts only `http://`/`https://` URLs, rejects embedded credentials and URLs longer than 2048 bytes, re-authorizes every redirect hop (at most 5), enforces a 10-second total timeout and caps the response body at 256 KiB (checked from `Content-Length` and while streaming). Error messages strip query, fragment and credentials from URLs.

Example `.tacet/tool-network.json` with synthetic entries:

```json
{
  "allow_hosts": ["localhost", "api.example.com"],
  "allow_cidrs": ["127.0.0.1/32"],
  "deny_hosts": ["blocked.example.com"],
  "deny_cidrs": ["192.0.2.0/24"]
}
```

**MCP server limits and network isolation.** `.tacet/mcp.json` is parsed strictly: unknown root or server fields are rejected, each server needs a non-empty `command` without NUL bytes, and each server accepts `args` (optional), `timeout_ms` (default `10000`, maximum `120000`; `0` falls back to the default), `network` (`none` by default, or `host`) and `max_response_bytes` (default `262144`, allowed range `1..=4194304`). An invalid config causes MCP tools to be skipped with a warning while native tools still load. With `network: "none"` the stdio server is wrapped in `bwrap --unshare-net` confined to the current workspace and fails closed when `bwrap` or network namespaces are unavailable; `network: "host"` explicitly opts out and spawns the server directly. A `tools/call` response whose extracted text exceeds `max_response_bytes` fails with an error.

Example `.tacet/mcp.json`:

```json
{
  "mcpServers": {
    "demo": {
      "command": "example-mcp",
      "args": [],
      "timeout_ms": 10000,
      "network": "none",
      "max_response_bytes": 262144
    }
  }
}
```

**Task branch lock and Cargo build cache.** `tacet task` acquires an exclusive OS file lock under `.tacet/locks/<sha256(branch)>.lock` before starting; a second live task on the same branch is refused during preflight, the lock is released on exit, error or panic, and stale lock metadata never blocks a free OS lock. Cargo checks receive `CARGO_TARGET_DIR` = `TACET_SHARED_TARGET_DIR` if set, else an explicit inherited `CARGO_TARGET_DIR`, else `.tacet/cargo-target`; they receive `CARGO_BUILD_JOBS` = an explicit caller value, else a positive `TACET_MAX_BUILD_JOBS`, else `min(available parallelism, 2)`. `.tacet/` paths are excluded from changed-file detection and refused for commit. In the daemon, active-turn and task-process limits (`TACET_DAEMON_API_MAX_ACTIVE_TURNS`, `TACET_DAEMON_API_MAX_TASK_PROCESSES`) bound concurrency; a task concurrency slot is released when the child process exits or is killed, before the terminal task status is persisted, so a caller that observes `success`, `failed` or `interrupted` via `GET /v1/tasks/{id}` or SSE can launch the next task without racing the slot release.

#### Local write API authentication and task runs

Read routes stay read-only and unauthenticated on loopback. Every write route (`POST /v1/sessions`, `POST /v1/sessions/{id}/turns`, `POST /v1/sessions/{id}/interrupt`, `POST /v1/tasks`, `POST /v1/team/stop`, `POST /v1/agents`, `PUT /v1/agents/{name}`, `DELETE /v1/agents/{name}`, `POST /v1/agents/{name}/stop`, `POST /v1/prs/{number}/validate`, `POST /v1/emergency-stop`, `POST /v1/emergency-stop/reset`, `POST /v1/auth/pairing-codes`, `POST /v1/auth/sessions/revoke`, `PUT /v1/permissions`, `POST /v1/memory`, `PUT /v1/memory/{id}`, `DELETE /v1/memory/{id}`, `POST /v1/memory/purge`, `POST /v1/routines`, `PUT /v1/routines/{id}`, `DELETE /v1/routines/{id}`, `POST /v1/routines/{id}/run`, `POST /v1/auth/logout`) requires either `Authorization: Bearer <token>` from `TACET_DAEMON_API_TOKEN` or the token file (the static token stays accepted for API/CLI clients) or a paired session cookie; `POST /v1/auth/pair` is the pairing exchange exception and accepts only a one-time code. If neither exists, startup creates `.tacet/api-token` with mode `0600` and a random 32-byte hex token; keep that file owner-only and never commit, log, paste, or put it in a URL. Existing token files with group/other permissions fail startup with `invalid_api_config`. Tokens are compared in constant time and never appear in structured logs or error messages. Requests with a token in the query string are rejected (`400 query_not_allowed`).

**Pairing codes and panel sessions.** `POST /v1/auth/pairing-codes` requires the static `Authorization: Bearer` token (not a session cookie), allowed `Host`/`Origin` checks (loopback or the configured `TACET_DAEMON_API_PUBLIC_URL`), and accepts an empty or JSON body; it mints a random 64-hex single-use code kept in memory only, returns `{"ok":true,"code":"...","expires_at":<unix>,"ttl_secs":N}` once, and never logs or exposes codes through any read route. Codes expire after `TACET_DAEMON_API_PAIRING_TTL_SECS` (default 600 seconds) and outstanding codes are bounded by `TACET_DAEMON_API_PAIRING_MAX_OUTSTANDING` (default 16; overflow returns `429 too_many_pairing_codes`). `POST /v1/auth/pair` accepts `{"code":"..."}` only (the static token is no longer accepted in this exchange); valid codes are consumed atomically once and issue the existing `tacet_session` cookie with `HttpOnly; SameSite=Strict; Path=/; Max-Age=43200` plus `Secure` when `TACET_DAEMON_API_PUBLIC_URL` is HTTPS. Expired, replayed, unknown, empty, or oversized codes return bounded `401 unauthorized` (`invalid or expired pairing code`) and count toward the lockout: five failed pair attempts from any client return `429 too_many_attempts` for 60 seconds, and a successful pair resets the counter. Cookie sessions live in memory, are bounded to 64 entries (oldest evicted), expire after 12 hours, and record bounded metadata only: `GET /v1/auth/sessions` (read-only, unauthenticated loopback) returns `sessions` entries with `id`, `created_at`, `last_seen_at`, `expires_at` (at most 50 listed, newest first), `current_session_id` when the request carries a valid cookie, and `max_sessions`/`max_listed`; raw tokens, cookies, and pairing codes are never returned or logged. `POST /v1/auth/sessions/revoke` requires bearer or session-cookie authentication and accepts `{"session_id":"<id>"}` to revoke one session or `{"all":true}` to revoke all sessions, returning `{"ok":true,"revoked":N,"remaining":M}` and clearing the current cookie when needed. `POST /v1/auth/logout` revokes the current session cookie.

Write requests also require an allowed `Host` (loopback or `TACET_DAEMON_API_PUBLIC_URL`) and, when present, an allowed `Origin` (`403 forbidden_origin` otherwise), `Content-Type: application/json` (`415`), and a single `Content-Length` (`411` if absent) within the 64 KiB body cap (`413`). Missing or wrong tokens return `401 unauthorized` before route/session lookup, so callers cannot probe session existence without the token. Limits: prompt/task input 32 KiB, session title 256 bytes, body 64 KiB, active turns default 4 (`429`), concurrent task processes default 2 (`429`). Daily per-session caps and `EngineConfig` step/tool budgets are unchanged, and turns still persist atomically or not at all.

**Interactive tool approvals.** Daemon turns gate mutating tools (`write_file`, `edit_file`, `run_shell`, `git`, `github`) behind a bounded in-memory approval queue (maximum 32 pending requests; redacted arguments bounded to 2048 bytes). `GET /v1/approvals` is a bounded read-only list (`approvals`, `max_pending`, `timeout_secs`). Decisions use `POST /v1/approvals/{id}/approve` or `POST /v1/approvals/{id}/deny` and **require a valid paired panel session cookie** (the static bearer token alone returns `401 unauthorized`), plus the usual `Host`/`Origin`/JSON/body/query guards; unknown ids return `404 approval_not_found`, already-resolved ids `409 approval_already_resolved`, expired ids `409 approval_expired`. Workspace and strict per-agent/per-role permission rules run first: deny rules and undefined agents block before approval, while matching allow rules still pass through the interactive approval gate for mutating tools. Requests and resolutions are published as SSE `tool_approval_requested` / `tool_approval_resolved` events and audited as `tool_approval_requested`, `tool_approval_approved`, `tool_approval_denied` and `tool_approval_expired` without argument payloads. `TACET_DAEMON_APPROVAL_TIMEOUT_SECS` controls expiry (default 120 s, max 3600, `0` disables approvals); timeout, interrupt, shutdown or dropped waiter deny by default. A late decision on an expired request returns `409 approval_expired`; a decision on an already approved/denied request returns `409 approval_already_resolved`.

**Guided routines.** Routines are persisted in schema v11 (`routines` and `routine_runs`) with a name, description, ordered steps (`title`, `instruction`, `requires_approval`), trigger metadata (`trigger_mode`: `manual`, `schedule` with a validated 5-field UTC cron expression, or `event` with a non-empty event name), optional `agent` attribution and created/updated timestamps. CRUD uses `GET /v1/routines?limit=`, `POST /v1/routines` (`201`), `GET /v1/routines/{id}`, `PUT /v1/routines/{id}`, `DELETE /v1/routines/{id}` and `GET /v1/routines/{id}/runs?limit=`; reads stay unauthenticated on loopback and writes require the usual bearer token or paired session cookie. `POST /v1/routines/{id}/run` starts a background execution (`202`) on a fresh `routine-run-*` session, runs each step sequentially through the daemon turn pipeline with its target agent and records a bounded per-routine run history (newest 100 retained). A step flagged `requires_approval` pauses the run in `awaiting_approval` and registers a pending `routine_step` request in the same bounded `/v1/approvals` queue used for tool approvals: it appears in `GET /v1/approvals`, requires a paired panel session cookie to approve or deny (bearer-only is rejected), defaults to deny on timeout, denial, cancellation, shutdown or disabled approvals, and never auto-approves. Tool calls inside routine steps still pass the normal permission and interactive approval gates; denial/expiry stops the run with status `denied` (`approval_denied` or `approval_expired`), leaves remaining steps pending and is audited (`routine_run_started`, `routine_run_finished`, plus the `tool_approval_*` rows). On startup, runs left `running` or `awaiting_approval` are marked failed with `error_code: "startup"` and logged as `orphaned_routine_runs_failed`. Step answers/errors in run payloads are redacted and bounded before persistence.

**Isolated browser workspaces.** Each agent has at most one browser session backed by an owner-only (`0700`) profile directory under `TACET_BROWSER_PROFILES_DIR` (default `.tacet/browser-profiles`), keyed by a hex-encoded agent name so profiles stay isolated and paths never appear in API responses, SSE events or audit rows. Read routes list snapshots (`GET /v1/browser/sessions`, `GET /v1/browser/sessions/{agent}`) and stream filtered live state/frames (`GET /v1/browser/sessions/{agent}/events`), while writes (`POST /v1/browser/sessions`, `.../actions`, `.../teardown`) accept the normal bearer token or paired session cookie; the human-only controls (`POST .../human-actions`, `.../takeover`, `.../handback`, `.../tabs/{tab}/permission`) require a valid paired panel session cookie and reject the static bearer token alone with `401 unauthorized`. Agent actions are bounded (navigate, click, type, tabs, downloads, screenshot/frame capture) and default-deny per tab until permission is explicitly granted; while human takeover is active, agent actions return `409 browser_human_takeover_active` and only human actions are accepted. Navigation and downloads are validated against the allow/deny policy in `TACET_BROWSER_NETWORK_POLICY` (default `.tacet/browser-network.json`; non-HTTP(S) schemes, embedded credentials, restricted/private addresses and denied hosts are blocked). Browser actions, permission changes, takeover/handback, start and teardown are audited without form input or full URLs; emergency stop and daemon shutdown tear down every session and remove its profile directory.

API task runs spawn `tacet task --json` without a shell (`--push`/`--pr` only from explicit request booleans) in a dedicated process group, inherit the repository git safety rules, and are bounded by `TACET_DAEMON_TASK_TIMEOUT_SECS` and a 512 KiB stdout cap. The whole process group is killed on timeout, daemon shutdown or task exit, so descendants cannot survive or keep output pipes open. Task metadata is stored in `task_runs` (schema v4); `GET /v1/tasks` and `GET /v1/tasks/{id}` expose the persisted status and report. On startup, any `task_runs` row still marked `running` from a previous process is marked failed with `error_step: "startup"` and log `orphaned_task_runs_failed`, so status survives restarts cleanly. API-launched tasks inherit the daemon's working directory and environment (including `TACET_DB_PATH`, `TACET_API_KEY`/provider settings, and `TACET_TASK_ID` set internally for correlation); ensure the daemon runs from the intended repository/worktree. The spawned `tacet task` also reads the `.tacet/config.json` dry-run setting from that working directory: `push`/`pr` requests are refused in preflight while dry-run is active (the default), until `tacet init --no-dry-run` is run in the daemon's working directory.

`POST /v1/tasks` and `POST /v1/sessions/{id}/turns` accept an optional `agent` field (trimmed, at most 128 printable bytes, no `/` or `\`). When `.tacet/agents/*.json` contains at least one valid profile, the name must match one of them or the request fails with `400 unknown_agent`; invalid names return `400 invalid_agent`. Attribution is stored in the task report (`agent`) and shown in the team view, and it scopes per-agent stop; unattributed work is stopped only by the global team stop or emergency stop.

#### Environment check and dry-run configuration (`tacet init`)

`tacet init` is an offline readiness check and local config bootstrap for CLI users, CI and agents. It never calls the LLM provider and never prints secrets or full environment values: it reports only whether `TACET_API_KEY` is present (including `.env` loading), plus the non-secret base URL and model, and runs `gh auth status` as a warning-only check when `gh` is available. It also reports whether the current directory is in a git repository and prints the resolved local store/task database, config, token, socket and health paths. Each check has status `OK`, `WARNING` or `FAILURE` with a one-line fix; missing/placeholder LLM keys and invalid local configs make the command exit non-zero.

In normal mode `tacet init` creates `.tacet/` and `.tacet/config.json` (`{"schema_version":1,"dry_run":true}` by default), ensures `.gitignore` covers `.tacet/` (including `.tacet/api-token`) and `.env`, and preserves existing `.gitignore` entries and existing config values on re-runs. It only writes inside `.tacet/` and `.gitignore`. A non-empty invalid config is never overwritten without `--force`; `--dry-run`/`--no-dry-run` persist the dry-run setting; `--json` emits a stable secret-free report (`schema_version`, `status`, `check_only`, `dry_run`, `writes`, `checks`, `paths`); `--check` performs the same checks without writing any file, which is suitable for CI and agents.

Dry-run is active by default (also when `.tacet/config.json` is missing, empty, or has `dry_run: true`). While active, `tacet task --push` and `tacet task --pr` fail during preflight with a clear message before any LLM call, session store write or commit. Opt out explicitly with `tacet init --no-dry-run` (persisted) or pass `--no-dry-run` to one `tacet task` invocation. Malformed `.tacet/config.json` fails closed. API-launched tasks inherit the daemon's working directory, so `POST /v1/tasks` with `push`/`pr` is also refused while the dry-run setting in that directory is active; opt out with `tacet init --no-dry-run` there before allowing remote mutations.

#### Local web control panel

The embedded web panel is served on the same loopback listener as the API, by default at `http://127.0.0.1:7878/` (also `/app/`); unified React/Vite UI assets are `/assets/index.css` and `/assets/app.js` (also reachable under `/app/assets/*`), plus installable PWA assets `/manifest.webmanifest`, `/icon.svg`, `/icon-192.png`, `/icon-512.png`, `/icon-maskable-512.png`, `/apple-touch-icon.png` and `/sw.js`. Adjust the host/port if `TACET_DAEMON_API_BIND` differs (the panel must still be opened through an allowed `Host`: `localhost`, `127.0.0.0/8`, `[::1]`, or the configured `TACET_DAEMON_API_PUBLIC_URL`). No separate static server, Node/npm runtime or external network access is needed: the built frontend assets are compiled into `tacet-daemon`. Responses carry a strict same-origin Content Security Policy, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `X-Frame-Options: DENY`, `Cache-Control` headers and correct MIME types; unknown assets return structured JSON `404`, traversal attempts return `400 invalid_path`, and non-`GET` methods on assets return `405`.

**Installable PWA and mobile entry.** The manifest declares `id`/`scope`/`start_url` `/`, `display: standalone`, dark theme colors, PNG icons (192/512, maskable 512, apple-touch 180) and shortcuts (including opening the tasks view directly via `/?action=new-task`). The service worker caches only the static app shell for offline launch (`tacet-shell-v4`) and never intercepts or caches `/v1/*`, SSE, or non-`GET` responses. On small screens the panel uses safe-area padding, responsive mobile navigation and touch-sized controls; opening the manifest shortcut `/?action=new-task` lands directly on the tasks view. Install from Safari/Brave (iOS) or Chrome (Android) over the private HTTPS Tailnet; the server still listens on loopback only.

The panel authenticates writes with a short-lived single-use pairing code exchanged for an `HttpOnly; SameSite=Strict` session cookie, never by storing the static API token in the browser. Mint a code locally with the static bearer token (`TACET_DAEMON_API_TOKEN` or the owner-only `.tacet/api-token` file), for example:

```bash
TOKEN=$(cat .tacet/api-token)
curl -sS -X POST "http://127.0.0.1:7878/v1/auth/pairing-codes" \
  -H "Host: 127.0.0.1:7878" \
  -H "Origin: http://127.0.0.1:7878" \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{}'
```

Copy the returned `code` into the panel's **Réglages** pairing form and choose **S'appairer**. The browser never sees or stores the static token; the exchange sets the `tacet_session` cookie (`credentials: same-origin`) and all panel writes rely on that cookie while `Host`/`Origin` CSRF checks remain enforced. The code expires quickly, works once, and codes are bounded in memory; never paste tokens, codes, or cookies into logs, URLs, or the HTML, and they are never logged or embedded by the daemon. Read views work without a session, and **Réglages** lets you log out the current session; listing active paired sessions and revoking one or all sessions remain available via the daemon `/v1/auth/sessions` and `/v1/auth/sessions/revoke` endpoints.

The unified React PWA provides 4 everyday views plus an opt-in **Mode Développeur**:

- **Chat**: create/resume sessions, send prompts, follow live SSE turn/tool/status events, stop active turns via `POST /v1/sessions/{id}/interrupt`, and handle pending **Approbations d'outils** (bounded arguments, expiry countdown, **Approuver**/**Refuser** behind a paired session cookie).
- **Tâches & Routines**: launch `tacet task` with explicit push/PR booleans, follow steps/checks/PR links, build and edit guided routines (ordered steps, trigger configuration, approval checkpoints, target teammate), launch them and inspect run history/status, submit explicit human PR validation (`POST /v1/prs/{number}/validate`), and inspect read-only UTC cron jobs and daily limits (`GET /v1/planning`).
- **Mémoire & Outils**: manage long-term memory entries (fact/lesson/rule) via `/v1/memory`, and inspect detected subscription CLIs and reported quota status (`/v1/drivers`).
- **Réglages**: pair or log out of the browser session, inspect daemon health and read-only effective settings (`GET /v1/settings`, no secrets or paths), and toggle **Mode Développeur**.
- **Chat**: manage everyday generalist teammates (presets, description, dedicated memory scope, scoped permissions), mention them with `@name` in sessions, see which teammate answered and recent structured handoffs; connect your session (pairing code or token), send streaming prompts, approve or deny pending tool actions, interrupt a turn, and use quick prompts.
- **Mode Développeur**: inspect `.tacet/agents/*.json` team profiles and per-agent daily consumption (`GET /v1/team`) with per-agent/global stop (`POST /v1/agents/{name}/stop`, `POST /v1/team/stop`), edit `.tacet/permissions.json` (`PUT /v1/permissions`), browse redacted SQLite audit events and verify the SHA-256 hash chain (`GET /v1/audit/integrity`), and trigger/reset the persistent emergency stop (`POST /v1/emergency-stop`, `POST /v1/emergency-stop/reset`).

Additional daemon endpoints — including active-session listing/revocation (`/v1/auth/sessions`, `/v1/auth/sessions/revoke`), deterministic audit JSON export (`GET /v1/audit/export`), bounded archive search (`GET /v1/archive/search`), and deterministic session summaries (`GET /v1/sessions/{id}/summary`) — remain available via the daemon `/v1/*` API and CLI (`tacet archive search|summary`).

All daemon, LLM, tool and task content is rendered as text nodes, never as raw HTML. Automated tests verify the embedded unified React/PWA assets, strict CSP and security headers, path traversal refusal, pairing/cookie auth, SSE streaming, and `/v1/*` API invariants.

#### Team, planning, settings and stop routes

These read routes are loopback-only, unauthenticated, return `Cache-Control: no-store`, validate `Host`, and are bounded in serialized size. Stop routes are authenticated writes using the same bearer-token/session-cookie, `Host`/`Origin`, JSON and body guards as other writes; `GET`/`PUT`/`DELETE` on POST-only routes return `405` with `Allow: POST`, and non-`GET` methods on read-only routes return `405` with `Allow: GET`.

**Agent roles and strict per-agent permissions (`.tacet/permissions.json`).** Agents are optional profiles in `.tacet/agents/*.json` with a `role` (`dev`, `reviewer`, `ops`, or everyday generalist roles `generalist`, `research`, `inbox`, `monitor`, `synthesis`), a `driver`, an optional `model`, optional `allowed_tools`, an optional `quota_budget`, an optional `description`, an optional `memory_scope` (defaults to the profile name) and optional embedded `permissions` (`allow`/`deny` rules); triggers route matching profiles with `--agent <profile> --driver <driver> --model <model>`.

**Generalist teammate profiles (`GET|POST /v1/agents`, `GET|PUT|DELETE /v1/agents/{name}`, `GET /v1/agents/presets`).** Writes require authentication, stay bounded (8 KiB file, at most 32 profiles, validated role/driver/scopes/permissions), use atomic file replacement in `TACET_AGENTS_DIR` (`.tacet/agents`) and audit `agent_create`/`agent_update`/`agent_delete`. Duplicate names return `409 agent_exists`, unknown profiles `404 agent_not_found`, invalid documents `400 invalid_agent_profile`. `GET /v1/agents/presets` lists built-in generalist presets (research, inbox triage, monitor, synthesis, operations) with labels, descriptions, memory scopes and recommended tools. `GET /v1/team` also exposes each profile's `description`, effective `memory_scope` and embedded `permissions` without paths or extra fields.

**Group threads, `@mention` routing and handoffs (`POST /v1/sessions/{id}/turns`, `GET /v1/sessions/{id}/handoffs`).** `POST /v1/sessions` accepts an optional `members` list (existing configured profiles). In any turn prompt, `@name` tokens are resolved against configured profiles (email-like tokens are ignored; unknown mentions fail with `400 unknown_agent`, invalid names `400 invalid_agent`). The first mention becomes the effective responder (`agent` in the response, stored on the assistant message so the UI shows who answered); all valid mentions persist structured `AgentHandoff` artifacts (`from_agent`, `to_agent`, artifact references, bounded redacted prompt summary and report) retrievable newest-first via `GET /v1/sessions/{id}/handoffs?limit=` (bounded retention: newest 64 per session). Routing updates per-agent quota usage, applies that profile's strict permissions (external `.tacet/permissions.json` agent entry wins over profile-embedded `permissions`), and audits `mention_route` / `handoff_recorded`.

**Scoped long-term memory (`GET|POST /v1/memory`, `PUT|DELETE /v1/memory/{id}`, `POST /v1/memory/purge`).** Entries carry a `scope` (default `general`); `GET /v1/memory?scope=<scope>` and purge accept a scope filter so generalist teammates keep dedicated memory isolated. Scopes are bounded identifiers without separators or control characters (`400 invalid_query` / `invalid_request` otherwise). A `reviewer` profile must use a driver and model distinct from the author (the cross-model review runner refuses same driver or same model before invoking any CLI). Per-agent permissions live in the same `.tacet/permissions.json` document alongside the daemon-wide `allow`/`deny` lists:

```json
{
  "allow": [{"tool": "read_file"}],
  "deny": [{"tool": "git_push"}],
  "agents": {
    "dev-agent": {
      "allow": [{"tool": "read_file"}, {"tool": "edit_file"}, {"tool": "write_file", "prefix": "src/"}],
      "deny": [{"tool": "write_file", "prefix": "src/secrets"}]
    }
  },
  "roles": {
    "reviewer": {"allow": [{"tool": "read_file"}, {"tool": "search_text"}]},
    "ops": {"allow": [{"tool": "read_file"}, {"tool": "run_shell", "prefix": "systemctl status"}]}
  }
}
```

Resolution order is the agent's `agents[<name>]` entry, then `roles[<role>]`, and otherwise **fail closed**: every tool call is denied with an explicit `no permissions configured` reason, never silently delegated to the daemon-wide allow-all or interactive gate. An entry is an explicit allowlist (deny always wins; unmatched tools are denied); it is independent from the daemon-wide `allow`/`deny` lists so an agent cannot inherit daemon-wide permissions. Agent rules are enforced in daemon turns attributed with `agent`, in API-launched `tacet task --agent <profile>`, in `tacet ask --agent <profile>`, and in the interactive CLI (`--agent <profile>`, including `--confirm-writes`, where an allowed mutating tool still prompts and a denied/undefined one is refused before any prompt). `PUT /v1/permissions` and the panel preserve `agents` and `roles` when editing the file; malformed keys or empty tool names are rejected (`400 invalid_permissions`). Agents without an entry cannot run tools until an explicit allowlist is added.

**Team activity (`GET /v1/team`, max 256 KiB).** Loads optional agent profiles from `.tacet/agents/*.json` (files up to 8 KiB, at most 32 profiles, each with `name`, `role` `dev`|`reviewer`|`ops`, `driver` `claude`|`codex`|`agy`|`opencode`|`api`, optional `model`, `allowed_tools` up to 32 entries and optional `quota_budget`). Missing directories, invalid, duplicate or oversized files are skipped; `usage.skipped_profiles` counts them, and no file paths or extra profile fields are exposed. The response contains `schema_version`, `generated_at`, `agents` (name, role, driver, model, allowed_tools, quota_budget, `status` `idle`|`working`, attributed `active_turns`/`active_tasks`, and `usage`: `day`, `turns`, `tasks`, `tokens`, `quota_budget`, `used_budget`, `remaining_budget`), global `active_turns` (`session_id`, `agent`, `status`, `started_at`) and `active_tasks` (`task_id`, `session_id`, `agent`, `status`, `created_at`, `updated_at`) each capped at 100 items, `usage` (`day`, `agents`, `active_turns`, `active_tasks`, `skipped_profiles`, `task_budget`), `task_budget` (`day`, `runs_used`, `runs_limit`, `tokens_used`, `tokens_limit`) and `emergency_stop` (`active`, `stopped_at`). Per-agent `usage` counters reset naturally on UTC day rollover and are persisted in the bounded `daily_agent_usage` table (migration v8; newest 31 days and at most 1024 rows retained, no secrets or paths). `used_budget` is `turns + tasks`; when `quota_budget` is set, `remaining_budget` is `quota_budget.saturating_sub(used_budget)`, otherwise `null`. Agents with no usage report zeros, and unattributed work is not charged to any agent.

**Global and per-agent stop (`POST /v1/team/stop`, `POST /v1/agents/{name}/stop`).** Both require authentication and accept an optional JSON body `{"source":"ui"|"api"|"cli"}` (default `api`; any other value returns `400 invalid_request`). `POST /v1/team/stop` cancels every active turn and every active task process group (attributed or not), waits up to 3 seconds for them to settle, marks tasks `interrupted` with `error_step: "team_stop"`, emits SSE `turn_interrupted`/`task_status_changed` events, and audits action `team_stop` with the actor and interrupted counts. It returns `{"ok":true,"interrupted_turns":N,"interrupted_tasks":M}` and does **not** activate the persistent emergency stop: new turns and tasks remain allowed. `POST /v1/agents/{name}/stop` validates the trimmed agent name (at most 128 printable bytes, no `/` or `\`; invalid names return `400 invalid_agent`), requires a configured profile (`404 agent_not_found`), and cancels only active turns and tasks attributed to that agent; other agents and unattributed work keep running. It returns `{"ok":true,"agent":"...","interrupted_turns":N,"interrupted_tasks":M}`, marks interrupted tasks with `error_step: "agent_stop"`, and audits `agent_stop`. Stopping an idle agent succeeds with zero counts.

**Planning (`GET /v1/planning`, max 256 KiB).** Read-only view of the configured schedule file and current UTC day: `day`, `schedules` (`jobs` up to 100 entries with `id`, `schedule`, `session_id`, `enabled`, `next_run_at`, `last_run_at`, `last_outcome`, `last_tokens`, plus `total`, `enabled`, `truncated`), `session_limits` (`max_turns_per_day`, `max_tokens_per_day`), `session_usage` (sessions with non-zero turns/tokens today: `session_id`, `turns_used`, `tokens_used`), `task_limits` and `task_budget`. Job prompts are never included. A missing schedule file returns an empty job list; malformed or unreadable schedules return `500 invalid_schedule_config` without exposing paths or prompts.

**Settings (`GET /v1/settings`, max 32 KiB).** Read-only secret-free snapshot of effective daemon configuration: active `driver` name/model plus a stable `reason` code (`detected_cli`, `env_override`, `profile`, `saved_selection`, `settings_selection`, `api_key_fallback`, or `unknown`; unsafe labels such as leading `/` paths, `~`, backslashes, `://` URLs or control characters are returned as `null`), engine context/vault/archive settings including the anti-loop `max_turn_secs`, `max_network_calls` and `max_retries` caps, daily session/task limits, API bind address, whether a public URL is configured, active-turn/task-process/event-queue limits, notification enable/configuration booleans and timeout, shutdown/API-task/SSE/notification timeouts and retention limits. `PUT /v1/settings/driver` accepts `driver` (`claude`, `codex`, `agy`, `opencode`, `api`) and optional `model`, persists the choice as the reserved `tacet-settings-selected` profile with `active` set in the drivers config, switches the running provider for subsequent turns, and returns the updated driver with `reason: "settings_selection"` (`restart_required: false`). Tokens, secret values, environment variable names and filesystem paths are never returned.

#### Audit log, task budget and emergency stop

**Audit log.** Migration v5 adds the append-only `audit_events` table (`timestamp`, `actor`, `action`, `session_id`, `task_id`, `outcome`, bounded `summary`) indexed newest-first; migration v7 adds `prev_hash` and `entry_hash` columns and backfills existing rows into a SHA-256 hash chain rooted at 64 zeroes. Tacet records at least session creation, turn submit/finish/fail, task launch/finish/fail/interrupt, team/agent stop, memory create/update/delete/purge, git commit/push/PR, emergency stop/reset and config/dry-run changes. Summaries are redacted (secret-like values and attached Authorization tokens become `[redacted]`) and truncated to 200 characters before persistence; API keys, tokens, prompts and raw tool output are never stored. Retention is FIFO with defaults of 1,000 events and 512 KiB, enforced on every append. Read it with the loopback `GET /v1/audit?limit=&before=` route (default 50, max 200, `before` is an exclusive event id, 1 MiB page cap) or from the web panel's **Journal d'audit** section. Rows survive restarts.

**Audit integrity and export.** `GET /v1/audit/integrity` (read-only, no token, max 16 KiB) verifies the retained hash chain in ascending id order and returns `{"valid":bool,"checked":N,"first_bad_id":id|null,"reason":string|null}`; reasons are `entry_hash_mismatch` (content tampered), `prev_hash_mismatch` (link cut, inserted or reordered) or `invalid_prev_hash` (malformed boundary hash). Retention eviction keeps the chain verifiable by treating the oldest retained row as the boundary; only its `prev_hash` hex shape is checked. `GET /v1/audit/export` (read-only, no token) returns a deterministic `application/json` attachment named `tacet-audit-export.json` with `Cache-Control: no-store`: default 100 events, hard limit 500, serialized cap 256 KiB. Accepted query parameters are `limit`, `before_id` (positive exclusive event id), `timestamp_from` and `timestamp_to` (integer Unix seconds, inclusive, `from <= to`); unknown or malformed parameters return `400 invalid_query`. The payload has `schema_version`, `store_schema_version`, `filters`, `events` newest-first (including `prev_hash` and `entry_hash`), `integrity` and `truncated`; if the serialized payload would exceed 256 KiB, oldest events in the page are dropped and `truncated` is set. Identical database state produces identical JSON. Store errors return a sanitized `500 internal_error` without paths or SQL details. Tampered chains are still exportable but report `integrity.valid: false` with `first_bad_id`/`reason`.

**Archive search and session summary routes.** Both are read-only, loopback-only, unauthenticated, return `Cache-Control: no-store`, validate `Host`, reject non-`GET` methods with `405` and `Allow: GET`, and map store failures to sanitized `500 internal_error` without paths or SQL. `GET /v1/archive/search` (max serialized response 256 KiB) accepts optional `query` (trimmed, literal case-insensitive substring, empty lists the newest turns, max 512 UTF-8 bytes, no control characters), `session_id` (1..=128 printable bytes), inclusive `from`/`to` Unix timestamps (`from <= to`), `limit` (default 20, max 100, clamped) and `snippet_chars` (default 200, max 512, clamped). Any unknown or malformed parameter returns `400 invalid_query` without echoing the raw value; query strings over 1 KiB return `400 request_too_large`. Response: `schema_version`, `text`, `session_id`, `created_at_from`, `created_at_to`, `limit`, `snippet_chars`, `count` and `matches` (`session_id`, `turn_index`, `created_at`, bounded `snippet` only; raw archived payloads are never returned). If serialization exceeds the byte cap it returns `413 response_too_large`. `GET /v1/sessions/{id}/summary` (max 32 KiB) validates the session id (`400 invalid_session_id` when invalid, `404 session_not_found` when unknown), accepts only optional `max_chars` (default 1000, max 4000, clamped, zero yields empty text with full counts) and returns `schema_version`, `session_id`, `max_chars`, role/message counts, `included_messages`, `omitted_messages`, `truncated` and the bounded `text` seed built from permanent messages only (archived turns are never read).

**Task daily budget.** `tacet task` (direct CLI and API-launched) reserves a run and records consumed tokens in the shared SQLite `daily_task_usage` table keyed by UTC day, so CLI and daemon restarts never reset or split the counter. Caps are checked before launch and before each model call, and each model response's tokens are persisted before its tool calls run so killed or timed-out tasks still count them; a hit returns `task_budget_exceeded` (`429` on the API, `error_code: "task_budget_exceeded"` in task reports) without committing changes. A dedicated per-task token counter enforces `TACET_TASK_MAX_TOKENS_PER_TASK` (default `250000`, `0` disables) independently of the daily cap and fails the same way before further tool calls run; the daemon propagates the cap to API-launched tasks. Current usage and limits appear in `GET /v1/health` under `task_budget` (`tokens_per_task_limit` included) and in the panel.

**Emergency stop.** `POST /v1/emergency-stop` and `POST /v1/emergency-stop/reset` are authenticated loopback writes using the same bearer-token, `Host`/`Origin`, JSON and body-size guards as other write routes (`401 unauthorized` without the token). Stop cancels every active turn, kills every active task process group including descendants, persists the stopped state in SQLite (`settings`), marks running tasks `interrupted` with `error_step: "emergency_stop"`, emits an SSE `emergency_stop_changed` event (envelope `session_id: "system"`) and audits the action; the state survives daemon and CLI restarts. While stopped, new turns and tasks return `409 emergency_stop_active` (direct CLI tasks fail preflight with `error_code: "emergency_stop_active"`). Only the explicit authenticated reset route clears the state, audits `emergency_stop_reset`, emits SSE and re-enables work. The panel's **Arrêt d'urgence (confirmation requise)** button asks for confirmation before calling stop.

#### Archive search and session summary (`tacet archive`)

`tacet archive search [QUERY] [--session <id>] [--from <ts>] [--to <ts>] [--limit <N>] [--snippet-chars <N>] [--json]` searches archived turns newest-first using the bounded `tacet-store` primitive (literal case-insensitive substring, SQL wildcards matched literally). `--limit` defaults to 20 and clamps to 100; `--snippet-chars` defaults to 200 and clamps to 512; `--from`/`--to` are inclusive Unix timestamps and must satisfy `from <= to`. `tacet archive summary <session_id> [--max-chars <N>] [--json]` prints the deterministic summary of one session's permanent messages, clamping `--max-chars` to 4000 (default 1000); archived tool payloads are never included. Both commands read the session SQLite database from `TACET_DB_PATH` (default `.tacet/tacet.sqlite`), never create a missing database, do not need an API key, and print stable JSON with `schema_version: 1` when `--json` is passed. Unknown subcommands/options or invalid values print usage on stderr and exit non-zero.

#### Multi-source triggers (`tacet triggers`)

`tacet triggers` is a CLI command (not a daemon background loop) configured from the current repository working directory. It reads rules and optional source definitions from `.tacet/triggers.json` when present (a missing file means built-in GitHub defaults) and persists queue, deduplication, retry/dispatch counters, source observations and audit atomically in `.tacet/triggers-state.json`. Triggers are strictly **polling or local-event based**: there is no webhook listener and no public port is exposed. Rules are a JSON array (or an object `{"rules":[...],"sources":{...}}`) of objects with `kind` (`issue_ready`, `pr_comment`, `ci_failed`, `email_received`, `calendar_upcoming`, `local_file_changed`, `web_page_changed`), optional `source` (must match the kind's source when present), `agent` (1..128 trimmed printable chars without path separators or `.`/`..`), `role` (`dev`, `reviewer`, `ops`), `allowed_action` (`read_only`, `run_task`, `comment`, `open_pr`), `max_retries`, `max_dispatches` (>= 1) and optional `session_id` (same bounded identifier rules); each `kind` may appear once and unknown fields are rejected. Built-in GitHub defaults are `issue_ready` → `dev-agent`/`dev`/`open_pr`/`max_retries` 0, `pr_comment` → `reviewer-agent`/`reviewer`/`comment`/`max_retries` 0 and `ci_failed` → `dev-agent`/`dev`/`open_pr`/`max_retries` 2, with `max_dispatches` 4. When `agent` matches a profile in `.tacet/agents/*.json`, the wakeup is launched with that profile's `driver` and optional `model` (its `role` and `allowed_tools` are carried in the audit/report); otherwise it keeps the legacy default launch path and records `route=legacy_default (legacy default routing)` in the audit detail. A rule's `session_id` deterministically reuses or creates that persisted session for both `tacet task` and `tacet ask`. The action limit, retries and dispatch budgets are enforced before execution. Invalid rules, invalid source definitions, invalid queued identifiers or malformed queued entries make `run` exit non-zero without modifying the state file.

The optional `sources` object in `.tacet/triggers.json` generalises trigger origins while keeping existing GitHub rules fully compatible:

```json
{
  "rules": [
    {"kind":"email_received","agent":"inbox-assistant","role":"ops","allowed_action":"run_task","max_retries":0,"max_dispatches":2},
    {"kind":"calendar_upcoming","agent":"calendar-assistant","role":"ops","allowed_action":"run_task","max_retries":0,"max_dispatches":2},
    {"kind":"local_file_changed","agent":"files-assistant","role":"ops","allowed_action":"read_only","max_retries":0,"max_dispatches":4},
    {"kind":"web_page_changed","agent":"watch-assistant","role":"ops","allowed_action":"run_task","max_retries":0,"max_dispatches":2}
  ],
  "sources": {
    "github": {"repo": "owner/repo"},
    "email": {"path": ".tacet/triggers/email.json", "max_items": 100},
    "calendar": {"path": ".tacet/triggers/calendar.json", "horizon_secs": 3600, "lookback_secs": 0, "max_items": 100},
    "local_files": {"paths": ["notes", "documents"], "extensions": ["md", "txt"], "max_files": 200},
    "web_watch": {"urls": ["https://example.com/feed"], "snapshot": ".tacet/triggers/web.json", "timeout_secs": 10, "max_bytes": 262144}
  }
}
```

Source definitions stay workspace-relative: snapshot paths reject `..`, absolute paths, `.git`, `.env` and protected `.tacet` files (only `.tacet/triggers/...` is accepted for fixtures); `local_files` rejects `.tacet`, `.git`, `.env*` and symlinks (`.` is allowed to watch the workspace root). Synthetic fixture formats (all read with a 1 MiB cap):
- **email** snapshot: `{"messages":[{"id":"msg-1", ...}]}` (or a top-level array). Each stable message `id` becomes an `email_received` event keyed by `email_received:<id>`; message bodies/subjects are never stored in state or audit. `max_items` bounds one snapshot.
- **calendar** snapshot: `{"events":[{"id":"evt-1","starts_at":1700000000}]}` (Unix seconds; aliases `start`/`start_at` accepted). Events starting within `[now - lookback_secs, now + horizon_secs]` become `calendar_upcoming` events keyed by `calendar_upcoming:<id>:<starts_at>` so a reschedule is a new event.
- **local_files**: recursively fingerprints configured paths (relative paths only; content hash up to 1 MiB, else size+mtime). Added/changed/removed files produce `local_file_changed` events keyed by relative path and fingerprint; first poll establishes the files as observable changes, and unchanged polls emit nothing. Observed fingerprints persist in state under `local_files:`.
- **web_watch**: loads local snapshot pages `{"pages":[{"url":"https://example.com/feed","content":"..."}]}` (from `snapshot` or `--snapshot`) or polls each configured URL over HTTP(S) with `TACET_TOOL_NETWORK_POLICY`/`.tacet/tool-network.json` checks, timeout and `max_bytes`. Redirects are disabled at the HTTP client and followed manually up to 3 hops, with URL/credential validation and the network policy re-applied to every hop (a redirect to a restricted address is rejected before any request is sent). The first poll records a baseline hash per URL; later content changes emit `web_page_changed` keyed by URL and hash. No webhook server or inbound port is ever opened.

`tacet triggers status [--json]` prints the queue, counters, configured sources (`github`, `email`, `calendar`, `local_files`, `web_watch` with rule/observed counts and safe detail) and bounded audit tail. The daemon exposes the same read-only summary through `GET /v1/triggers` (loopback only, bounded response, no secrets or raw payloads), reading `TACET_TRIGGERS_RULES_PATH` (default `.tacet/triggers.json`) and `TACET_TRIGGERS_STATE_PATH` (default `.tacet/triggers-state.json`). `tacet triggers poll [--repo owner/repo] [--source github|email|calendar|local_files|web_watch] [--json] [--snapshot <path>]` polls one source (default `github`) into the persisted queue. GitHub polls via `gh` (open issues labelled `ready`, comments on open PRs, failing CI checks; `--repo`, else `sources.github.repo`, else `TACET_GITHUB_REPO`, else `gh repo view`) or ingests an offline synthetic snapshot of at most 1 MiB; non-GitHub sources use their `sources` definition and accept `--snapshot` to override the local fixture (email/calendar/web_watch can be polled with `--snapshot` even without a `sources` block). Poll only updates the queue: dedup keys are recorded, the bounded queue holds 16 entries, retry/dispatch counters are updated, and outcomes are appended to the redacted audit tail (capped at 128 entries). Each poll outcome is also appended to the SQLite audit trail (`actor: "cli"`, action `trigger_poll`) when the store is available.

`tacet triggers run [--max <N>] [--json] [--dry-run]` drains queued triggers FIFO, one at a time; `--max` defaults to 5 and accepts 1..100. `--dry-run` reports planned items (`outcome: "planned"`) without executing anything or saving state. Before execution, the rule/action policy is checked (no rule or denied action → `policy_denied`, nothing launched, loop continues) and budgets are checked (`max_dispatches`/`max_retries` → `budget_exhausted`, loop stops and remaining queued triggers stay). Subprocesses run in dedicated process groups with a 512 KiB output cap per stream; timeouts kill the whole process group and stop the loop. Actions are:

- `issue_ready`: `tacet task #<issue> --pr --json`, with `--driver <profile-driver>`, `--model <profile-model>` and `--session-id <rule-session>` flags when a profile matches or `session_id` is set;
- `ci_failed`: `tacet task --pr --json` with a bounded CI-fix prompt for that PR, using the same optional profile/session routing flags;
- `pr_comment` with `comment`: fetches the comment body via `gh api` (redacted and truncated to 4000 chars, wrapped in `TACET_UNTRUSTED_GITHUB_COMMENT` markers), asks `tacet ask` for a reply (with the same optional profile/session routing flags), redacts/truncates it to 4000 chars and posts it with `gh pr comment`. With `read_only`, neither `gh` nor the agent is invoked; the run records `succeeded` with a `read_only` detail.
- `email_received`, `calendar_upcoming`, `local_file_changed`, `web_page_changed` with `run_task`: launches `tacet task --json` locally (never `--pr`, never a remote mutation) with the same optional profile/session routing flags and a bounded prompt containing only the source, kind and event resource inside `TACET_UNTRUSTED_TRIGGER_EVENT` markers; with `read_only`, the event is recorded without invoking the agent.

Timeouts use `TACET_TRIGGERS_GH_TIMEOUT_SECS` (default 30), `TACET_TRIGGERS_TASK_TIMEOUT_SECS` (default 900) for trigger tasks and `TACET_TRIGGERS_COMMENT_TIMEOUT_SECS` (default 120) for comment replies; absent, zero or invalid values use the defaults. Each executed trigger records `started` then `succeeded` or `failed`; `policy_denied`, `budget_exhausted` and `quota_paused` are recorded before or instead of execution. `quota_paused` occurs when `tacet task` reports `quota_exhausted`; the paused trigger is removed and remaining queued triggers stay for a later run. State is saved after each outcome, and the JSON report includes `queue_before`/`queue_len`, `attempted`, `planned`, `started`, `succeeded`, `failed`, `policy_denied`, `quota_paused`, `budget_exhausted`, per-trigger results (`source`, `resource`, `session_id`, `routing` `profile`|`legacy_default`, optional `profile`/`driver`/`model`/`profile_role`, `allowed_tools`, `detail`, optional `pr_url`/`error_code`) and a bounded audit tail. Run outcomes are also appended to the SQLite audit trail (action `trigger_run`) when the store is available. Details are redacted (never include `TACET_API_KEY`, `GH_TOKEN`, `GITHUB_TOKEN`, comment bodies or replies) and truncated to 500 chars; ordinary task failures continue to the next queued trigger within `--max`, while timeout/spawn/output-limit/quota/budget stop the loop. `tacet task --pr` still obeys repository dry-run and git guardrails (`tacet init --no-dry-run` is required before remote mutations); triggers never merge, force-push or push to `main`.

#### Optional gateway variables

Both gateways connect to the running daemon through `TACET_DAEMON_SOCKET` and log structured JSON to stderr. `tacet-telegram` and `tacet-discord` are separate processes from `tacet-daemon`; run the daemon first.

**Read-only gateways.** Incoming bot messages can never create a session, turn, task or pull request. For each allowlisted plain-text message the gateway performs only a read-only daemon health probe (`{"op":"health"}`) and replies with a short, bounded read-only notice; disallowed users, commands and non-text updates are still ignored, state deduplication, bounded sizing, retries, shutdown and notification delivery remain unchanged. The gateways require no `TACET_DAEMON_API_TOKEN` or other write-capable credential: every write goes through the web panel behind its paired session or API bearer token.

| Telegram variable | Default | Purpose |
| --- | --- | --- |
| `TACET_TELEGRAM_BOT_TOKEN` | required | BotFather bot token; empty, placeholder, or malformed values fail startup. |
| `TACET_TELEGRAM_ALLOWED_USER_IDS` | required | Comma-separated numeric Telegram sender ids allowed to receive the read-only notice. Fails closed when empty or invalid. |
| `TACET_TELEGRAM_API_BASE_URL` | `https://api.telegram.org` | Telegram Bot API base URL. |
| `TACET_TELEGRAM_STATE_PATH` | `.tacet/telegram-state.json` | Atomic state file containing only the last handled Telegram update id. |
| `TACET_TELEGRAM_POLL_TIMEOUT_SECS` | `30` | Long-poll timeout in seconds. |
| `TACET_TELEGRAM_RETRY_BACKOFF_MS` | `500` | Initial retry backoff in milliseconds, 1 to 30000, exponential and capped at 30 seconds. |
| `TACET_TELEGRAM_SHUTDOWN_GRACE_SECS` | `10` | Grace period in seconds for the current update/health probe on shutdown. |

| Discord variable | Default | Purpose |
| --- | --- | --- |
| `TACET_DISCORD_BOT_TOKEN` | required | Discord bot token; empty, placeholder, or malformed values fail startup. |
| `TACET_DISCORD_ALLOWED_USER_IDS` | required | Comma-separated numeric Discord user ids allowed to receive the read-only notice. Fails closed when empty or invalid. |
| `TACET_DISCORD_API_BASE_URL` | `https://discord.com/api/v10` | Discord REST API base URL. |
| `TACET_DISCORD_GATEWAY_URL` | unset | Optional explicit `ws://` or `wss://` Gateway URL; discovered through `GET /gateway/bot` when unset. |
| `TACET_DISCORD_STATE_PATH` | `.tacet/discord-state.json` | Atomic state file containing handled Discord message ids per channel. |
| `TACET_DISCORD_RETRY_BACKOFF_MS` | `500` | Initial retry backoff in milliseconds, 1 to 30000, exponential and capped at 30 seconds. |
| `TACET_DISCORD_SHUTDOWN_GRACE_SECS` | `10` | Grace period in seconds for the current event/health probe on shutdown. |

Gateway numeric settings are stricter than the daemon: invalid or out-of-range values fail gateway startup instead of falling back. Neither gateway reads or needs a daemon API token. See [`.env.example`](../.env.example) for the full commented template and the README gateway sections for message handling.

### Minimal foreground run

Use a non-root account with write access to the data directory. From a temporary test directory with a local provider, or from a repository checkout with a `.env` file:

```bash
cd /var/lib/tacet
TACET_DB_PATH=/var/lib/tacet/tacet.sqlite \
TACET_DAEMON_SOCKET=/run/tacet/daemon.sock \
TACET_DAEMON_HEALTH=/var/lib/tacet/daemon-health.json \
TACET_DAEMON_API_BIND=127.0.0.1:7878 \
TACET_SCHEDULES_PATH=/var/lib/tacet/schedules.json \
/usr/local/bin/tacet-daemon
```

The daemon also loads `/var/lib/tacet/.env` if present and the variables above are not already set. Stop it with `Ctrl-C` (`SIGINT`) or `SIGTERM` for graceful shutdown. Keep it in a terminal multiplexer or a service manager for unattended use.

## 2. System launch

### Dedicated non-root user and directories

Create a dedicated system user and owner-only data directories. Run the daemon as this user, never as root.

```bash
sudo groupadd --system tacet
sudo useradd --system --gid tacet --home-dir /var/lib/tacet --no-create-home --shell /usr/sbin/nologin tacet
sudo install -d -o tacet -g tacet -m 0700 /var/lib/tacet /var/lib/tacet/backups
sudo install -d -o root -g root -m 0700 /etc/tacet
```

Create `/etc/tacet/tacet.env` with mode `0600`, owned by root or by `tacet`, and replace `your_api_key_here`:

```bash
sudo install -m 0600 -o root -g root /dev/null /etc/tacet/tacet.env
sudoedit /etc/tacet/tacet.env
```

```env
TACET_API_BASE_URL=https://opencode.ai/zen/go/v1
TACET_API_KEY=your_api_key_here
TACET_MODEL=deepseek-v4.1-flash
TACET_DB_PATH=/var/lib/tacet/tacet.sqlite
TACET_DAEMON_SOCKET=/run/tacet/daemon.sock
TACET_DAEMON_HEALTH=/var/lib/tacet/daemon-health.json
TACET_DAEMON_API_BIND=127.0.0.1:7878
TACET_SCHEDULES_PATH=/var/lib/tacet/schedules.json
TACET_SESSION_MAX_TURNS_PER_DAY=100
TACET_SESSION_MAX_TOKENS_PER_DAY=1000000
```

`systemd` reads `EnvironmentFile` as root before dropping privileges. The file still contains a secret: keep it `0600` and outside Git. A placeholder is not a working key; template placeholders (`colle_ta_cle` and `your_api_key_here`) are rejected at startup, while any other invalid key fails later with a provider error.

### systemd unit template

For a per-user install with the default `~/.local/bin` prefix, the [Installation guide](INSTALL.md) provides `deploy/tacet-daemon.service` and `deploy/tacet.env.example`. The system-wide template below is for a dedicated non-root account. Save as `/etc/systemd/system/tacet-daemon.service` and adjust paths or the user if needed:

```ini
[Unit]
Description=Tacet headless daemon
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=tacet
Group=tacet
WorkingDirectory=/var/lib/tacet
EnvironmentFile=/etc/tacet/tacet.env
ExecStart=/usr/local/bin/tacet-daemon
Restart=on-failure
RestartSec=2
RuntimeDirectory=tacet
RuntimeDirectoryMode=0700
UMask=0077
KillSignal=SIGTERM
TimeoutStopSec=20
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/tacet /run/tacet

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now tacet-daemon
systemctl status tacet-daemon
```

- `RuntimeDirectory=tacet` creates `/run/tacet`, owned by `tacet`, for the `0600` socket.
- `KillSignal=SIGTERM` starts graceful shutdown. `TimeoutStopSec` must be strictly greater than `TACET_DAEMON_SHUTDOWN_GRACE_SECS` with margin, for example `20` seconds for the default grace of `10`; if you raise the grace, raise `TimeoutStopSec` too.
- `Restart=on-failure` restarts after crashes or forced failures, not after a clean `SIGTERM` stop that exits `0`.
- `UMask=0077` keeps the SQLite database and sidecar files owner-only; the `0700` data directory already blocks other local users.
- If you use a per-user unit under `~/.config/systemd/user/`, use the same sections with `systemctl --user` and paths under a directory owned by that user (for example `%h/tacet`). `%h` is a systemd specifier for the user's home, not a literal path. The system unit above is the recommended headless deployment.

### macOS launchd and non-systemd notes

On macOS there is no systemd. Run the daemon in the foreground as in section 1 under a dedicated non-root account, or create a `launchd` agent/daemon property list with `ProgramArguments` pointing to the installed `tacet-daemon`, an absolute `WorkingDirectory` under a writable data directory, a `StandardErrorPath`/`StandardOutPath` log destination, `RunAtLoad` enabled, and `KeepAlive` configured to restart after failures. Put environment variables in the plist's `EnvironmentVariables` dictionary or load them from an owner-only (`0600`) file in a small wrapper script; `launchd` does not expand shell syntax or `~` in paths. Install the binary outside user data directories and never run it as root. The `systemd` and `logrotate` examples in this guide are Linux-specific.

## 3. Logs, health, and liveness

### Structured logs on stderr

The daemon writes one JSON object per line to stderr; stdout stays empty in normal operation. Each record has `ts` (Unix timestamp in seconds), `level` (`info`, `warn`, or `error`), `event`, and event-specific fields. Logs never contain prompts, answers, or API keys.

Illustrative lines:

```json
{"event":"daemon_ready","level":"info","pid":12345,"scheduled_jobs":0,"api_addr":"127.0.0.1:7878","ts":1760000000}
{"event":"turn_started","level":"info","session_id":"demo","ts":1760000001}
{"event":"turn_completed","level":"info","session_id":"demo","tokens":16,"ts":1760000002}
{"event":"daemon_shutting_down","level":"info","ts":1760000100}
{"event":"daemon_stopped","level":"info","ts":1760000100}
```

Common events:

| Event | Level | Fields |
| --- | --- | --- |
| `daemon_ready` | info | `pid`, `scheduled_jobs`, `api_addr` |
| `daemon_failed` | error | `code`, optional `reason` for startup failures (schedule configuration, driver, API bind, or `daemon_already_running`); followed by exit code `1` |
| `turn_started`, `turn_completed`, `turn_failed` | info, info, warn | `session_id`, optional `job_id`; completion adds `tokens`; failure adds `code` |
| `scheduled_job_completed`, `scheduled_job_failed` | info, warn | `job_id`, `session_id`, `outcome`, `tokens`, `next_run_at`; failure adds `error` |
| `scheduler_started`, `scheduler_stopped` | info | `enabled_jobs` on start |
| `daemon_shutting_down`, `daemon_stopped` | info | none beyond standard fields |
| `daemon_shutdown_forced` | warn | `reason`: `second_signal` or `grace_expired`; process exits non-zero |
| `health_write_failed` | warn or error | `kind` (for example `io_error`) |
| `scheduler_state_error`, `scheduler_health_failed`, `scheduler_run_record_failed` | error | job or session identifiers and `kind` |
| `orphaned_task_runs_failed` | warn | `count` of running task rows marked failed on startup |
| `task_persist_failed` | error | `task_id`, `kind` (`store_error`) when a finished task result cannot be saved |
| `accept_failed`, `connection_task_failed`, `api_accept_failed`, `api_connection_task_failed` | warn | none beyond standard fields (API logs never include headers, tokens, or bodies) |

#### journald with systemd

`systemd` captures stderr into the journal automatically and handles rotation according to journald limits:

```bash
journalctl -u tacet-daemon -f -o cat
journalctl -u tacet-daemon --since "1 hour ago" -o cat | jq -c 'select(.level == "error" or .level == "warn")'
```

Tune retention in `/etc/systemd/journald.conf` (for example `SystemMaxUse=200M`) and apply with `sudo systemctl restart systemd-journald`, or vacuum old entries with `sudo journalctl --vacuum-time=14d`.

#### Redirected file with logrotate

For non-systemd foreground runs, redirect stderr (and stdout) to a file and rotate it. The daemon has no log-reopen signal, so use `copytruncate`. Copying followed by truncating can lose a few lines written during the copy, which is acceptable for operational logs.

```bash
sudo install -d -o tacet -g tacet -m 0700 /var/log/tacet
# Then launch with: /usr/local/bin/tacet-daemon >>/var/log/tacet/daemon.log 2>&1
```

Example `/etc/logrotate.d/tacet`:

```text
/var/log/tacet/daemon.log {
    daily
    rotate 14
    compress
    delaycompress
    missingok
    notifempty
    copytruncate
}
```

Check the configuration with `sudo logrotate -d /etc/logrotate.d/tacet`. Use `journald` or `logrotate`, not both on the same stream.

### Health snapshot

The persisted snapshot and `GET /v1/health` also expose `task_budget` (`day`, `runs_used`, `runs_limit`, `tokens_used`, `tokens_limit`) and `emergency_stop` (`active`, `stopped_at`). `GET /v1/health` refreshes both from the SQLite counters/state so they reflect CLI runs and restarts.

The daemon writes `TACET_DAEMON_HEALTH` atomically (temporary file then rename) with mode `0600`. The same snapshot is returned by the `health` socket operation:

```bash
printf '%s\n' '{"op":"health"}' | socat - "UNIX-CONNECT:/run/tacet/daemon.sock"
```

```json
{
  "pid": 12345,
  "started_at": 1760000000,
  "state": "ready",
  "turns_completed": 0,
  "turns_failed": 0,
  "last_turn_at": null,
  "scheduler": {
    "enabled_jobs": 0,
    "next_due_at": null,
    "last_run_at": null,
    "last_run_job_id": null,
    "last_run_outcome": null,
    "last_run_tokens": 0,
    "max_turns_per_day": 100,
    "max_tokens_per_day": 1000000
  }
}
```

| Field | Meaning |
| --- | --- |
| `pid`, `started_at` | Current daemon process id and Unix start time. |
| `state` | `starting`, `ready`, `busy`, `shutting_down`, or `stopped`. `busy` means a turn is in progress. |
| `turns_completed`, `turns_failed` | Turn counters since this process started. They reset on restart. |
| `last_turn_at` | Unix time of the last finished turn, or `null`. |
| `scheduler.enabled_jobs`, `next_due_at` | Number of enabled jobs and next due Unix time, if any. |
| `scheduler.last_run_at`, `last_run_job_id`, `last_run_outcome`, `last_run_tokens` | Summary of the last recorded scheduled run. |
| `scheduler.max_turns_per_day`, `max_tokens_per_day` | Effective daily caps (`0` means unlimited). |

The snapshot never contains prompts, answers, or API keys. A clean stop leaves the file with `"state":"stopped"` and removes the socket; the file remains on disk for monitoring.

### Minimal liveness checks

Check the live socket rather than only the process list. This succeeds with exit status `0` only when the daemon answers and reports `ready` or `busy`:

```bash
SOCKET=/run/tacet/daemon.sock
printf '%s\n' '{"op":"health"}' \
  | timeout 5 socat - "UNIX-CONNECT:$SOCKET" \
  | jq -e '.ok == true and (.health.state == "ready" or .health.state == "busy")' >/dev/null
```

Check the health file when you only need the last snapshot:

```bash
HEALTH=/var/lib/tacet/daemon-health.json
jq -e '.state == "ready" or .state == "busy"' "$HEALTH" >/dev/null
```

Verify the socket and snapshot are owner-only (GNU `stat`):

```bash
test -S /run/tacet/daemon.sock
[ "$(stat -c %a /run/tacet/daemon.sock)" = "600" ]
[ "$(stat -c %a /var/lib/tacet/daemon-health.json)" = "600" ]
```

A `stopped` or missing health file, a refused socket connection, or a non-zero exit from the `jq` checks means the daemon is not available. The socket check is authoritative because it proves the process is accepting requests; the file can be read even if the process is hung. Grant monitoring access by running the check as the daemon user (or as a privileged monitoring agent); do not widen socket permissions.

### Automated health check (systemd user timer)

`scripts/healthcheck.sh` wraps the live socket check above: it sends `{"op":"health"}` with `socat` under a bounded `timeout`, validates the reply with `jq`, and exits `0` only when the daemon answers `ready` or `busy`. A missing socket, timeout, invalid reply or any other state exits non-zero. It reads no secret and does not print the raw response. It requires `socat`, `jq` and coreutils `timeout`. The socket defaults to `$HOME/.tacet/daemon.sock` (override with `TACET_DAEMON_SOCKET`), and `TACET_HEALTHCHECK_TIMEOUT_SECS` sets the timeout in seconds (default `5`, positive integer).

For the per-user install from the [Installation guide](INSTALL.md), install the script and the example units:

```bash
install -d "$HOME/.config/tacet"
install -m 0755 scripts/healthcheck.sh "$HOME/.config/tacet/healthcheck.sh"
mkdir -p "$HOME/.config/systemd/user"
cp deploy/tacet-healthcheck.service "$HOME/.config/systemd/user/tacet-healthcheck.service"
cp deploy/tacet-healthcheck.timer "$HOME/.config/systemd/user/tacet-healthcheck.timer"
systemctl --user daemon-reload
systemctl --user enable --now tacet-healthcheck.timer
systemctl --user list-timers tacet-healthcheck.timer
```

The timer triggers the `Type=oneshot` service two minutes after boot and every five minutes afterwards (`OnUnitActiveSec=5min`). A failed check leaves `tacet-healthcheck.service` failed and visible in `systemctl --user status tacet-healthcheck.service` and `journalctl --user -u tacet-healthcheck.service`; the next timer run executes it again. To customize the socket or timeout, add a drop-in with `systemctl --user edit tacet-healthcheck.service`, for example:

```ini
[Service]
Environment=TACET_DAEMON_SOCKET=/run/tacet/daemon.sock
Environment=TACET_HEALTHCHECK_TIMEOUT_SECS=5
```

For a system-wide daemon, create an equivalent system service/timer (or cron entry) running the script as the daemon user, pass that user's socket path through `TACET_DAEMON_SOCKET`, and do not widen the `0600` socket permissions.

## 4. SQLite backup, restore, and retention

### What is stored and what survives

The SQLite database at `TACET_DB_PATH` (default `.tacet/tacet.sqlite`) contains schema version 8: `sessions`, permanent `messages` (`system`, `user`, `assistant` only), `archived_turns` (out-of-context tool archives), `settings`, `scheduler_jobs`, `scheduler_runs`, `daily_session_usage`, `daily_agent_usage` (per-agent, per-UTC-day turns/tasks/tokens counters), `turn_metrics` (safe completed-turn metric summaries, cascading with the session), `task_runs` (persisted `tacet task` and API task-run states), `audit_events` (redacted audit events with `prev_hash`/`entry_hash` chain), `daily_task_usage` (shared task budget counters), `long_term_memory` (fact/lesson/rule entries with source and creation time) and `mission_checkpoints` (interrupted mission state). SQLite uses its default rollback journal mode, not WAL. The database contains conversation text, archived tool payloads and task reports, so treat it and all backups as sensitive: owner-only permissions, never public, and never committed. API keys and the write API bearer token are not stored in the database; the store rejects secret-like setting keys, and the token lives only in its owner-only file or process environment.

Bounded retention applies automatically inside the same transaction as each write:

- **32 sessions** maximum. When a new session exceeds the cap, the oldest sessions by `updated_at` (then `id`) are evicted, protecting the freshly created session. Eviction cascades to their messages, archived turns, daily usage, and turn metrics.
- **32 archived turns per session** maximum, evicting oldest by `turn_index`, while keeping the freshly appended archive.
- **8 MiB of serialized archived-turn JSON per session** maximum, evicting oldest archives until both the count and byte caps fit. An individual archived turn whose serialized payload exceeds 8 MiB is rejected with `archive_too_large` before writing, and the whole turn rolls back so no partial session or message is persisted.
- **200 turn metrics entries and 1 MiB of serialized metrics JSON per session** maximum, evicting oldest by `turn_index` (then insertion order) while keeping the freshly appended metrics row; zero limits are rejected.
- **Scheduler run history** is capped at 256 entries and 64 KiB across all jobs. Daily session usage is kept per session for the current UTC day; per-agent daily usage keeps the newest 31 UTC days and at most 1024 rows, always preserving the freshly written row.

The in-memory `OutputVault` is bounded and is not persisted; raw vaulted tool outputs do not survive a restart. Old turns older than retention are gone from the database and cannot be recovered from a later backup. If you need longer history, schedule backups before it is evicted.

### Automatic pre-migration backups

Migrations still run automatically and transactionally, but before a file-backed, non-empty database with `PRAGMA user_version` below the current schema version is migrated, Tacet writes and verifies a consistent SQLite copy next to it: `<database>.pre-migration-v<old>-<timestamp>.bak`. The copy is created with `VACUUM INTO` inside an owner-only temporary directory, checked with `PRAGMA integrity_check` and the old schema version, given mode `0600` on Unix, and published without overwriting any existing file. The newest 5 pre-migration backups per database are kept; older ones are pruned. New databases, in-memory databases and databases already at the current schema version create no backup. If the backup or its integrity check fails, the open aborts before any migration runs and the original database is left untouched.

### Online backup

Do not copy the live database file with `cp` (and do not copy only a sidecar journal) while the daemon may be writing; that can produce an inconsistent copy. Use the SQLite online backup API through the `sqlite3` command-line tool (install the `sqlite3` package if needed). Both `.backup` and `VACUUM INTO` read a consistent snapshot while the daemon keeps serving writes.

Example backup script (replace `DB` and `BACKUP_DIR` with your paths; run as the daemon user or a user that can read the database and write the backup directory):

```bash
#!/usr/bin/env bash
set -euo pipefail

DB=/var/lib/tacet/tacet.sqlite
BACKUP_DIR=/var/lib/tacet/backups
STAMP=$(date -u +%Y%m%dT%H%M%SZ)
DEST="$BACKUP_DIR/tacet-$STAMP.sqlite"

umask 077
mkdir -p "$BACKUP_DIR"
chmod 700 "$BACKUP_DIR"
test ! -e "$DEST"
WORK=$(mktemp -d "$BACKUP_DIR/.tacet-backup.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
TMP="$WORK/backup.sqlite"

sqlite3 "$DB" ".backup '$TMP'"
CHECK=$(sqlite3 "$TMP" "PRAGMA integrity_check;")
if [ "$CHECK" != "ok" ]; then
  echo "Backup integrity check failed: $CHECK" >&2
  exit 1
fi
chmod 600 "$TMP"
mv "$TMP" "$DEST"
rmdir "$WORK"
trap - EXIT

# Optional retention example: remove backups older than 14 days.
find "$BACKUP_DIR" -maxdepth 1 -type f -name 'tacet-*.sqlite' -mtime +13 -delete
```

The script writes to a temporary destination, checks `PRAGMA integrity_check` for `ok`, sets mode `0600`, and only then renames the verified file into place. If SQLite fails or the disk fills, `set -euo pipefail` stops the script and the trap removes the partial temporary file; the live database is not modified. Keep backup storage (`BACKUP_DIR`, or an off-host copy) on a different filesystem when possible, and ensure free space roughly equal to the database size plus existing backups.

`VACUUM INTO` is an alternative online backup command that writes a compacted copy. The destination must not already exist:

```bash
#!/usr/bin/env bash
set -euo pipefail

DB=/var/lib/tacet/tacet.sqlite
BACKUP_DIR=/var/lib/tacet/backups
STAMP=$(date -u +%Y%m%dT%H%M%SZ)
DEST="$BACKUP_DIR/tacet-$STAMP.sqlite"

umask 077
mkdir -p "$BACKUP_DIR"
chmod 700 "$BACKUP_DIR"
test ! -e "$DEST"
WORK=$(mktemp -d "$BACKUP_DIR/.tacet-vacuum.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
TMP="$WORK/backup.sqlite"

sqlite3 "$DB" "VACUUM INTO '$TMP';"
CHECK=$(sqlite3 "$TMP" "PRAGMA integrity_check;")
if [ "$CHECK" != "ok" ]; then
  echo "Backup integrity check failed: $CHECK" >&2
  exit 1
fi
chmod 600 "$TMP"
mv "$TMP" "$DEST"
rmdir "$WORK"
trap - EXIT
```

Run backups on a schedule that matches your recovery point objective, for example daily off-peak via a systemd timer or cron, and test restoring one backup periodically. Retention is your policy; the example keeps 14 days. Never leave backups world-readable, and never commit them.

### Restore with the daemon stopped

Never swap the database or restore files while the daemon is running. Restore while it is cleanly stopped.

#### Guided restore with `tacet restore`

After stopping the daemon (step 1 below), the CLI can validate a backup and restore it atomically:

```bash
tacet restore --backup /var/lib/tacet/backups/tacet-20261214T000000Z.sqlite \
  --database /var/lib/tacet/tacet.sqlite
```

It validates that the backup is a readable SQLite database with a supported schema version (`1` through the current version) and a passing `PRAGMA integrity_check`, refusing newer or corrupt backups. It also refuses a target database with an active transaction lock or leftover `-journal`/`-wal`/`-shm` sidecars, saves the current target as a verified, owner-only `<database>.pre-restore-<timestamp>.bak` (newest 5 kept), copies the backup to a temporary file next to the target, verifies it again, replaces the target with an atomic rename, removes stale sidecars and prints concise next steps. The command asks for confirmation before touching anything unless `--yes` is passed; error messages are bounded and never include database contents. An older supported backup is accepted and migrated on the next open, which first creates the automatic pre-migration backup described above. Stop the daemon first and verify the restored data after restarting it.

#### Manual restore steps

1. **Stop the daemon and verify it exited cleanly.**

   ```bash
   sudo systemctl stop tacet-daemon
   ```

   For a foreground process, send `SIGTERM` and wait for exit code `0`. Confirm the health file reports `"state":"stopped"` and the socket is gone:

   ```bash
   jq -e '.state == "stopped"' /var/lib/tacet/daemon-health.json >/dev/null
   test ! -e /run/tacet/daemon.sock
   ```

2. **Verify the backup before touching the live database.** `PRAGMA integrity_check` must print `ok`:

   ```bash
   BACKUP=/var/lib/tacet/backups/tacet-20261214T000000Z.sqlite
   sqlite3 "$BACKUP" "PRAGMA integrity_check;"
   ```

   If it does not print `ok`, stop and choose another verified backup.

3. **Install the backup and remove stale SQLite sidecars.** Keep the previous database as a rollback copy. The daemon is stopped, so moving files is safe:

   ```bash
   DB=/var/lib/tacet/tacet.sqlite
   PRE="$DB.pre-restore-$(date -u +%Y%m%dT%H%M%SZ)"
   install -o tacet -g tacet -m 0600 "$BACKUP" "$DB.restore"
   sqlite3 "$DB.restore" "PRAGMA integrity_check;"
   mv "$DB" "$PRE"
   mv "$DB.restore" "$DB"
   rm -f "$DB-wal" "$DB-shm" "$DB-journal"
   ```

   Removing `-wal`, `-shm`, and `-journal` sidecars prevents a leftover journal from a previous run from being applied to the restored database. For a foreground run under your own account, omit `-o tacet -g tacet` and ensure the file is owned by the daemon user.

4. **Restart cleanly and verify.** `systemctl start tacet-daemon` (or the foreground command), then check liveness and inspect the restored data:

   ```bash
   printf '%s\n' '{"op":"health"}' \
     | socat - "UNIX-CONNECT:/run/tacet/daemon.sock" \
     | jq -e '.ok == true and (.health.state == "ready" or .health.state == "busy")' >/dev/null
   sqlite3 /var/lib/tacet/tacet.sqlite "SELECT COUNT(*) FROM sessions; SELECT COUNT(*) FROM messages;"
   ```

   Check the logs for `daemon_ready` and no `store_error`. Only delete the `$PRE` rollback copy after confirming the restored data and a successful test turn.

Restoring a backup rolls the database back to the backup point: turns completed after it are lost, along with newer persisted turn metrics, scheduler history, memory entries, mission checkpoints, audit rows, and daily usage counters (including per-agent usage). Archived tool payloads and turn metrics beyond retention were already gone when the backup was taken. The daemon opens the restored database, applies any pending additive schema migrations (for example v1..=v7 to v8; migration v7 backfills the audit hash chain, migration v8 adds `daily_agent_usage`) after creating the automatic pre-migration backup, fails startup with `store_error` if the backup schema is newer than the binary supports, and reinitializes health and scheduler state. Overdue scheduled jobs catch up at most once as described above.

## 5. Troubleshooting

### Socket path, permissions, or stale socket

- **Connection refused or socket missing:** the daemon is not running, is still starting, or the client uses a different `TACET_DAEMON_SOCKET`. Check `systemctl status tacet-daemon`, the stderr logs, and `test -S /run/tacet/daemon.sock`. Under systemd, `/run/tacet` is created by `RuntimeDirectory`; without systemd, create the socket directory yourself with mode `0700` owned by the daemon user.
- **Permission denied:** the socket is always created `0600` and the parent directory is `0700`. Clients and gateways must run as the same user as the daemon (or the monitoring client must be privileged). Do not `chmod 0666` the socket. A gateway running under another systemd unit should use `User=tacet` (or connect through a privileged proxy); a different group does not help a `0600` socket.
- **Stale socket after crash or `kill -9`:** the health file may still show `ready` or `busy` and the socket file remains. On startup the daemon detects an existing Unix socket with no listener, removes it, and binds a fresh `0600` socket. If an old daemon is still serving that socket, startup fails with `socket_in_use` and leaves it alone. If the path is a regular file or symlink instead of a socket, startup fails with `invalid_socket_path`. Only delete `/run/tacet/daemon.sock` manually after confirming the daemon is stopped and the path is a stale socket; then restart the service.
- **A second daemon exits immediately (`daemon_already_running`):** the local API IPC endpoint is already owned by a daemon for this user — a Unix API socket on Unix, or the user-scoped Named Pipe on Windows. Startup logs `daemon_failed` with code `daemon_already_running` and reason `a Tacet daemon is already running for this user`; the desktop onboarding and Réglages display “Un daemon Tacet tourne déjà pour cet utilisateur.” Stop the existing `tacet-daemon` process (or use the daemon already running) before starting another. Older Windows binaries may report `api_bind_failed` with OS error `5`, `123` or `231`; the desktop app classifies those as the same already-running case.

### Missing API key or bad configuration

Startup failures log `daemon_failed` and exit `1`:

```json
{"code":"missing_api_key","event":"daemon_failed","level":"error"}
```

The daemon does not print the key or prompt for it. Check that `TACET_API_KEY` is set in the process environment or `.env`/`EnvironmentFile`, is not empty or whitespace, and does not contain a template placeholder (`colle_ta_cle` or `your_api_key_here`). If you use subscription CLIs under systemd, ensure the service unit sets `Environment="PATH=..."` including `~/.local/bin` and `~/.opencode/bin`. Fix the file permissions (`0600`) without pasting the key into logs or chat, and remember that process environment variables override `.env`; under systemd edit `/etc/tacet/tacet.env` and run `sudo systemctl restart tacet-daemon`. For `invalid_schedule_config`, the log includes a `reason` pointing to the malformed job or cron expression.

- **Daemon uses a subscription CLI instead of the configured `TACET_API_KEY`:** automatic selection prefers a detected authenticated subscription CLI. Add `TACET_DRIVER=api` next to `TACET_API_KEY` in the daemon's `.env` and restart it. For the desktop app, the daemon runs from the user-home directory, so use `%USERPROFILE%\.env` (Windows) or `~/.env` (Unix); a repository `.env` is only read when the daemon runs from that repository. The startup `effective_config` log line reports loaded recognized overrides by variable name only (`env_file_overrides`) and never logs secret values.

### Provider errors

A provider failure returns a structured turn error and increments `turns_failed` without stopping the daemon:

```json
{"ok":false,"op":"turn","session_id":"demo","error":{"code":"provider_error","message":"..."}}
```

Check `TACET_API_BASE_URL` (the base URL must include the API version path expected by the provider), `TACET_MODEL`, key validity and quota, and connectivity/DNS/TLS from the host. The error message may include the upstream HTTP status and response body; logs never include the key. Failed turns write no messages, archive, or usage. Retry after fixing configuration or upstream availability. If a turn is refused with `session_limit_exceeded`, wait for the UTC day to reset or raise/disable the relevant daily cap and restart; counters are persisted. A `budget_exceeded` error (`TACET_BUDGET_EXCEEDED: wall_clock|network_calls|retries limit reached`) means an anti-loop cap (`TACET_MAX_TURN_SECS`, `TACET_MAX_NETWORK_CALLS`, `TACET_MAX_RETRIES`) cut the turn cleanly; the audit log and `turn_failed` log record the `TACET_BUDGET_EXCEEDED` marker, and raising the documented cap is the only way to allow longer/heavier turns.

### Disk full or failed backup

Symptoms include startup `daemon_failed` with `store_error` or `io_error`, turns failing with `persistence_error`, logs `health_write_failed` or `turn_failed`, or `sqlite3` exiting non-zero during backup.

- Free space on the filesystem holding the database and socket/health files (`df -h /var/lib/tacet /run/tacet`). The daemon's store writes inside one transaction, so a failed turn rolls back and leaves no partial messages, archive, or daily usage.
- If a backup command fails, remove any partial `.tmp` file, verify free space for a copy roughly the size of the database, and retry using a unique destination. Do not delete the live database or its `-journal` file while the daemon is running. If an automatic pre-migration backup fails, the database is not migrated and stays at its previous schema version; free space in the database directory and retry startup or `tacet restore`.
- If the health file cannot be written, the daemon logs `health_write_failed`; turns may fail with `internal_error` or `persistence_error` depending on where the write fails. Restore write permissions and disk space for the health path and data directory, then restart if the process cannot recover.
- An oversized single archived turn logs `archive_too_large` and is rejected before any write; split the work into smaller turns or lower tool output size if this recurs.

### Triggers, team profiles, or tool network policy problems

- **`tacet triggers run` fails before executing:** malformed `.tacet/triggers.json` or invalid `sources` definitions, an agent or session id containing path separators/control characters, a malformed `.tacet/triggers-state.json` queue entry, an invalid `--max`, or a wrong working directory (state/rules are relative to the repository root where you run the command) fails with a message and leaves the state unchanged. Check the queue and rules with `tacet triggers status --json`, test with `--dry-run`, and verify the repository dry-run setting: `issue_ready`/`ci_failed` use `tacet task --pr`, which is refused until `tacet init --no-dry-run` is active in that directory. Profiles in `.tacet/agents/*.json` must be valid agent profiles; an unknown rule agent falls back to legacy default routing with an audit note. Polling `email`, `calendar` or `web_watch` without `--snapshot` requires a matching `sources` entry; `local_files` requires `sources.local_files.paths` and ignores symlinks/protected files (`max_files` bounds the watched set). Timeouts are controlled by `TACET_TRIGGERS_GH_TIMEOUT_SECS`, `TACET_TRIGGERS_TASK_TIMEOUT_SECS` and `TACET_TRIGGERS_COMMENT_TIMEOUT_SECS`.
- **Team view is empty or shows skipped files:** profiles live in `.tacet/agents/*.json`; each file must be valid JSON with `name`, `role` and `driver`, at most 8 KiB, with unique names (at most 32 profiles). Invalid, duplicate or oversized files are skipped and counted in `usage.skipped_profiles`; unknown extra fields are not exposed. Restart is not needed because the team view reloads profiles on each request.
- **`http_fetch` refuses a URL or reports a blocked access:** restricted addresses are denied by default. Check `TACET_TOOL_NETWORK_POLICY` (if set, the file must exist and parse) or `.tacet/tool-network.json`, validate that `allow_hosts`/`allow_cidrs` cover the resolved host/IP, remember deny entries win, and keep lists within 128 entries. Redirects are re-checked on every hop, and responses over 256 KiB or requests over 10 seconds fail.
- **An MCP server is skipped at startup:** `.tacet/mcp.json` rejects unknown fields, blank commands, NUL bytes, `timeout_ms > 120000` and `max_response_bytes` outside `1..=4194304`. Servers with `network: "none"` (the default) require a working Linux `bwrap` with network namespace support; use `network: "host"` only when you explicitly accept direct network access, and raise `max_response_bytes` for large responses.

### Graceful versus forced shutdown and restart behavior

- **First `SIGTERM` or `SIGINT`:** the daemon stops accepting new connections and scheduling new runs, enters `shutting_down`, waits for in-flight turns and connections to finish and persist, up to `TACET_DAEMON_SHUTDOWN_GRACE_SECS` (default `10`), then writes health `stopped`, removes the socket, logs `daemon_stopped`, and exits `0`. The systemd `TimeoutStopSec` should exceed this grace period so the daemon's own bound triggers first.
- **Second signal during shutdown:** tasks are aborted, health is written `stopped`, the socket is removed, `daemon_shutdown_forced` is logged with `reason: second_signal`, and the process exits non-zero. An aborted turn may not be persisted, but the store's transaction prevents partial writes.
- **Grace period expires:** the same forced shutdown happens with `reason: grace_expired` and non-zero exit (`shutdown_grace_expired` in startup/shutdown failure logs). Increase `TACET_DAEMON_SHUTDOWN_GRACE_SECS` (and `TimeoutStopSec`) if legitimate turns routinely need longer.
- **After any restart or crash:** SQLite sessions, messages within retention, archived turns within retention, daily usage, scheduler job state, and processed gateway state files remain. The in-memory vault is empty, health counters (`turns_completed`, `turns_failed`) and `pid`/`started_at` reset, and health goes `starting` then `ready`. An interrupted turn is absent if it was not committed; no partial turn exists. A stale socket is cleaned as described above. Scheduled overdue jobs catch up at most once and never repeat a completed period; malformed schedule files still prevent startup until fixed.

### Secret redaction, CI guard and rotation

**Where secrets can never appear.** Tacet redacts credential values before they reach logs, SSE/event payloads, JSON task/turn reports and persisted task reports/session messages. The shared redactor replaces known environment secrets (`TACET_API_KEY`, `TACET_DAEMON_API_TOKEN`, `GH_TOKEN`, `GITHUB_TOKEN`, `TACET_GITHUB_TOKEN`, Telegram/Discord bot tokens) and common credential shapes (provider API keys, GitHub/Slack/Stripe/npm/PyPI/Hugging Face tokens, JWTs, Telegram bot tokens, private key headers, `Authorization: Bearer ...` values, `api_key=`/`access_token=` parameters and `tacet_session=...` cookies) with `[redacted]`. Prompt and answer text persisted by the daemon is redacted the same way; session detail/archive/summary routes, `/v1/tasks`, `/v1/audit/export`, SSE frames and JSON responses therefore never carry those values. Audit summaries remain independently redacted and bounded. `scripts/privacy-guard.sh` scans tracked code, docs, tests and CI definitions for tokens/keys, hardcoded authorization headers, session cookies, private keys, personal paths, private IPs and non-synthetic emails, and reports only path:line without the matched value. Run it locally before pushing: `sh scripts/privacy-guard.sh`.

**Rotation procedure.** Treat any credential pasted into a log, report, terminal transcript, issue or commit as compromised; rotate it at its source first, then clean up.

- **Provider API key (`TACET_API_KEY`)**: create a new key in the provider console, update `.env` or the systemd `EnvironmentFile` (mode `0600`), restart the daemon/CLI, verify a test turn works, then revoke the old key. Never validate the new key by committing it or echoing it into logs.
- **Daemon bearer token (`TACET_DAEMON_API_TOKEN` or `.tacet/api-token`)**: generate a new random token (for example `openssl rand -hex 32`) or delete the owner-only token file and let the daemon regenerate it with mode `0600` on restart. Restart the daemon, update API/CLI clients, and mint fresh pairing codes; existing paired sessions should be revoked with `POST /v1/auth/sessions/revoke {"all":true}` before rotating.
- **Panel session cookies and pairing codes**: cookies are in-memory, bounded and expire after 12 hours; revoke one with `POST /v1/auth/sessions/revoke {"session_id":"..."}`, all with `{"all":true}`, or the current one with `POST /v1/auth/logout`. Restarting the daemon invalidates all sessions and outstanding pairing codes. Pairing codes are short-lived and single-use; never paste a code or `tacet_session` cookie value into logs, URLs or tickets.
- **GitHub CLI token (`gh auth`)**: rotate or re-authenticate with `gh auth login`/`gh auth refresh`; the daemon inherits `gh` credentials from the host user, and drivers never receive `GH_TOKEN`/`GITHUB_TOKEN`. Revoke the old token in GitHub settings.
- **Telegram/Discord bot tokens**: regenerate the bot token (BotFather `/revoke` or the Discord developer portal), update the gateway environment or `.env` (`0600`), restart only the affected gateway, and confirm the old token is rejected. Remove any notifications configuration that still references the old token.
- **Leak check**: after rotation, run `sh scripts/privacy-guard.sh`, inspect `GET /v1/audit`/`/v1/audit/export` and recent logs for the old value (without printing it), and report suspected repository leaks privately through [SECURITY.md](../SECURITY.md) instead of opening a public issue.

### Related documents

- [Installation guide](INSTALL.md) and [guide d'installation](INSTALL.fr.md) for the Linux install script, systemd user service and local web panel
- [README](../README.md) and [README.fr.md](../README.fr.md) for architecture, local HTTP API routes, token setup and gateway behavior
- [Tacet desktop dashboard](../README.md#tacet-desktop-dashboard) for the read-only loopback Tauri UI, its prerequisites and `TACET_DASHBOARD_API_URL`
- [Local web control panel](../README.md#local-web-control-panel) for the embedded browser UI served by the daemon, its token setup and views
- [ARCHITECTURE.md](../ARCHITECTURE.md) for the four Golden Rules
- [`.env.example`](../.env.example) for the commented variable template
