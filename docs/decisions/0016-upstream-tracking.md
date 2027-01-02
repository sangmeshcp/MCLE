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
  An older model vendored by hand needs `retained` too, or the sync moves it to the newest one.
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

RFC 0003 (2026-12-04) lets a service answer several protocols and API versions: CloudWatch
serves CBOR, JSON and query clients; OCI Functions serves `20181201` and `20260325`; Azure
detection matches tenant-scoped Entra paths (`azure-identity` floor 1.25.0); a route that
changes upstream stays served from the retained previous spec. Remaining:

- A fixture whose resource type the previous provider major does not have carries
  `# needs: <namespace>/<provider> >= <version>`, the release that added the type by the
  provider's CHANGELOG. With `TF_PROVIDER_VERSION` set, `run.py` reports it as N/A after `init`
  when the installed provider is older; without it (the latest provider) the fixture always runs.
- Floor expected failures (`TF_XFAIL` in the canary), measured on 2026-12-04 against google
  7.46.2, oci 8.29.0 and ibm 1.89.0:
  - azurerm 4.x `azurerm_private_dns_zone_virtual_network_link`: the fixture uses the 5.x
    argument names.
- google 7.x `google_secret_manager_secret_version` and oci 8.x `oci_functions_application`,
  `oci_functions_function` were expected failures until 2026-12-07, when the canary reported
  them as unexpected passes. Their apply and destroy succeed on the floor, so they are no
  longer listed.
- Key Vault clients that reach the emulator through a plain host (`localhost`) are told apart
  from App Configuration by the dotted `api-version` (`7.5`); both serve `GET /keys`.
- Responses are not projected onto the requested API version; clients see the stored superset.
- Added on 2027-01-02, against aws 5.100 and azurerm 4: `aws_batch_compute_environment`,
  `aws_batch_job_queue`, `aws_config_configuration_aggregator` and `azurerm_cdn_frontdoor_route` use
  arguments or blocks that the previous major does not have. `aws_s3tables_table_bucket`, `_namespace`
  and `_table` fail because aws 5 does not expect the default encryption that a table bucket reports;
  aws 6 marks it as computed.
- `aws_mq_broker` fails on aws 5 because it reads a RabbitMQ broker's users back and then plans a
  change; aws 6 leaves them as they are.
- `oci` before 2.174 ignores `OCI_METADATA_BASE_URL` for instance principals; the floor is
  2.174.0.

## Excerpt re-verification log

- 2026-12-07: all IBM excerpts re-checked against their SDK's REST paths and methods; no
  excerpt operation changed, so only `tracks_ref` moved.
  - keyprotect-go-client v0.17.4 replaced the hand-written client with a generated one
    (`ibmkeyprotectapiv2`); all 11 excerpt operations keep their method and path.
  - event-notifications-go-admin-sdk v0.26.0 reworked the metrics and SMTP operations, which the
    excerpt does not include.
  - platform-services-go-sdk v0.103.6, networking-go-sdk v0.56.3 and ibm-cos-sdk-go v1.15.2 only
    add operations; secrets-manager, code-engine, container-registry and cos-config changed
    only their version or doc comments.
- 2026-12-29 ([0091](0091-oci-ibm-catalogue.md)): every operation of the OCI excerpts that was
  in oci-go-sdk v65.132.0 is still in v65.134.1 with the same method and path (the four
  pre-authenticated request URLs are not in the SDK). The same holds for code-engine-go-sdk
  v6.0.37 to v6.0.47 (function invocation URLs are not in the SDK), networking-go-sdk v0.56.3
  to v0.57.0 and secrets-manager-go-sdk v2.0.27 to v2.0.37; v2.0.36 to v2.0.37 changed only
  the version and `go.mod`, and `tracks_ref` moved to it. azure-cosmos 4.17.2 was not compared
  file by file; the Cosmos DB SDK tests pass with it.
- 2027-01-01: secrets-manager-go-sdk v2.0.37 to v2.0.38 changed only the version and `go.mod`.

