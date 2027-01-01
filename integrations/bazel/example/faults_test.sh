#!/bin/sh
# The first read is throttled, the second succeeds.
set -eu
read_secret() {
    curl -sS --noproxy "*" -H "Content-Type: application/x-amz-json-1.1" \
        -H "X-Amz-Target: secretsmanager.GetSecretValue" \
        -d '{"SecretId": "orders"}' "$AWS_ENDPOINT_URL"
}
read_secret | grep ThrottlingException
read_secret | grep s3cret
