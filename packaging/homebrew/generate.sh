#!/bin/sh
# Prints the Homebrew formula for a release: generate.sh <tag> <path to its SHA256SUMS>
set -eu

[ $# -eq 2 ] || { echo "usage: generate.sh <tag> <SHA256SUMS>" >&2; exit 2; }
tag=$1
sums=$2
echo "$tag" | grep -Eqx 'v[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?' ||
    { echo "generate.sh: bad tag '$tag'" >&2; exit 1; }
version=${tag#v}
base=${version%%-*}

sum() {
    v=$(awk -v f="mcle-$base-$1.tar.gz" '$2 == f { print $1 }' "$sums")
    echo "$v" | grep -Eqx '[0-9a-f]{64}' ||
        { echo "generate.sh: no checksum for mcle-$base-$1.tar.gz in $sums" >&2; exit 1; }
    echo "$v"
}

darwin=$(sum universal-apple-darwin)
arm64=$(sum aarch64-unknown-linux-musl)
x86_64=$(sum x86_64-unknown-linux-musl)

sed -e "s/@VERSION@/$version/g" -e "s/@TAG@/$tag/g" -e "s/@BASE@/$base/g" \
    -e "s/@SHA_DARWIN@/$darwin/" -e "s/@SHA_ARM64@/$arm64/" -e "s/@SHA_X86_64@/$x86_64/" \
    "$(dirname "$0")/mcle.rb.in"
