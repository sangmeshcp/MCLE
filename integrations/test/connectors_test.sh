#!/bin/bash
# Runs mcle-ci.sh, the Buildkite hooks, the GitLab service script and the Tekton step script
# against a real release, from this checkout: connectors_test.sh [tag]
set -euo pipefail

tag=${1:-v0.3.0}
root=$(cd "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d)
cleanup() {
  for d in "$tmp/ci" "$tmp"/mcle-*/ "$tmp/service"; do
    if [[ -d $d ]]; then MCLE_CI_DIR=$d sh "$root/integrations/mcle-ci.sh" stop; fi
  done
  rm -rf "$tmp"
}
trap cleanup EXIT
export NO_PROXY=localhost,127.0.0.1 XDG_DATA_HOME="$tmp/data"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}
unsupported() {
  curl -s -o /dev/null -H 'X-Amz-Target: DynamoDB_20120810.NoSuchOp' -d '{}' "$MCLE_ENDPOINT/"
}

echo "== mcle-ci.sh"
export MCLE_CI_DIR="$tmp/ci" MCLE_CI_VERSION="$tag"
sh "$root/integrations/mcle-ci.sh" start
# shellcheck disable=SC1091
. "$MCLE_CI_DIR/env.sh"
[[ -n $AWS_ENDPOINT_URL && -n $MCLE_KAFKA_BOOTSTRAP ]] || fail "env not exported"
curl -fsS "$MCLE_ENDPOINT/_mcle/ready" >/dev/null
MCLE_CI_STRICT=L1 sh "$root/integrations/mcle-ci.sh" report "$tmp/report"
unsupported
status=0
MCLE_CI_STRICT=L1 sh "$root/integrations/mcle-ci.sh" report "$tmp/report" || status=$?
[[ $status == 10 ]] || fail "strict exit was $status, expected 10"
[[ -s $tmp/report/report.xml ]] || fail "no junit report"
pid=$(cat "$MCLE_CI_DIR/pid")
sh "$root/integrations/mcle-ci.sh" stop
if kill -0 "$pid" 2>/dev/null; then fail "instance still running after stop"; fi

echo "== buildkite hooks"
(
  cd "$tmp"
  unset MCLE_CI_DIR MCLE_CI_VERSION MCLE_ENDPOINT
  export TMPDIR="$tmp" BUILDKITE_JOB_ID=test BUILDKITE_PLUGIN_MCLE_VERSION="$tag"
  export BUILDKITE_PLUGIN_MCLE_STRICT=L1
  export MCLE_CI_SCRIPT_URL="file://$root/integrations/mcle-ci.sh"
  export MCLE_CI_INSTALLER="$root/install.sh"
  # shellcheck disable=SC1091
  . "$root/integrations/buildkite/hooks/environment"
  curl -fsS "$MCLE_ENDPOINT/_mcle/ready" >/dev/null
  unsupported
  status=0
  bash "$root/integrations/buildkite/hooks/pre-exit" || status=$?
  [[ $status == 10 ]] || fail "pre-exit exit was $status, expected 10"
  [[ -s mcle-report/report.md ]] || fail "no buildkite report"
)

echo "== gitlab service script"
MCLE_CI_DIR="$tmp/service" MCLE_CI_VERSION="$tag" sh "$root/integrations/mcle-ci.sh" start
url=$(sed -n 's/^MCLE_ENDPOINT=//p' "$tmp/service/env")
python3 - "$root/integrations/gitlab/mcle.gitlab-ci.yml" "$url" >"$tmp/gitlab.sh" <<'PY'
import sys, yaml
steps = yaml.safe_load(open(sys.argv[1]))[".mcle-service"]["before_script"]
print("set -e")
print("\n".join(steps).replace("http://mcle:4700", sys.argv[2]))
print("test \"$AWS_ENDPOINT_URL\" = " + sys.argv[2])
print("curl -fsS --cacert \"$SSL_CERT_FILE\" \"${MCLE_ENDPOINT/http:/https:}/_mcle/health\" >/dev/null")
PY
bash "$tmp/gitlab.sh"

echo "== tekton task script"
python3 - "$root/integrations/tekton/mcle-task.yaml" >"$tmp/tekton.sh" <<'PY'
import sys, yaml
print(yaml.safe_load(open(sys.argv[1]))["spec"]["steps"][0]["script"])
PY
mkdir -p "$tmp/tekton"
tekton() {
  (
    cd "$tmp/tekton"
    env -u MCLE_CI_DIR TMPDIR="$tmp/tekton" MCLE_CI_VERSION="$tag" MCLE_CI_REF=main \
      MCLE_CI_ARGS='' MCLE_CI_STRICT=L1 MCLE_CI_SCRIPT_URL="file://$root/integrations/mcle-ci.sh" \
      MCLE_CI_INSTALLER="$root/install.sh" MCLE_SCRIPT="$1" sh "$tmp/tekton.sh"
  )
}
# shellcheck disable=SC2016
tekton 'curl -fsS "$MCLE_ENDPOINT/_mcle/ready" >/dev/null'
status=0
# shellcheck disable=SC2016
tekton 'curl -s -o /dev/null -H "X-Amz-Target: DynamoDB_20120810.NoSuchOp" -d "{}" "$MCLE_ENDPOINT/"' ||
  status=$?
[[ $status == 10 ]] || fail "tekton step exit was $status, expected 10"
[[ -s "$tmp/tekton/mcle-report/report.xml" ]] || fail "no tekton report"
echo "connectors_test: passed"
