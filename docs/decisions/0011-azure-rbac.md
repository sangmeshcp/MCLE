# 0011 — Azure RBAC (DESIGN.md §9.2–9.3)

Date: 2026-12-02 · Status: accepted

## Decision

- `azure/authorization` (L2) serves role assignments and role definitions from the vendored
  `Microsoft.Authorization` 2022-04-01 specs at any scope (subscription, resource group,
  resource), routed by their spec paths (`/{scope+}/providers/…`, RFC 0002). Built-in roles:
  Owner, Contributor, Reader, User Access Administrator, Key Vault Administrator, Key Vault
  Secrets User, Storage Blob Data Contributor/Reader (permission lists abbreviated). Custom role
  definitions are stored per sandbox. `$filter` supports `atScope()`, `principalId eq`,
  `assignedTo()` and `roleName eq`.
- `mcle_cloud_azure::rbac::AzureEvaluator`: a sandbox with no role assignments is treated as
  "RBAC not modelled" and allows everything, so existing setups see no change. Once any
  assignment exists, the caller (`oid`) needs one whose scope contains the resource and whose role
  grants the action (`actions`/`dataActions` minus `notActions`/`notDataActions`).
- Generic ARM resource ops declare a resource-ID template; the evaluator resolves
  `{resourceType}` in their actions from it (`Microsoft.KeyVault/vaults/write`).

## Not yet

Deny assignments, ABAC conditions, management-group scopes, principal existence checks.
