# 0016 — Following upstream API changes, keeping old clients working

Date: 2026-12-03 · Status: accepted

## Context

The clouds change their contracts continuously: AWS models move several times a week, and
clients change wire behaviour independently (the Go SDK moved CloudWatch to rpcv2 CBOR). MCLE
must pick up new operations quickly without breaking clients built against older contracts.

## Decision

Two daily jobs in `.github/workflows/upstream.yml`:

1. **Spec sync.** `cargo xtask spec-sync --write` fetches every vendored spec at its upstream
   default-branch HEAD (`git ls-remote` + raw file, no API token needed) and, for each file
   whose bytes changed, reports a contract diff:
   - additive: operations, members, enum values; new shapes with required members;
   - breaking: removed operations, changed routes or protocol, removed members or enum values,
     members that became required on an existing shape;
   - the upstream licence must still match the vendored licence text.
   It updates the file, `specs.lock` and the services' `source` refs, then the job regenerates,
   runs the gates and opens (or refreshes) one PR per day, titled with `(breaking)` or
   `(gates failing)` when that applies. Merging is a human decision.
2. **Client canary.** The SDK and Terraform suites run against the newest client releases and
   against a floor: `tests/sdk/requirements-floor.txt` and the previous major of every
   Terraform provider (aws `~> 5.0`, azurerm `~> 4.0`, google `~> 7.0`, oci `~> 8.0`, ibm
   `~> 1.0`). Every provider runs even when an earlier one fails; a failure opens or updates a
   `client-canary` issue.

Backward compatibility:

- **Operations never disappear.** When upstream drops an operation, the previous file is kept
  as a retained spec (`<name>.<ref12>.json`, `retained = …` in `specs.lock`) and listed in the
  service's `extra_specs`; codegen merges newest-first, so old routes keep resolving.
- **Responses are supersets.** Stored records keep every member ever written; SDKs ignore
  members they do not model, so a newer contract does not break older clients.
- **Requests are lenient.** Members that became required upstream are not enforced unless a
  service's semantics need them.
- **Floors move deliberately**, in a PR that says which clients stop being supported.

Excerpt specs (OCI, IBM and MCLE-authored subsets) have no machine-readable upstream. Those
written from a client SDK record it in `specs.lock` (`tracks` = repository, `tracks_ref` = the
release they were checked against, taken from the Terraform provider's `go.mod`). Spec sync looks
up the newest same-major release tag of each and lists excerpts that are behind, with compare
links, in the report and in one open `spec-excerpt` issue. After re-verifying an excerpt against
the new release, bump its `tracks_ref`. Identity excerpts (metadata and token endpoints) have no
SDK to track and stay manual; the canary covers their clients.

## Known gaps

- A service answers one protocol and one API version at a time (see 0015). Serving several
  (CloudWatch over JSON for botocore 1.44, Azure `api-version` projections, GCP `v1beta`) needs
  the request's protocol and version in `RequestContext`: RFC 0003.
- Terraform AWS provider 5.x (aws-sdk-go-v2 cloudwatch v1.45) sends CloudWatch requests as
  `awsQuery`, so `aws_cloudwatch_metric_alarm` fails on the floor; the canary lists it in
  `TF_XFAIL` (`tests/terraform/run.py`), which also fails the run if it starts passing.
- Floor expected failures (`TF_XFAIL` in the canary), measured on 2026-12-04 against google
  7.46.2, oci 8.29.0 and ibm 1.89.0:
  - aws 5.x `aws_cloudwatch_metric_alarm`: awsQuery, above.
  - azurerm 4.x `azurerm_private_dns_zone_virtual_network_link`: the fixture uses the 5.x
    argument names.
  - google 7.x `google_secret_manager_secret_version`: apply and destroy succeed, but 7.x never
    reads the version back (`versions.access`), so the fixture's marker is not exercised.
  - oci 8.x `oci_functions_application`, `oci_functions_function`: the 8.x provider calls
    Functions at API version `20181201`; MCLE serves `20260325` only (RFC 0003).
- `azure-identity` before 1.26 asks for `/{tenant}/v2.0/.well-known/openid-configuration`
  without an Azure header, so cloud detection cannot route it (detection has no pattern rule).
  The floor is 1.26.0 until RFC 0003 adds path-pattern detection.
- `oci` before 2.174 ignores `OCI_METADATA_BASE_URL` for instance principals; the floor is
  2.174.0.
- A route changed upstream for an operation that keeps its name serves only the new route.
