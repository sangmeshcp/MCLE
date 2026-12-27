# 0075 — `run --proxy`, parity scenarios for four clouds, the GCS XML API

Date: 2026-12-27 · Status: accepted

## `mcle run --proxy`

- It is the proxy of `mcle tf` around any command, and answers the open question of
  [0068](0068-reference-apps.md). The CA key stays in memory unless `--ca-dir` or `MCLE_CA_DIR`
  is set; the certificates the command reads are in a 0700 directory removed on exit.
- `AWS_ENDPOINT_URL` is not set, so SDKs sign for the real hosts, which the proxy serves.
  `NODE_USE_ENV_PROXY=1` is set for Node's own `fetch`.
- The proxy has no authentication, as in `mcle tf`. A client that ignores `HTTPS_PROXY` still
  reaches the real cloud, with dummy credentials.
- A CA trust bundle is now replaced in one step: concurrent `mcle` processes sharing a CA
  directory could read half a file. Two processes creating a CA at once can still race.

## Parity scenarios

- One each for Azure Key Vault (secrets and keys), Secret Manager (REST), OCI Notifications and
  IBM Resource Manager, tested against stand-ins only.
- Key Vault needed `PATCH` without a version (`UpdateCurrentSecret`, `UpdateCurrentKey`), which
  the Python SDK sends.

## Cloud Storage

- XML object requests are rewritten to the JSON API request that does the same, so IAM,
  preconditions, faults and coverage are one. Only `storage.googleapis.com` hosts and signed
  URLs are rewritten: a plain `/<bucket>/<object>` on the emulator's address could be anything.
- Paths starting `/b/` are read as `/storage/v1/b/`, for the Node client. Bucket names have at
  least three characters, so this cannot be an XML request.
- A signed URL names its caller by the account in `X-Goog-Credential`. The signature is not
  verified, as bearer tokens are not; expiry is.
- `objects.insert` is judged on the object's name, taken from the query and the body; both are
  checked when both are there. The data requests of a resumable upload are no longer judged:
  the session URI is the credential, as Cloud Storage documents.

## Sidecars

- `mcle-embed` now reaps at start, as `mcle` does.
- The `mcle.place` label (host name and process namespace) limits reaping to containers whose
  owner could be seen from here. Containers without it are reaped as before. A host renamed
  after a crash keeps them. Networks are matched by process id only, as before.
- Redis reads its password from standard input through a short shell script that keeps the
  image's entrypoint; `psql`, `mysql` and `sqlcmd` read statements from standard input.

## Open [VERIFY]

- No container engine was available: the Redis script was run against a local `redis-server`,
  and the statements against local PostgreSQL and MariaDB, not in the images. That the images'
  entrypoints pass standard input on, and that `sqlcmd` reads a batch and `SQLCMDPASSWORD`
  through `exec -i`, is unconfirmed.
- The XML API's error codes and response headers, `ExpiredToken` for an expired signed URL,
  and Node's client with the rewritten paths.
- `OCI_CLI_CERT_BUNDLE` and `NODE_USE_ENV_PROXY` behaviour in the clients that read them.
- The permissions listed in [record and parity](../record-and-parity.md), the hand-written
  response shapes of the OCI, IBM and Azure scenarios, and Key Vault purge timing: no scenario
  has run against a real account.
