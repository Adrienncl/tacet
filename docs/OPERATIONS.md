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

### Environment variables

The daemon reads configuration from its process environment, then falls back to a `.env` file in its current working directory (or `../../.env` if `.env` is absent). Existing process variables win over `.env` values. The `.env` parser accepts plain `KEY=VALUE` lines, ignores blank lines and lines starting with `#`, and strips matching surrounding quotes. It does not expand variables or accept `export KEY=VALUE`.

Keep `.env` owner-only (`0600`) and never commit it. `.env` and `.tacet/` are already ignored by Git. Copy the template only as a starting point:

```bash
cp .env.example .env
chmod 600 .env
```

Replace the placeholder key in `.env` with your real OpenAI-compatible key. Never paste keys into logs, issues, or support transcripts; rotate a key at the provider if it leaks.

#### Daemon and engine variables

| Variable | Default | Purpose |
| --- | --- | --- |
| `TACET_API_KEY` | required | API key for the OpenAI-compatible provider. Empty, whitespace-only, or `.env.example` placeholder values containing `colle_ta_cle` fail startup with `missing_api_key`. Never logged and never stored in SQLite. |
| `TACET_API_BASE_URL` | `https://opencode.ai/zen/go/v1` | Provider base URL; the client posts to `<base>/chat/completions`. |
| `TACET_MODEL` | `deepseek-v4.1-flash` | Model name sent to the provider. |
| `TACET_DB_PATH` | `.tacet/tacet.sqlite` | SQLite database path for daemon sessions, archives, scheduler state, and daily usage. |
| `TACET_DAEMON_SOCKET` | `.tacet/daemon.sock` | Local Unix socket path. Created with mode `0600`; an existing stale socket is replaced on startup. |
| `TACET_DAEMON_HEALTH` | `.tacet/daemon-health.json` | Atomic health snapshot path. Written with mode `0600`. |
| `TACET_DAEMON_API_BIND` | `127.0.0.1:7878` | Loopback TCP address for the local HTTP/SSE API. Non-loopback or invalid addresses fail startup. |
| `TACET_DAEMON_API_TOKEN` | unset | Local bearer token required by write routes. When unset or empty, `tacet-daemon` reads or generates `TACET_DAEMON_API_TOKEN_PATH`. Never logged, never accepted in URLs or query strings. |
| `TACET_DAEMON_API_TOKEN_PATH` | `.tacet/api-token` | Owner-only (`0600`) token file used when `TACET_DAEMON_API_TOKEN` is unset. Missing files are generated with a random 32-byte token; files readable by group or others fail startup. |
| `TACET_DAEMON_API_MAX_ACTIVE_TURNS` | `4` | Maximum concurrent active turns across the daemon; excess turn requests are refused with `429 too_many_active_turns`. Zero or invalid values fail/revert per parsing rules. |
| `TACET_DAEMON_API_MAX_TASK_PROCESSES` | `2` | Maximum concurrent API-launched `tacet task` child processes; excess requests are refused with `429 too_many_task_runs`. |
| `TACET_DAEMON_TASK_TIMEOUT_SECS` | `900` | Wall-clock timeout for one API-launched task before its whole process group is killed and the run is marked failed (`timeout`). Zero or invalid values fall back to `900`. |
| `TACET_CLI_BIN` | unset | Optional path to the `tacet` binary used for API-launched task runs. Defaults to the sibling `tacet` next to `tacet-daemon`, then `tacet` on `PATH`. |
| `TACET_DAEMON_SHUTDOWN_GRACE_SECS` | `10` | Seconds to wait for in-flight turns to finish and persist on `SIGTERM` or `SIGINT`. Zero or invalid values fall back to `10`. |
| `TACET_SCHEDULES_PATH` | `.tacet/schedules.json` | Cron schedule file. A missing file means no scheduled jobs; malformed or invalid content fails startup. |
| `TACET_SESSION_MAX_TURNS_PER_DAY` | `100` | Maximum completed turns per session and UTC day. `0` disables the turn cap. Invalid values fall back to the default. |
| `TACET_SESSION_MAX_TOKENS_PER_DAY` | `1000000` | Maximum completed prompt plus completion tokens per session and UTC day. `0` disables the token cap. Invalid values fall back to the default. |
| `TACET_TASK_MAX_RUNS_PER_DAY` | `50` | Maximum `tacet task` launches per UTC day, shared by direct CLI runs and API-launched runs in SQLite (`daily_task_usage`). `0` disables the cap. |
| `TACET_TASK_MAX_TOKENS_PER_DAY` | `2000000` | Maximum `tacet task` prompt plus completion tokens per UTC day, shared by CLI and API-launched runs. `0` disables the cap. |
| `TACET_CONTEXT_TOKEN_BUDGET` | `8192` | Total context budget in estimated tokens (local deterministic estimator: ~4 characters per token, partial tokens rounded up; no network call or tokenizer). Split into 10% system prompt, 45% compacted `SessionHistory`, 35% current-turn working context (current user input included) and 10% answer headroom. Within a turn a tool result is sent in full to the step that consumes it, then collapses to a compact reference (tool, call id, size, vault entry) on later steps; the full result is vaulted before collapsing and stays readable through `read_vault`. References are never sliced (whole oldest request/result pairs are omitted from the model projection when the working share is exceeded, while the archive keeps them), and a collapsed `read_vault` result keeps its source vault. Oversized results are head/tail capped and vaulted within the result's share of the working context. Zero or invalid values fall back to `8192`. |
| `TACET_MAX_STEPS` | `25` | Maximum LLM round trips per turn. Zero or invalid values fall back to the default. |
| `TACET_MAX_TOOL_CALLS` | unset | Optional cap on tool calls per turn, counting each call in a parallel batch. Unset means only `TACET_MAX_STEPS` bounds the turn; `0` allows no tool calls. Tool-result budget footers add the remaining tool calls line only when this variable is set (otherwise they show remaining steps, with explicit `last step` / `last call` wording at the end). |
| `TACET_HISTORY_MAX_CHARS` | `40000` | Permanent session history cap in characters. Older turns are compacted between turns above this threshold or above the 45% history share of `TACET_CONTEXT_TOKEN_BUDGET` (~14,744 characters at the default 8,192-token budget), whichever is smaller. |
| `TACET_HISTORY_KEEP_RECENT_TURNS` | `2` | Number of recent turns never compacted out of the history budget. Zero or invalid values fall back to the default. |

