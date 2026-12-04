# 0022 — The secrets engine

Date: 2026-12-04 · Status: accepted

## Context

P2 WS-Secrets (DESIGN §19) puts version semantics in one engine instead of five facades. Before
this, AWS Secrets Manager kept versions in a `_versions` array on its CRUD record and GCP Secret
Manager stored each version as its own CRUD record, with separate rules for labels and states.

## Decision

- **`engines/secrets` (`mcle-engine-secrets`).** A concrete `SecretsEngine` over the state
  store (namespace `secrets`), keyed by the facade's secret id. It holds ordered versions with
  opaque payloads and facade `meta`, and provides:
  - Labels that name at most one version. An optional `Rotation` moves a `previous` label to
    the version that loses `current` (AWSCURRENT/AWSPREVIOUS).
  - Caller-chosen version ids that act as idempotency tokens. A repeat with the same payload
    returns the existing version; a different payload is `VersionExists`.
  - `move_label`, which needs the current holder named, as UpdateSecretVersionStage does.
  - Enabled, disabled and destroyed states. A destruction can be scheduled; it is applied
    lazily on the next read once due.
  - Secret-level soft delete with a window, `restore`, `purge_due` and `purge`.
- **No SDK trait yet.** DESIGN §11 says each engine has a trait in `mcle-sdk`. Like `crud`, the
  engine is a concrete type until a second implementation (a sidecar) exists; adding the trait
  then is an RFC.
- **Facades keep metadata in CRUD.** Name, description, tags, policies and replication stay on
  the CRUD record, so the generic list/describe paths and Terraform fixtures are unchanged.
  Only versions and deletion move to the engine.
- **AWS Secrets Manager (L2).**
  - `DeleteSecret` schedules deletion: 30 days by default, `RecoveryWindowInDays` 7–30, and
    `ForceDeleteWithoutRecovery` purges at once.
  - A secret scheduled for deletion is still described, with `DeletedDate`. It is hidden from
    `ListSecrets` unless `IncludePlannedDeletion` is set.
  - It refuses `GetSecretValue`, `PutSecretValue`, updates and a second delete with
    `InvalidRequestException`. Its name cannot be reused until it is purged.
  - `RestoreSecret` undoes the deletion. The secret is purged on first access after the window.
  - `UpdateSecret` with a value adds a version. Versions that lose all labels are kept as
    deprecated: listed with `IncludeDeprecated` and readable by id.
- **GCP Secret Manager (L2).**
  - `latest` is the newest version whatever its state, so accessing it while that version is
    disabled is `FAILED_PRECONDITION`. Before this, MCLE skipped to the newest enabled version.
  - `versionAliases` on the secret resolve in version names.
  - With `versionDestroyTtl`, destroy disables the version and sets `scheduledDestroyTime`;
    enabling it cancels the destruction.
  - `payload.dataCrc32c` is verified on add (`INVALID_ARGUMENT` on mismatch) and returned on
    access. `clientSpecifiedPayloadChecksum` records whether the client sent one.
  - `versions.list` honours `filter=state:<STATE>`.

## Consequences

- Snapshots from before this change still load (0006). On first use of a secret, the facade
  moves its old versions into the engine: AWS `_versions` on the record, and GCP
  `secret_version` records. It uses `SecretsEngine::adopt`, which writes only when the engine
  has no state for that key.
- Secret version etags are not checked on enable, disable or destroy.
- RotateSecret (rotation hooks) and replication status stay as they were (L0 and static).
- Azure Key Vault secrets, OCI Vault and IBM Secrets Manager move to the engine next.
