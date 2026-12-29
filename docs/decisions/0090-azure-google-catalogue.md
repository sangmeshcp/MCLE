# 0090 — Azure and Google Cloud catalogue gaps

Date: 2026-12-29 · Status: accepted

## Decision

DESIGN.md §12.3 names Azure and Google Cloud services that had no facade. They are added from
the sources of [0047](0047-wave2-specs.md): Google discovery documents from
`googleapis/google-api-go-client` (BSD-3-Clause, ref `e0f566e`) and Azure OpenAPI files from
`Azure/azure-rest-api-specs` (MIT, ref `f86561b`), recorded in `specs/specs.lock`.

Google facades with checks of their own share `mcle_cloud_gcp::aip`: standard methods over one
record store per service, every write under its lock, finished operations kept for
`operations.get`.

## Certificate Manager

- Self-managed certificates: expiry and `sanDnsnames` are read from the leaf's DER. The private
  key is checked only for its PEM label and is not kept.
- Managed certificates: nothing is issued. With DNS authorizations the certificate is `ACTIVE`
  while every CNAME record is in a Cloud DNS zone of the sandbox, otherwise `PROVISIONING`.
  `[VERIFY]` the shape of `authorizationAttemptInfo` states and of the record data.
- A certificate used by a map entry, a map with entries, and a DNS authorization or issuance
  config used by a certificate cannot be deleted. `[VERIFY]` the real error status
  (`FAILED_PRECONDITION` is used).
- `orderBy` is refused; `filter` supports the subset of `mcle_cloud_gcp::lists`.

## Managed Service for Apache Kafka

- A cluster is a record. Its `bootstrapAddress` is the Kafka listener's `host:port`; the real
  address has no port, which would not reach a listener on a free port.
- Topics and consumer groups are the listener's (log engine `kafka/`), so all clusters of a
  sandbox list the same ones. A cluster delete removes the topics created through its API.
- Consumer groups are built from committed offsets; a group that has committed none is not
  listed. `replicationFactor` is only recorded.
- ACLs, Connect clusters and the schema registry are L0.
- `[VERIFY]` the default `kafkaVersion` (3.7.1) and the capacity limits (at least 3 vCPU, 1 to
  8 GiB per vCPU).

## Azure Application Gateway

- `applicationGateways` and WAF policies were already stored by the ARM facade's generic
  resources; the new facade adds child ids, reference checks, `start`/`stop` and typed routes.
  Public IP addresses and private endpoints stay generic ARM resources.
- Gateways the generic facade stored in older state move to the new one on first use.
- `[VERIFY]` the error codes of a missing reference or required property.

## Azure AI Search, Logic Apps, Data Factory and Synapse

- They share `mcle_cloud_azure::records`: the generic ARM methods under one lock, parent checks
  for nested resources, and a hook per service for validation, computed fields and actions.
- All are L1: no official SDK for them is a test dependency. Tests use the resource management
  SDK's generic resources and Terraform.
- Search keys are stored apart from the service, so no read of the service returns them.
- Data Factory and Synapse answer a few reads azurerm always makes with fixed defaults (managed
  virtual networks, pool encryption and geo-backup).
- `[VERIFY]` the error codes of rejected requests and the default values filled in.

## Azure Communication Services SMS

- A new `smsdata` facade. On a `communication.azure.com` host, which email shares, `POST /sms` goes
  to it. On a plain host so does a `POST` with an `api-version`; any other `/sms` is a bucket or a
  container.
- Authorized as `Microsoft.Communication/CommunicationServices/write`.
- `[VERIFY]` the message length limit (2048 characters) and the per-recipient error text.

## AlloyDB

- L2 on the database server engine, as Cloud SQL is: one PostgreSQL server per cluster, started
  by the primary instance. The tests use an external server address; no container ran.
- The initial user's password is stored apart from the cluster so that no read returns it.
- `[VERIFY]` the default `databaseVersion` (POSTGRES_17) and the permission of
  `getConnectionInfo` (`alloydb.instances.connect` is used).

## Vertex AI Search

- L1. Search is left unimplemented rather than answered with a substring match, which would not
  be an honest ranking.
- The `global-`, `us-` and `eu-discoveryengine` hosts name the service.
- `[VERIFY]` id rules of data stores, engines and documents.

## Dataflow

- L1 records. Jobs report `JOB_STATE_RUNNING` rather than staying queued, because clients wait
  for a job to leave the pending states; the service and docs say that nothing runs.
- `[VERIFY]` the job id format, the default job type of a template launch and the pipeline
  options reported for it.
