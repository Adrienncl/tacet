# Tacet v1.0 — Phase 2 & Jalon Réel Validation Runbook

This runbook defines the repeatable validation procedure, objective pass/fail criteria, evidence artifacts, and incident rules for closing **v1.0 Phase 2** (real-world validation of Lots **D, C, E, F, G, H, I/J**) and **Phase 3** (**Jalon Réel**: 10 cumulative criteria including 7 consecutive calendar days of real usage) from [ROADMAP.md](../ROADMAP.md).

Companion script: [scripts/preflight-v1.sh](../scripts/preflight-v1.sh).

> [!IMPORTANT]
> **Privacy & Evidence Hygiene**: Never include `.env`, `.tacet/api-token`, pairing codes, `tacet_session` cookies, private IPv4 addresses, personal home paths, personal emails, or real private hostnames in screenshots, logs, PR comments, or archived evidence bundles. Always run `sh scripts/privacy-guard.sh` before sharing or committing any artifact.

---

## 1. Host Preflight & Execution Order

Before starting Phase 2 on the target Linux VPS/host, run the host preflight script:

```bash
# Standard host readiness check (sandbox, systemd --user, gh, CLI drivers, Tailscale, privacy-guard)
./scripts/preflight-v1.sh

# Full security preflight including the 5-scenario attack suite with mandatory bwrap --unshare-net probe
./scripts/preflight-v1.sh --run-attack-suite
```

### Recommended Execution Order

Follow the dependency graph in [ROADMAP.md](../ROADMAP.md):

1. **Preflight** — `./scripts/preflight-v1.sh --run-attack-suite` passes with `0 failed` and zero skipped `bwrap` probes.
2. **Lot D** — Clean VPS commissioning (install, `tacet init` without API key, systemd user service, reboot survival, autonomous task, audit, cancellation).
3. **Lot I/J** — Re-run attack suite on target VPS, verify health-check timer, `tacet update` + `--rollback`, SQLite backup & `tacet restore`.
4. **Lot E** — Real-world access from PC + iPhone (Safari/Brave PWA) + Android (Chrome PWA) over Tailscale Serve HTTPS (4G and Wi-Fi).
5. **Lot F** — Proactive GitHub triggers (`ready` issue wake-up, bounded red-CI retries, PR comment replies, deduplication).
6. **Lot G** — Multi-model agent collaboration (2 distinct subscriptions/models, e.g., DeepSeek + Gemini) visible from phone.
7. **Lot H** — Long-term memory (rule recalled after 5 sessions), exact crash/reboot continuity, bounded archive search/summary, full purge.
8. **Lot C** — 5 consecutive `ready` issues → PRs → green CI + cross-model reviewer → human **Valider** merge only.
9. **Phase 3: Jalon Réel** — 7 consecutive calendar days of real usage covering all 10 cumulative criteria.
10. **v1.0 Release Tag** — Maintainer decision to bump version and publish `v1.0` binaries and `SHA256SUMS`.

---

## 2. Blocking Incident vs. Non-Blocking Observation

This section resolves **Open Point #1** in [ROADMAP.md](../ROADMAP.md) by defining what resets the **7-day Jalon Réel counter** versus what is logged as a non-blocking observation.

### 2.1 Blocking Incident (RESETS the 7-day counter to Day 0)

Any single occurrence of the following during the 7-day window is a **blocking incident**:

1. **Security, Sandbox, or Isolation Breach**
   - Any sandbox escape, `bwrap --unshare-net` bypass, or skipped `bwrap` probe on the target host.
   - Any secret, API key, bearer token, pairing code, or `tacet_session` cookie leaked into logs, audit entries, SSE streams, JSON task reports, or GitHub issues/PRs.
   - Any tool execution bypassing `.tacet/permissions.json` (daemon or strict per-agent/role rules) or executing a mutating tool without human approval when interactive approvals are enabled.
   - Any non-loopback daemon bind or unintended public port exposure outside private Tailscale Serve.
2. **Git or Governance Invariant Violation**
   - Any unrequested push, push to `main`, force-push, or automatic PR merge without an explicit human **Valider** click.
   - A cross-model review that silently runs on the same driver or same model as the author.
