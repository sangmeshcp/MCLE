#!/bin/sh
# Stands in for a test command: it sees the client settings `mcle run` gave it.
set -eu
: "${AWS_ENDPOINT_URL:?not run under mcle run}"
curl -fsS --noproxy '*' "$AWS_ENDPOINT_URL/_mcle/ready" >/dev/null
echo "recipe: passed"