At startup, the CLI interactive banner, `ask`/`task` stderr and the daemon's `effective_config` JSON stderr log line print the effective `model`, `context_token_budget`, `history_max_chars`, `history_keep_recent_turns`, `max_steps` and `max_tool_calls` (`unset` when unset), each marked `(default)` or with the overriding env variable name (`TACET_MODEL`, `TACET_CONTEXT_TOKEN_BUDGET`, `TACET_HISTORY_MAX_CHARS`, `TACET_HISTORY_KEEP_RECENT_TURNS`, `TACET_MAX_STEPS`, `TACET_MAX_TOOL_CALLS`). Recognized overrides actually loaded from `.env` that differ from defaults are also listed by variable name only; secret values are never printed, and `tacet task --json` keeps stdout as the JSON report.

The daemon does not currently expose environment variables for retention limits; the fixed defaults are described in section 4.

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

#### Local write API authentication and task runs

Read routes stay read-only and unauthenticated on loopback. Every write route (`POST /v1/sessions`, `POST /v1/sessions/{id}/turns`, `POST /v1/sessions/{id}/interrupt`, `POST /v1/tasks`, `POST /v1/emergency-stop`, `POST /v1/emergency-stop/reset`) requires `Authorization: Bearer <token>` from `TACET_DAEMON_API_TOKEN` or the token file. If neither exists, startup creates `.tacet/api-token` with mode `0600` and a random 32-byte hex token; keep that file owner-only and never commit, log, paste, or put it in a URL. Existing token files with group/other permissions fail startup with `invalid_api_config`. Tokens are compared in constant time and never appear in structured logs or error messages. Requests with a token in the query string are rejected (`400 query_not_allowed`).

