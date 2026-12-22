#!/bin/sh
# Tacet v1.0 host preflight check for Phase 2 and Jalon Reel validation.
# Verifies sandbox isolation, systemd --user, gh auth, subscription CLI drivers,
# Tailscale status, privacy-guard, and optionally runs the attack suite with
# TACET_REQUIRE_BWRAP_PROBE=1. Never prints secrets, tokens, or personal paths.
set -eu

usage() {
    cat <<'EOF'
Usage: scripts/preflight-v1.sh [--run-attack-suite] [--help]

Checks whether the current Linux host is ready for Tacet v1.0 Phase 2 and
Jalon Reel validation:
  1. bwrap --unshare-net sandbox probe (+ bash availability for attack_05)
  2. systemd --user availability
  3. GitHub CLI authentication (gh auth status, output suppressed)
  4. Authenticated subscription CLI drivers (claude, codex, agy, opencode)
  5. Tailscale status (informational/warning; required for Lot E remote HTTPS)
  6. Privacy guard (scripts/privacy-guard.sh when run in a Git checkout)
  7. Optional: attack suite with TACET_REQUIRE_BWRAP_PROBE=1 (--run-attack-suite)

Options:
  --run-attack-suite  Run `TACET_REQUIRE_BWRAP_PROBE=1 cargo test -p tacet-tools --test attack_bench -- --nocapture`
                      and fail if any test fails or skips the bwrap probe.
  -h, --help          Show this help message and exit 0.

Environment:
  TACET_PREFLIGHT_PROBE_TIMEOUT_SECS  Timeout in seconds per non-interactive CLI
                                      probe (default: 10, positive integer).

Exit codes:
  0  All required checks passed (warnings may be present).
  1  One or more required checks failed.
  2  Invalid arguments or environment configuration.
EOF
}

run_attack_suite=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        -h | --help)
            usage
            exit 0
            ;;
        --run-attack-suite)
            run_attack_suite=1
            ;;
        *)
            printf 'error: unknown argument: %s (try --help)\n' "$1" >&2
            exit 2
            ;;
    esac
    shift
done

probe_timeout=${TACET_PREFLIGHT_PROBE_TIMEOUT_SECS:-10}
case "$probe_timeout" in
    '' | *[!0-9]*)
        printf 'error: TACET_PREFLIGHT_PROBE_TIMEOUT_SECS must be a positive integer\n' >&2
        exit 2
        ;;
esac
if [ "$probe_timeout" -le 0 ]; then
    printf 'error: TACET_PREFLIGHT_PROBE_TIMEOUT_SECS must be a positive integer\n' >&2
    exit 2
fi

passed=0
warned=0
failed=0

pass() {
    passed=$((passed + 1))
    printf '[PASS] %s\n' "$1"
}

warn() {
    warned=$((warned + 1))
    printf '[WARN] %s\n' "$1"
}

fail() {
    failed=$((failed + 1))
    printf '[FAIL] %s\n' "$1"
}

info() {
    printf '[INFO] %s\n' "$1"
}

run_quiet_probe() {
    if command -v timeout >/dev/null 2>&1; then
        timeout "$probe_timeout" "$@" </dev/null >/dev/null 2>&1
    else
        "$@" </dev/null >/dev/null 2>&1
    fi
}

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)

printf 'Tacet v1.0 Host Preflight\n'
printf '=========================\n'

# 1. Bubblewrap sandbox probe (bwrap --unshare-net)
if ! command -v bwrap >/dev/null 2>&1; then
    fail 'bwrap not found on PATH (required for sandbox and --unshare-net isolation)'
elif run_quiet_probe bwrap --ro-bind / / --dev /dev --proc /proc --unshare-net -- true; then
    pass 'bwrap --unshare-net sandbox probe succeeded'
else
    fail 'bwrap --unshare-net sandbox probe failed (check user/network namespaces)'
fi

if [ -x /bin/bash ] || [ -x /usr/bin/bash ]; then
    pass 'bash available for attack_05 /dev/tcp network isolation probe'
else
    warn 'bash not found at /bin/bash or /usr/bin/bash (attack_05 requires bash /dev/tcp)'
fi

# 2. systemd --user availability
if ! command -v systemctl >/dev/null 2>&1; then
    fail 'systemctl not found (systemd --user required for Lot D service persistence)'
else
    systemd_state=$(systemctl --user is-system-running </dev/null 2>/dev/null || true)
    case "$systemd_state" in
        running)
            pass 'systemd --user is running'
            ;;
        degraded | starting)
            warn "systemd --user is reachable (state: $systemd_state)"
            ;;
        *)
            fail 'systemd --user is not reachable (check user session / loginctl enable-linger)'
            ;;
    esac
