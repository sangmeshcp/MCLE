# Compatibility

## Fidelity levels

MCLE states for every operation how faithfully it is emulated. The level is declared in the
service's manifest. CI rejects any level above L0 that a test doesn't back.

| Level | Meaning | Backed by |
|---|---|---|
| **L0** | Recognized, but not emulated. Returns HTTP 501 in the cloud's error format. | — |
| **L1 — CRUD** | Resources can be created, read, listed, updated and deleted. Shapes, identifiers and errors are native. | Rust tests against the wire protocol |
| **L2 — Functional** | Behaves as the cloud does, e.g. versions, states, lifecycles and side effects. | Tests that use the official SDKs |
| **L3 — Parity** | Matches recorded responses from the real cloud. No operation is at L3 yet. | [Parity recordings](record-and-parity.md) |

[STATUS.md](../STATUS.md) shows the level of every operation and is regenerated from the code.
The [coverage report](testing.md#coverage-report) tells you which levels your own code relies
on.

## Supported clients

MCLE is tested against the latest release and a minimum supported release ("floor") of each
client:

| Client | Floor |
|---|---|
| Official SDKs | Pinned in [`tests/sdk/requirements-floor.txt`](../tests/sdk/requirements-floor.txt) |
| IBM Go SDKs (Cloud Databases, App Configuration, COS resource configuration) | One pinned release each, in `tests/sdk/go/go.mod` |
| Terraform providers | The previous major version (see [Terraform](terraform.md#supported-providers)) |

Floors are raised only on purpose, in a reviewed pull request, and the change is listed in the
[changelog](../CHANGELOG.md).

## Tracking upstream API changes

Cloud APIs change constantly. A daily workflow keeps MCLE current without breaking older
clients ([decision 0016](decisions/0016-upstream-tracking.md)):

- **Specification sync.**
  - Vendored API specifications are synced from upstream.
  - Each change is classified as additive or breaking.
  - The code is regenerated, the full test suite is run and a pull request is opened.
  - Operations removed upstream stay available from a retained copy of the old specification.
- **Excerpt tracking.**
  - Some OCI and IBM Cloud specifications are hand-written excerpts, because the full
    specifications aren't openly licensed.
  - Each excerpt records the SDK release it was checked against.
  - An issue is opened when a newer SDK release changes those operations.
- **Client canary.**
  - The SDK tests and every Terraform fixture run against the latest clients and against the
    floors.
  - A failure opens an issue.

Responses only ever gain fields, and requests are parsed leniently. A client built against an
older version of an API therefore keeps working.

## Multiple client generations

One service can serve several generations of clients at once
([RFC 0003](../rfcs/0003-request-protocol-and-version.md)):

- **Protocols.** An AWS service answers in every protocol its model declares, matching the
  protocol of the request. CloudWatch, for example, serves CBOR for current SDKs, and JSON and
  query for older botocore releases and Terraform AWS provider 5.x.
- **API versions.** Older API versions stay served alongside current ones. OCI Functions, for
  example, answers both `20181201` (Terraform OCI provider 8.x) and `20260325`.
- **Request detection.** Requests without cloud-specific headers are recognized by path
  pattern, such as the tenant-scoped Entra ID endpoints that older `azure-identity` releases
  call.

## Versioning of MCLE

MCLE follows [Semantic Versioning](https://semver.org/). Before 1.0, minor releases may change
command-line flags and the `/_mcle` management API, and each such change is listed in the
[changelog](../CHANGELOG.md). State snapshots stay loadable across releases.
