# 0028 — The KMS engine

Date: 2026-12-06 · Status: accepted

Every cloud's key management service now does real cryptography on one shared engine,
`engines/kms`. Each facade keeps its resources as records and keeps their key material in the
engine. All five services are at L2.

## Decision

### The engine

- **Keys and versions.**
  - A key has one spec: symmetric (AES-256), RSA 2048, 3072 or 4096, EC P-256 or P-384, or
    HMAC.
  - A key has ordered versions and a primary version.
  - Each version is enabled, disabled, pending destruction or destroyed. A scheduled
    destruction is applied when it comes due, against the emulator clock.
  - A cancelled destruction leaves the version disabled.
  - Facades attach their own ids to versions with `set_meta`.
- **Symmetric encryption.**
  - AES-256-GCM, with the caller's additional authenticated data.
  - The ciphertext names its key and version, so a decrypt needs no key id and old versions
    still decrypt.
  - Format: `"MK1"`, the key and version names (each with a 16-bit length), a 12-byte nonce,
    then the ciphertext and tag.
- **RSA encryption.** OAEP with SHA-1, SHA-256, SHA-384 or SHA-512, and PKCS #1 v1.5.
  - OAEP is implemented over `ring` digests (RFC 8017), because the `rsa` crate's OAEP would
    need a separate SHA-1 crate.
  - A unit test checks it against the `rsa` crate's own implementation.
- **Signatures.**
  - RSA PKCS #1 v1.5 and PSS (salt length equal to the digest length), over a message or a
    digest.
  - ECDSA P-256 over a message or a digest, with `p256`.
  - ECDSA P-384 over a message only, with `ring`.
  - Signatures are DER. `der_to_fixed` and `fixed_to_der` convert to and from the JWS
    `r || s` form.
