# Local development (Windows)

This guide covers building Tacet locally on Windows without relying on GitHub
Actions: the React/Vite dashboard UI, the full Cargo workspace, and the Tauri
desktop dashboard. Linux/macOS contributors can follow the same Cargo commands
plus the Linux Tauri libraries listed in [CONTRIBUTING.md](../CONTRIBUTING.md).

## 1. Prerequisites (Windows 10/11 x64)

Install the following once per machine:

1. **Git for Windows** (or any Git with `git` on `PATH`).
2. **Rust stable MSVC toolchain** through [rustup](https://rustup.rs/):
   ```powershell
   rustup default stable-x86_64-pc-windows-msvc
   rustup component add rustfmt clippy
   rustc -vV
   ```
   The `host:` line must end in `windows-msvc`; Tacet targets the MSVC ABI.
3. **Microsoft Visual Studio Build Tools 2022** with the
   **Desktop development with C++** workload. This installs:
   - MSVC v143 C++ build tools (`link.exe`, Windows SDK import libraries);
   - a Windows 10/11 SDK.
   The workload is required by Rust's MSVC linker; the full Visual Studio IDE is
   not needed. Install through the Visual Studio Installer or:
   ```powershell
   winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
   ```
4. **WebView2 Runtime**. Windows 11 includes it; on Windows 10 install the
   Evergreen Bootstrapper from Microsoft if the dashboard window cannot load.
5. **Node.js 22 LTS** (includes npm) for the dashboard UI build. The desktop
   runtime does not need Node, but building or changing `crates/tacet-dashboard/ui`
   does:
   ```powershell
   winget install OpenJS.NodeJS.LTS
   node --version
   npm --version
   ```
6. **Tauri CLI 2** (only needed for `cargo tauri` dev/bundle commands):
   ```powershell
   cargo install tauri-cli --version "^2" --locked
   cargo tauri --version
   ```

Verify the toolchain from a normal PowerShell window:

```powershell
rustc -vV
cargo --version
node --version
npm --version
```

If `cargo` reports that `link.exe` cannot be found, repair or modify the Visual
Studio Build Tools installation and confirm the **Desktop development with C++**
workload and Windows SDK are checked.

## 2. Build locally with `scripts/dev-windows.ps1`

From the repository root:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\dev-windows.ps1
```

The script runs three local steps:

1. builds the dashboard UI assets (`npm ci` + `npm run build` in
   `crates/tacet-dashboard/ui`, writing `crates/tacet-dashboard/frontend`);
2. builds the Cargo workspace in debug mode (`cargo build --workspace --locked`);
3. builds the Tauri desktop dashboard binary (`cargo build --locked -p tacet-dashboard`).

Resulting binaries (with the default Cargo target directory):

- `target\debug\tacet-daemon.exe`
- `target\debug\tacet.exe`
- `target\debug\tacet-dashboard.exe`

Use `-Release` for optimized binaries:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\dev-windows.ps1 -Release
```

Use `-Installer` to also stage the `tacet-daemon.exe` sidecar and build an
unsigned NSIS desktop installer with the Tauri CLI (the signed installer remains
a GitHub Actions release step):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\dev-windows.ps1 -Release -Installer
```

The script respects `CARGO_TARGET_DIR`. It never reads `.env`, API keys, or
signing secrets.

## 3. Run and test locally

Start the daemon and desktop app from the same directory, for example your user
profile directory so relative `.tacet/` paths and `%USERPROFILE%\.env` match the
installed desktop app:

```powershell
cd $env:USERPROFILE
& "$repo\target\debug\tacet-daemon.exe"
```

In a second PowerShell window launch:

```powershell
& "$repo\target\debug\tacet-dashboard.exe"
```

The desktop app starts a local daemon automatically if one is not running and
reconnects to the dashboard at `http://127.0.0.1:7878`. To force the optional
API-key driver, set `TACET_DRIVER=api` and `TACET_API_KEY` in
`%USERPROFILE%\.env` (see [OPERATIONS.md](OPERATIONS.md)).

Run the standard checks before opening a pull request:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

For the UI unit tests:

```powershell
cd crates\tacet-dashboard\ui
npm test
```

For live development of the desktop shell with the Tauri CLI:

```powershell
cd crates\tacet-dashboard
cargo tauri dev
```

## 4. Troubleshooting

- **`npm ci` fails:** delete `crates\tacet-dashboard\ui\node_modules` and retry;
  use Node.js 22 LTS.
- **`link.exe not found`:** open the Visual Studio Installer and add the
  **Desktop development with C++** workload to Build Tools 2022, then restart
  PowerShell.
- **Dashboard shows a blank window:** ensure the UI step succeeded and
  `crates\tacet-dashboard\frontend\index.html` exists, then rebuild.
- **Second daemon exits immediately:** another `tacet-daemon` already owns the
  user-scoped Named Pipe; stop the existing daemon or use the desktop app.
- **Port 7878 is already in use:** stop the other daemon or set
  `TACET_DAEMON_API_BIND=127.0.0.1:<port>` and point the dashboard at it with
  `TACET_DASHBOARD_API_URL`.
