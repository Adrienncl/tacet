#!/bin/sh
# Privacy and secrets guard for tracked files (used by CI).
# Prints only file paths and line numbers, never matched values.
# Usage: sh scripts/privacy-guard.sh (from anywhere inside a Git checkout)
set -eu

ROOT=$(git rev-parse --show-toplevel)
cd "$ROOT"

status=0

# Never scan the guard itself or CI workflow definitions: they contain the patterns.
PATTERN_FILES=":!.github/workflows/ci.yml :!scripts/privacy-guard.sh"

report_failure() {
    printf 'ERROR: %s\n' "$1" >&2
    status=1
}

report_matches() {
    label=$1
    pattern=$2
    shift 2
    matches=$(git grep -n -I -E "$pattern" -- "$@" 2>/dev/null | sed -E 's/^([^:]+):([0-9]+):.*/\1:\2/' || true)
    if [ -n "$matches" ]; then
        report_failure "$label"
        printf '%s\n' "$matches" >&2
    fi
}

# 1. Tracked secret or local runtime files.
bad_files=$(git ls-files | grep -E '(^|/)\.env($|\.)|(^|/)\.tacet/|\.(db|db-wal|db-shm|sqlite|sqlite3|sqlite-wal|sqlite-shm|sqlite3-wal|sqlite3-shm)$|\.log$' | grep -vE '(^|/)\.env\.example$' || true)
if [ -n "$bad_files" ]; then
    report_failure "Forbidden secret or local runtime file is tracked in Git"
    printf '%s\n' "$bad_files" >&2
fi

# 2. Hardcoded personal home directory paths (Windows/macOS/Linux).
# shellcheck disable=SC2086
report_matches "Hardcoded personal home directory path detected" \
    '([A-Za-z]:\\Users\\|/Users/|/home/)[A-Za-z0-9._-]+' $PATTERN_FILES

# 3. Common leaked API keys, tokens and private key headers.
# shellcheck disable=SC2086
report_matches "Potential API key or secret token detected" \
    '(sk-[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xai-[A-Za-z0-9]{20,}|AIza[0-9A-Za-z_-]{30,}|glpat-[A-Za-z0-9_-]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|-----BEGIN [A-Z ]*PRIVATE KEY-----|eyJ[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{10,}|[0-9]{8,10}:AA[A-Za-z0-9_-]{30,})' \
    $PATTERN_FILES

# 4. Private IPv4 addresses.
# shellcheck disable=SC2086
report_matches "Private IPv4 address detected" \
    '\b(10\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}|192\.168\.[0-9]{1,3}\.[0-9]{1,3}|172\.(1[6-9]|2[0-9]|3[01])\.[0-9]{1,3}\.[0-9]{1,3})\b' \
    $PATTERN_FILES

# 5. Email addresses outside documented synthetic/reserved domains.
# shellcheck disable=SC2086
bad_emails=$(git grep -n -I -E '[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}' -- ':!Cargo.lock' $PATTERN_FILES 2>/dev/null | awk -F: '
function allowed(domain) {
    return domain == "example.com" || domain == "example.org" || domain == "example.net" ||
           domain == "example.invalid" || domain == "example.test" || domain == "evil.example" ||
           domain == "users.noreply.github.com" || domain == "tacet.local";
}
{
    pathline = $1 ":" $2;
    rest = substr($0, length($1) + length($2) + 3);
    while (match(rest, /[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/)) {
        email = substr(rest, RSTART, RLENGTH);
        rest = substr(rest, RSTART + RLENGTH);
        domain = email;
        sub(/^.*@/, "", domain);
        if (!allowed(domain)) {
            print pathline;
            next;
        }
    }
}' || true)
if [ -n "$bad_emails" ]; then
    report_failure "Personal or non-synthetic email address detected"
    printf '%s\n' "$bad_emails" >&2
fi

if [ "$status" -ne 0 ]; then
    exit 1
fi
