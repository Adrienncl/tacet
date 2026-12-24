# Tacet Installation Guide (Linux)

This guide walks through installing Tacet on a Linux machine from a Git checkout: the install script builds and installs the binaries, a systemd user service keeps the daemon running, and the local web panel is ready after the first start. For long-lived service details such as a dedicated system user, logs, health checks, online SQLite backup/restore and troubleshooting, see the [Operations guide](OPERATIONS.md).

Examples use placeholders such as `example.com` and `your_api_key_here`. Never commit real keys, tokens or personal paths.

## 1. Prerequisites

- **Linux** with a POSIX shell (`sh`), Git and coreutils (`mktemp`, `cp`, `mv`, `chmod`).
- **Rust stable toolchain** with Cargo. The install script builds only `tacet-cli` and `tacet-daemon`, so the Tauri desktop libraries are not needed for this install.
- **Optional GitHub CLI (`gh`)**: needed for GitHub issue/PR features; authenticate with `gh auth login`.
- **systemd user manager** for the background service (optional if you run the daemon in the foreground).
- An **OpenAI-compatible API key** and, optionally, a custom base URL or model.

Verify the toolchain with `cargo --version` and `git --version`.

## 2. Install with the script

From the repository root:

```bash
git clone https://github.com/Adrienncl/tacet.git
cd tacet
sh scripts/install.sh --check
sh scripts/install.sh --dry-run
sh scripts/install.sh
```

- `--check` verifies that Cargo is available, the checkout contains both crates, and the install prefix and `$HOME/.tacet` are usable. It builds and writes nothing.
- `--dry-run` prints the planned build, install and directory actions, then exits. It writes nothing.
- A real install runs `cargo build --release -p tacet-cli -p tacet-daemon`, verifies both release binaries exist and are executable, stages them in the prefix and moves them into place. This avoids a partial copy on failure.
- It installs `tacet` and `tacet-daemon` (mode `0755`) into `${TACET_INSTALL_PREFIX:-$HOME/.local/bin}` and creates `$HOME/.tacet` with mode `0700` if it is missing.
- It never reads, copies or prints `.env`, API keys or tokens, and repeated runs are idempotent.

Use a custom prefix when needed:

```bash
TACET_INSTALL_PREFIX="$HOME/bin" sh scripts/install.sh
```

If the install directory is not already on your `PATH`, add it:

```bash
export PATH="$HOME/.local/bin:$PATH"
```

Check the CLI with `tacet --help`, confirm both binaries are installed and executable with `test -x "$HOME/.local/bin/tacet" && test -x "$HOME/.local/bin/tacet-daemon"` (adjust the path if you used a custom prefix), or run `tacet init --check` in a checkout. The daemon takes no `--help` flag: it validates its environment and starts directly.

## 3. Configure the API key, GitHub CLI and `tacet init`

### Interactive CLI and repositories

Inside the repository, copy the environment template, keep it owner-only and replace the placeholder key:

```bash
cp .env.example .env
chmod 600 .env
# edit .env and set TACET_API_KEY to your real key
```

Run the offline environment check and local bootstrap:

```bash
tacet init --check
tacet init
```

`tacet init` creates `.tacet/config.json` with `dry_run=true` by default and keeps `.gitignore` covering `.tacet/` and `.env`. `--json` prints the machine-readable report. While dry-run is active, `tacet task --push` and `tacet task --pr` are refused; opt out explicitly with `tacet init --no-dry-run` in the repository where you want to allow remote mutations. On non-Cargo repositories, `.tacet/config.json` can also carry an optional `checks` array (`[{"name":"lint","program":"npm","args":["run","lint"]}]`) for direct, shell-free checks used by `tacet task`; without `Cargo.toml` and without configured checks, checks are reported as skipped with an explicit reason.

For GitHub features, install `gh` and run `gh auth login`. Missing or unauthenticated `gh` is only a warning in `tacet init`.

### Daemon environment file

The systemd user service reads an owner-only environment file. Start from the template:

