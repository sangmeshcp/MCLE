# 0091: the OCI and IBM services DESIGN.md §12.3 names

Date: 2026-12-29. Status: accepted.

## What was there

None of OCI Cache, Certificates, Connector Hub or Data Flow. IBM Event Streams served its
topics over the Kafka protocol only; its admin REST API was missing. There was no Db2 or
OpenShift support.

## Decisions

- **OCI Cache** (L2): clusters are records with nodes and work requests; the data plane is the
  Valkey engine (a sidecar, or `MCLE_EXTERNAL_REDIS_URL`).
- **Certificates** (L2): authorities and certificates are real X.509, issued with the KMS
  engine's key pairs. `kmsKeyId` is recorded and the KMS key is not used. CSR-based and
  externally managed configurations are refused. Issuing from an authority also takes
  `CERTIFICATE_AUTHORITY_APPLY`.
- **Connector Hub** (L2): a mover per sandbox reads Streaming and hands batches to Functions,
  Notifications, Object Storage or another stream over the event bus. Other sources, function
  tasks and other targets are refused. Batches are not held for the batch time, a failed
  target is not retried by the connector, and the connector's own policies are not evaluated.
  The gzip files use stored blocks, so no compression dependency was added.
- **Data Flow** (L1): records. A run stays `ACCEPTED`; no Spark runs. Reporting `SUCCEEDED`
  would be false, and `FAILED` would break a caller that only launches runs.
- **Event Streams admin REST** (L1): topics and the REST producer v2 on MCLE's Kafka listener.
  No approved SDK covers it, so the tests use plain HTTP and read the topics over Kafka.
  (Since 2027-01-01 the topic operations are L2, see [0062](0062-ibm-test-clients.md).)
- **Db2** (control plane, L1): `dashdb-for-transactions` resource instances. Resource keys are
  refused because there is no server to name, and the Db2 SaaS API is not served.
- **Red Hat OpenShift on IBM Cloud** (control plane): clusters with a `4.x_openshift` version
  are records, with `--kubernetes` too. k3s is not used, so that nothing passes for OpenShift.
- **IBM Data Engine is not built.** IBM withdrew it: no new instances from 2024-02-18, support
  for existing ones ended 2025-01-18 and remaining instances are deleted. Source:
  the README of IBM's module
  <https://github.com/terraform-ibm-modules/terraform-ibm-data-engine> (read 2026-12-29).

## Specs

`redis`, `certificates`, `connectorhub` and `dataflow` (OCI) and `eventstreams` (IBM) are
MCLE-authored excerpts in the same form as [0003](0003-vendored-specs.md), checked against
oci-go-sdk v65.134.1 and eventstreams-go-sdk v1.4.1 and recorded in `specs.lock`.

## [VERIFY]

- OCI Cache limits (1–5 nodes, 2–500 GB per node, 1–99 shards) and response status codes.
- Connector Hub: the record shape sent to functions and written to objects, the object name
  `{prefix}/{connectorId}/{time}.{batch}.data.gz`, and one Notifications message per record.
- Data Flow: the permissions of the two `Change…Compartment` operations.
- Certificates: the default validity (3650 days for authorities, 90 for certificates) and the
  30-day default for scheduled deletion.
- Event Streams REST: 422 for an existing or invalid topic, the REST producer's 202 response,
  that the Writer role cannot manage topics, and reporting `replicationFactor` 1.
- Db2 plan names, and OpenShift's two-worker minimum.
