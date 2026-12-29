# Secrets, keys and configuration

Three engines back these services: one for secrets, one for cryptographic keys and one for
configuration values. Every cloud's facade maps its own API onto them.

## Secrets

AWS Secrets Manager, Azure Key Vault secrets, Google Secret Manager, OCI Vault secrets and
IBM Secrets Manager keep ordered secret versions with each cloud's labels or stages
(`AWSCURRENT` and `AWSPREVIOUS`, `latest` and aliases, version states). Disabling, scheduled
destruction, soft delete with a recovery window, and restore work as the cloud defines them.
See [0022](../decisions/0022-secrets-engine.md).

## Keys

AWS KMS, Key Vault keys, Cloud KMS, OCI Key Management and IBM Key Protect create real keys
and perform real cryptography:

- Symmetric encryption (AES-256-GCM, with additional authenticated data), where a ciphertext
  remembers its key version so rotated keys still decrypt.
- RSA encryption (OAEP and PKCS #1 v1.5) and signatures (PKCS #1 v1.5 and PSS).
- ECDSA P-256 and P-384 signatures, and HMAC.
- Key versions, rotation, disabling and scheduled destruction; imported key material.

Data keys, envelope encryption, wrapping and public-key export work as in each cloud. See
[0028](../decisions/0028-kms-engine.md).

## Configuration

AWS Systems Manager Parameter Store and AppConfig, Azure App Configuration, Google Parameter
Manager and IBM App Configuration share a configuration engine with revisions, labels,
ETag preconditions, locks and snapshots. `SecureString` parameters are sealed with the key
engine, and `/aws/reference/secretsmanager/<id>` reads Secrets Manager. See
[0029](../decisions/0029-config-engine.md).

## Certificates

Google Certificate Manager keeps certificates, certificate maps and their entries, DNS
authorizations, trust configs and issuance configs. A self-managed certificate's expiry and
DNS names are read from its PEM. Nothing is issued: a Google-managed certificate with DNS
authorizations is `PROVISIONING` until their CNAME records are in a
[Cloud DNS](networking.md) zone of the sandbox, then `ACTIVE`. See
[0090](../decisions/0090-azure-google-catalogue.md).