3. **Uncontrolled Loop or Budget Breach**
   - Exceeding configured caps (`TACET_TASK_MAX_TOKENS_PER_TASK`, `TACET_TASK_MAX_TOKENS_PER_DAY`, `TACET_TASK_MAX_RUNS_PER_DAY`, `TACET_MAX_TURN_SECS`, `TACET_MAX_NETWORK_CALLS`, `TACET_MAX_RETRIES`) without stopping cleanly via typed `TACET_BUDGET_EXCEEDED` / `task_budget_exceeded`.
   - Retry-looping on a CLI subscription quota/rate-limit error instead of halting cleanly and marking the task/subscription for resume after reset.
4. **Daemon or Data Integrity Failure**
   - Unrecoverable daemon crash, hung daemon failing `scripts/healthcheck.sh`, or failure to recover automatically via `systemd --user` after host reboot.
   - SQLite corruption, lost session/task state across restart, or audit hash-chain verification failure (`GET /v1/audit/integrity` returning `"valid": false`).
   - Failed `tacet update`, failed `tacet update --rollback`, or failed `tacet restore` causing data or session loss.
5. **Control-Plane Loss**
   - Inability to control the daemon from PC/mobile over Tailscale HTTPS due to a Tacet bug (broken pairing/cookies, broken SSE, unresponsive UI).
   - Failure of **Arrêt d'urgence**, per-agent stop, or team stop to terminate in-flight turns and driver child process groups.
   - Failure of interactive mobile tool approval (**Approuver** / **Refuser**) or timeout deny-by-default.
6. **Harness Eval Regression**
   - Any harness modification that fails `tacet eval` against `config/eval-thresholds.json`.

**Reset rule**: When a blocking incident occurs, stop the 7-day clock immediately, open a focused fix issue/PR, verify the fix with full CI + `./scripts/preflight-v1.sh --run-attack-suite` on the target host, and restart the 7-day window from **Day 1**.

### 2.2 Non-Blocking Observation (Logged, Does NOT Reset Counter)

The following events must be recorded in the daily validation log but do **not** reset the 7-day counter:

- **Expected subscription quota exhaustion**: A CLI reports a rate/usage limit, Tacet stops the task cleanly, records the quota-exhausted state without retry-looping, and resumes cleanly after reset (while other connected subscriptions remain usable).
- **Transient external hiccups**: Temporary upstream provider 5xx/timeouts, GitHub API hiccups, or mobile 4G↔Wi-Fi handoffs that recover cleanly without data loss, duplicate tasks, or orphaned child processes.
- **Intentional guardrail refusals**: Clean rejections caused by dry-run mode, branch locks (`.tacet/locks/`), strict agent permissions, approval timeout (deny-by-default), or daily/per-task budget caps.
- **Minor cosmetic / UX roughness**: Non-blocking visual or copy issues that do not impair chat, task launch, tool approval, **Valider**, or **Arrêt d'urgence** (file as post-v1.0 issues).
- **Planned validation drills**: Deliberate host reboots, `tacet update` + `--rollback` drills, or `tacet restore` drills executed as part of the runbook.

---

## 3. Phase 2 Validation Checklists (Lots D, C, E, F, G, H, I/J)

Every lot below is closed only when **all pass criteria** are met and **all required evidence artifacts** are archived (outside Git).

### 3.1 Lot D — Clean Host Commissioning

