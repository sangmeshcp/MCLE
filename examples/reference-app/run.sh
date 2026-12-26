#!/bin/sh
# Provisions one cloud's reference app with Terraform on MCLE, runs it, checks the end state
# and destroys it. MCLE_BIN and TERRAFORM name the binaries; see README.md.
set -eu
cloud=${1:?usage: run.sh aws|azure|gcp|oci|ibm}
mcle=${MCLE_BIN:-mcle}
terraform=${TERRAFORM:-terraform}
here=$(cd "$(dirname "$0")" && pwd)
test -d "$here/$cloud" || { echo "unknown cloud: $cloud" >&2; exit 2; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp -R "$here/$cloud/." "$work/"
cp "$here/drive.sh" "$work/"
cd "$work"

# The three MCLE runs below must answer on the same ports: resources record them.
read -r MCLE_PORT MCLE_KAFKA_PORT PORT <<PORTS
$(python3 -c 'import socket
s = [socket.socket() for _ in range(3)]
[x.bind(("127.0.0.1", 0)) for x in s]
print(*[x.getsockname()[1] for x in s])')
PORTS
export MCLE_PORT MCLE_KAFKA_PORT PORT

if [ -n "${MCLE_EXTERNAL_POSTGRES_URL:-}" ]; then
    # Terraform is told the login of the server you provide.
    eval "$(python3 -c 'import os, shlex
from urllib.parse import unquote, urlsplit
u = urlsplit(os.environ["MCLE_EXTERNAL_POSTGRES_URL"])
for name, value in [("username", u.username), ("password", u.password), ("name", u.path[1:])]:
    print(f"export TF_VAR_db_{name}={shlex.quote(unquote(value or str()))}")')"
elif [ -n "${CI:-}" ]; then
    echo "CI must set MCLE_EXTERNAL_POSTGRES_URL: the database step is not optional" >&2
    exit 1
else
    export REFAPP_SKIP_DB=1
    cat >&2 <<'WARNING'
!!!
!!! MCLE_EXTERNAL_POSTGRES_URL is not set: THE RELATIONAL DATABASE STEP WILL BE SKIPPED.
!!!
WARNING
fi

tf() { "$mcle" tf --iam enforce --strict=L2 -- "$@"; }

tf init -input=false
tf apply -auto-approve -input=false
tf plan -input=false -detailed-exitcode
"$terraform" output -json > outputs.json

export OUTPUTS="$work/outputs.json"
"$mcle" run --iam enforce --strict=L2 --state-import .mcle/state.json --artifacts-dir report -- sh drive.sh
# Destroy sees what the app left behind.
cp report/state.json .mcle/state.json
tf destroy -auto-approve -input=false

if [ -n "${REFAPP_SKIP_DB:-}" ]; then
    echo "PASS (WITHOUT the relational database step): $cloud"
else
    echo "PASS: $cloud"
fi
