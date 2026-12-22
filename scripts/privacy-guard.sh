#!/bin/sh
# Privacy and secrets guard for tracked files (used by CI).
# Prints only file paths and line numbers, never matched values.
# Usage: sh scripts/privacy-guard.sh (from anywhere inside a Git checkout)
set -eu

ROOT=$(git rev-parse --show-toplevel)
cd "$ROOT"

status=0

# Never scan the guard itself: it contains the patterns. CI workflow definitions
# are tracked files and must be scanned like any other file.
PATTERN_FILES=":!scripts/privacy-guard.sh"

report_failure() {
    printf 'ERROR: %s\n' "$1" >&2
    status=1
}

report_matches() {
    label=$1
    pattern=$2
    shift 2
    # --null gives "path\0line\0content\n"; print only "path:line" so paths
    # containing ':' cannot shift the fields and leak matched content.
    matches=$(git grep -n -I -E --null -e "$pattern" -- "$@" 2>/dev/null | awk '
        BEGIN { RS = "\0"; state = 0 }
        state == 0 { path = $0; state = 1; next }
        state == 1 { print path ":" $0; state = 2; next }
        {
            # Content is one line ending in newline; a following match path starts after it.
            nl = index($0, "\n")
            if (nl == 0 || nl == length($0)) { state = 3; next }
            path = substr($0, nl + 1)
            state = 1
        }' || true)
    if [ -n "$matches" ]; then
        report_failure "$label"
        printf '%s\n' "$matches" >&2
    fi
}

# 1. Tracked secret or local runtime files.
bad_files=$(git ls-files | grep -E '(^|/)\.env($|\.)|(^|/)\.tacet/|\.(db|db-wal|db-shm|db-journal|sqlite|sqlite3|sqlite-wal|sqlite-shm|sqlite-journal|sqlite3-wal|sqlite3-shm|sqlite3-journal)$|\.log$' | grep -vE '(^|/)\.env\.example$' || true)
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
    '(sk-[A-Za-z0-9]{20,}|sk_live_[A-Za-z0-9]{16,}|rk_live_[A-Za-z0-9]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xai-[A-Za-z0-9]{20,}|AIza[0-9A-Za-z_-]{30,}|glpat-[A-Za-z0-9_-]{20,}|npm_[A-Za-z0-9]{20,}|pypi-[A-Za-z0-9_-]{20,}|hf_[A-Za-z0-9]{20,}|dop_v1_[A-Fa-f0-9]{32,}|sbp_[A-Za-z0-9]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|-----BEGIN [A-Z ]*PRIVATE KEY-----|eyJ[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{10,}|[0-9]{8,10}:AA[A-Za-z0-9_-]{30,})' \
    $PATTERN_FILES

# 4. Hardcoded bearer/authorization credentials or session cookies in code/docs.
# shellcheck disable=SC2086
report_matches "Hardcoded authorization credential detected" \
    '(Authorization[[:space:]]*:[[:space:]]*(Bearer|Basic|Token)[[:space:]]+[A-Za-z0-9._~+/=-]{24,}|[Bb]earer[[:space:]]+[A-Za-z0-9._~+/=-]{24,})' \
    $PATTERN_FILES
# shellcheck disable=SC2086
report_matches "Session cookie or cookie token detected" \
    '(tacet_session=[A-Za-z0-9._~+/=-]{16,}|(Set-Cookie|Cookie):[[:space:]]*[A-Za-z0-9_-]+=[A-Za-z0-9._~+/=-]{16,})' \
    $PATTERN_FILES

# 5. Private IPv4 addresses.
# shellcheck disable=SC2086
report_matches "Private IPv4 address detected" \
    '\b(10\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}|192\.168\.[0-9]{1,3}\.[0-9]{1,3}|172\.(1[6-9]|2[0-9]|3[01])\.[0-9]{1,3}\.[0-9]{1,3})\b' \
    $PATTERN_FILES

# 6. Email addresses outside documented synthetic/reserved domains.
# shellcheck disable=SC2086
bad_emails=$(git grep -n -I -E --null -e '[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}' -- ':!Cargo.lock' $PATTERN_FILES 2>/dev/null | awk '
function allowed(domain) {
    return domain == "example.com" || domain == "example.org" || domain == "example.net" ||
           domain == "example.invalid" || domain == "example.test" || domain == "evil.example" ||
           domain == "users.noreply.github.com" || domain == "tacet.local" ||
           domain ~ /^[23]x\.png$/; # HiDPI icon filenames such as 128x128@2x.png
}
BEGIN { RS = "\0"; state = 0 }
state == 0 { path = $0; state = 1; next }
state == 1 { line = $0; state = 2; next }
{
    raw = $0;
    nl = index(raw, "\n");
    if (nl == 0) {
        content = raw;
        has_next = 0;
    } else {
        content = substr(raw, 1, nl - 1);
        has_next = nl < length(raw);
        next_path = substr(raw, nl + 1);
    }
    rest = content;
    while (match(rest, /[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/)) {
        email = substr(rest, RSTART, RLENGTH);
        rest = substr(rest, RSTART + RLENGTH);
        domain = email;
        sub(/^.*@/, "", domain);
        if (!allowed(domain)) {
            print path ":" line;
            break;
        }
    }
    if (has_next) {
        path = next_path;
        state = 1;
    } else {
        state = 3;
    }
}' || true)
if [ -n "$bad_emails" ]; then
    report_failure "Personal or non-synthetic email address detected"
    printf '%s\n' "$bad_emails" >&2
fi

if [ "$status" -ne 0 ]; then
    exit 1
fi
