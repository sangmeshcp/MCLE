# 0021 — `mcle tf`: Terraform with unmodified provider blocks

Date: 2026-12-04 · Status: accepted

## Context

DESIGN §17.1 planned a generated `_mcle_override.tf` with endpoints and skip flags per provider.
The fixture work (0017–0020) showed that most providers have no complete endpoint override:
azurerm's data planes, google, oci and ibm reach MCLE only through a CONNECT proxy. The runner
proved the proxy approach for all five providers.

## Decision

- **Proxy, not overrides.** `mcle tf [-- <terraform args>]` starts the emulator, a CONNECT proxy
  on `127.0.0.1:0`, and terraform with `HTTPS_PROXY` pointing at it. Tunnels to a host that
  any enabled adapter's `HostSuffix`/`HostContains` rule matches end at the emulator, which
  serves TLS for the SNI name. Other tunnels (registry, provider downloads, modules) go to
  the proxy the caller already had (`HTTPS_PROXY`/`ALL_PROXY`, `http://` only, honouring
  `NO_PROXY` and userinfo as Basic auth), or directly. No file in the configuration changes.
- **Credentials by environment.** The child gets the adapters' variables plus what each
  provider reads: `ARM_CLIENT_ID`/`ARM_CLIENT_SECRET`/`ARM_TENANT_ID`/`ARM_SUBSCRIPTION_ID`
  and `ARM_RESOURCE_PROVIDER_REGISTRATIONS=none`; `GOOGLE_OAUTH_ACCESS_TOKEN`,
  `GOOGLE_PROJECT`, `GOOGLE_REGION`, `GOOGLE_ZONE`; `IC_API_KEY`, `IC_REGION`; and for oci,
  which reads no key from the environment, `OCI_CONFIG_FILE` naming a generated config and
  RSA key (`<ca dir>/oci-config`, `oci-api-key.pem`). The Azure adapter also claims
  `login.microsoftonline.com`, where azurerm sends client-credential token requests.
- **AWS.** `AWS_ENDPOINT_URL` is dropped so every service uses its real hostname through the
  proxy; account-prefixed hosts (`<account>.s3-control.<region>.amazonaws.com`) then work
  without DNS. S3 included: virtual-hosted bucket hosts are rewritten to path style by the AWS
  adapter before routing ([RFC 0004](../../rfcs/0004-normalize-request-head.md)).
- **S3 Control tagging.** With a plain provider block the AWS provider knows the account ID and
  reads bucket tags with S3 Control `ListTagsForResource`, falling back to `GetBucketTagging`
  only on AccessDenied/MethodNotAllowed. `aws/s3control` serves `ListTagsForResource`,
  `TagResource` and `UntagResource` for general purpose bucket ARNs on the S3 bucket record
  through the CRUD engine, so both APIs see one tag set.
- **State between runs.** Each `mcle tf` invocation is a fresh emulator, so emulator state is
  loaded from `--state` (default `.mcle/state.json`, `MCLE_TF_STATE`) when present and saved at
  exit. `apply`, `plan` and `destroy` can then run as separate commands, like `terraform.tfstate`.

## Consequences

- Verified with bare provider blocks (`provider "aws" { region = "us-east-1" }`,
  `provider "azurerm" { features {} }`, `provider "google" {}`, `provider "oci" {}`,
  `provider "ibm" {}`): init → apply → empty plan → destroy for aws 6.x, azurerm 4.x,
  google 7.x, oci 9.x and ibm 2.x.
- Go's TLS on macOS uses the system keychain and ignores `SSL_CERT_FILE`: trust the MCLE CA in
  the keychain (`mcle ca export --out mcle-ca.pem`, then add it as trusted) before `mcle tf`.
- Virtual-hosted S3 requests (`<bucket>.s3.amazonaws.com`) are routed through
  `CloudAdapter::normalize_head` (RFC 0004), so Terraform's `s3` backend and the provider's S3
  resources work without `use_path_style`. Over TLS the AWS SDKs send `aws-chunked` bodies with
  trailing checksums, which the AWS adapter and S3 decode.
- The fixture runner keeps its own proxy and explicit provider blocks, which pin the
  configurations the coverage numbers were measured with.
