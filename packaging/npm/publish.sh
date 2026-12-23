#!/bin/sh
# publish.sh <dir of npm tarballs>: publishes the platform packages, then `mcle`, which depends
# on them. Versions npm already has are skipped, so a run can be repeated.
set -eu

[ $# -eq 1 ] || { echo "usage: publish.sh <dir>" >&2; exit 2; }
# Absolute, because npm reads a relative path such as npm/x.tgz as a GitHub repository.
dir=$(cd "$1" && pwd)

for name in mcle-linux-x64 mcle-linux-arm64 mcle-darwin mcle; do
    set -- "$dir/$name"-[0-9]*.tgz
    [ $# -eq 1 ] && [ -f "$1" ] ||
        { echo "publish.sh: expected one $name tarball in $dir" >&2; exit 1; }
    version=${1##*/"$name"-}
    version=${version%.tgz}
    if [ "$(npm view "$name@$version" version 2>/dev/null)" = "$version" ]; then
        echo "$name@$version is already published"
        continue
    fi
    case $version in
        *-*) dist_tag=next ;;
        *) dist_tag=latest ;;
    esac
    npm publish "$1" --tag "$dist_tag" --access public --provenance
done
