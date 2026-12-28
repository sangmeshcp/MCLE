# 0080: Google Cloud, wave 8

Date: 2026-12-28 · Status: accepted

## API Gateway and API Keys

- Two new services, `gcp/apigateway` and `gcp/apikeys`; the latter exists because a gateway's
  API key check needs keys to exist. Specs: `apigateway/v1` and `apikeys/v2` discovery documents
  from `googleapis/google-api-go-client` at the commit already pinned (BSD-3-Clause).
- A gateway answers on `<id>-<hash>.<region code>.gateway.dev`, reached as function URLs are
  (the `Host` header, decision 0041). Requests run against the OpenAPI 2.0 document of its config.
- Backends are reached like Cloud Scheduler targets (`mcle_cloud_gcp::outbound`): Cloud Run and
  Cloud Functions inside MCLE, authorized as the config's `gatewayServiceAccount` under
  `--iam enforce`; loopback http; nothing else.
- JWT keys are taken from `MCLE_OIDC_JWKS` for the issuer if set, else Google's own JWKS URLs as
  MCLE serves them, else a loopback URL.
- Refused at config creation: OpenAPI 3, gRPC configs, `x-google-management`, `x-google-quota`,
  `x-google-endpoints`, `x-google-jwt-locations`, `basic` security, operations without a backend.
  Of API key restrictions only `apiTargets` is enforced; the others are refused.
- [VERIFY] the gateway's error messages and status codes (taken from ESPv2), that the real service
  rejects an operation without `x-google-backend`, the default audience
  (`https://<managed service>`), and the default backend deadline of 15 seconds.

## Cloud Scheduler

- `jobs.run` makes one attempt at the target before answering and records `lastAttemptTime` and
  `status` (replaces the row in decision 0058). HTTP targets go through the same outbound path;
  Pub/Sub targets are published without an IAM check, as the service agent holds the permission.
  App Engine targets answer unimplemented. Schedules still do not fire by themselves.

## L1 to L2

This replaces rows of decisions 0058 and 0070.

- BigQuery routines, IAM `listAttestationRules`, `anywhereCaches.list`, `tokeninfoPost` and
  Secret Manager `secrets.create` are L2; their differences stay listed as known gaps.
  `secrets.create` still accepts a secret without `replication`; requiring it remains the
  owner's call.
- `tokeninfoV2` (GET) stays L1: no official client sends it.
- Spanner session and data operations stay L1: they only behave with the Spanner emulator,
  which could not be run here.

## Compute Engine

- Snapshots, images, health checks, backend services, URL maps, target proxies, SSL
  certificates, forwarding rules, routes, instance groups and autoscalers are records: nothing
  carries traffic or scales. References to resources MCLE holds must exist, and a referenced
  resource cannot be deleted (`resourceInUseByAnotherResource`). Private keys are not kept.
- A read of an image MCLE does not hold still synthesizes a public image.
- [VERIFY] the default values filled in (health check intervals, backend service protocol and
  timeout, route priority) against the live API.

## Cloud Monitoring

- Uptime check configs, groups, snoozes, services and SLOs are stored records: no check runs,
  groups list no members and no SLO is computed. REST only is tested for them.

## Firestore administration

- Databases, composite indexes and field overrides are records, for tools that manage them.
  Queries need no index, TTL deletes nothing, and documents are still served for a database
  that was never created. `indexes.create` refuses a single-field index, as the service does.
- [VERIFY] the refusal message for unnecessary indexes and the defaults of a new database.

## Left open

Pub/Sub snapshots, seek and schemas; Cloud Storage HMAC keys, managed folders, folders and
soft-delete restore; Cloud SQL backups and clones; KMS import jobs; Cloud Tasks buffer;
Logging exclusions, buckets, views and links; Artifact Registry rules and package patches;
Resource Manager folders, organizations and tags; Compute `aggregatedList`, `getHealth`,
managed instance listing and IAM policies.
