#!/bin/sh
# The secret came from the snapshot, not from this test.
set -eu
curl -fsS --noproxy "*" -H "Content-Type: application/x-amz-json-1.1" \
    -H "X-Amz-Target: secretsmanager.GetSecretValue" \
    -d '{"SecretId": "orders"}' "$AWS_ENDPOINT_URL" | grep s3cret
