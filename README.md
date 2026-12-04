# MCLE

Multi-cloud local emulator: one fast binary that emulates AWS, Azure, GCP, OCI and IBM Cloud
APIs locally so official SDKs, CLIs and Terraform providers work with endpoint configuration only.

Status: **P2 — Tier-0 depth**. P1 is complete: Terraform apply/plan/destroy passes for the
top-50 resource types of every provider (below). P2 deepens services category by category,
starting with secrets. See [STATUS.md](STATUS.md) for what works per service,
[DESIGN.md](DESIGN.md) for the plan and [docs/decisions](docs/decisions/README.md) for why things
are the way they are.

## Install

From a release (static Linux x86_64/arm64 binaries, macOS universal):

```sh
cargo binstall mcle-cli                                   # or download from GitHub Releases
docker run --rm -p 4700:4700 ghcr.io/sangmeshcp/mcle      # distroless image, amd64/arm64
```

Releases ship `SHA256SUMS`, keyless cosign signatures (`*.sigstore.json`) and SLSA build
provenance (`gh attestation verify <file> --repo sangmeshcp/MCLE`).

## Quick start

```sh
cargo build --release -p mcle-cli
./target/release/mcle start                 # listens on :4700, all clouds
eval "$(./target/release/mcle env)"         # SDK endpoint/credential exports

# or wrap a test command: start → inject env → run → report → stop
./target/release/mcle run --strict --artifacts-dir out -- pytest tests/
```

| Cloud | Point the SDK at |
|---|---|
| AWS | `AWS_ENDPOINT_URL=http://localhost:4700` |
| Azure | `base_url=https://localhost:4700` (ARM); credentials with `authority=https://localhost:4700, disable_instance_discovery=True` |
| GCP | `api_endpoint=http://localhost:4700` (REST transport) |
| OCI | `service_endpoint=http://localhost:4700` |
| IBM | service URL and IAM URL `http://localhost:4700` |

Useful flags: `--port 0 --port-file p.json`, `--iam off|audit|enforce`, `--seed N`,
`--clock fixed:<rfc3339>`, `--lro-delay-ms N`, `--faults faults.json`, `--state-import state.json`.
Internal API: `/_mcle/{health,ready,info,env,reset,report,state/export,state/import,sandboxes,faults,lro,iam/explain,ca.pem}`.

### HTTPS

The same port serves HTTP and HTTPS. Certificates come from a local CA kept in
`~/.local/share/mcle/ca` (`--ca-dir`/`MCLE_CA_DIR`; `--no-tls` disables it). `mcle run` and
`mcle env` point `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`, `AWS_CA_BUNDLE` and
`CURL_CA_BUNDLE` at a bundle of the system roots plus that CA; `mcle ca export --out ca.pem`
writes the CA for anything else. Azure credentials (MSAL) need HTTPS.

### Identity

| Cloud | Endpoints |
|---|---|
| AWS | STS (`AssumeRole`, `AssumeRoleWithWebIdentity`, `GetCallerIdentity`, …), IMDSv2 |
| Azure | Entra ID token/OIDC endpoints (client secret, federated assertion, v1 `resource=`), managed identity (IMDS, App Service) |
| GCP | OAuth2 token/tokeninfo, metadata server, STS (workload identity federation), IAM Credentials |
| OCI | Instance principals (IMDS v2 + X.509 federation, `OCI_METADATA_BASE_URL`), resource principals and session tokens (`ST$` key ids) |
| IBM | IAM token (API key, trusted profile assume, CR token), VPC instance identity |

CI OIDC tokens (GitHub Actions, GitLab, …) are accepted by every federation endpoint. Set
`MCLE_OIDC_JWKS` to a JSON file `{"<issuer>": <JWKS or path to one>}` to require tokens from
those issuers with valid RS256/ES256 signatures.

## Terraform

`mcle tf` runs terraform against the emulator with your configuration unchanged:

```sh
mcle tf -- init
mcle tf -- apply -auto-approve
mcle tf -- plan
mcle tf -- destroy -auto-approve
```

Plain provider blocks work, e.g. `provider "aws" { region = "us-east-1" }`,
`provider "azurerm" { features {} }`, `provider "google" {}`, `provider "oci" {}`,
`provider "ibm" {}`. Terraform gets `HTTPS_PROXY` pointing at a proxy built into `mcle`:
connections to cloud hosts go to the emulator, everything else (registry, provider downloads)
goes out as before, through your own `HTTPS_PROXY` if you have one. Credentials come from
environment variables `mcle tf` sets. Emulator state is saved in `.mcle/state.json` between
runs (`--state`), so separate apply, plan and destroy commands see the same resources.
`--terraform tofu` runs OpenTofu. On macOS, trust the MCLE CA in the keychain first
(`mcle ca export --out mcle-ca.pem`); Go ignores `SSL_CERT_FILE` there. Details:
[docs/decisions/0021](docs/decisions/0021-mcle-tf.md).

