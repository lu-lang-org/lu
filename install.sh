#!/bin/sh
# install.sh — Install the `lu` compiler on macOS and Linux.
#
# Quick install (downloads prebuilt binary from GitHub Releases with SHA-256 verification):
#   curl -fsSL https://raw.githubusercontent.com/lu-lang-org/lu/main/install.sh | sh
#
# Options:
#   --version <vX.Y.Z>   Install a specific release tag (default: latest)
#   --prefix <dir>       Install into <dir>/bin (default: ~/.lu)
#   --from-source        Build locally from bootstrap/lu.c (requires cc)
#   -h, --help           Show this help

set -eu

REPO="${LU_REPO:-lu-lang-org/lu}"
VERSION="${LU_VERSION:-latest}"
PREFIX="${LU_PREFIX:-${PREFIX:-}}"
FROM_SOURCE=0

while [ $# -gt 0 ]; do
    case "$1" in
        --version)
            VERSION="$2"
            shift 2
            ;;
        --version=*)
            VERSION="${1#--version=}"
            shift
            ;;
        --prefix)
            PREFIX="$2"
            shift 2
            ;;
        --prefix=*)
            PREFIX="${1#--prefix=}"
            shift
            ;;
        --from-source)
            FROM_SOURCE=1
            shift
            ;;
        -h|--help)
            echo "usage: $0 [--version <tag>] [--prefix <dir>] [--from-source]"
            exit 0
            ;;
        *)
            echo "error: unknown option '$1'" >&2
            exit 1
            ;;
    esac
done

if [ -z "$PREFIX" ]; then
    PREFIX="$HOME/.lu"
fi
BINDIR="$PREFIX/bin"

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Darwin) os_id="darwin" ;;
        Linux)  os_id="linux" ;;
        *)
            echo "error: unsupported OS '$os' (use install.ps1 on Windows)" >&2
            exit 1
            ;;
    esac
    case "$arch" in
        arm64|aarch64) arch_id="arm64" ;;
        x86_64|amd64)  arch_id="x86_64" ;;
        *)
            echo "error: unsupported architecture '$arch'" >&2
            exit 1
            ;;
    esac
    echo "${os_id}-${arch_id}"
}

download() {
    url="$1"
    dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$url" -o "$dest"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$dest" "$url"
    else
        echo "error: curl or wget is required to download Lu" >&2
        exit 1
    fi
}

sha256_file() {
    file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file" | awk '{print $1}'
    else
        echo ""
    fi
}

build_from_source() {
    script_dir=""
    if [ -n "${0:-}" ] && [ -f "$0" ]; then
        script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
    fi
    seed="${script_dir:+$script_dir/bootstrap/lu.c}"
    if [ -z "$seed" ] || [ ! -f "$seed" ]; then
        if [ -f "./bootstrap/lu.c" ]; then
            seed="./bootstrap/lu.c"
        else
            echo "error: bootstrap/lu.c not found for --from-source build" >&2
            exit 1
        fi
    fi
    cc_bin="${CC:-cc}"
    mkdir -p "$BINDIR"
    tmp_out="$BINDIR/.lu.tmp.$$"
    echo "Building lu from $seed using $cc_bin..."
    "$cc_bin" -std=gnu11 -O2 -pthread -w "$seed" -lm -o "$tmp_out"
    mv "$tmp_out" "$BINDIR/lu"
    chmod 755 "$BINDIR/lu"
}

finish_install() {
    ver=$("$BINDIR/lu" --version)
    echo "Installed $ver to $BINDIR/lu"
    case ":$PATH:" in
        *":$BINDIR:"*) ;;
        *)
            echo ""
            echo "Add Lu to your PATH:"
            echo "  export PATH=\"$BINDIR:\$PATH\""
            ;;
    esac
}

if [ "$FROM_SOURCE" -eq 1 ]; then
    build_from_source
    finish_install
    exit 0
fi

TARGET=$(detect_target)
TMPDIR_WORK=$(mktemp -d 2>/dev/null || mktemp -d -t lu-install)
trap 'rm -rf "$TMPDIR_WORK"' EXIT INT TERM

if [ "$VERSION" = "latest" ]; then
    BASE_URL="https://github.com/$REPO/releases/latest/download"
    ARCHIVE="lu-${TARGET}.tar.gz"
else
    BASE_URL="https://github.com/$REPO/releases/download/$VERSION"
    ARCHIVE="lu-${TARGET}.tar.gz"
fi

echo "Downloading Lu ($VERSION) for $TARGET..."
if ! download "$BASE_URL/$ARCHIVE" "$TMPDIR_WORK/$ARCHIVE" 2>/dev/null; then
    # Fallback to local source build if invoked inside a cloned repository.
    if [ -f "./bootstrap/lu.c" ] || { [ -n "${0:-}" ] && [ -f "$(dirname -- "$0")/bootstrap/lu.c" ]; }; then
        echo "No prebuilt release found for $TARGET; falling back to local bootstrap/lu.c..."
        build_from_source
        finish_install
        exit 0
    fi
    echo "error: failed to download $BASE_URL/$ARCHIVE" >&2
    echo "hint: check available releases at https://github.com/$REPO/releases" >&2
    exit 1
fi

if download "$BASE_URL/checksums.txt" "$TMPDIR_WORK/checksums.txt" 2>/dev/null; then
    expected=$(grep "  ${ARCHIVE}\$" "$TMPDIR_WORK/checksums.txt" | awk '{print $1}' || true)
    actual=$(sha256_file "$TMPDIR_WORK/$ARCHIVE")
    if [ -n "$expected" ] && [ -n "$actual" ]; then
        if [ "$expected" != "$actual" ]; then
            echo "error: SHA-256 mismatch for $ARCHIVE" >&2
            echo "  expected: $expected" >&2
            echo "  actual:   $actual" >&2
            exit 1
        fi
        echo "Verified SHA-256 checksum."
    fi
fi

mkdir -p "$BINDIR"
tar -xzf "$TMPDIR_WORK/$ARCHIVE" -C "$TMPDIR_WORK"
if [ -f "$TMPDIR_WORK/lu" ]; then
    mv "$TMPDIR_WORK/lu" "$BINDIR/lu"
else
    echo "error: archive did not contain 'lu' binary" >&2
    exit 1
fi
chmod 755 "$BINDIR/lu"

finish_install
