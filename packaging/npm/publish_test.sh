#!/bin/sh
# Runs publish.sh against a stand-in `npm`, so nothing is published.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
cat >"$tmp/bin/npm" <<'NPM'
#!/bin/sh
case $1 in
    view) grep -qx "$2" "$PUBLISHED" && echo "${2##*@}" || exit 1 ;;
    publish) echo "$(basename "$2") $4" >>"$LOG" ;;
esac
NPM
chmod +x "$tmp/bin/npm"

run() {
    version=$1
    rm -rf "$tmp/pkg" "$tmp/log"
    mkdir "$tmp/pkg"
    : >"$tmp/log"
    for name in mcle mcle-darwin mcle-linux-arm64 mcle-linux-x64; do
        : >"$tmp/pkg/$name-$version.tgz"
    done
    (cd "$tmp" && PATH="$tmp/bin:$PATH" PUBLISHED="$tmp/published" LOG="$tmp/log" \
        sh "$here/publish.sh" pkg >/dev/null)
}

expect() {
    printf '%s\n' "$@" | diff - "$tmp/log"
}

: >"$tmp/published"
v=0.2.0
run 0.2.0
expect "mcle-linux-x64-0.2.0.tgz latest" "mcle-linux-arm64-0.2.0.tgz latest" \
    "mcle-darwin-0.2.0.tgz latest" "mcle-$v.tgz latest"
run 0.2.0-rc.1
expect "mcle-linux-x64-0.2.0-rc.1.tgz next" "mcle-linux-arm64-0.2.0-rc.1.tgz next" \
    "mcle-darwin-0.2.0-rc.1.tgz next" "mcle-$v-rc.1.tgz next"
printf '%s\n' mcle-linux-x64@0.2.0 mcle-darwin@0.2.0 >"$tmp/published"
run 0.2.0
expect "mcle-linux-arm64-0.2.0.tgz latest" "mcle-$v.tgz latest"
echo "publish.sh: ok"
