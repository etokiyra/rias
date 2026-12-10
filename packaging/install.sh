#!/bin/sh
# rias installer — downloads a checksum-verified release binary.
#
#   curl -fsSL https://kiyra.dev/rias/install.sh | sh
#   curl -fsSL https://kaworilinux.org/rias/install.sh | sh
#
# Environment:
#   RIAS_VERSION       install a specific version, e.g. 0.1.0 (default: latest)
#   RIAS_INSTALL_DIR   install here instead of the first writable PATH dir
#   RIAS_REPO          override the GitHub repository
#
# The script never elevates privileges and never edits shell startup files.
# After it finishes, run `rias setup` once to bootstrap Nix and create /nix.
set -eu

REPO="${RIAS_REPO:-etokiyra/rias}"
BIN="rias"
PROGRAM="rias-install"

say() { printf '%s\n' "$*" >&2; }
die() { printf '%s: %s\n' "$PROGRAM" "$*" >&2; exit 1; }

usage() {
    cat <<'EOF'
Install rias from a GitHub release.

Usage: install.sh [options]

Options:
  --prefix <dir>    Install into <dir> instead of the first writable PATH dir
  --version <ver>   Install a specific version (default: latest)
  --help            Show this help

Environment:
  RIAS_VERSION       Same as --version
  RIAS_INSTALL_DIR   Same as --prefix
  RIAS_REPO          GitHub repository (default: etokiyra/rias)
EOF
}

PREFIX="${RIAS_INSTALL_DIR:-}"
VERSION="${RIAS_VERSION:-}"

while [ "$#" -gt 0 ]; do
    case "$1" in
    --prefix)
        [ "$#" -ge 2 ] || die "--prefix needs a directory"
        PREFIX=$2
        shift 2
        ;;
    --prefix=*)
        PREFIX=${1#*=}
        shift
        ;;
    --version)
        [ "$#" -ge 2 ] || die "--version needs a version"
        VERSION=$2
        shift 2
        ;;
    --version=*)
        VERSION=${1#*=}
        shift
        ;;
    -h | --help)
        usage
        exit 0
        ;;
    *)
        die "unknown option: $1 (try --help)"
        ;;
    esac
done

[ -n "${HOME:-}" ] || die "HOME is not set"

# --- platform -------------------------------------------------------------

os=$(uname -s 2>/dev/null || true)
arch=$(uname -m 2>/dev/null || true)
[ "$os" = "Linux" ] || die "unsupported operating system: $os (rias supports Linux)"
case "$arch" in
x86_64 | amd64) cpu=x86_64 ;;
aarch64 | arm64) die "no aarch64 release yet; build from source (see README)" ;;
*) die "unsupported architecture: $arch" ;;
esac

# rias itself is a static musl binary. Fall back to the gnu build only if a
# release is missing the portable artifact.
candidates="x86_64-unknown-linux-musl x86_64-unknown-linux-gnu"

# --- tools ----------------------------------------------------------------

if command -v curl >/dev/null 2>&1; then
    fetch() { curl -fsSL "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
    fetch() { wget -q "$1" -O "$2"; }
else
    die "this installer needs curl or wget"
fi
command -v tar >/dev/null 2>&1 || die "this installer needs tar"

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    elif command -v openssl >/dev/null 2>&1; then
        openssl dgst -sha256 "$1" | sed 's/.*= //'
    else
        die "no SHA-256 tool found (need sha256sum, shasum or openssl)"
    fi
}

on_path() {
    case ":$PATH:" in
    *":$1:"*) return 0 ;;
    *) return 1 ;;
    esac
}

usable_dir() {
    [ -d "$1" ] || mkdir -p "$1" 2>/dev/null || return 1
    [ -w "$1" ]
}

# --- version --------------------------------------------------------------

tmp=$(mktemp -d "${TMPDIR:-/tmp}/rias-install.XXXXXX") || die "cannot create a temporary directory"
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

if [ -z "$VERSION" ]; then
    say "→ looking up the latest release"
    fetch "https://api.github.com/repos/$REPO/releases/latest" "$tmp/release.json" ||
        die "could not reach the GitHub API; set RIAS_VERSION"
    VERSION=$(sed -n 's/.*"tag_name": *"v\{0,1\}\([^"]*\)".*/\1/p' "$tmp/release.json" | head -n1)
    [ -n "$VERSION" ] || die "could not determine the latest version; set RIAS_VERSION"
fi
VERSION=${VERSION#v}
base="https://github.com/$REPO/releases/download/v$VERSION"

# --- download and verify --------------------------------------------------

say "→ downloading SHA256SUMS for v$VERSION"
fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" || die "could not download SHA256SUMS"

unpacked=""
for target in $candidates; do
    archive="$BIN-$VERSION-$target.tar.gz"
    say "→ downloading $archive"
    if ! fetch "$base/$archive" "$tmp/$archive"; then
        say "  download failed; trying the next build"
        continue
    fi

    expected=$(sed -n "s/^\([0-9a-f]\{64\}\)  *$archive$/\1/p" "$tmp/SHA256SUMS" | head -n1)
    [ -n "$expected" ] || die "no checksum published for $archive"
    actual=$(sha256_of "$tmp/$archive")
    [ "$expected" = "$actual" ] || die "checksum mismatch for $archive"
    say "→ checksum verified"

    rm -rf "$tmp/unpack"
    mkdir -p "$tmp/unpack"
    tar -xzf "$tmp/$archive" -C "$tmp/unpack" "$BIN" || die "could not unpack $archive"
    unpacked="$tmp/unpack/$BIN"
    break
done
[ -n "$unpacked" ] || die "no release artifact for $cpu in v$VERSION"

# --- install --------------------------------------------------------------

if [ -n "$PREFIX" ]; then
    dir=$PREFIX
    usable_dir "$dir" || die "cannot write to RIAS_INSTALL_DIR ($dir)"
elif usable_dir /usr/local/bin; then
    dir=/usr/local/bin
else
    dir=""
    for candidate in "$HOME/.local/bin" "$HOME/bin" "$HOME/.bin"; do
        if on_path "$candidate" && usable_dir "$candidate"; then
            dir=$candidate
            break
        fi
    done
    if [ -z "$dir" ]; then
        dir="$HOME/.local/bin"
        usable_dir "$dir" || die "could not create $dir"
        say ""
        say "  No writable directory on your PATH was found."
        say "  Add it with:"
        say ""
        say "    echo 'export PATH=\"$dir:\$PATH\"' >> ~/.profile"
        say ""
    fi
fi

install -m 755 "$unpacked" "$dir/$BIN" 2>/dev/null ||
    { cp "$unpacked" "$dir/$BIN" && chmod 755 "$dir/$BIN"; } ||
    die "could not write to $dir"

say "→ installed $BIN $VERSION to $dir/$BIN"
"$dir/$BIN" --version >/dev/null 2>&1 ||
    die "the installed binary did not start; inspect $dir/$BIN"

say ""
say "Next: run \`rias setup\` once. It downloads a verified static Nix,"
say "creates /nix with one sudo prompt, and indexes nixpkgs."
say ""
say "Then:"
say "  rias install hello"
say "  rias search firefox"
