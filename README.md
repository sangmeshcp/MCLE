# MCLE

Multi-cloud local emulator: one fast binary that emulates AWS, Azure, GCP, OCI and IBM Cloud
APIs locally so official SDKs, CLIs and Terraform providers work with endpoint configuration only.

Status: **P0 — Foundation**. See [STATUS.md](STATUS.md) for what works per service and
[DESIGN.md](DESIGN.md) for the plan.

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

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md).

Licence: Apache-2.0.