Write requests also require a loopback `Host` and, when present, a loopback `Origin` (`403 forbidden_origin` otherwise), `Content-Type: application/json` (`415`), and a single `Content-Length` (`411` if absent) within the 64 KiB body cap (`413`). Missing or wrong tokens return `401 unauthorized` before route/session lookup, so callers cannot probe session existence without the token. Limits: prompt/task input 32 KiB, session title 256 bytes, body 64 KiB, active turns default 4 (`429`), concurrent task processes default 2 (`429`). Daily per-session caps and `EngineConfig` step/tool budgets are unchanged, and turns still persist atomically or not at all.

API task runs spawn `tacet task --json` without a shell (`--push`/`--pr` only from explicit request booleans) in a dedicated process group, inherit the repository git safety rules, and are bounded by `TACET_DAEMON_TASK_TIMEOUT_SECS` and a 512 KiB stdout cap. The whole process group is killed on timeout, daemon shutdown or task exit, so descendants cannot survive or keep output pipes open. Task metadata is stored in `task_runs` (schema v4); `GET /v1/tasks` and `GET /v1/tasks/{id}` expose the persisted status and report. On startup, any `task_runs` row still marked `running` from a previous process is marked failed with `error_step: "startup"` and log `orphaned_task_runs_failed`, so status survives restarts cleanly. API-launched tasks inherit the daemon's working directory and environment (including `TACET_DB_PATH`, `TACET_API_KEY`/provider settings, and `TACET_TASK_ID` set internally for correlation); ensure the daemon runs from the intended repository/worktree. The spawned `tacet task` also reads the `.tacet/config.json` dry-run setting from that working directory: `push`/`pr` requests are refused in preflight while dry-run is active (the default), until `tacet init --no-dry-run` is run in the daemon's working directory.

#### Environment check and dry-run configuration (`tacet init`)

`tacet init` is an offline readiness check and local config bootstrap for CLI users, CI and agents. It never calls the LLM provider and never prints secrets or full environment values: it reports only whether `TACET_API_KEY` is present (including `.env` loading), plus the non-secret base URL and model, and runs `gh auth status` as a warning-only check when `gh` is available. It also reports whether the current directory is in a git repository and prints the resolved local store/task database, config, token, socket and health paths. Each check has status `OK`, `WARNING` or `FAILURE` with a one-line fix; missing/placeholder LLM keys and invalid local configs make the command exit non-zero.

In normal mode `tacet init` creates `.tacet/` and `.tacet/config.json` (`{"schema_version":1,"dry_run":true}` by default), ensures `.gitignore` covers `.tacet/` (including `.tacet/api-token`) and `.env`, and preserves existing `.gitignore` entries and existing config values on re-runs. It only writes inside `.tacet/` and `.gitignore`. A non-empty invalid config is never overwritten without `--force`; `--dry-run`/`--no-dry-run` persist the dry-run setting; `--json` emits a stable secret-free report (`schema_version`, `status`, `check_only`, `dry_run`, `writes`, `checks`, `paths`); `--check` performs the same checks without writing any file, which is suitable for CI and agents.

Dry-run is active by default (also when `.tacet/config.json` is missing, empty, or has `dry_run: true`). While active, `tacet task --push` and `tacet task --pr` fail during preflight with a clear message before any LLM call, session store write or commit. Opt out explicitly with `tacet init --no-dry-run` (persisted) or pass `--no-dry-run` to one `tacet task` invocation. Malformed `.tacet/config.json` fails closed. API-launched tasks inherit the daemon's working directory, so `POST /v1/tasks` with `push`/`pr` is also refused while the dry-run setting in that directory is active; opt out with `tacet init --no-dry-run` there before allowing remote mutations.

#### Local web control panel

