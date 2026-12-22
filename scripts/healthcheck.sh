#!/bin/sh
# Tacet daemon health check: queries the live Unix socket health operation and
# exits non-zero unless the daemon answers ready or busy. Bounded by timeout.
set -eu

usage() {
    cat <<'EOF'
Usage: scripts/healthcheck.sh [--help]

Checks the live Tacet daemon Unix socket by sending {"op":"health"} with socat
and validating the reply with jq. Exits 0 only when the daemon reports state
"ready" or "busy"; exits non-zero on a missing socket, timeout, invalid reply
or unhealthy state. No secret is read, printed or transmitted.

Environment:
  TACET_DAEMON_SOCKET            Socket path (default: $HOME/.tacet/daemon.sock)
  TACET_HEALTHCHECK_TIMEOUT_SECS Timeout in seconds (default: 5, positive integer)

Requires: socat, jq and timeout (coreutils).
EOF
}

case "${1:-}" in
    -h | --help)
        usage
        exit 0
        ;;
    '')
        ;;
    *)
        printf 'error: unknown argument: %s (try --help)\n' "$1" >&2
        exit 2
        ;;
esac

timeout_secs=${TACET_HEALTHCHECK_TIMEOUT_SECS:-5}
case "$timeout_secs" in
    '' | *[!0-9]*)
        printf 'error: TACET_HEALTHCHECK_TIMEOUT_SECS must be a positive integer\n' >&2
        exit 2
        ;;
esac
[ "$timeout_secs" -gt 0 ] || {
    printf 'error: TACET_HEALTHCHECK_TIMEOUT_SECS must be a positive integer\n' >&2
    exit 2
}

socket=${TACET_DAEMON_SOCKET:-}
if [ -z "$socket" ]; then
    if [ -z "${HOME:-}" ]; then
        printf 'error: HOME is not set and TACET_DAEMON_SOCKET is unset\n' >&2
        exit 2
    fi
    socket="$HOME/.tacet/daemon.sock"
fi

for tool in socat jq timeout; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        printf 'error: required tool not found: %s\n' "$tool" >&2
        exit 2
    fi
done

if [ ! -S "$socket" ]; then
    printf 'error: daemon socket not found or not a socket: %s\n' "$socket" >&2
    exit 1
fi

response=$(printf '%s\n' '{"op":"health"}' | timeout "$timeout_secs" socat - "UNIX-CONNECT:$socket") || {
    printf 'error: daemon did not answer on %s within %s seconds\n' "$socket" "$timeout_secs" >&2
    exit 1
}

if printf '%s' "$response" | jq -e '.ok == true and (.health.state == "ready" or .health.state == "busy")' >/dev/null 2>&1; then
    state=$(printf '%s' "$response" | jq -r '.health.state')
    printf 'ok: daemon is %s (%s)\n' "$state" "$socket"
    exit 0
fi

printf 'error: daemon reported an unhealthy or invalid health response on %s\n' "$socket" >&2
exit 1
