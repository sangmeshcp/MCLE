#!/bin/sh
# Applies the program to a private MCLE, checks that a second preview plans nothing, and destroys.
# Needs `mcle` and `pulumi` on PATH and requirements.txt installed for `python3`.
set -eu
cd "$(dirname "$0")"
state=$(mktemp -d)
trap 'rm -rf "$state"' EXIT
export PULUMI_BACKEND_URL="file://$state" PULUMI_CONFIG_PASSPHRASE="" PULUMI_SKIP_UPDATE_CHECK=1
mcle run --proxy --strict=L2 -- sh -ec '
    pulumi stack init test --non-interactive
    pulumi up --yes --skip-preview --non-interactive
    pulumi preview --expect-no-changes --non-interactive
    pulumi destroy --yes --skip-preview --non-interactive
    pulumi stack rm --yes --non-interactive
'
echo "pulumi: passed"