The embedded web panel is served on the same loopback listener as the API, by default at `http://127.0.0.1:7878/` (also `/app/`); assets are `/app/styles.css` and `/app/app.js`. Adjust the host/port if `TACET_DAEMON_API_BIND` differs (the panel must still be opened through a loopback `Host`: `localhost`, `127.0.0.0/8` or `[::1]`). No separate static server, Node/npm toolchain, build step or external network access is needed: the files are compiled into `tacet-daemon`. Responses carry a strict same-origin Content Security Policy, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `X-Frame-Options: DENY`, `Cache-Control` headers and correct MIME types; unknown assets return structured JSON `404`, traversal attempts return `400 invalid_path`, and non-`GET` methods on assets return `405`.

Token setup uses the existing write token: read it from `TACET_DAEMON_API_TOKEN` or from the owner-only token file (`TACET_DAEMON_API_TOKEN_PATH`, default `.tacet/api-token`), then paste it into the panel's “Jeton d'API” dialog. The browser keeps it only in `sessionStorage` for that tab and sends it only as `Authorization: Bearer` on write requests; the token is never embedded in served HTML/JS, never accepted in a URL or query string, and never logged. Read views (health, sessions, messages, archives, metrics, tasks) work without a token. Closing the tab clears the token; a missing or rejected token (`401 unauthorized`) shows a clear message and dialog instead of silently failing.

The panel provides chat and session views (create/resume sessions, send prompts, follow SSE turn/tool/status events, Stop via `POST /v1/sessions/{id}/interrupt`, archives and metrics), task views (launch `tacet task` with explicit push/PR booleans, follow steps/checks/PR links, surface failure step/error and API limits such as `429`), and health plus live activity views. All daemon, LLM, tool and task content is rendered as text nodes, never as HTML. A manual headless Chromium check against a real daemon with a temporary database, synthetic token and fake task CLI verified the read views, session creation, streamed chat and Stop flow, task launch/inspection and inert malicious markup, without external network or Node.

#### Audit log, task budget and emergency stop

**Audit log.** Migration v5 adds the append-only `audit_events` table (`timestamp`, `actor`, `action`, `session_id`, `task_id`, `outcome`, bounded `summary`) indexed newest-first. Tacet records at least session creation, turn submit/finish/fail, task launch/finish/fail/interrupt, git commit/push/PR, emergency stop/reset and config/dry-run changes. Summaries are redacted (secret-like values and attached Authorization tokens become `[redacted]`) and truncated to 200 characters before persistence; API keys, tokens, prompts and raw tool output are never stored. Retention is FIFO with defaults of 1,000 events and 512 KiB, enforced on every append. Read it with the loopback `GET /v1/audit?limit=&before=` route (default 50, max 200, `before` is an exclusive event id, 1 MiB page cap) or from the web panel's **Journal d'audit** section. Rows survive restarts.

**Task daily budget.** `tacet task` (direct CLI and API-launched) reserves a run and records consumed tokens in the shared SQLite `daily_task_usage` table keyed by UTC day, so CLI and daemon restarts never reset or split the counter. Caps are checked before launch and before each model call, and each model response's tokens are persisted before its tool calls run so killed or timed-out tasks still count them; a hit returns `task_budget_exceeded` (`429` on the API, `error_code: "task_budget_exceeded"` in task reports) without committing changes. Current usage and limits appear in `GET /v1/health` under `task_budget` and in the panel.

**Emergency stop.** `POST /v1/emergency-stop` and `POST /v1/emergency-stop/reset` are authenticated loopback writes using the same bearer-token, `Host`/`Origin`, JSON and body-size guards as other write routes (`401 unauthorized` without the token). Stop cancels every active turn, kills every active task process group including descendants, persists the stopped state in SQLite (`settings`), marks running tasks `interrupted` with `error_step: "emergency_stop"`, emits an SSE `emergency_stop_changed` event (envelope `session_id: "system"`) and audits the action; the state survives daemon and CLI restarts. While stopped, new turns and tasks return `409 emergency_stop_active` (direct CLI tasks fail preflight with `error_code: "emergency_stop_active"`). Only the explicit authenticated reset route clears the state, audits `emergency_stop_reset`, emits SSE and re-enables work. The panel's **Arrêt d'urgence (confirmation requise)** button asks for confirmation before calling stop.

