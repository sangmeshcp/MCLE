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

## Access control

How these identities are authorized is covered in [Configuration: IAM](configuration.md#iam).
The decision record [0008](decisions/0008-identity-flows.md) lists the SDK credential flows
each cloud was verified with.
