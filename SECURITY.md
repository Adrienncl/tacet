# Security & Privacy Policy

Tacet is a local-first autonomous agent harness. This document describes the current security model, how to report a vulnerability privately, and the privacy guarantees enforced by the repository and its CI.

## Supported versions

Tacet is pre-1.0: the workspace currently declares version `0.1.0` and no tagged release binaries or tags exist yet. Security fixes land on the `main` branch. Release tagging and v1.0 decisions remain with the maintainer.

## Reporting a vulnerability

If you discover a security vulnerability in **Tacet** (for example, a command-injection bypass in `run_shell`, an SSRF or origin-check bypass in `http_fetch`, an authentication or loopback-guard bypass in the daemon HTTP API, or accidental secret leakage), please **do not** open a public issue, pull request, or discussion.

Report it privately through GitHub Security Advisories: on the repository page, open **Security -> Report a vulnerability**. Include:

- the affected component or file and the commit you tested;
- reproduction steps or a minimal proof of concept;
- the expected impact and any suggested fix.

Never include real API keys, bot tokens, personal paths, or other live credentials in a report or proof of concept; use synthetic placeholders such as `your_api_key_here` instead. The maintainer will acknowledge the report and coordinate disclosure once a fix is available; please do not publish details before that.

## Security model and scope

- **Local secrets**: provider keys and gateway tokens live in `.env` or the process environment, never in Git, SQLite, structured logs, SSE/event streams, JSON reports, prompts, or audit summaries. `.env.example` and `deploy/tacet.env.example` contain synthetic placeholders only. A shared redactor masks known environment secrets and credential shapes (API keys, bearer tokens, JWTs, private key headers, session cookies) with `[redacted]` before events, logs, task/turn reports and persisted daemon messages are written; audit summaries independently redact secret-like values and bearer tokens before persistence.
- **Agent roles, permissions and approvals**: `.tacet/agents/*.json` profiles carry a role (`dev`, `reviewer`, `ops`), driver/model and optional quota. A reviewer must differ from the author driver and model; cross-model review refuses a same-driver or same-model reviewer before launching a CLI. `.tacet/permissions.json` supports strict `agents` and `roles` allow/deny entries that are independent from the daemon-wide rules; a named agent with no matching entry is denied every tool explicitly (no silent allow-all fallback). The rules are enforced in daemon tool control, task/ask runs and the interactive CLI approval gate. Daemon turns additionally gate mutating tools behind a bounded interactive approval queue (`GET /v1/approvals`, `POST /v1/approvals/{id}/approve|deny`); decisions require a paired panel session cookie (bearer-only is rejected), expire after `TACET_DAEMON_APPROVAL_TIMEOUT_SECS` (default 120 s) and deny by default on timeout, interrupt, shutdown or dropped waiter, with redacted SSE events and audit rows.
- **Secret rotation**: provider API keys, the daemon bearer token, panel session cookies/pairing codes, GitHub CLI credentials and Telegram/Discord bot tokens have documented rotation steps in [docs/OPERATIONS.md](docs/OPERATIONS.md) (revoke the old credential at the provider, update the `0600` file or environment, restart, then re-pair/verify).
- **Daemon API and local panel**: `tacet-daemon` binds loopback only by default (`127.0.0.1:7878`) and rejects non-loopback `Host`/`Origin` values. Write routes require a local bearer token supplied in the `Authorization` header, compared in constant time, and never accepted in URLs or query strings. The token is generated with mode `0600` when no environment token is set. Read routes are read-only and unauthenticated on loopback, and there is no TLS; do not expose the daemon through a proxy or tunnel. The embedded web panel is served from the same origin with a strict Content Security Policy and renders all model, tool, session, and task content as text nodes.
- **Desktop dashboard**: `crates/tacet-dashboard` is a read-only Tauri 2 shell with a strict CSP, capabilities limited to events and window access, and no shell, filesystem, HTTP, or process plugins. It talks only to the loopback daemon and has no authentication of its own; anyone who can reach the loopback port can read its views.
- **Tools**: `run_shell` executes host commands under timeouts and a safety guard, but it is **not** a sandbox. Run Tacet under a dedicated non-root account and do not expose it to untrusted input unattended. The `git` tool is bounded (fixed arguments, timeout, truncated output) but not sandboxed; the `github` tool is bounded and restricted to the repository allowlisted in `TACET_GITHUB_REPO`. Destructive workflow rules still apply. Tool outputs are bounded in Rust and overflow is stored in the in-memory `OutputVault`.
- **CI guard**: `scripts/privacy-guard.sh` checks tracked code, docs, tests and workflow files for forbidden runtime artifacts, personal home paths, token and private-key patterns (provider keys, GitHub/Slack/Stripe/npm/PyPI/Hugging Face tokens, JWTs, Telegram tokens), hardcoded `Authorization: Bearer ...` credentials, session cookies (`tacet_session=...` and `Cookie`/`Set-Cookie` headers), private IPv4 addresses, and non-synthetic email addresses. It reports only paths and line numbers, never matched values. CI runs it in the `Privacy & Secrets Guard` job, and its fixtures are tested with synthetic values in `crates/tacet-cli/tests/privacy_guard.rs`.

## Privacy and zero-secrets guarantees

- `.env` files (except `.env.example`), `.tacet/`, SQLite databases and their journal files, and local logs are gitignored and blocked from tracking by the privacy guard.
- No personal home directory paths, personal email addresses, real API keys or tokens, private IPs, or private keys may enter tracked files, docs, tests, fixtures, workflow files, commit metadata, or PR descriptions.
- Tests and fixtures use synthetic placeholders such as `your_api_key_here`, `example.com`/`.invalid` domains, documentation-test IP ranges, and loopback addresses. CI checks tracked files; reviewers check commit metadata.
- If a real secret or personal datum is ever found, do not rewrite history, force-push, or delete evidence without maintainer approval. Report it privately through the process above and rotate any exposed credential at its provider.

## Repository privacy audit (2026-12-16)

Audited revision: `main` at `9296e7c` (122 tracked files, 125 commits across all refs).

Scope and method:

- Tracked files, docs, tests, fixtures, and workflow files were scanned with the privacy guard patterns plus targeted searches for additional token formats, private IP addresses, private key headers, and email addresses.
- Git history was scanned across all revisions for the same secret, personal-path, and private-IP patterns; all commit author and committer emails were reviewed by domain and shape without printing local parts.
- `.gitignore`, `.env.example`, `deploy/tacet.env.example`, and the README EN/FR links to `SECURITY.md`, `CONTRIBUTING.md`, and `docs/` were checked.

Result: **no real secret or personal datum was found**. Reported counts and locations only:

- No tracked `.env` file (only `.env.example`), `.tacet/` directory, SQLite database, or eval log.
- Only synthetic placeholders appear in tracked files: `your_api_key_here`, `colle_ta_cle_opencode_go_ici`, `your_local_api_token_here`, `your_telegram_bot_token_here`, `your_discord_bot_token_here`, reserved example/test domains, documentation-test IP ranges, and loopback addresses.
- No personal home directory path, private IPv4 address, private key header, or real API token appears in tracked files or history. Commit metadata uses GitHub noreply addresses, synthetic local identities, and one literal non-address placeholder; no personal email address appears.
- One older revision of `crates/tacet-tools/src/github.rs` contained a synthetic sequential `ghp_` test fixture; commit `f1c31a1` replaced it with a concatenated string so the current tree and the guard pass.
- `.env.example` documents optional settings with placeholders only; `.gitignore` covers `.env.*` (except `.env.example`), `.tacet/`, SQLite files and sidecars, and local logs.
