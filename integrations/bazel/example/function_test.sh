#!/bin/sh
# Deploys the package that Bazel built, and calls it.
set -eu
lambda="$AWS_ENDPOINT_URL/2015-03-31/functions"
printf '{"FunctionName": "hello", "Runtime": "python3.13", "Handler": "app.handler",
  "Role": "arn:aws:iam::000000000000:role/hello", "Code": {"ZipFile": "%s"}}' \
    "$(base64 <"$(dirname "$0")/hello.zip" | tr -d '\n')" |
    curl -fsS --noproxy "*" -H "Content-Type: application/json" -d @- "$lambda" >/dev/null
curl -fsS --noproxy "*" -d '{"name": "bazel"}' "$lambda/hello/invocations" | grep "hello bazel"
