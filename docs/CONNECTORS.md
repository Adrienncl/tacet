# Everyday Connectors (MCP & Skills)

> 🇫🇷 **Version française** : [docs/CONNECTORS.fr.md](CONNECTORS.fr.md)

Tacet is an everyday personal AI assistant first. The starter packs under `templates/connectors/` give you ready-to-use, privacy-safe templates for **Email**, **Calendar**, and **Local Files** built on Tacet's stdio MCP client (`.tacet/mcp.json`) and on-demand workspace skills (`.tacet/skills/*.md`).

All examples use synthetic placeholders (`example.com`, `your_token_here`, `./documents`). Never commit `.tacet/`, real tokens, personal emails, or absolute home directory paths.

---

## Available Starter Packs

| Connector | Directory | Network Policy | Timeout / Response Cap | Human Approval Required For |
|---|---|---|---|---|
| **Email** | `templates/connectors/email/` | `"host"` (explicit opt-in, counted in network quota) | `15 000 ms` / `256 KiB` | Sending, replying, forwarding, bulk-archiving, deleting |
| **Calendar** | `templates/connectors/calendar/` | `"host"` (explicit opt-in, counted in network quota) | `15 000 ms` / `128 KiB` | Creating, rescheduling, editing, responding, cancelling events |
| **Local Files** | `templates/connectors/files/` | `"none"` (offline via `bwrap --unshare-net`) | `10 000 ms` / `256 KiB` | Moving, renaming, overwriting, deleting files or folders |

Each pack contains two files:
- `mcp.json` — a strict `.tacet/mcp.json` configuration validated by `tacet_tools::load_mcp_config`.
- `<connector>-assistant.md` — an on-demand skill loaded via `read_skill` from `.tacet/skills/`.

---

## Guided Activation in the UI & Daemon API

The **Memory & Tools** view includes a guided three-step connector flow: choose a template (**Email**, **Calendar**, **Local Files**, or a **custom MCP server**), fill the guided fields and target teammate, review the summary, then activate. Active bindings show their agent, network policy, credential field names (never values), status, a **Check** action, and a one-click **Revoke** button.

Daemon endpoints (all write routes require the normal Bearer token or paired session cookie; Tauri IPC exposes the same commands):

| Method & Path | Purpose |
|---|---|
| `GET /v1/connectors` | List connector templates and active agent bindings (secret-free). |
| `GET /v1/connectors/{id}` | Check one binding, its isolated file, and executable availability (`active`, `missing_binary`, `missing`, `invalid`). |
| `POST /v1/connectors` | Guided activation: `{template, agent, name?, config, credentials}`. |
| `DELETE /v1/connectors/{id}` | One-click revoke: deletes metadata and the isolated per-agent credential file. |

Isolation guarantees:
- Each binding writes its own MCP config under `.tacet/connectors/agents/<agent>/<name>.json` with owner-only `0600` permissions (directory `0700`). One agent's tools and credentials are never loaded for another agent or unattributed turns.
- Custom MCP connectors map `credentials` to isolated child-process environment variables; `network` defaults to `"none"` under `bwrap --unshare-net`.
- Credential values are never returned by API responses, emitted over SSE, or written to audit logs; audit entries only record template, name, agent and credential field names.

---

## Quick Start

### 1. List and install connectors with the CLI (recommended)

All starter packs are embedded inside the `tacet` binary, so these commands work from any workspace directory:

```bash
# Inspect available starter packs, network policies, and local install status
tacet connectors list

# Install a single connector into ./.tacet/
tacet connectors install files

# Combine multiple connectors safely (merges into .tacet/mcp.json without clobbering existing servers)
tacet connectors install email
tacet connectors install calendar
```

Useful flags:
- `--dir <path>` — target a specific workspace directory instead of `.`.
- `--force` — overwrite an existing skill file or MCP server entry of the same name (refused by default to protect local edits).

After installing **Email** or **Calendar**, edit `.tacet/mcp.json` locally to replace the synthetic placeholders (`imap.example.com`, `smtp.example.com`, `caldav.example.com`, `assistant@example.com`, `your_token_here`). Secret tokens are stored in `env` (`TACET_EMAIL_TOKEN`, `TACET_CALENDAR_TOKEN`) and never passed on command-line argv. All three packs use the built-in `tacet mcp <files|email|calendar>` stdio servers out of the box. On Unix, `tacet connectors install` automatically sets `.tacet/mcp.json` to `0600` (owner-only).

### 2. Manual installation (reference)

If you prefer copying templates manually from a repository checkout:

```bash
mkdir -p .tacet/skills
cp templates/connectors/files/mcp.json .tacet/mcp.json
cp templates/connectors/files/files-assistant.md .tacet/skills/
chmod 600 .tacet/mcp.json
```

Tacet reads a single `.tacet/mcp.json` file with a top-level `mcpServers` map. When combining Email, Calendar, and Local Files (either via `tacet connectors install` or manually), the merged configuration looks like this:

