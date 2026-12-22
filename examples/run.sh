#!/bin/sh
# Runs every example of one language (python, go or node) under `mcle run --strict=L2`.
# MCLE_BIN is the emulator binary; it defaults to `mcle` on PATH.
set -eu
language=${1:?usage: run.sh python|go|node}
mcle=${MCLE_BIN:-mcle}
cd "$(dirname "$0")"
for dir in */"$language"; do
    echo "== $dir"
    case $language in
        python) (cd "$dir" && "$mcle" run --strict=L2 --kafka-port 0 -- python3 main.py) ;;
        go) (cd "$dir" && "$mcle" run --strict=L2 --kafka-port 0 -- go run .) ;;
        node) (cd "$dir" && npm ci --no-audit --no-fund && "$mcle" run --strict=L2 --kafka-port 0 -- node main.js) ;;
        *) echo "unknown language: $language" >&2; exit 2 ;;
    esac
done
