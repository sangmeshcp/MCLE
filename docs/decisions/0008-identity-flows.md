# 0008 — Identity flows confirmed against official SDKs (DESIGN.md §9.1)

Date: 2026-12-02 · Status: accepted

The `[VERIFY]` notes in the §9.1 table, as confirmed by `tests/sdk/test_*_identity.py`:

| Cloud | Confirmed |
|---|---|
| AWS | botocore reads `AWS_EC2_METADATA_SERVICE_ENDPOINT` for IMDSv2; STS over awsQuery with web identity tokens. |
| Azure | MSAL accepts a local authority only over HTTPS and with `disable_instance_discovery=True`; `IDENTITY_ENDPOINT`/`IDENTITY_HEADER` select App Service managed identity. |
| GCP | google-auth reads `GCE_METADATA_HOST`/`GCE_METADATA_IP`; WIF needs explicit scopes, as in production. |
| OCI | The instance principal signer honours `OCI_METADATA_BASE_URL` and `federation_endpoint`; it reads the tenancy from the leaf certificate's `opc-tenant:` subject attribute and signs with RSA only (MCLE generates the RSA key lazily, off the startup path). Resource principal v2.2 and session tokens use `ST$<jwt>` key ids. |
| IBM | `VPCInstanceAuthenticator` uses `/instance_identity/v1/*` (2022-03-01) or `/identity/v1/*` (2025-08-26) with `Metadata-Flavor: ibm`. SDKs only read `exp`/`iat`; the other claim names (`iam_id`, `sub_type`, `account.bss`) follow IBM's docs and are not otherwise confirmed. |

CI federation: tokens are accepted unverified by default. `MCLE_OIDC_JWKS` enables offline
RS256/ES256 verification, issuer allow-listing and expiry checks (`mcle-identity::oidc`).

Cloud detection now checks path prefixes before header presence (§7.2): GCP's metadata server
and IBM's VPC metadata service both send `Metadata-Flavor`.