fi

# 3. GitHub CLI authentication (output suppressed to avoid printing account metadata)
if ! command -v gh >/dev/null 2>&1; then
    fail 'gh CLI not found (required for GitHub issues/PRs and triggers)'
elif run_quiet_probe gh auth status; then
    pass 'gh auth status succeeded'
else
    fail 'gh is installed but not authenticated (run: gh auth login)'
fi

# 4. Authenticated subscription CLI drivers (same non-interactive probes as `tacet init`)
auth_drivers=0
installed_drivers=0

check_driver() {
    bin_name=$1
    label=$2
    shift 2
    if ! command -v "$bin_name" >/dev/null 2>&1; then
        info "driver $bin_name ($label): not installed"
        return 0
    fi
    installed_drivers=$((installed_drivers + 1))
    if run_quiet_probe "$bin_name" "$@"; then
        auth_drivers=$((auth_drivers + 1))
        info "driver $bin_name ($label): authenticated"
    else
        info "driver $bin_name ($label): installed, not authenticated"
    fi
}

check_driver claude 'Claude Max' auth status
check_driver codex 'ChatGPT / Codex' login status
check_driver agy 'Gemini / agy' usage
check_driver opencode 'opencode Go' auth list

if [ "$auth_drivers" -ge 2 ]; then
    pass "authenticated subscription drivers: $auth_drivers (multi-model ready)"
elif [ "$auth_drivers" -eq 1 ]; then
    warn 'authenticated subscription drivers: 1 (single-driver ready; Lots C and G require >= 2 distinct drivers/models)'
else
    fail "authenticated subscription drivers: 0 (installed: $installed_drivers; authenticate at least one CLI without relying on an API key)"
fi

# 5. Tailscale status (informational / warning; output suppressed to avoid printing Tailnet hostnames/IPs)
if ! command -v tailscale >/dev/null 2>&1; then
    warn 'tailscale not installed (optional locally; required for Lot E HTTPS access via Tailscale Serve)'
elif run_quiet_probe tailscale status; then
    pass 'tailscale is connected'
else
    warn 'tailscale is installed but not connected (required for Lot E remote HTTPS access)'
fi

# 6. Privacy guard (scripts/privacy-guard.sh)
if [ -f "$script_dir/privacy-guard.sh" ] && command -v git >/dev/null 2>&1 && git -C "$script_dir/.." rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    if sh "$script_dir/privacy-guard.sh" >/dev/null 2>&1; then
        pass 'scripts/privacy-guard.sh passed'
    else
        fail 'scripts/privacy-guard.sh failed (run `sh scripts/privacy-guard.sh` for details)'
    fi
else
    warn 'scripts/privacy-guard.sh skipped (not running inside a Tacet Git checkout)'
fi

# 7. Optional attack suite with mandatory bwrap --unshare-net probe
if [ "$run_attack_suite" -eq 1 ]; then
    if ! command -v cargo >/dev/null 2>&1; then
        fail 'cargo not found (required for --run-attack-suite)'
    elif [ ! -f "$script_dir/../Cargo.toml" ]; then
        fail 'Cargo.toml not found relative to script (run from a Tacet checkout for --run-attack-suite)'
    else
        info 'running attack suite with TACET_REQUIRE_BWRAP_PROBE=1...'
        repo_root=$(CDPATH='' cd -- "$script_dir/.." && pwd)
        attack_log=$(mktemp "${TMPDIR:-/tmp}/tacet-attack-suite.XXXXXX")
        trap 'rm -f "$attack_log"' EXIT INT TERM
        if (cd "$repo_root" && TACET_REQUIRE_BWRAP_PROBE=1 cargo test -p tacet-tools --test attack_bench -- --nocapture) >"$attack_log" 2>&1; then
            if grep -q 'skipping bwrap' "$attack_log"; then
                fail 'attack suite reported a skipped bwrap probe'
            else
                pass 'attack suite passed (5 scenarios, TACET_REQUIRE_BWRAP_PROBE=1, no skips)'
            fi
        else
            fail 'attack suite failed (run `TACET_REQUIRE_BWRAP_PROBE=1 cargo test -p tacet-tools --test attack_bench -- --nocapture`)'
        fi
        rm -f "$attack_log"
        trap - EXIT INT TERM
    fi
fi

printf '=========================\n'
printf 'Summary: %d passed, %d warnings, %d failed\n' "$passed" "$warned" "$failed"

if [ "$failed" -gt 0 ]; then
    exit 1
fi
exit 0
