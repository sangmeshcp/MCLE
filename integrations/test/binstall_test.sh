#!/bin/sh
# Checks the binstall metadata of mcle-cli against a published release:
#   binstall_test.sh [version]
set -eu

version=${1:-0.2.0}
root=$(cd "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/src"
echo 'fn main() {}' >"$tmp/src/main.rs"
{
    printf '[package]\nname = "mcle-cli"\nversion = "%s"\nedition = "2021"\n' "$version"
    printf 'repository = "https://github.com/sangmeshcp/MCLE"\n\n[[bin]]\nname = "mcle"\npath = "src/main.rs"\n\n'
    sed -n '/^\[package\.metadata\.binstall/,/^\[lints\]/p' "$root/crates/mcle-cli/Cargo.toml" | sed '/^\[lints\]/d'
} >"$tmp/Cargo.toml"

cargo binstall --no-confirm --no-track --disable-telemetry --strategies crate-meta-data \
    --manifest-path "$tmp" --install-path "$tmp/bin" mcle-cli
"$tmp/bin/mcle" --version | grep -Fx "mcle $version"
