# 0012 — GCP IAM (DESIGN.md §9.2–9.3)

Date: 2026-12-02 · Status: accepted

## Decision

- Allow policies live in one store keyed by full resource name (`mcle_cloud_gcp::iam`), served
  by every `getIamPolicy`/`setIamPolicy`/`testIamPermissions` method: projects (Resource Manager
  v1 and v3), Secret Manager secrets, and service accounts. `setIamPolicy` enforces etags.
- `gcp/iam` (L2): service accounts (create/get/list/patch/delete; `projects/-` and unique-id
  lookups) and keys. Created keys are real RSA key files whose `token_uri` points at MCLE, so
  google-auth can use them directly.
- `gcp/cloudresourcemanager` (L2): projects exist implicitly (ACTIVE, stable 12-digit number).
- `GcpEvaluator`: no policies in a sandbox means "IAM not modelled" and allows all. Otherwise a
  binding on the resource or an ancestor must grant the caller a role containing the permission.
  Predefined roles are an abbreviated table (owner, editor, viewer, Secret Manager, service
  account, Resource Manager, Storage and Pub/Sub roles); editor cannot change IAM policies.
- Secret Manager ops declare full resource-name templates so secret-level bindings apply.

## Not yet

Custom roles, IAM conditions, deny policies, folder/organization ancestry,
`allAuthenticatedUsers` beyond token presence. Secret versions remain L0.
