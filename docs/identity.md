# Identity

MCLE serves each cloud's token, metadata and federation endpoints. Code that gets credentials
the way it would in production, such as instance roles, managed identity, workload identity
federation or instance principals, works locally without special cases.

| Cloud | Endpoints |
|---|---|
| AWS | STS (`AssumeRole`, `AssumeRoleWithWebIdentity`, `GetCallerIdentity` and more); IMDSv2 instance metadata and role credentials |
| Azure | Entra ID token and OpenID endpoints (client secret, federated assertion, v1 `resource=` requests); managed identity through IMDS and App Service |
| Google Cloud | OAuth2 token and tokeninfo; metadata server; STS token exchange for workload identity federation; IAM Credentials |
| OCI | Instance principals (IMDS v2 and X.509 federation, with `OCI_METADATA_BASE_URL`); resource principals; session tokens |
| IBM Cloud | IAM tokens from API keys, trusted-profile assumption and compute-resource tokens; VPC instance identity |

`mcle env` points the SDKs' metadata and token settings at the emulator, such as
`AWS_EC2_METADATA_SERVICE_ENDPOINT`, `GCE_METADATA_HOST`, `AZURE_AUTHORITY_HOST` and
`OCI_METADATA_BASE_URL`.

Tokens MCLE issues are JWTs with the claims the real cloud puts in them, such as tenant,
object and app IDs. Code that reads its own identity from a token works as it does in
production.

To change the identity the metadata servers hand out, set these where MCLE runs:

| Variable | Default | What it names |
|---|---|---|
| `MCLE_AWS_INSTANCE_ROLE` | `mcle-instance-role` | The IMDS instance role. |
| `MCLE_AZURE_MI_CLIENT_ID` | a built-in id | The client ID of the managed identity. |
| `MCLE_GCP_SERVICE_ACCOUNT` | a built-in address | The metadata server's service account. |

## Federation with CI identity tokens

Every federation endpoint accepts OIDC tokens from CI systems such as GitHub Actions and GitLab
CI:

- AWS `AssumeRoleWithWebIdentity`
- Azure federated credentials
- Google Cloud STS
- OCI and IBM token exchange

By default, any well-formed JWT is accepted. To accept only tokens from issuers you trust, set
`MCLE_OIDC_JWKS` to a JSON file that maps each issuer to its JWKS, given inline or as a path:

```json
{
  "https://token.actions.githubusercontent.com": "/etc/mcle/github-jwks.json"
}
```

Tokens must then come from a listed issuer, carry a valid RS256 or ES256 signature from that
issuer's keys, and be unexpired.

## AWS web identity tokens

After `iam:EnableOutboundWebIdentityFederation`, `sts:GetWebIdentityToken` returns a JWT for the
calling principal, signed with RS256. Its issuer is `<endpoint>/sts-issuers/<id>`, which serves
the discovery document and keys without credentials, so another system can verify the token.
Signing keys are made anew when MCLE restarts.

## Google Cloud accounts, keys and workload identity pools

- A disabled or deleted service account gets no new tokens, and under `--iam enforce` the
  tokens it already holds are refused. A deleted one can be restored for 30 days.
- Token requests are refused for a key that is disabled, deleted or outside its validity. A key
  MCLE issued or you uploaded must also have signed the request.
- Accounts and keys MCLE has never seen are accepted as before.
- When a token exchange names a workload identity pool you have created, the pool and provider
  must be enabled, and an OIDC provider's issuer, audience, `attributeMapping` and
  `attributeCondition` are applied. Signatures are checked against the provider's `jwksJson`,
  or `MCLE_OIDC_JWKS`. SAML and X.509 providers can be created but exchange nothing.
- Exchanges naming a pool MCLE does not have are accepted as before.

## Signature verification

By default MCLE reads who signed a request and does not check the signature. Start it with
`MCLE_VERIFY_SIGNATURES=1` to have wrong signatures refused, as the cloud would. It catches a
client that signs with a stale or mistyped secret, or a proxy that changes a signed request. It
is a test aid, not a security boundary: a request signed with a key MCLE does not know is
accepted, and so is an unsigned one.

| Cloud | Checked | Refusal |
|---|---|---|
| AWS | SigV4, in the `Authorization` header or a presigned URL, for access keys made with `iam:CreateAccessKey` and temporary credentials from STS or IMDS | `SignatureDoesNotMatch`, or `InvalidSignatureException` from JSON services; `XAmzContentSHA256Mismatch` for an S3 body |
| Azure | Storage Shared Key and Shared Key Lite, and service and account SAS, for accounts whose keys `listKeys` or `regenerateKey` has returned | 403 `AuthenticationFailed` |
| Azure | Bearer tokens that name this process's signing key | 401 `InvalidAuthenticationToken` |
| OCI | Request signatures of API keys uploaded with `UploadApiKey`, including `x-content-sha256` when sent | 401 `NotAuthenticated` |
| Google Cloud | JWTs, such as metadata identity tokens, that name this process's signing key | 401 `UNAUTHENTICATED` |
| IBM Cloud | IAM tokens that name this process's signing key | 401 |

Keys and tokens MCLE does not know are accepted: the usual dummy credentials (`test`), storage
accounts whose keys were never listed, tokens from before a restart or from other issuers, and
opaque Google access tokens.

Not checked:

- Expiry and clock skew, of signatures, presigned URLs and SAS. This setting adds no time checks.
- AWS: SigV2, SigV4A, presigned POST forms, the per-chunk signatures of streaming uploads, and the
  session token itself.
- Azure: user delegation SAS, Service Bus and Event Hubs SAS, and keys of other services.
- OCI: session and instance-principal tokens, and S3-compatible (customer secret key) requests.
- Google Cloud: XML API HMAC signatures and signed URLs.
- IBM Cloud: Cloud Object Storage HMAC signatures.
- Kubernetes bearer tokens for EKS and OKE clusters, which MCLE replays on another request.
- gRPC and message protocols (Kafka, AMQP), except bearer tokens on gRPC calls.

No secret or signature is logged.

## Access control

How these identities are authorized is covered in [Configuration: IAM](configuration.md#iam).
The decision record [0008](decisions/0008-identity-flows.md) lists the SDK credential flows
each cloud was verified with.