- **Other operations.** HMAC, public keys as SPKI DER, PEM and JWK, random bytes, and key pairs
  that are not stored (PKCS #8).
- **Imported material.**
  - Symmetric and HMAC keys are imported as raw bytes.
  - RSA and P-384 keys are imported as PKCS #8.
  - P-256 keys are imported as PKCS #8 and stored as the scalar.

### Facades (all L2)

- **AWS KMS.**
  - Key references: key ids, key ARNs, alias names and alias ARNs resolve to the same key.
  - Symmetric keys:
    - `Encrypt`, `Decrypt` and `ReEncrypt`.
    - The encryption context is bound as authenticated data.
    - A wrong context fails with `InvalidCiphertextException`. A mismatched `KeyId` fails with
      `IncorrectKeyException`.
  - Data keys and key pairs: `GenerateDataKey`, `GenerateDataKeyPair` and their
    `WithoutPlaintext` variants.
  - Asymmetric keys: `Sign`, `Verify` and `GetPublicKey`, with RSA encryption on RSA keys.
    `MessageType` can be `RAW` or `DIGEST`.
  - HMAC keys: `GenerateMac` and `VerifyMac`.
  - Key states:
    - Enabled, disabled, `PendingDeletion` and `PendingImport`.
    - A scheduled deletion removes the key when its date passes.
  - Rotation:
    - Automatic rotation (`RotationPeriodInDays`, 90–2560) is applied on the next request
      after it is due.
    - `RotateKeyOnDemand` rotates at once.
    - `ListKeyRotations` lists both kinds.
  - Imported material:
    - `GetParametersForImport`, `ImportKeyMaterial` and `DeleteImportedKeyMaterial`.
    - Wrapping algorithms: RSAES_OAEP_SHA_1 and RSAES_OAEP_SHA_256.
    - Origin `EXTERNAL` symmetric keys only.
  - `GenerateRandom`.
- **Azure Key Vault keys.**
  - Each key version is its own engine key.
  - Key types: RSA and EC (P-256, P-384), including the `-HSM` key types.
  - Operations:
    - `encrypt`, `decrypt`, `wrapKey` and `unwrapKey`: RSA-OAEP, RSA-OAEP-256 and RSA1_5.
    - `sign` and `verify` over a digest: RS*, PS*, ES256 and ES384. ES signatures are JWS
      `r || s`.
    - `rotate` and `import`.
    - `getRandomBytes`.
  - Restrictions:
    - Disabled versions fail with 403.
    - Operations missing from `key_ops` fail with 403.
  - JWK import accepts RSA keys and P-256 EC keys with their private parameters.
- **Google Cloud KMS.**
  - Algorithms:
    - `GOOGLE_SYMMETRIC_ENCRYPTION`.
    - `RSA_SIGN_PSS_*` and `RSA_SIGN_PKCS1_*`.
    - `RSA_DECRYPT_OAEP_*`, including SHA-1.
    - `EC_SIGN_P256_SHA256` and `EC_SIGN_P384_SHA384`.
    - `HMAC_SHA256`, `HMAC_SHA384` and `HMAC_SHA512`.
  - Every request field with a `*Crc32c` checksum is checked. Responses carry the response
    checksums and the `verified*` flags.
  - Version states:
    - `ENABLED` and `DISABLED`, set by `patch`.
    - `DESTROY_SCHEDULED`, then `DESTROYED` after the key's `destroyScheduledDuration`.
    - `restore` returns a version to `DISABLED`.
  - Other operations:
    - `updatePrimaryVersion`.
    - `generateRandomBytes`.
    - Import jobs and `cryptoKeyVersions.import`.
  - Enum values sent as numbers (`$alt=json;enum-encoding=int`, the REST transport's default)
    are accepted.
- **OCI Vault keys.**
  - The excerpt spec gains these operations:
    - The crypto endpoint: `Encrypt`, `Decrypt`, `GenerateDataEncryptionKey`, `Sign` and
      `Verify`.
    - `ImportKey`, `ImportKeyVersion` and `GetWrappingKey`.
    - Key version deletion: `ScheduleKeyVersionDeletion` and `CancelKeyVersionDeletion`.
  - `associatedData` is bound as authenticated data.
  - Asymmetric key versions carry their public key.
  - Disabled keys and versions pending deletion fail with 409.
- **IBM Key Protect.**
  - Root keys:
    - `wrap`, `unwrap` and `rewrap` use the engine, with `aad`.
    - `rotate` adds a key version, and unwrapping names the version that wrapped the data
      key.
    - Imported root keys need a payload to rotate.
  - Standard keys keep their payload on the record and cannot be used for key actions.

## [VERIFY]

- **AWS.**
  - The import token format is MCLE's own; clients treat it as opaque.
  - Automatic rotation is applied lazily, on the next request for the key.
- **GCP.** Integer enum values are mapped with tables taken from the `google-cloud-kms`
  protobuf definitions. A value that is not in the tables is passed through unchanged.
- **OCI.**
  - The IAM actions of the added operations follow the Vault policy reference:
    - `KEY_ENCRYPT` for `Encrypt` and `GenerateDataEncryptionKey`.
    - `KEY_DECRYPT`, `KEY_SIGN`, `KEY_VERIFY` and `KEY_IMPORT`.
    - `KEY_DELETE` for version deletion.
    - `VAULT_READ` for `GetWrappingKey`.
  - `plaintextChecksum` is a CRC-32 (IEEE) in decimal.
- **IBM.**
  - The response of `rewrap` (`keyVersion` and `rewrappedKeyVersion`) follows the SDK
    models.
  - The first key version id equals the key id.
- **SDK floors.** keyprotect 2.x is a different client. The floor is 3.0.1, the first release
  of the current API.

## Not yet

- **Key types.**
  - ECDSA P-384 signing of a precomputed digest; `ring` signs only messages and `p384` is
    not on the dependency list.
  - secp256k1, P-521, Ed25519, SM2, ML-DSA and ML-KEM keys.
  - AES-128 and AES-192 keys.
  - Raw AES-GCM, CBC or CTR keys (GCP `RAW_ENCRYPT_DECRYPT`, OCI AES 16/24).
- **Import.**
  - Asymmetric key import on AWS, GCP and OCI.
  - Wrapping methods that need AES key wrap (RFC 5649): `RSA_AES_KEY_WRAP_*` on AWS,
    `RSA_OAEP_*_AES_256` on GCP, `RSA_OAEP_AES_SHA256` on OCI.
  - Re-imported material is not checked against the original.
- **Service features.**
  - Multi-Region keys, custom key stores and grants on AWS.
  - Key release, backup and restore on Azure.
  - EKM, Autokey and key handles on GCP.
  - Key export, replication and external key management on OCI.
  - Dual authorization, key policies, KMIP, `restore` and `purge` on IBM.
- **Version algorithms.** GCP keys keep the spec of their first version. A later change to
  `versionTemplate.algorithm` does not change the material of new versions.
