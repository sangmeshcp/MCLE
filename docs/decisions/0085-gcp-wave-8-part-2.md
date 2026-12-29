# 0085: Google Cloud, wave 8, part 2

Date: 2026-12-28 · Status: accepted

The most used operations [0080](0080-gcp-wave-8.md) left at L0. No new dependency, spec or
engine trait.

## Pub/Sub

- A topic keeps a publish log while it retains messages, a subscription retains acked messages
  or a snapshot of it exists. A snapshot copies the unacked backlog; seek restores from the
  copy and the log, or from the log by time.
- Schemas have revisions, and a topic with schema settings refuses messages that do not match.
  Avro and Protocol Buffers are parsed and checked by hand, in JSON and BINARY, so no
  dependency was added. [VERIFY] binary protobuf with fields the schema does not declare is
  refused.

## Cloud Storage

- Soft delete keeps deleted and replaced objects for the bucket's policy (7 days by default),
  and deleted buckets too. Retention periods, object retention and holds refuse deletes and
  overwrites. Managed folders, folders, HMAC keys, move and bulk restore are served.
- An HMAC-signed XML API request names the key's service account as its caller. The signature
  is not verified, as for signed URLs.
- [VERIFY] the error messages for retention and holds.

## Cloud Logging

- Sinks deliver to Pub/Sub, Cloud Storage and BigQuery (rows only with a BigQuery emulator),
  and exclusions drop entries after log-based metrics count them. Log buckets, views and links
  are records.
- Delivery crosses services through the Pub/Sub engine's relay, so no service depends on
  another.
- [VERIFY] the object names of the Storage export, the format of `writerIdentity` and the
  default view names.
- `projects.locations.get`, `list` and `operations.*` stay L0: another service answers those
  paths on the shared endpoint.

## Cloud SQL, Cloud Tasks, Cloud KMS

- A backup, restore or clone carries settings, databases and users, not data. A point-in-time
  clone is refused.
- `tasks.buffer` needs a queue with `httpTarget.uriOverride.host`.
- Import jobs have IAM policies.

## Resource Manager, Firestore, Artifact Registry

- Any numeric id is an organization. Folders, tag keys, values and bindings are records under
  the v3 API; no project is nested in a folder and tags are not evaluated.
- Firestore backup schedules are records. `partitionQuery` cuts the documents a collection
  group query matches now into ranges. Database and index operations now carry `@type` in
  their response, which the REST protobuf client needs.
- Artifact Registry rules and cleanup policies are checked and stored, not applied.
  Annotations on packages and versions are kept.

## Compute Engine

- `aggregatedList` covers the stored collections and takes only a name filter.
- Resource policies grant access to that resource.
- `getHealth` reports every member of an instance group backend as HEALTHY: nothing probes.
  [VERIFY] what the service reports for a group it has not probed yet.
- Managed instance groups create no instances, so their instance, error and per-instance
  config listings are empty. Regional managed groups are served.

## Eventarc, Service Networking

- Channels, channel connections, message buses, pipelines, enrollments, Google API sources and
  the Google channel config are records. A channel is ACTIVE at once; [VERIFY] the service
  keeps a third-party channel PENDING until the provider connects.
- Peered DNS domains and VPC Service Controls settings are records.

## Left at L0

- Secret Manager: regional `locations.get` and `list` (another service answers those paths),
  `locations.backups.*`, operations, `rotateSecret` and managed rotation, which needs a
  database behind it.
- Service Usage `operations.*`: every operation is returned finished, and `/v1/operations/{id}`
  is answered by another service on the shared endpoint. The same applies to Eventarc's
  operations.
- Artifact Registry files, attachments, language package listings and project settings.
- Cloud SQL export, import, failover, replicas and certificates.
- Resource Manager project create, update and delete, liens and org policies.
