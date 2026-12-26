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

## Spanner

- Administration is L2 without an engine. Backups copy the recorded schema, which is the whole
  database when nothing can write rows. While an engine is configured, `backups.create` and
  `databases.restore` are refused, as MCLE cannot copy rows out of the emulator.
- Data operations and sessions stay L1: they behave only with the emulator, which the tests run
  where CI has Docker ([decision 0063](0063-google-data-engines.md)).
- Instance display names must be 4 to 30 characters when sent, and processing units multiples of
  100 below 1000 and of 1000 above.
- Backup schedules, instance partitions, database roles and custom instance configurations stay
  at L0: nothing would run or enforce them.

## Bigtable

- Backups follow Spanner: schema only, refused while the engine holds rows.
- App profiles act only where MCLE can: unknown names and disallowed transactions are refused.
- [VERIFY] backup expiry limits (6 hours to 90 days), that a `default` profile cannot be deleted,
  and that `bigtable.backups.read` is what copying asks of the source. `ignoreWarnings` is
  accepted and never required, as MCLE raises no warnings.

## BigQuery

- Routines stay L1, since a query cannot call one. Row access policies stay L0: stored but not
  enforced, they would let a test pass that must fail.
- Job cancel and delete are tested against a stub engine that only makes the job.

## Dashboards, Secret Manager, Scheduler

- Dashboards replaced the generic store so `patch` replaces and checks the etag. [VERIFY] that the
  real service lets `patch` omit the etag.
- `secrets.create` and Scheduler's `jobs.run` stay L1 for the reasons in decision 0058.

## IBM and OCI

This replaces the `gcp/iam` role and pool rows of decision 0058, and its `oci/workrequests`
level. OCI Work Requests are now L2: other services record them and the OCI SDK reads them.
MCLE's policy language knows the permission as resource type `workrequests`, so a policy grants
it through `all-resources`; [VERIFY] how OCI names it.

Left at L1:

| Operations | Why |
|---|---|
| `ibm/atracker` (10) | No event is ever routed to a target. |
| `ibm/usermanagement` (2) | There are no invited users, so the list is empty. |
| `ibm/cos` retention and object lock (4), `ibm/cosconfig` `update_bucket_config` | Stored, not enforced. |
| `ibm/containers` (7) | No Python client in the test requirements. IBM's Go `container-services-go-sdk` would be a new dependency. |
| `ibm/watsonx` (7) | Needs `ibm-watsonx-ai`, which is not a test requirement. |
| `ibm/logs`, `ibm/monitoring`, `ibm/clouddatabases`, `ibm/iampolicymanagement` `list_roles` | As in decisions 0058 and 0062. |
| `oci/functions` work requests (3) | The Functions client of the OCI SDK has no call for them. |
| `oci/objectstorage` `ListRetentionRules` | Retention rules cannot be made or enforced. |
| `oci/artifacts` `UpdateContainerRepository` | As in decision 0058. |

[VERIFY] The token endpoint's messages for disabled accounts and keys, the status of
`generateAccessToken` for a disabled account, the permission `keys.upload` needs
(`iam.serviceAccountKeys.create` here), and the refusal codes of repeated role and pool
deletion were not checked against a live project.
