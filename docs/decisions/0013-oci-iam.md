# 0013 — OCI Identity and policies (DESIGN.md §9.2–9.3)

Date: 2026-12-02 · Status: accepted

## Decision

- `oci/identity` (L2, MCLE-authored excerpt; Oracle's spec is not redistributable): compartments,
  users, groups, user-group memberships, dynamic groups and policies. Names are unique per
  tenancy; groups with members cannot be deleted; compartments nest.
- `mcle_cloud_oci::identity::OciEvaluator` parses `Allow <subject> to <verb> <type> in <location>`
  (subjects `group`, `group id`, `dynamic-group`, `any-user`; locations `tenancy`,
  `compartment <name>`, `compartment id <ocid>` including sub-compartments). Permissions map to
  a resource type and minimum verb by name (`BUCKET_UPDATE` → `use buckets`); families
  `all-resources`, `object-family`, `secret-family`, `vault-family`, `virtual-network-family`,
  `instance-family` expand to their types. Members of `Administrators` are always allowed.
  A sandbox with no policies allows all.
- Dynamic groups match when their rule text contains the caller's OCID (instance or resource).

## Not yet

`where` conditions (statements apply unconditionally), `Endorse`/`Admit`, tag-based rules, full
matching-rule grammar. A request's compartment comes from its `compartmentId`; operations that
address resources by name only (e.g. `GetBucket`) evaluate against the tenancy.
