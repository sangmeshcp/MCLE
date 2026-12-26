# 0070: Depth for Google Cloud, IBM Cloud and OCI

Raises operations [decision 0058](0058-remaining-l1.md) left at L1, and fills commonly used L0
ones. It replaces the rows of 0058 it covers.

## Google Cloud IAM

- Disabled and deleted accounts are refused at the token endpoints in every IAM mode, and their
  issued tokens under `enforce`.
- MCLE verifies an assertion's signature only when its `kid` names a key on record; other
  assertions are accepted, as before.
- A token exchange is judged against a pool only when MCLE has a pool of that id. Audiences name
  projects by number and MCLE records the id used at creation, so the pool id decides.

Left at L0 or L1:

| Operations | Why |
|---|---|
| `roles.get`, `roles.list`, `roles.queryGrantableRoles`, `permissions.queryTestablePermissions` | MCLE has no catalogue of Google's roles and permissions. Its predefined roles are abbreviated, so answering from them would be wrong. |
| `signBlob`, `signJwt` | MCLE keeps no Google-managed key per account. |
| `projects.serviceAccounts.actAs` | A permission, not a public method. |
| `workloadIdentityPools.listAttestationRules` | Attestation rules cannot be set, so the list is empty. |

[VERIFY] The token endpoint's messages for disabled accounts and keys, the status of
`generateAccessToken` for a disabled account, the permission `keys.upload` needs
(`iam.serviceAccountKeys.create` here), and the refusal codes of repeated role and pool
deletion were not checked against a live project.