#### Optional gateway variables

Both gateways connect to the running daemon through `TACET_DAEMON_SOCKET` and log structured JSON to stderr. `tacet-telegram` and `tacet-discord` are separate processes from `tacet-daemon`; run the daemon first.

| Telegram variable | Default | Purpose |
| --- | --- | --- |
| `TACET_TELEGRAM_BOT_TOKEN` | required | BotFather bot token; empty, placeholder, or malformed values fail startup. |
| `TACET_TELEGRAM_ALLOWED_USER_IDS` | required | Comma-separated numeric Telegram sender ids allowed to talk to the bot. Fails closed when empty or invalid. |
| `TACET_TELEGRAM_API_BASE_URL` | `https://api.telegram.org` | Telegram Bot API base URL. |
| `TACET_TELEGRAM_STATE_PATH` | `.tacet/telegram-state.json` | Atomic state file containing only the last handled Telegram update id. |
| `TACET_TELEGRAM_POLL_TIMEOUT_SECS` | `30` | Long-poll timeout in seconds. |
| `TACET_TELEGRAM_RETRY_BACKOFF_MS` | `500` | Initial retry backoff in milliseconds, 1 to 30000, exponential and capped at 30 seconds. |
| `TACET_TELEGRAM_SHUTDOWN_GRACE_SECS` | `10` | Grace period in seconds for the current update on shutdown. |

| Discord variable | Default | Purpose |
| --- | --- | --- |
| `TACET_DISCORD_BOT_TOKEN` | required | Discord bot token; empty, placeholder, or malformed values fail startup. |
| `TACET_DISCORD_ALLOWED_USER_IDS` | required | Comma-separated numeric Discord user ids allowed to talk to the bot. Fails closed when empty or invalid. |
| `TACET_DISCORD_API_BASE_URL` | `https://discord.com/api/v10` | Discord REST API base URL. |
| `TACET_DISCORD_GATEWAY_URL` | unset | Optional explicit `ws://` or `wss://` Gateway URL; discovered through `GET /gateway/bot` when unset. |
| `TACET_DISCORD_STATE_PATH` | `.tacet/discord-state.json` | Atomic state file containing handled Discord message ids per channel. |
| `TACET_DISCORD_RETRY_BACKOFF_MS` | `500` | Initial retry backoff in milliseconds, 1 to 30000, exponential and capped at 30 seconds. |
| `TACET_DISCORD_SHUTDOWN_GRACE_SECS` | `10` | Grace period in seconds for the current event on shutdown. |

Gateway numeric settings are stricter than the daemon: invalid or out-of-range values fail gateway startup instead of falling back. See [`.env.example`](../.env.example) for the full commented template and the README gateway sections for message handling.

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

`systemd` reads `EnvironmentFile` as root before dropping privileges. The file still contains a secret: keep it `0600` and outside Git. A placeholder is not a working key; `.env.example`'s placeholder is rejected at startup, while another placeholder can pass startup and fail later with a provider error.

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
| `daemon_failed` | error | `code`, optional `reason` for schedule configuration errors; followed by exit code `1` |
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

## 4. SQLite backup, restore, and retention

### What is stored and what survives

The SQLite database at `TACET_DB_PATH` (default `.tacet/tacet.sqlite`) contains schema version 4: `sessions`, permanent `messages` (`system`, `user`, `assistant` only), `archived_turns` (out-of-context tool archives), `settings`, `scheduler_jobs`, `scheduler_runs`, `daily_session_usage`, `turn_metrics` (safe completed-turn metric summaries, cascading with the session), and `task_runs` (persisted `tacet task` and API task-run states). SQLite uses its default rollback journal mode, not WAL. The database contains conversation text, archived tool payloads and task reports, so treat it and all backups as sensitive: owner-only permissions, never public, and never committed. API keys and the write API bearer token are not stored in the database; the store rejects secret-like setting keys, and the token lives only in its owner-only file or process environment.

