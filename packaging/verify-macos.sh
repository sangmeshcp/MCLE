#!/bin/sh
# Checks the macOS build of a published release on this Mac: verify-macos.sh <tag>
# An Intel Mac runs the Intel half only; the Apple silicon half is checked for a valid signature,
# without which macOS refuses to start it.
set -eu

tag=$1
version=${tag#v}
version=${version%%-*}
name=mcle-$version-universal-apple-darwin
url=https://github.com/${GITHUB_REPOSITORY:-sangmeshcp/MCLE}/releases/download/$tag/$name.tar.gz

dir=$(mktemp -d)
pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null || :; rm -rf "$dir"' EXIT
curl -fsSL --retry 5 -o "$dir/mcle.tar.gz" "$url"
tar -xzf "$dir/mcle.tar.gz" -C "$dir"
bin=$dir/$name/mcle

lipo "$bin" -verify_arch x86_64 arm64
codesign --verify --strict --architecture arm64 "$bin"
said=$("$bin" --version)
echo "$said" | grep -F "$version"

"$bin" start --port 0 --port-file "$dir/port.json" &
pid=$!
tries=0
until port=$(sed -n 's/.*"http": *\([0-9]*\).*/\1/p' "$dir/port.json" 2>/dev/null) && [ -n "$port" ] &&
  curl -sf "http://localhost:$port/_mcle/ready" >/dev/null; do
  tries=$((tries + 1))
  [ "$tries" -lt 50 ] || { echo "MCLE did not become ready" >&2; exit 1; }
  sleep 0.2
done
echo "ok: $tag runs on $(uname -m)"