### Fixtures

Each top-50 resource type (`coverage/terraform/top50.toml`) has a fixture in
`tests/terraform/<cloud>/<type>.tf`. The runner does init → apply → plan (must be empty) →
destroy against a fresh emulator and checks that the operations each fixture's `verifies(L1)`
markers name were actually called.

| Provider | Tested versions | Result | How it reaches MCLE |
|---|---|---|---|
| `hashicorp/aws` | 6.x, floor 5.x | 50/50 | `AWS_ENDPOINT_URL`, path-style S3 |
| `hashicorp/azurerm` | 5.x, floor 4.x | 50/50 | `metadata_host` + `msi_endpoint`; data-plane hosts through a CONNECT proxy |
| `hashicorp/google` | 8.x, floor 7.x | 50/50 | CONNECT proxy, `access_token` |
| `oracle/oci` | 9.x, floor 8.x | 57/57, plus 18 published module examples | CONNECT proxy, API signing key |
| `IBM-Cloud/ibm` | 2.x, floor 1.x | 50/50 | CONNECT proxy, any API key |

The working provider blocks are in `tests/terraform/run.py`. Providers without an endpoint
override reach the emulator through a local CONNECT proxy that the runner starts; MCLE serves
TLS for every cloud host by SNI. Results per type are in `coverage/terraform/results-<cloud>.json`.

```sh
cargo build -p mcle-cli
python3 tests/terraform/run.py gcp                         # all fixtures for one provider
python3 tests/terraform/run.py aws aws_s3_bucket aws_vpc    # selected types
TF_PROVIDER_VERSION="~> 7.0" python3 tests/terraform/run.py gcp   # an older provider major
python3 tests/terraform/modules.py oci                     # oracle-terraform-modules examples
```

Other runner settings (provider mirror, plugin cache, timeouts, expected failures) are listed at
the top of `run.py`.

## Compatibility and upstream changes

MCLE follows the clouds' API contracts and keeps older clients working
([decision 0016](docs/decisions/0016-upstream-tracking.md)). A daily workflow
(`.github/workflows/upstream.yml`):

- **Syncs vendored specs** (`cargo xtask spec-sync`) at upstream HEAD, classifies each change as
  additive or breaking, regenerates, runs the gates and opens a PR. Operations dropped upstream
  stay served from a retained copy of the old spec.
- **Tracks hand-written excerpts** (OCI, IBM) against the client SDK release they were checked
  with (`tracks`/`tracks_ref` in `specs/specs.lock`) and keeps a `spec-excerpt` issue listing
  those that fall behind.
- **Runs the client canary**: the SDK tests and all Terraform fixtures against the latest
  clients and against the supported floors (`tests/sdk/requirements-floor.txt`, previous
  provider major). Failures open a `client-canary` issue.

Responses only ever gain members and requests are parsed leniently, so a client built against an
older contract keeps working. Floors are raised deliberately, in a PR.

One service can answer several client generations at once ([RFC 0003](rfcs/0003-request-protocol-and-version.md)):

- **Protocols.** An AWS service answers every RPC protocol its model declares, in the protocol
  the request came in: CloudWatch serves CBOR (current Go SDK and botocore), JSON and query
  (older botocore, Terraform AWS provider 5.x).
- **API versions.** Routes of an older spec version stay served next to the current ones: OCI
  Functions answers both `20181201` (Terraform oci 8.x) and `20260325`. Facades see the
  requested version in `ctx.api_version`.
- **Detection.** Requests without cloud headers are recognised by path pattern, such as the
  tenant-scoped Entra endpoints older `azure-identity` releases call.

## Releases

Pushing a tag `v<version>` publishes a release; `v<version>-rc.N` (note the dot, for example
`v0.1.0-rc.8`) publishes a pre-release. `<version>` must equal `workspace.package.version` in
`Cargo.toml`; any other tag, such as `v0.1.0-rc7`, fails within seconds, before any build. Each release
ships static binaries, a container image, checksums, cosign signatures and build provenance
([decision 0005](docs/decisions/0005-release-pipeline.md)).

## Development

```sh
cargo build --workspace
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo xtask ci
cargo test --workspace
cargo build -p mcle-cli && pytest tests/sdk -k <cloud>    # official SDKs (tests/sdk/requirements.txt)
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md).

Licence: Apache-2.0.