Bounded retention applies automatically inside the same transaction as each write:

- **32 sessions** maximum. When a new session exceeds the cap, the oldest sessions by `updated_at` (then `id`) are evicted, protecting the freshly created session. Eviction cascades to their messages, archived turns, daily usage, and turn metrics.
- **32 archived turns per session** maximum, evicting oldest by `turn_index`, while keeping the freshly appended archive.
- **8 MiB of serialized archived-turn JSON per session** maximum, evicting oldest archives until both the count and byte caps fit. An individual archived turn whose serialized payload exceeds 8 MiB is rejected with `archive_too_large` before writing, and the whole turn rolls back so no partial session or message is persisted.
- **200 turn metrics entries and 1 MiB of serialized metrics JSON per session** maximum, evicting oldest by `turn_index` (then insertion order) while keeping the freshly appended metrics row; zero limits are rejected.
- **Scheduler run history** is capped at 256 entries and 64 KiB across all jobs. Daily usage is kept per session for the current UTC day.

The in-memory `OutputVault` is bounded and is not persisted; raw vaulted tool outputs do not survive a restart. Old turns older than retention are gone from the database and cannot be recovered from a later backup. If you need longer history, schedule backups before it is evicted.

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

Never swap the database or restore files while the daemon is running. Restore while it is cleanly stopped:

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

Restoring a backup rolls the database back to the backup point: turns completed after it are lost, along with newer persisted turn metrics, scheduler history, and daily usage counters. Archived tool payloads and turn metrics beyond retention were already gone when the backup was taken. The daemon opens the restored database, applies any pending additive schema migrations (for example v1 or v2 to v3), fails startup with `store_error` if the backup schema is newer than the binary supports, and reinitializes health and scheduler state. Overdue scheduled jobs catch up at most once as described above.

## 5. Troubleshooting

### Socket path, permissions, or stale socket

- **Connection refused or socket missing:** the daemon is not running, is still starting, or the client uses a different `TACET_DAEMON_SOCKET`. Check `systemctl status tacet-daemon`, the stderr logs, and `test -S /run/tacet/daemon.sock`. Under systemd, `/run/tacet` is created by `RuntimeDirectory`; without systemd, create the socket directory yourself with mode `0700` owned by the daemon user.
- **Permission denied:** the socket is always created `0600` and the parent directory is `0700`. Clients and gateways must run as the same user as the daemon (or the monitoring client must be privileged). Do not `chmod 0666` the socket. A gateway running under another systemd unit should use `User=tacet` (or connect through a privileged proxy); a different group does not help a `0600` socket.
- **Stale socket after crash or `kill -9`:** the health file may still show `ready` or `busy` and the socket file remains. On startup the daemon detects an existing Unix socket with no listener, removes it, and binds a fresh `0600` socket. If an old daemon is still serving that socket, startup fails with `socket_in_use` and leaves it alone. If the path is a regular file or symlink instead of a socket, startup fails with `invalid_socket_path`. Only delete `/run/tacet/daemon.sock` manually after confirming the daemon is stopped and the path is a stale socket; then restart the service.

### Missing API key or bad configuration

Startup failures log `daemon_failed` and exit `1`:

```json
{"code":"missing_api_key","event":"daemon_failed","level":"error"}
```

The daemon does not print the key or prompt for it. Check that `TACET_API_KEY` is set in the process environment or `.env`/`EnvironmentFile`, is not empty or whitespace, and does not contain the `.env.example` placeholder marker `colle_ta_cle`. Note that another placeholder, such as `your_api_key_here`, passes startup and fails later at the provider with `provider_error`. Fix the file permissions (`0600`) without pasting the key into logs or chat, and remember that process environment variables override `.env`; under systemd edit `/etc/tacet/tacet.env` and run `sudo systemctl restart tacet-daemon`. For `invalid_schedule_config`, the log includes a `reason` pointing to the malformed job or cron expression.

