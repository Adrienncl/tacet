#!/bin/sh
# Tacet Linux installer: build release binaries, install them into a user prefix
# and prepare the local data directory. No secrets are read, printed or copied.
set -eu

usage() {
    cat <<'EOF'
Usage: scripts/install.sh [--check | --dry-run] [--help]

Builds tacet and tacet-daemon in release mode and installs them into
${TACET_INSTALL_PREFIX:-$HOME/.local/bin}. A real install also creates
$HOME/.tacet with mode 0700.

  --check     Verify prerequisites and the prefix without writing or building anything
  --dry-run   Print the planned actions without writing or building anything
  -h, --help  Show this help
EOF
}

error() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

parent_dir() {
    case "$1" in
        */*)
            parent=${1%/*}
            [ -n "$parent" ] || parent=/
            printf '%s\n' "$parent"
            ;;
        *)
            printf '.\n'
            ;;
    esac
}

mode=install
while [ "$#" -gt 0 ]; do
    case "$1" in
        --check | --dry-run)
            if [ "$mode" != "install" ]; then
                error "--check and --dry-run cannot be combined or repeated"
            fi
            mode=${1#--}
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            error "unknown argument: $1 (try --help)"
            ;;
    esac
done

[ -n "${HOME:-}" ] || error "HOME is not set; set HOME before running the installer"
if [ -n "${TACET_INSTALL_PREFIX:-}" ]; then
    PREFIX=$TACET_INSTALL_PREFIX
else
    PREFIX=$HOME/.local/bin
fi
[ -n "$PREFIX" ] || error "TACET_INSTALL_PREFIX must not be empty"

case "$0" in
    */*) script_path=${0%/*} ;;
    *) script_path=. ;;
esac
SCRIPT_DIR=$(CDPATH= cd -- "$script_path" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
[ -f "$REPO_ROOT/Cargo.toml" ] || error "Cargo.toml not found under $REPO_ROOT; run this script from a Tacet checkout"
[ -f "$REPO_ROOT/crates/tacet-cli/Cargo.toml" ] && [ -f "$REPO_ROOT/crates/tacet-daemon/Cargo.toml" ] ||
    error "tacet-cli or tacet-daemon crate is missing under $REPO_ROOT"

if [ -e "$PREFIX" ] || [ -L "$PREFIX" ]; then
    [ -d "$PREFIX" ] || error "install prefix is not a directory: $PREFIX"
    [ -w "$PREFIX" ] || error "install prefix is not writable: $PREFIX"
else
    ancestor=$(parent_dir "$PREFIX")
    while [ "$ancestor" != "/" ] && [ "$ancestor" != "." ] && [ ! -e "$ancestor" ]; do
        ancestor=$(parent_dir "$ancestor")
    done
    [ -d "$ancestor" ] || error "parent of install prefix is not a directory: $ancestor"
    [ -w "$ancestor" ] || error "cannot create install prefix under $ancestor (not writable)"
fi

if [ -e "$HOME/.tacet" ] || [ -L "$HOME/.tacet" ]; then
    [ -d "$HOME/.tacet" ] || error "$HOME/.tacet exists but is not a directory"
else
    [ -w "$HOME" ] || error "HOME is not writable to create $HOME/.tacet"
fi

if ! command -v cargo >/dev/null 2>&1; then
    error "cargo not found; install a stable Rust toolchain and retry"
fi

if [ "$mode" = "check" ]; then
    cargo_version=$(cargo --version 2>/dev/null) || error "cargo is present but not runnable"
    printf 'check: %s\n' "$cargo_version"
    printf 'check: repository OK (%s)\n' "$REPO_ROOT"
    printf 'check: install prefix OK (%s)\n' "$PREFIX"
    printf 'check: data directory OK (%s/.tacet)\n' "$HOME"
    exit 0
fi

if [ "$mode" = "dry-run" ]; then
    printf '[dry-run] would build: cargo build --release -p tacet-cli -p tacet-daemon (in %s)\n' "$REPO_ROOT"
    printf '[dry-run] would install: tacet and tacet-daemon into %s\n' "$PREFIX"
    printf '[dry-run] would create: %s/.tacet with mode 0700 if missing\n' "$HOME"
    printf '[dry-run] no files were written\n'
    exit 0
fi

TARGET_DIR=${CARGO_TARGET_DIR:-$REPO_ROOT/target}
case "$TARGET_DIR" in
    /*) ;;
    *) TARGET_DIR=$REPO_ROOT/$TARGET_DIR ;;
esac

printf 'Building tacet and tacet-daemon (release)...\n'
if ! (cd "$REPO_ROOT" && cargo build --release -p tacet-cli -p tacet-daemon); then
    error "cargo build failed; fix the build errors and retry"
fi
for bin in tacet tacet-daemon; do
    if [ ! -f "$TARGET_DIR/release/$bin" ] || [ ! -x "$TARGET_DIR/release/$bin" ]; then
        error "built binary missing or not executable: $TARGET_DIR/release/$bin"
    fi
done

if [ ! -d "$PREFIX" ]; then
    mkdir -p "$PREFIX" 2>/dev/null || error "cannot create install prefix: $PREFIX"
fi
[ -d "$PREFIX" ] || error "install prefix is not a directory: $PREFIX"
[ -w "$PREFIX" ] || error "install prefix is not writable: $PREFIX"

STAGE=$(mktemp -d "$PREFIX/.tacet-install.XXXXXX") || error "cannot create staging directory in $PREFIX"
cleanup() {
    rm -rf -- "$STAGE"
}
trap cleanup EXIT HUP INT TERM

for bin in tacet tacet-daemon; do
    cp "$TARGET_DIR/release/$bin" "$STAGE/$bin" || error "failed to stage $bin"
    chmod 0755 "$STAGE/$bin" || error "failed to set permissions on staged $bin"
    [ -x "$STAGE/$bin" ] || error "staged binary is not executable: $bin"
done
for bin in tacet tacet-daemon; do
    mv -f "$STAGE/$bin" "$PREFIX/$bin" || error "failed to install $bin into $PREFIX"
done
rm -rf -- "$STAGE"
trap - EXIT HUP INT TERM

if [ ! -d "$HOME/.tacet" ]; then
    mkdir -p "$HOME/.tacet" 2>/dev/null || error "cannot create $HOME/.tacet"
fi
chmod 0700 "$HOME/.tacet" || error "cannot set permissions on $HOME/.tacet"

printf 'Installed tacet and tacet-daemon into %s\n' "$PREFIX"
printf 'Prepared %s/.tacet (mode 0700); no secret was read or copied.\n\n' "$HOME"
cat <<EOF
Next steps:
  1. Add the install directory to PATH if needed: export PATH="$PREFIX:\$PATH"
  2. Copy deploy/tacet.env.example to ~/.config/tacet/tacet.env (mode 0600) and set TACET_API_KEY.
  3. Run "tacet init --check" in your repository, then "tacet init".
  4. Install deploy/tacet-daemon.service as a user unit, then: systemctl --user enable --now tacet-daemon
  5. Open the local web panel at http://127.0.0.1:7878/ (write token in ~/.tacet/api-token).
  Guide: docs/INSTALL.md (Francais: docs/INSTALL.fr.md)
EOF
