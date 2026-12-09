# Security & Privacy Policy

## Reporting a Vulnerability
If you discover a security vulnerability in **Tacet** (for example, a command-injection bypass in `run_shell`, SSRF in `http_fetch`, or accidental secret leakage), please **do not** open a public issue.

Instead, report it privately via GitHub Security Advisories (**Security -> Report a vulnerability**) on this repository.

## Privacy & Zero-Secrets Guarantee
- Local credentials MUST live exclusively in `.env` (gitignored) and are never read into logs or prompts.
- Local runtime artifacts (`.tacet/`, SQLite databases, eval logs) are gitignored.
- Automated CI (`privacy-guard`) blocks pull requests that introduce tracked `.env` files, personal home directory paths, or common API key patterns.