### Provider errors

A provider failure returns a structured turn error and increments `turns_failed` without stopping the daemon:

```json
{"ok":false,"op":"turn","session_id":"demo","error":{"code":"provider_error","message":"..."}}
```

Check `TACET_API_BASE_URL` (the base URL must include the API version path expected by the provider), `TACET_MODEL`, key validity and quota, and connectivity/DNS/TLS from the host. The error message may include the upstream HTTP status and response body; logs never include the key. Failed turns write no messages, archive, or usage. Retry after fixing configuration or upstream availability. If a turn is refused with `session_limit_exceeded`, wait for the UTC day to reset or raise/disable the relevant daily cap and restart; counters are persisted.

### Disk full or failed backup

Symptoms include startup `daemon_failed` with `store_error` or `io_error`, turns failing with `persistence_error`, logs `health_write_failed` or `turn_failed`, or `sqlite3` exiting non-zero during backup.

- Free space on the filesystem holding the database and socket/health files (`df -h /var/lib/tacet /run/tacet`). The daemon's store writes inside one transaction, so a failed turn rolls back and leaves no partial messages, archive, or daily usage.
- If a backup command fails, remove any partial `.tmp` file, verify free space for a copy roughly the size of the database, and retry using a unique destination. Do not delete the live database or its `-journal` file while the daemon is running.
- If the health file cannot be written, the daemon logs `health_write_failed`; turns may fail with `internal_error` or `persistence_error` depending on where the write fails. Restore write permissions and disk space for the health path and data directory, then restart if the process cannot recover.
- An oversized single archived turn logs `archive_too_large` and is rejected before any write; split the work into smaller turns or lower tool output size if this recurs.

### Graceful versus forced shutdown and restart behavior

- **First `SIGTERM` or `SIGINT`:** the daemon stops accepting new connections and scheduling new runs, enters `shutting_down`, waits for in-flight turns and connections to finish and persist, up to `TACET_DAEMON_SHUTDOWN_GRACE_SECS` (default `10`), then writes health `stopped`, removes the socket, logs `daemon_stopped`, and exits `0`. The systemd `TimeoutStopSec` should exceed this grace period so the daemon's own bound triggers first.
- **Second signal during shutdown:** tasks are aborted, health is written `stopped`, the socket is removed, `daemon_shutdown_forced` is logged with `reason: second_signal`, and the process exits non-zero. An aborted turn may not be persisted, but the store's transaction prevents partial writes.
- **Grace period expires:** the same forced shutdown happens with `reason: grace_expired` and non-zero exit (`shutdown_grace_expired` in startup/shutdown failure logs). Increase `TACET_DAEMON_SHUTDOWN_GRACE_SECS` (and `TimeoutStopSec`) if legitimate turns routinely need longer.
- **After any restart or crash:** SQLite sessions, messages within retention, archived turns within retention, daily usage, scheduler job state, and processed gateway state files remain. The in-memory vault is empty, health counters (`turns_completed`, `turns_failed`) and `pid`/`started_at` reset, and health goes `starting` then `ready`. An interrupted turn is absent if it was not committed; no partial turn exists. A stale socket is cleaned as described above. Scheduled overdue jobs catch up at most once and never repeat a completed period; malformed schedule files still prevent startup until fixed.

### Related documents

- [Installation guide](INSTALL.md) and [guide d'installation](INSTALL.fr.md) for the Linux install script, systemd user service and local web panel
- [README](../README.md) and [README.fr.md](../README.fr.md) for architecture, local HTTP API routes, token setup and gateway behavior
- [Tacet desktop dashboard](../README.md#tacet-desktop-dashboard) for the read-only loopback Tauri UI, its prerequisites and `TACET_DASHBOARD_API_URL`
- [Local web control panel](../README.md#local-web-control-panel) for the embedded browser UI served by the daemon, its token setup and views
- [ARCHITECTURE.md](../ARCHITECTURE.md) for the four Golden Rules
- [`.env.example`](../.env.example) for the commented variable template
