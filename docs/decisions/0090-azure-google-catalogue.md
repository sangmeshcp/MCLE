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
- Records written by the generic facade before this change are not read by the new one (state
  from an older MCLE).
- `[VERIFY]` the error codes of a missing reference or required property.
