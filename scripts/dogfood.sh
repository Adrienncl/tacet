#!/bin/sh
# Dogfood Tacet on its own repository in a temporary isolated git worktree.
# Usage: sh scripts/dogfood.sh "<task prompt or #issue>" [extra tacet task args...]
set -eu

if [ "$#" -lt 1 ]; then
    echo "Usage: $0 \"<task prompt or #issue>\" [extra tacet task args...]" >&2
    exit 1
fi

REPO_ROOT="$(git rev-parse --show-toplevel)"
STAMP="$(date +%Y%m%d-%H%M%S)"
BRANCH_NAME="dogfood-${STAMP}-$$"
WORKTREE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/tacet-dogfood.XXXXXX")"
REPORT_PATH="${TACET_DOGFOOD_REPORT:-${TMPDIR:-/tmp}/tacet-dogfood-${STAMP}-$$.json}"

cleanup() {
    git -C "$REPO_ROOT" worktree remove --force "$WORKTREE_DIR" >/dev/null 2>&1 || true
    git -C "$REPO_ROOT" branch -D "$BRANCH_NAME" >/dev/null 2>&1 || true
    rm -rf "$WORKTREE_DIR" >/dev/null 2>&1 || true
}
trap cleanup EXIT INT TERM

git -C "$REPO_ROOT" worktree add -b "$BRANCH_NAME" "$WORKTREE_DIR" HEAD >/dev/null

STATUS=0
(
    cd "$WORKTREE_DIR"
    cargo run -p tacet-cli -- task \
        --check '{"name":"test","program":"cargo","args":["test","--workspace"]}' \
        --max-retries 2 \
        --json-report "$REPORT_PATH" \
        "$@"
) || STATUS=$?

echo "Dogfood telemetry report: $REPORT_PATH"
exit "$STATUS"