```json
{
  "mcpServers": {
    "email": {
      "command": "tacet",
      "args": ["mcp", "email", "--imap-host", "imap.example.com", "--smtp-host", "smtp.example.com", "--account", "assistant@example.com", "--read-only-default"],
      "env": {
        "TACET_EMAIL_TOKEN": "your_token_here"
      },
      "timeout_ms": 15000,
      "network": "host",
      "max_response_bytes": 262144
    },
    "calendar": {
      "command": "tacet",
      "args": ["mcp", "calendar", "--caldav-url", "https://caldav.example.com/dav/assistant@example.com/", "--timezone", "UTC", "--read-only-default"],
      "env": {
        "TACET_CALENDAR_TOKEN": "your_token_here"
      },
      "timeout_ms": 15000,
      "network": "host",
      "max_response_bytes": 131072
    },
    "files": {
      "command": "tacet",
      "args": ["mcp", "files", "--root", "./documents", "--read-only-default"],
      "timeout_ms": 10000,
      "network": "none",
      "max_response_bytes": 262144
    }
  }
}
```

Then copy all three skills into `.tacet/skills/`:

```bash
cp templates/connectors/email/email-assistant.md .tacet/skills/
cp templates/connectors/calendar/calendar-assistant.md .tacet/skills/
cp templates/connectors/files/files-assistant.md .tacet/skills/
```

When Tacet starts a session, it exposes only the short skill names and one-line summaries in context; the full skill Markdown is loaded on demand through `read_skill` and bounded by `OutputVault`.

---

## Security, Sandbox & Approval Guardrails

### Strict MCP Config Schema

`tacet_tools::load_mcp_config` enforces `#[serde(deny_unknown_fields)]` on both the root object (`mcpServers`) and every server entry. Allowed server fields are:

- `command` (required, non-empty string): executable to spawn over stdio JSON-RPC 2.0.
- `args` (optional string array): command-line arguments.
- `env` (optional object map): explicit child environment variables (valid keys match `[A-Za-z_][A-Za-z0-9_]*`, max 64 entries, 16 KiB value cap); merged into the sanitized sandbox environment.
- `timeout_ms` (optional integer, default `10000`, max `120000`): per-request timeout in milliseconds.
- `network` (optional enum, default `"none"`): `"none"` or `"host"`.
- `max_response_bytes` (optional integer, default `262144`, max `4194304`): hard byte cap per tool call response.

Discovered tools are registered as `mcp__<server>__<tool>` (for example `mcp__email__list_messages` or `mcp__files__search`) and every tool output passes through `enforce_output_budget` and `OutputVault`.

### Network Isolation (`bwrap --unshare-net`)

- **`network: "none"` (default — used by `files`)**: Tacet spawns the MCP server inside Bubblewrap (`bwrap --unshare-net`). If `bwrap` is unavailable, Tacet **fails closed** and refuses to start the server rather than silently granting network access.
- **`network: "host"` (explicit opt-in — used by `email` and `calendar`)**: required only for servers that must talk to remote IMAP/SMTP or CalDAV endpoints. Every call to a `network: "host"` MCP tool is counted against the per-turn `TACET_MAX_NETWORK_CALLS` anti-loop quota.

### Human-in-the-Loop Approvals

Skill instructions alone are a first layer; enforce mutating actions at the tool-permission layer as well:

1. Configure `.tacet/permissions.json` so read-only MCP tools (such as `mcp__email__list_*`, `mcp__calendar__list_*`, `mcp__files__search`) are allowed while mutating tools (such as `mcp__email__send_*`, `mcp__calendar__create_*`, `mcp__files__delete_*`) require interactive approval (`ask`) or are denied by default.
2. When an approval-gated tool is invoked, Tacet pauses and sends an approval request to the CLI, web panel, or desktop app (with a bounded timeout and deny-by-default fallback).
3. Review the exact recipients, dates, or file paths before approving.

### Credential Hygiene

- `.tacet/` is gitignored by default. Never force-add `.tacet/mcp.json` to Git.
- Keep `.tacet/mcp.json` owner-only (`chmod 600 .tacet/mcp.json`).
- Prefer dedicated app passwords or narrowly scoped read/draft tokens over primary account passwords.

---

## Customizing Connectors

- **Swap the MCP server binary**: any stdio JSON-RPC 2.0 MCP server works. Replace `command` and `args` with your preferred local binary or launcher (for example an IMAP/CalDAV/filesystem MCP server installed on your machine).
- **Adjust bounds**: keep `timeout_ms` and `max_response_bytes` as small as practical for your workflow; Tacet rejects values above `120000` ms or `4194304` bytes.
- **Tailor skills**: edit your local copies in `.tacet/skills/` to add folder naming conventions, preferred working hours/timezones, or VIP sender rules while keeping the human approval gate intact.
