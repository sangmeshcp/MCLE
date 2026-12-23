#!/bin/sh
# tag.sh <version> <commit>: creates the tags `go get` needs for the Go modules, which live in
# subdirectories. Needs `gh`, GH_TOKEN and GITHUB_REPOSITORY. A tag already on the commit is
# left alone; one elsewhere is an error, because the Go module proxy never forgets a version.
set -eu

[ $# -eq 2 ] || { echo "usage: tag.sh <version> <commit>" >&2; exit 2; }
for module in integrations/go integrations/go/testcontainers; do
    tag=$module/v$1
    if at=$(gh api "repos/$GITHUB_REPOSITORY/git/ref/tags/$tag" --jq .object.sha 2>/dev/null); then
        [ "$at" = "$2" ] || { echo "tag.sh: $tag is on $at, not $2" >&2; exit 1; }
        echo "$tag exists"
    else
        gh api "repos/$GITHUB_REPOSITORY/git/refs" -f "ref=refs/tags/$tag" -f "sha=$2" >/dev/null
        echo "created $tag"
    fi
done
