param(
    [switch]$Release,
    [switch]$Installer
)

$ErrorActionPreference = "Stop"

function Invoke-Step {
    param(
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][string]$FilePath,
        [string[]]$Arguments = @()
    )
    Write-Host "==> $Label"
    & $FilePath @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Label failed with exit code $LASTEXITCODE"
    }
}

function Assert-Command {
    param([Parameter(Mandatory = $true)][string]$Name)
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
        throw "Required command '$Name' was not found on PATH. See docs/DEVELOPMENT.md."
    }
}

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$UiDir = Join-Path $RepoRoot "crates\tacet-dashboard\ui"
$DashboardDir = Join-Path $RepoRoot "crates\tacet-dashboard"

foreach ($tool in @("cargo", "rustc", "node", "npm")) {
    Assert-Command $tool
}

if ($Installer) {
    $tauri = Get-Command cargo-tauri -ErrorAction SilentlyContinue
    if (-not $tauri) {
        # `cargo tauri` is provided by the tauri-cli crate as a cargo subcommand.
        & cargo tauri --version *> $null
        if ($LASTEXITCODE -ne 0) {
            throw "cargo tauri is not installed. Run: cargo install tauri-cli --version '^2' --locked"
        }
    }
}

$rustInfo = (& rustc -vV) -join "`n"
if ($LASTEXITCODE -ne 0) {
    throw "rustc -vV failed"
}
if ($rustInfo -notmatch "host: .*windows-msvc") {
    Write-Warning "rustc host is not a windows-msvc toolchain; Tauri desktop builds expect the MSVC toolchain (see docs/DEVELOPMENT.md)."
}

$ProfileName = if ($Release) { "release" } else { "debug" }
$TargetDir = if ($env:CARGO_TARGET_DIR) {
    if ([System.IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
        $env:CARGO_TARGET_DIR
    } else {
        Join-Path $RepoRoot $env:CARGO_TARGET_DIR
    }
} else {
    Join-Path $RepoRoot "target"
}

Push-Location $UiDir
try {
    Invoke-Step "Build dashboard UI assets (npm ci)" "npm" @("ci")
    Invoke-Step "Build dashboard UI assets (npm run build)" "npm" @("run", "build")
} finally {
    Pop-Location
}

$buildArgs = @("build", "--workspace", "--locked")
if ($Release) {
    $buildArgs += "--release"
}
Invoke-Step "Build Cargo workspace" "cargo" $buildArgs

$dashboardArgs = @("build", "--locked", "-p", "tacet-dashboard")
if ($Release) {
    $dashboardArgs += "--release"
}
Invoke-Step "Build Tauri desktop dashboard" "cargo" $dashboardArgs

if ($Installer) {
    $hostLine = (& rustc -vV | Select-String -Pattern "^host: ").Line
    $hostTriple = $hostLine.Substring("host: ".Length).Trim()
    $daemonExe = Join-Path $TargetDir (Join-Path $ProfileName "tacet-daemon.exe")
    if (-not (Test-Path $daemonExe)) {
        throw "Missing $daemonExe; the workspace build must produce tacet-daemon.exe"
    }
    $sidecarDir = Join-Path $DashboardDir "binaries"
    New-Item -ItemType Directory -Force -Path $sidecarDir | Out-Null
    $sidecarExe = Join-Path $sidecarDir ("tacet-daemon-" + $hostTriple + ".exe")
    Copy-Item -Force -Path $daemonExe -Destination $sidecarExe

    $tauriArgs = @("tauri", "build", "--bundles", "nsis", "--config", "tauri.bundle.conf.json")
    if (-not $Release) {
        $tauriArgs += "--debug"
    }
    $tauriArgs += @("--", "--locked")
    Push-Location $DashboardDir
    try {
        Invoke-Step "Build unsigned Tauri desktop installer" "cargo" $tauriArgs
    } finally {
        Pop-Location
    }
    Write-Host "Installer output: $(Join-Path $TargetDir (Join-Path $ProfileName 'bundle\nsis'))"
}

$dashboardExe = Join-Path $TargetDir (Join-Path $ProfileName "tacet-dashboard.exe")
$daemonExe = Join-Path $TargetDir (Join-Path $ProfileName "tacet-daemon.exe")
Write-Host ""
Write-Host "Local build complete:"
Write-Host "  dashboard UI: $(Join-Path $DashboardDir 'frontend')"
Write-Host "  dashboard app: $dashboardExe"
Write-Host "  daemon: $daemonExe"
Write-Host "See docs/DEVELOPMENT.md for run, test and troubleshooting steps."
