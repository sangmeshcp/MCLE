#!/bin/sh
# One cloud's reference app in a CI job on Linux x86_64: installs what the job's image lacks,
# waits for the database and runs ../run.sh. Needs python3, curl and the database server named
# by MCLE_EXTERNAL_POSTGRES_URL (OCI: MCLE_EXTERNAL_MYSQL_URL). MCLE_BIN skips the build.
set -eu
cloud=${1:?usage: run.sh aws|azure|gcp|oci|ibm}
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
tools=$(mktemp -d)
trap 'rm -rf "$tools"' EXIT
export CI="${CI:-true}"

if [ -z "${MCLE_BIN:-}" ]; then
    (cd "$root" && cargo build -p mcle-cli)
    export MCLE_BIN="${CARGO_TARGET_DIR:-$root/target}/debug/mcle"
fi

if [ -z "${TERRAFORM:-}" ] && ! command -v terraform >/dev/null; then
    version=${TERRAFORM_VERSION:-1.17.3}
    base=https://releases.hashicorp.com/terraform/$version
    zip=terraform_${version}_linux_amd64.zip
    (cd "$tools" &&
        curl -sfLO "$base/$zip" &&
        curl -sfL "$base/terraform_${version}_SHA256SUMS" | grep " $zip\$" | sha256sum -c - &&
        python3 -m zipfile -e "$zip" bin)
    chmod +x "$tools/bin/terraform"
    export TERRAFORM="$tools/bin/terraform"
fi

python3 -m venv "$tools/venv"
"$tools/venv/bin/pip" install -q -r "$here/../$cloud/requirements.txt"
export PATH="$tools/venv/bin:$PATH"

case $cloud in
    oci) url=${MCLE_EXTERNAL_MYSQL_URL:?} ;;
    *) url=${MCLE_EXTERNAL_POSTGRES_URL:?} ;;
esac
DB_URL=$url python3 - <<'PY'
import os, socket, sys, time
from urllib.parse import urlsplit
u = urlsplit(os.environ["DB_URL"])
for _ in range(120):
    try:
        socket.create_connection((u.hostname, u.port), 1).close()
        sys.exit()
    except OSError:
        time.sleep(1)
sys.exit(f"no database server at {u.hostname}:{u.port}")
PY

"$here/../run.sh" "$cloud"