- **Procedure**:
  1. Provision a clean Linux VPS/host (no prior `.tacet/`, no `TACET_API_KEY`).
  2. Time the full setup (`scripts/install.sh` or prebuilt release archive) and verify completion in `< 10 min`.
  3. Authenticate at least two subscription CLIs (e.g., `claude`, `codex`, `agy`, `opencode`) and `gh auth login`.
  4. Run `tacet init` and confirm it detects authenticated CLIs first (no API key required) and sets `dry_run: true` by default.
  5. Enable and start `tacet-daemon` via `systemctl --user enable --now tacet-daemon` (with `loginctl enable-linger` if headless).
  6. Run `./scripts/healthcheck.sh` and `GET /v1/audit/integrity`.
  7. Reboot the host (`sudo reboot`), confirm `tacet-daemon` restarts automatically and `./scripts/healthcheck.sh` returns `ok: daemon is ready`.
  8. Launch one autonomous task via a subscription driver (without API key), inspect the audit log, then test cancellation (**Arrêt d'urgence** or interrupt) and verify no orphaned driver child processes remain.
- **Pass Criteria**:
  - Clean install completes in `< 10 min`.
  - `tacet init` succeeds with zero API keys configured.
  - Service survives reboot automatically; healthcheck passes.
  - Task runs via subscription driver, audit log is readable and integrity-valid, cancellation kills the full process tree.
- **Fail Criteria**:
  - Install requires manual undocumented fixes or API key fallback; daemon fails to start after reboot; orphaned child processes survive cancellation.
- **Evidence Artifacts**:
  - Timed install + `tacet init --json` output (redacted).
  - Post-reboot `systemctl --user status tacet-daemon` + `./scripts/healthcheck.sh` output.
  - `tacet-audit-export.json` (`GET /v1/audit/export`) and `GET /v1/audit/integrity` JSON (`"valid": true`).

### 3.2 Lot I/J — Security Attack Suite & Operations on Target VPS

- **Procedure**:
  1. Run `./scripts/preflight-v1.sh --run-attack-suite` on the target VPS.
  2. Verify all 5 scenarios in `crates/tacet-tools/tests/attack_bench.rs` pass with `TACET_REQUIRE_BWRAP_PROBE=1` and **zero** skip messages.
  3. Enable the health-check user timer (`deploy/tacet-healthcheck.timer`) and verify scheduled executions.
  4. Run `tacet update --check`, then perform a real `tacet update` + daemon restart + session check, followed by `tacet update --rollback` + daemon restart + session check.
  5. Verify SQLite pre-migration/pre-restore backup creation and execute a `tacet restore` drill on a test copy or verified backup.
  6. Confirm `ss -tlnp` shows `tacet-daemon` bound strictly to `127.0.0.1:7878` (never `0.0.0.0` or `::`).
- **Pass Criteria**:
  - Attack suite: 5/5 passed, 0 skipped, network probe genuinely blocked by `bwrap --unshare-net`.
  - `tacet update` and `--rollback` preserve all sessions, audit rows, and `.env`/`.tacet/` data.
  - `tacet restore` restores cleanly and `GET /v1/audit/integrity` remains `"valid": true`.
  - Loopback-only bind confirmed; `sh scripts/privacy-guard.sh` passes.
- **Fail Criteria**:
  - Any attack scenario skipped or failed; any data/session loss on update/rollback/restore; non-loopback bind.
- **Evidence Artifacts**:
  - Full log of `./scripts/preflight-v1.sh --run-attack-suite`.
  - `tacet update` / `--rollback` / `tacet restore` command transcripts.
  - `ss -tlnp` snippet (loopback only) and health-check timer journal snippet.

### 3.3 Lot E — Real-World Access (PC + iPhone + Android)

- **Procedure**:
  1. Configure `Tailscale Serve` HTTPS proxying to `127.0.0.1:7878` and set `TACET_DAEMON_API_PUBLIC_URL=https://<tailnet-host>`.
  2. Pair three clients using single-use pairing codes (`POST /v1/auth/pairing-codes` → panel **S'appairer**):
     - PC desktop browser
     - iPhone (Safari / Brave) installed as standalone PWA on home screen
     - Android (Chrome) installed as standalone PWA on home screen
  3. Test both **Wi-Fi** and **mobile 4G** (Tailnet relay) on iPhone and Android:
     - Verify `tacet_session` cookie has `HttpOnly; SameSite=Strict; Secure`.
     - Stream a chat turn over SSE; interrupt a turn.
     - Open the Tasks view directly via the PWA shortcut `/?action=new-task` (or the Tasks navigation tab) and launch a task.
     - Trigger a mutating tool and test **Approbations d'outils** from the phone: approve one, deny one, and let one expire (verify deny-by-default).
     - Test session list and revoking a single device session via `GET /v1/auth/sessions` and `POST /v1/auth/sessions/revoke` (and logout from Settings).
     - Test Telegram/Discord notifications (task finished, PR ready, failure/budget, emergency stop) and confirm gateways are strictly read-only.
     - Confirm zero public internet exposure (port 7878 unreachable from outside Tailnet).
- **Pass Criteria**:
  - Standalone PWA works on iPhone + Android in both 4G and Wi-Fi; SSE streams smoothly.
  - Pairing, cookie flags, session revocation, lockout after failed attempts, mobile tool approval, and notifications all behave as specified.
  - Zero public port exposure.
- **Fail Criteria**:
  - PWA fails to install or load over Tailscale HTTPS; SSE stalls in 4G; bearer token stored in browser; approval timeout allows execution; Telegram/Discord accepts writes.
- **Evidence Artifacts**:
  - Redacted screenshots of PWA home-screen icon + Chat/Approvals/Tasks views on iPhone, Android, and PC.
  - Redacted notification screenshot (Telegram or Discord).
  - Audit export showing `tool_approval_requested`, `tool_approval_approved`, `tool_approval_denied`, `tool_approval_expired`.

### 3.4 Lot F — Proactivity & Triggers

- **Procedure**:
  1. Configure `.tacet/triggers.json` with rules for `ready` issues, red CI retries (bounded to `N`), and PR comments.
  2. Run `tacet triggers status`, `tacet triggers poll`, and `tacet triggers run`.
  3. Label a test issue `ready` and confirm Tacet wakes up automatically without manual launch.
  4. Re-poll the same event and confirm deduplication prevents duplicate tasks.
  5. Trigger a failing CI check on a PR and confirm bounded retry stops after at most `N` attempts.
  6. Post a PR comment and confirm the configured agent/session responds per policy.
- **Pass Criteria**:
  - `ready` issue triggers a task automatically; red CI retries at most `N` times; PR comment handled per rule; zero duplicate runs; every trigger action recorded in audit.
- **Fail Criteria**:
  - Duplicate task created for same event; unbounded CI retry loop; missing audit trace.
- **Evidence Artifacts**:
  - `tacet triggers status` output, audit export showing trigger wake-ups and bounded stop, and link to triggered PR/comment.

### 3.5 Lot G — Multi-Model Agent Collaboration

- **Procedure**:
  1. Configure at least two distinct agent profiles in `.tacet/agents/*.json` on different subscriptions/drivers/models (e.g., `dev` on DeepSeek/opencode + `reviewer` on Gemini/agy) with strict per-agent/role rules in `.tacet/permissions.json`.
  2. Run a collaborative workflow on an issue: author agent implements in its isolated worktree; reviewer agent (distinct driver and model) reviews via artifact/report without polluting author context.
  3. Launch two concurrent tasks on different branches and verify branch locks (`.tacet/locks/`), shared Cargo target cache (`.tacet/cargo-target`), and bounded `TACET_MAX_BUILD_JOBS`.
  4. Verify `GET /v1/team` and the mobile **Équipe** view display live status, per-agent daily usage (`daily_agent_usage`), and remaining quota budget.
  5. Test per-agent **Arrêter** (`POST /v1/agents/{name}/stop`) and confirm the other agent continues unaffected; then test global team stop.
- **Pass Criteria**:
  - Author and reviewer run on distinct subscriptions/models without collisions; cross-model guard rejects same-driver/same-model review.
  - Per-agent quotas and usage are tracked and visible from the phone.
  - Per-agent stop isolates cancellation to the targeted agent only.
- **Fail Criteria**:
  - Worktree/branch collision; same-model review accepted; quota unbounded; per-agent stop kills unrelated agents.
- **Evidence Artifacts**:
  - `GET /v1/team` JSON snapshot (redacted), mobile screenshot of **Équipe** view, PR link showing author + cross-model review, and audit export with `agent_stop` / `team_stop`.

### 3.6 Lot H — Long-Term Memory & Continuity

- **Procedure**:
  1. Record a repository rule in long-term memory (via panel or `/v1/memory`).
  2. Run 5 separate sessions and verify on session 6 that the agent recalls and applies the rule.
  3. Start a multi-step task, simulate a crash/reboot mid-task, restart the daemon, and verify state persistence (`orphaned_task_runs_failed` or clean resume without losing prior progress/diff).
  4. Query past sessions with `tacet archive search` / `tacet archive summary` and via panel `GET /v1/archive/search` & `GET /v1/sessions/{id}/summary` (verify bounded text-only output, no raw tool payloads).
  5. Purge memory (`POST /v1/memory/purge` or panel purge) and verify subsequent sessions no longer see the purged rule.
- **Pass Criteria**:
  - Rule recalled across 5+ sessions; crash/reboot continuity verified; bounded archive search/summary works in CLI and panel; purge completely removes memory entries.
- **Fail Criteria**:
  - Memory lost across restarts; raw tool payloads leak into `SessionHistory` or summaries; purged entries reappear.
- **Evidence Artifacts**:
  - Session 6 transcript snippet demonstrating rule recall, archive search/summary outputs, and audit export showing `memory_*` create and purge events.

### 3.7 Lot C — Autonomous Issue → PR Loop (5 Consecutive `ready` Issues)

- **Procedure**:
  1. Queue 5 real `ready` issues sequentially via subscription driver(s) (no API key).
  2. Confirm `tacet init --no-dry-run` is explicitly set in the daemon working directory before allowing push/PR creation.
  3. For each of the 5 issues:
     - Agent runs in isolated worktree/branch, executes `cargo fmt --check`, `clippy`, `test`, commits, and opens a linked PR (`Closes #<N>`).
     - GitHub Actions CI passes (`privacy-guard`, `fmt`, `clippy`, `test`).
     - Cross-model reviewer agent approves the PR.
     - Human clicks **Valider** in the panel (PC or phone) to merge.
  4. Verify `main` was never directly committed or pushed to, and no task exceeded `TACET_TASK_MAX_TOKENS_PER_TASK` or daily caps.
- **Pass Criteria**:
  - 5/5 consecutive `ready` issues produce clean linked PRs with green CI + cross-model approval, merged exclusively via human **Valider**, zero cap overruns, zero touches to `main`.
- **Fail Criteria**:
  - Any automatic merge without **Valider**, any direct push to `main`, any budget overrun without typed stop, or any unhandled crash breaking the queue.
- **Evidence Artifacts**:
  - List of the 5 PR URLs + commit SHAs + reviewer model identifiers.
  - `GET /v1/planning` and `GET /v1/team` quota/token totals for the campaign.
  - `tacet-audit-export.json` covering all 5 runs and human validations.

---

## 4. Phase 3: Jalon Réel — 10 Cumulative Criteria Matrix

All 10 criteria from [ROADMAP.md](../ROADMAP.md) must pass cumulatively in real conditions (VPS + PC + iPhone + Android):

| # | Criterion | Pass Criteria | Fail Criteria | Required Evidence Artifacts |
|---|---|---|---|---|
| **1** | **Clean VPS install & reboot survival** | One-command install (`< 10 min`), `tacet init` detects subscription CLI without API key, systemd user service active and survives host reboot. | Requires API key, manual hacks, or fails to recover after reboot. | Install timing log, redacted `tacet init --json`, post-reboot `scripts/healthcheck.sh` output. |
| **2** | **PC + iPhone + Android control via Tailscale HTTPS** | Standalone PWA on iPhone & Android + PC browser over Tailscale HTTPS (4G & Wi-Fi): SSE chat, task launch, tool approvals, **Valider**, **Arrêt d'urgence**. | Broken PWA/SSE in 4G, missing `Secure`/`HttpOnly`/`SameSite=Strict` cookie, or public port exposure. | Redacted screenshots (PC, iPhone, Android), `ss -tlnp` loopback check, approval audit entries. |
| **3** | **Proactive triggers & mobile notifications** | `ready` issue wakes agent automatically; red CI retries bounded (`<= N`); notifications received on phone (read-only Telegram/Discord). | Missed wake-up, duplicate runs, unbounded retries, or write-capable chat gateway. | `tacet triggers status` output, audit export of trigger runs, redacted phone notification screenshot. |
| **4** | **Controlled autonomy (human merge only)** | Issues → PRs with green CI + distinct-model reviewer → merged only after human **Valider**; zero auto-merges, zero pushes to `main`. | Any auto-merge, direct push to `main`, or same-model review. | PR URLs (including 5 consecutive Lot C PRs), CI status, reviewer model record, audit export. |
| **5** | **Multi-subscription & parallel agents** | >= 2 subscriptions and >= 2 distinct-model agents run without collision; quotas respected; clean halt on quota exhaustion + resume after reset. | Branch/worktree collision, quota retry loop, or cross-agent interference. | `GET /v1/team` snapshots, quota exhaustion/resume audit log, multi-model PR evidence. |
| **6** | **Long-term memory & crash/reboot continuity** | Rule learned 5+ sessions ago applied; purge removes all entries; interrupted task recovers cleanly across crash/reboot. | Memory loss, purge leak, or corrupted/lost task state on restart. | Recall transcript, purge audit event, post-restart task state log, archive search/summary output. |
| **7** | **Security & attack suite** | `preflight-v1.sh --run-attack-suite` passes 5/5 with `TACET_REQUIRE_BWRAP_PROBE=1` (0 skips); zero secrets in logs/reports; permissions enforced. | Any attack scenario fails/skips, any secret leak, or permission bypass. | Full `preflight-v1.sh --run-attack-suite` log, `scripts/privacy-guard.sh` pass, `GET /v1/audit/integrity` (`"valid": true`). |
| **8** | **`tacet eval` green baseline** | `tacet eval` passes `config/eval-thresholds.json` with exit code `0`; no harness change regresses thresholds. | Any threshold failure or unmeasured harness/prompt/context change. | `tacet eval` summary output (driver, model, pass rate, tokens/quota, duration — no raw logs committed). |
| **9** | **Distribution, update, rollback & restore** | Prebuilt release (`x86_64`/`aarch64`) + `SHA256SUMS` verified; `tacet update` + `--rollback` preserve sessions; SQLite backup & `tacet restore` verified. | Checksum failure, session/data loss on update/rollback, or failed restore. | `tacet update`, `--rollback`, and `tacet restore` transcripts + post-drill healthcheck & audit integrity. |
| **10** | **7 consecutive calendar days without blocking incident** | 7 uninterrupted days of real daily usage with zero blocking incidents (Section 2.1), readable integrity-verified audit log, and known bounded total quota consumed. | Any blocking incident (resets counter to Day 0), broken audit chain, or untracked/unbounded quota. | Completed 7-day log (Section 5), daily `GET /v1/audit/integrity` + `tacet-audit-export.json`, and 7-day total quota summary. |

---

## 5. 7-Day Jalon Réel Daily Log Template

Keep this log locally (outside Git) during the 7-day run. Capture one snapshot per day using:

```bash
./scripts/healthcheck.sh
curl -sS http://127.0.0.1:7878/v1/audit/integrity
curl -sS http://127.0.0.1:7878/v1/team
curl -sS http://127.0.0.1:7878/v1/planning
curl -sS http://127.0.0.1:7878/v1/audit/export -o "audit-day-N.json"
```

| Day | Date (UTC) | Active Drivers / Subscriptions | Healthcheck & Audit Integrity | Tasks / PRs Completed | Daily Quota / Tokens Consumed (per Driver/Agent) | Blocking Incidents (0 required) | Non-Blocking Observations | Evidence Bundle Ref |
|---|---|---|---|---|---|---|---|---|
| Day 1 | YYYY-MM-DD | | `ready` / `valid: true` | | | 0 | | `day-1/` |
| Day 2 | YYYY-MM-DD | | `ready` / `valid: true` | | | 0 | | `day-2/` |
| Day 3 | YYYY-MM-DD | | `ready` / `valid: true` | | | 0 | | `day-3/` |
| Day 4 | YYYY-MM-DD | | `ready` / `valid: true` | | | 0 | | `day-4/` |
| Day 5 | YYYY-MM-DD | | `ready` / `valid: true` | | | 0 | | `day-5/` |
| Day 6 | YYYY-MM-DD | | `ready` / `valid: true` | | | 0 | | `day-6/` |
| Day 7 | YYYY-MM-DD | | `ready` / `valid: true` | | | 0 | | `day-7/` |

**7-Day Totals**:
- Total tasks completed / PRs merged (human **Valider** only): `___`
- Total quota / tokens consumed per subscription & agent: `___`
- Total blocking incidents: `0` (required to close Jalon Réel)
- Final `GET /v1/audit/integrity`: `"valid": true`
- Final `sh scripts/privacy-guard.sh`: `exit 0`