```bash
mkdir -p "$HOME/.config/tacet"
cp deploy/tacet.env.example "$HOME/.config/tacet/tacet.env"
chmod 600 "$HOME/.config/tacet/tacet.env"
# edit the file and replace TACET_API_KEY=your_api_key_here
```

The template only sets `TACET_API_BASE_URL`, `TACET_API_KEY`, `TACET_MODEL` and `TACET_DAEMON_API_BIND`. Default data paths stay relative to the service working directory (`%h`, your home directory), so the database, token, socket, health snapshot and schedules live under `~/.tacet/`. The placeholder key is not a working key. Never commit this file or paste its key into logs, issues or chat.

## 4. Start the daemon

### Foreground test

From your home directory (the same working directory as the user service):

```bash
cd "$HOME"
tacet-daemon
```

Stop it with `Ctrl-C` (`SIGINT`) or `SIGTERM`. Logs are structured JSON on stderr.

### systemd user service

The example unit in `deploy/tacet-daemon.service` assumes the default install prefix `~/.local/bin`. If you used a custom prefix, update `ExecStart` before enabling it.

```bash
mkdir -p "$HOME/.config/systemd/user"
cp deploy/tacet-daemon.service "$HOME/.config/systemd/user/tacet-daemon.service"
systemctl --user daemon-reload
systemctl --user enable --now tacet-daemon
systemctl --user status tacet-daemon
```

The unit sets `WorkingDirectory=%h`, loads `EnvironmentFile=%h/.config/tacet/tacet.env`, restarts on failure (`Restart=on-failure`), stops gracefully with `SIGTERM` and a 20-second timeout, applies `UMask=0077`, and sends stdout/stderr to the systemd journal. It contains no secrets and no personal absolute paths (`%h` expands to your home directory).

If the user service stops when you log out, enable lingering so it keeps running without an active session (this may require an administrator):

```bash
loginctl enable-linger "$USER"
```

Inspect logs and keep journal usage bounded through journald settings:

```bash
journalctl --user -u tacet-daemon -f
journalctl --user -u tacet-daemon -n 100
journalctl --disk-usage
# optional: journalctl --vacuum-size=200M
```

API-launched task runs inherit the service working directory (`%h`). To use `POST /v1/tasks`, point `WorkingDirectory` in the unit to your Git repository and run `tacet init --no-dry-run` there (only if you want remote push/PR allowed). For a system-wide service under a dedicated non-root account, follow section 2 of the [Operations guide](OPERATIONS.md).

## 5. API token, session pairing and local web panel

On first start, unless `TACET_DAEMON_API_TOKEN` is set in the environment file, the daemon generates a random token in `~/.tacet/api-token` with mode `0600`. Read it locally when you need to mint a panel pairing code or call the API as a CLI client:

```bash
cat "$HOME/.tacet/api-token"
```

Never paste the token into logs, URLs or public issues. Open the local web panel in a browser on the same machine:

```
http://127.0.0.1:7878/
```

The panel never stores the static token. Mint a short-lived single-use pairing code with the local bearer token, then paste the returned `code` into the panel's “Session” dialog and click **S'appairer**:

```bash
TOKEN=$(cat "$HOME/.tacet/api-token")
curl -sS -X POST "http://127.0.0.1:7878/v1/auth/pairing-codes" \
  -H "Host: 127.0.0.1:7878" \
  -H "Origin: http://127.0.0.1:7878" \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{}'
```

The exchange sets an `HttpOnly; SameSite=Strict` session cookie (`Secure` when `TACET_DAEMON_API_PUBLIC_URL` is HTTPS); read views work without a session. The same dialog lists active sessions with bounded metadata and lets you revoke one session, revoke all sessions, or log out. Codes are single-use, expire after `TACET_DAEMON_API_PAIRING_TTL_SECS` (default 600 seconds), and repeated failed pairing attempts are locked out. The API listens on loopback only by default (`127.0.0.1:7878`). When exposing it through an HTTPS tunnel such as Tailscale Serve, set `TACET_DAEMON_API_PUBLIC_URL` to that exact public origin in the environment file. See the README and [Operations guide](OPERATIONS.md) for the full route list and panel views.

