# 0081: IBM and OCI, wave 8

Date: 2026-12-28. Status: accepted.

IBM and Oracle specs here are MCLE-authored excerpts, so a low L0 count hides missing
operations. This wave closed remaining L1 operations an approved client covers, then widened
the excerpts from the official SDKs.

## Decisions

- **OCI Object Storage** serves retention rules, replication policies (with copies made as
  objects are written), `CopyObject` with its work requests, and `HeadBucket`. A bucket with
  versioning on cannot take retention rules; a replication destination is read-only.
- **OCI Identity** serves a user's API keys, auth tokens, customer secret keys and SMTP
  credentials. They are records: MCLE does not check requests against them. An API key's
  fingerprint is the MD5 of its DER public key.
- **OCI policies**: `volume-family` now grants `volumes*` and `boot-volume-backups` types. It
  granted nothing before (only denies reached).
- **IBM COS** enforces protection configuration and Object Lock default retention: protected
  objects cannot be overwritten or deleted.
- **IBM Code Engine** resolves config map and secret references in environment variables when
  a workload starts. Apps keep the references. Secrets of format `service_access` and
  `service_operator` are refused.
- **IBM VPC** flow log collectors are records: no flow logs are written to the bucket.
  Instance templates are stored prototypes that `source_template` expands.
- **Spec tracking** (issue #94): tracked SDK releases were compared route by route (Cosmos by
  client method and path names) and bumped. New SDK operations not served: OCI load balancer
  `icmpConfig`, IBM DNS Services custom resolver cache clearing.

## Not done

- `ibm/atracker`, `ibm/logs-router`, `ibm/logs`, `ibm/monitoring` stay as they are: their
  clients are not approved. The same holds for `get_rbac_status` and the worker pool
  operating system operation in Kubernetes Service, and Cloud Databases v4 reads.
- `list_worker_pools` stays L1: the Go client decodes it as a single pool.
- OCI pre-authenticated requests (they need anonymous access through the pipeline), object
  storage tiers and `RestoreObjects`, and replication of lifecycle deletions.
- IBM Code Engine builds and bindings; VPC instance groups and VPN; Secrets Manager locks and
  rotation; DNS Services custom resolvers.

## [VERIFY]

- OCI status and code for a write refused by a retention rule (403 `RetentionRuleViolation`)
  and for a write to a replication destination (403 `NotAllowed`).
- IBM COS status and code for a write refused by retention (403 `AccessDenied`).
- IBM VPC: what happens to a flow log collector when its target is deleted (MCLE keeps it).
- IBM and OCI IAM action names of the new operations, taken from the vendors' permission
  naming and not from a published catalog.
