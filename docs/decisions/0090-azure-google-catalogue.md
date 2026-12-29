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
