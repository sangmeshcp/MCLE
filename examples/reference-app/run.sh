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
# -L: under `bazel test` the files are links.
cp -RL "$here/$cloud/." "$work/"
cp "$here/drive.sh" "$work/"
cd "$work"

# Every MCLE run below must answer on the same ports: resources record them.
read -r MCLE_PORT MCLE_KAFKA_PORT PORT <<PORTS
$(python3 -c 'import socket
s = [socket.socket() for _ in range(3)]
[x.bind(("127.0.0.1", 0)) for x in s]
print(*[x.getsockname()[1] for x in s])')
PORTS
export MCLE_PORT MCLE_KAFKA_PORT PORT

# OCI's relational database is MySQL, the others' is PostgreSQL.
case $cloud in
    oci) url_variable=MCLE_EXTERNAL_MYSQL_URL ;;
    *) url_variable=MCLE_EXTERNAL_POSTGRES_URL ;;
esac
eval "url=\${$url_variable:-}"
if [ -n "$url" ]; then
    # Terraform is told the login of the server you provide.
    eval "$(DB_URL=$url python3 -c 'import os, shlex
from urllib.parse import unquote, urlsplit
u = urlsplit(os.environ["DB_URL"])
for name, value in [("username", u.username), ("password", u.password), ("name", u.path[1:])]:
    print(f"export TF_VAR_db_{name}={shlex.quote(unquote(value or str()))}")')"
elif [ -n "${CI:-}" ]; then
    echo "CI must set $url_variable: the database step is not optional" >&2
    exit 1
else
    export REFAPP_SKIP_DB=1
    printf '!!!\n!!! %s is not set: THE RELATIONAL DATABASE STEP WILL BE SKIPPED.\n!!!\n' "$url_variable" >&2
fi

# Where a cloud's Kafka bootstrap address is a Terraform variable, it is MCLE's.
export TF_VAR_kafka_bootstrap="localhost:$MCLE_KAFKA_PORT"

mcle_tf() { "$mcle" tf --iam enforce --strict=L2 "$@"; }

# IBM's Terraform provider is not mirrored everywhere: REFAPP_PROVISION=sdk makes the same
# resources with the SDKs instead. CI must use Terraform.
sdk=
if [ "${REFAPP_PROVISION:-}" = sdk ] && [ -f provision.py ]; then
    test -z "${CI:-}" || { echo "CI must provision with Terraform" >&2; exit 1; }
    sdk=1
    printf '!!!\n!!! PROVISIONING WITH THE SDKs: main.tf IS NOT APPLIED.\n!!!\n' >&2
fi

[ -n "$sdk" ] || mcle_tf -- init -input=false
# Stands for the administrator who runs Terraform, where the cloud has no implicit one.
if [ -f bootstrap.py ]; then
    mcle_tf --terraform python3 -- bootstrap.py
fi
if [ -n "$sdk" ]; then
    mcle_tf --terraform python3 -- provision.py
else
    mcle_tf -- apply -auto-approve -input=false
    mcle_tf -- plan -input=false -detailed-exitcode
    "$terraform" output -json > outputs.json
fi

# The app is not Terraform: `mcle run --proxy` gives it the same HTTPS proxy and CA, so its SDKs
# call the cloud's real host names. It continues from the state the Terraform runs left, and
# hands its own on to the next run.
export OUTPUTS="$work/outputs.json"
app() {
    "$mcle" run --proxy --iam enforce "$@" --state-import .mcle/state.json \
        --artifacts-dir .mcle/app -- sh drive.sh
    cp .mcle/app/state.json .mcle/state.json
}
if [ "$cloud" = ibm ]; then
    # MCLE serves Cloud Logs and Cloud Monitoring at L1, which --strict=L2 rejects. So the app
    # runs strictly without them, then again with them and without --strict.
    export REFAPP_SKIP_TELEMETRY=1
    app --strict=L2
    unset REFAPP_SKIP_TELEMETRY
    printf '!!!\n!!! NOW WITH LOGS AND METRICS, WITHOUT --strict: they are L1 in MCLE.\n!!!\n' >&2
    app
else
    app --strict=L2
fi
[ -n "$sdk" ] || mcle_tf -- destroy -auto-approve -input=false

if [ -n "${REFAPP_SKIP_DB:-}" ]; then
    echo "PASS (WITHOUT the relational database step): $cloud"
else
    echo "PASS: $cloud"
fi
