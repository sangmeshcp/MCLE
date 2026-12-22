#!/bin/sh
# End-to-end checks of install.sh against a real release, including the fail-closed paths:
#   install_test.sh [tag]
set -eu

tag=${1:-v0.1.0}
base=${tag#v}
base=${base%%-*}
root=$(cd "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

sh "$root/install.sh" --version "$tag" --dir "$tmp/bin"
"$tmp/bin/mcle" --version | grep -Fx "mcle $base" || fail "wrong version installed"
"$tmp/bin/mcle" run -- true || fail "installed binary does not run"

case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) target=x86_64-unknown-linux-musl ;;
    Linux-aarch64) target=aarch64-unknown-linux-musl ;;
    Darwin-*) target=universal-apple-darwin ;;
    *) fail "unexpected host" ;;
esac
archive=mcle-$base-$target.tar.gz
mirror=$tmp/mirror/$tag
mkdir -p "$mirror"
for f in SHA256SUMS "$archive"; do
    curl -fsSL -o "$mirror/$f" "https://github.com/sangmeshcp/MCLE/releases/download/$tag/$f"
done
cp "$mirror/SHA256SUMS" "$tmp/sums"

from_mirror() {
    MCLE_BASE_URL=file://$tmp/mirror sh "$root/install.sh" --version "$tag" --dir "$tmp/neg" 2>"$tmp/err"
}
rejects() {
    if from_mirror; then fail "$1: install succeeded"; fi
    grep -q "$2" "$tmp/err" || fail "$1: unexpected message: $(cat "$tmp/err")"
    [ ! -e "$tmp/neg/mcle" ] || fail "$1: a binary was installed"
    echo "ok: $1"
}

from_mirror || fail "mirror install"
rm -rf "$tmp/neg"

grep -v "$archive" "$tmp/sums" >"$mirror/SHA256SUMS" || true
rejects "missing entry" "no entry"
cp "$tmp/sums" "$mirror/SHA256SUMS"
printf x >>"$mirror/$archive"
rejects "tampered archive" "checksum mismatch"

mkdir "$tmp/fake"
printf '#!/bin/sh\necho Plan9\n' >"$tmp/fake/uname"
chmod +x "$tmp/fake/uname"
if PATH=$tmp/fake:$PATH sh "$root/install.sh" --version "$tag" --dir "$tmp/neg" 2>"$tmp/err"; then
    fail "unsupported OS: install succeeded"
fi
grep -q "unsupported operating system" "$tmp/err" || fail "unsupported OS: $(cat "$tmp/err")"
echo "install_test: passed"
