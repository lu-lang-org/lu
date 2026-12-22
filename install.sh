#!/bin/sh
# install.sh — Build and install the self-hosted `lu` compiler from `bootstrap/lu.c`.
# Requires only a C11 compiler (`cc`, `clang`, or `gcc`) — no Rust or external toolchain needed.
#
# Usage:
#   ./install.sh                  # installs to /usr/local/bin/lu (or ~/.local/bin/lu if not writable)
#   ./install.sh --prefix ~/.local
#   PREFIX=/opt/lu ./install.sh

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
SEED="$SCRIPT_DIR/bootstrap/lu.c"

if [ ! -f "$SEED" ]; then
    echo "error: bootstrap seed not found at $SEED" >&2
    exit 1
fi

PREFIX="${PREFIX:-}"
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix)
            PREFIX="$2"
            shift 2
            ;;
        --prefix=*)
            PREFIX="${1#--prefix=}"
            shift
            ;;
        -h|--help)
            echo "usage: $0 [--prefix <dir>]"
            exit 0
            ;;
        *)
            echo "error: unknown option '$1'" >&2
            exit 1
            ;;
    esac
done

if [ -z "$PREFIX" ]; then
    if [ -w "/usr/local/bin" ] || [ ! -e "/usr/local/bin" ] && [ -w "/usr/local" ]; then
        PREFIX="/usr/local"
    else
        PREFIX="$HOME/.local"
    fi
fi

BINDIR="$PREFIX/bin"
CC_BIN="${CC:-cc}"

mkdir -p "$BINDIR"
TMP_OUT="$BINDIR/.lu.tmp.$$"

echo "Building lu from bootstrap/lu.c using $CC_BIN..."
"$CC_BIN" -std=gnu11 -O2 -pthread -w "$SEED" -lm -o "$TMP_OUT"
mv "$TMP_OUT" "$BINDIR/lu"
chmod 755 "$BINDIR/lu"

VER=$("$BINDIR/lu" --version)
echo "Installed $VER to $BINDIR/lu"

case ":$PATH:" in
    *":$BINDIR:"*) ;;
    *)
        echo "note: add $BINDIR to your PATH to run \`lu\` from anywhere:"
        echo "  export PATH=\"$BINDIR:\$PATH\""
        ;;
esac