## 6. Update

Data under `~/.tacet/`, `~/.config/tacet/tacet.env` and any `~/.env` are not touched by updates. Back up the SQLite database first if it matters (see [Operations guide](OPERATIONS.md), section 4).

### Verified self-update (`tacet update`)

Version tags publish one archive per Linux target:

- `tacet-x86_64-unknown-linux-gnu.tar.gz`
- `tacet-aarch64-unknown-linux-gnu.tar.gz`

Each archive contains both `tacet` and `tacet-daemon`, and a single `SHA256SUMS` file covers both archives. With `tacet` already installed (from a checkout with `scripts/install.sh` or unpacked from a release archive), update both binaries in place:

```bash
tacet update --check    # read-only check for a newer release
tacet update            # download, verify SHA256SUMS, replace both binaries
tacet update --rollback # restore the previous tacet and tacet-daemon binaries
systemctl --user restart tacet-daemon
systemctl --user status tacet-daemon
```

`tacet update` selects the archive matching the current architecture (`x86_64` or `aarch64`; other architectures fail with a clear error), verifies the archive against `SHA256SUMS`, and installs `tacet-daemon` as a sibling of the running `tacet` binary. The previous binaries are kept as `tacet.bak` and `tacet-daemon.bak`; `--rollback` restores both together. Restart the daemon after an update or rollback so it loads the new binaries. There is no background auto-updater: updates are explicit commands. To install a release manually, download the archive and `SHA256SUMS` from the GitHub release, verify with `sha256sum -c SHA256SUMS --ignore-missing` in the download directory, and extract both binaries into `~/.local/bin`.

### From a Git checkout

```bash
cd tacet
git pull --ff-only
sh scripts/install.sh --check
sh scripts/install.sh
systemctl --user restart tacet-daemon
systemctl --user status tacet-daemon
```

## 7. Windows via WSL

Windows is supported through WSL2 running a Linux distribution (Ubuntu is the reference). The Linux target remains the only supported platform: releases are Linux binaries (`x86_64` or `aarch64`) and there is no Windows-native build.

1. From an elevated Windows PowerShell prompt, install WSL2 with Ubuntu and open the Ubuntu shell:

   ```powershell
   wsl --install -d Ubuntu
   ```

2. Enable systemd inside WSL. Add this to `/etc/wsl.conf` in the Ubuntu shell:

   ```ini
   [boot]
   systemd=true
   ```

   Then run `wsl --shutdown` from PowerShell, reopen Ubuntu and check the user manager with `systemctl --user is-system-running`. If your user service stops when the terminal closes, run `loginctl enable-linger "$USER"`.

3. Build and install inside WSL on the Linux filesystem (for example under the WSL home directory, not under `/mnt/c`, for reliable permissions and Cargo build performance). Follow sections 2 to 5 in the WSL shell: clone the repository, run `sh scripts/install.sh`, create `~/.config/tacet/tacet.env`, install `deploy/tacet-daemon.service` and start the user service. Published Linux `x86_64`/`aarch64` archives can also be unpacked or updated in place with `tacet update`.

4. Open the local panel from the Windows browser at `http://127.0.0.1:7878/`; WSL2 forwards loopback ports to Windows by default while the daemon still listens on loopback only. The panel assets are compiled into `tacet-daemon`, so no Node/npm dependency is required.

5. For phone or remote access, run Tailscale inside the WSL/Linux environment and expose the loopback listener with `Tailscale Serve` (private HTTPS tailnet), setting `TACET_DAEMON_API_PUBLIC_URL` to that exact HTTPS origin in `~/.config/tacet/tacet.env` as in section 5. Keep `TACET_DAEMON_API_BIND` on loopback.

6. `tacet update` selects the Linux archive matching the WSL architecture (`x86_64` or `aarch64`), verifies `SHA256SUMS`, replaces both binaries and supports `--rollback` as in section 6. Restart the user service afterwards.

## 8. Desktop application (Windows, macOS, Linux)

