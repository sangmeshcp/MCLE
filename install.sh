#!/bin/sh
# Installs a prebuilt mcle binary from GitHub Releases.
#
#   sh install.sh [--version v0.1.0] [--dir ~/.local/bin]
#
# MCLE_BASE_URL overrides the release download location (for a mirror); it must hold
# <tag>/SHA256SUMS and <tag>/<archive>, and needs --version.
set -eu

REPO=https://github.com/sangmeshcp/MCLE

die() {
    echo "mcle install: $*" >&2
    exit 1
}

usage() {
    cat <<USAGE
Usage: install.sh [--version VERSION] [--dir DIR]

  --version VERSION  Release to install, such as v0.1.0 (default: latest stable release)
  --dir DIR          Install directory (default: \$HOME/.local/bin)
USAGE
}

target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os" in
        Linux)
            case "$arch" in
                x86_64 | amd64) echo x86_64-unknown-linux-musl ;;
                aarch64 | arm64) echo aarch64-unknown-linux-musl ;;
                *) die "unsupported architecture '$arch' on Linux (x86_64 and arm64 are released)" ;;
            esac
            ;;
        Darwin) echo universal-apple-darwin ;;
        *) die "unsupported operating system '$os' (releases exist for Linux and macOS only; on Windows use WSL or the container image)" ;;
    esac
}

fetch() {
    curl -fsSL --retry 3 -o "$2" "$1" || die "download failed: $1"
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        die "neither sha256sum nor shasum is available; cannot verify the download"
    fi
}

latest_tag() {
    url=$(curl -fsSL --retry 3 -o /dev/null -w '%{url_effective}' "$REPO/releases/latest") ||
        die "cannot look up the latest release; pass --version"
    echo "${url##*/}"
}

main() {
    version=
    dir=
    while [ $# -gt 0 ]; do
        case "$1" in
            --version)
                [ $# -ge 2 ] || die "--version needs a value"
                version=$2
                shift 2
                ;;
            --version=*) version=${1#*=} && shift ;;
            --dir)
                [ $# -ge 2 ] || die "--dir needs a value"
                dir=$2
                shift 2
                ;;
            --dir=*) dir=${1#*=} && shift ;;
            -h | --help)
                usage
                exit 0
                ;;
            *) die "unknown option '$1' (see --help)" ;;
        esac
    done
    if [ -z "$dir" ]; then
        [ -n "${HOME:-}" ] || die "HOME is not set; pass --dir"
        dir=$HOME/.local/bin
    fi

    triple=$(target)
    command -v curl >/dev/null 2>&1 || die "curl is required"
    command -v tar >/dev/null 2>&1 || die "tar is required"

    base=${MCLE_BASE_URL:-}
    if [ -z "$base" ]; then
        base=$REPO/releases/download
    elif [ -z "$version" ] || [ "$version" = latest ]; then
        die "MCLE_BASE_URL needs --version"
    fi
    if [ -z "$version" ] || [ "$version" = latest ]; then
        version=$(latest_tag)
    fi
    tag=v${version#v}
    case "$tag" in
        *[!v0-9.rc-]*) die "'$tag' is not a release version (expected vX.Y.Z or vX.Y.Z-rc.N)" ;;
    esac
    echo "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?$' ||
        die "'$tag' is not a release version (expected vX.Y.Z or vX.Y.Z-rc.N)"

    # Archives carry the crate version; only the tag has the -rc.N suffix.
    number=${tag#v}
    name=mcle-${number%%-*}-$triple
    archive=$name.tar.gz

    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM

    echo "mcle install: downloading $archive ($tag)"
    fetch "$base/$tag/SHA256SUMS" "$tmp/SHA256SUMS"
    fetch "$base/$tag/$archive" "$tmp/$archive"

    want=$(awk -v f="$archive" '$2 == f || $2 == "*" f { print $1 }' "$tmp/SHA256SUMS")
    [ -n "$want" ] || die "SHA256SUMS has no entry for $archive; nothing installed"
    got=$(sha256_of "$tmp/$archive")
    [ "$got" = "$want" ] || die "checksum mismatch for $archive (expected $want, got $got); nothing installed"

    tar -xzf "$tmp/$archive" -C "$tmp" "$name/mcle" || die "$archive does not contain $name/mcle"
    mkdir -p "$dir" || die "cannot create $dir"
    staged=$dir/.mcle.$$
    trap 'rm -rf "$tmp" "$staged"' EXIT
    cp "$tmp/$name/mcle" "$staged" || die "cannot write to $dir"
    chmod 755 "$staged"
    mv -f "$staged" "$dir/mcle" || die "cannot install to $dir/mcle"

    echo "mcle install: installed $("$dir/mcle" --version) to $dir/mcle"
    case ":${PATH:-}:" in
        *":$dir:"*) ;;
        *) echo "mcle install: $dir is not on your PATH; add it in your shell profile" ;;
    esac
}

main "$@"