Each tagged GitHub Release also publishes native Tauri desktop installers alongside the Linux CLI/daemon archives and `SHA256SUMS`:

- **Linux**: `.AppImage` and `.deb` packages.
- **macOS**: `.dmg` disk image.
- **Windows**: `.msi` and `.exe` (NSIS) installers.

Download the installer for your operating system from the GitHub Releases page, verify its checksum against `SHA256SUMS`, and install it normally. Desktop installers bundle `tacet-daemon` as a sidecar next to the app binary, so first-run local mode works without a separate CLI install.

### Connecting to a local daemon

By default, the desktop app connects to the local loopback daemon at `http://127.0.0.1:7878` (overrideable with `TACET_DASHBOARD_API_URL` for another loopback address). When the configured URL is local, launching the app automatically starts the bundled daemon (reusing an already-running one) and authenticates locally. If the daemon is stopped or restarted, the app retries the health check with bounded backoff and reconnects automatically; you can also click the offline status badge to retry or use **Démarrer le serveur local** in Settings (or **Démarrer Tacet** in the welcome assistant). If you installed `tacet-daemon` manually (or inside WSL2 on Windows, which forwards `127.0.0.1:7878`), the app also finds it in `~/.local/bin` or on `PATH`; you can then pair the desktop session using a single-use pairing code minted from `/v1/auth/pairing-codes` (see section 5).

### Connecting to a remote VPS daemon over Tailscale Serve

To drive a `tacet-daemon` running on a Linux VPS without exposing any public port:

1. On the VPS, keep `TACET_DAEMON_API_BIND=127.0.0.1:7878` and expose it privately over HTTPS with `Tailscale Serve` (`tailscale serve --bg http://127.0.0.1:7878`).
2. Set `TACET_DAEMON_API_PUBLIC_URL` in `~/.config/tacet/tacet.env` on the VPS to that exact HTTPS origin (for example `https://tacet.example.com`) and restart `tacet-daemon`.
3. On your computer (joined to the same Tailnet), open the Tacet desktop app, enter the remote `https://` daemon URL in the connection settings (plain `http://` is refused for non-loopback hosts), and pair the session with a single-use pairing code minted on the VPS.

## 9. Uninstall and backup

Stop and remove the user service, binaries and optionally the local data:

```bash
systemctl --user disable --now tacet-daemon
rm -f "$HOME/.config/systemd/user/tacet-daemon.service"
systemctl --user daemon-reload
rm -f "$HOME/.local/bin/tacet" "$HOME/.local/bin/tacet-daemon"
```

Only after backing up anything you need, remove the configuration and data directories:

```bash
rm -rf "$HOME/.tacet" "$HOME/.config/tacet"
```

For online SQLite backup, guided restore (`tacet restore`), retention limits and log/health troubleshooting, use the [Operations guide](OPERATIONS.md).

## 10. Known limits

- **Daemon target vs desktop client**: the install script, systemd user unit and prebuilt `tacet`/`tacet-daemon` archives target Linux (and Windows via WSL2, section 7). The Tauri desktop application is packaged natively for Linux (`.AppImage`/`.deb`), macOS (`.dmg`), and Windows (`.msi`/`.exe`) and connects to a local or remote daemon (section 8).
- **Loopback-only API**: the HTTP API and web panel listen on loopback (`127.0.0.1`) and reject non-loopback binds or origins. Remote access requires your own tunnel or proxy, such as `Tailscale Serve`.
- **Local shell tool risk**: the `run_shell` tool executes commands on the host under timeouts and guards. Use a dedicated non-root account, review prompts before running them unattended, and do not expose the agent to untrusted input without supervision.
- **No native mobile app**: the web panel is an installable PWA served by the daemon in a browser; there is no separate native application.
- **Explicit updates only**: `tacet update` is manual (no background auto-updater); release binaries and `SHA256SUMS` are published per version tag, and the v1.0 release decision remains separate.
- **User service permissions**: the systemd user service runs as your account. For a dedicated service user with stricter filesystem isolation, follow the [Operations guide](OPERATIONS.md).
