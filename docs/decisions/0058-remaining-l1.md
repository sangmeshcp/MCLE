# 0058: Operations of core services left at L1

L2 means the operation behaves like the real service and an official SDK test proves it. These
stay at L1:

| Operations | Why |
|---|---|
| `aws/rds` `DescribeDBParameters`, `DescribeDBClusterParameters` | Only parameters the user set are returned. AWS also returns the engine's whole catalogue, which MCLE does not have. |
| `azure/queue`, `azure/tables` `Service_GetStatistics` | Always answers that the secondary is live. MCLE has no secondary region and does not refuse the primary endpoint or accounts without read-access geo-redundancy. |
| `azure/loganalyticsdata` `Query_Get`, `Query_GetWithResourceId`, `Metadata_Get`, `Metadata_Post` | No current official client calls them; `azure-monitor-query` uses `POST /query`. |
| `azure/appinsightsdata` `Track_V2` | Accepts envelopes; the breeze protocol's per-item validation and partial success are not implemented. |
| `azure/arm` `Providers_Get`, `Providers_Register` | Every namespace is reported as registered. The real service answers `InvalidResourceNamespace` for unknown ones; MCLE's generic resource store accepts any namespace, so refusing it here would contradict it. |
| `azure/arm` `Metadata_Endpoints`, `Subscriptions_Get`, `Subscriptions_List` | One fixed subscription, and any id is accepted by `Get`. No client for subscriptions is in the test requirements. |
| `azure/sql` `Databases_Pause`, `Databases_Resume` | Only the status changes: a paused database is not refused by the data plane, and the real service pauses only data warehouses on request. |
| `azure/sql` `LongTermRetentionPolicies_*`, `BackupShortTermRetentionPolicies_*`, `GeoBackupPolicies_*`, `DatabaseSecurityAlertPolicies_*`, `TransparentDataEncryptions_*` | Stored and returned. MCLE takes no backups, detects no threats and encrypts nothing, so the settings have nothing to act on. |
| `azure/sql` `ReplicationLinks_Get`, `ReplicationLinks_ListByDatabase` | No replication link can be created (the write operations are L0), so these only ever answer empty. |
| `gcp/iam` `projects.roles.delete`, `organizations.roles.delete` | The role is removed at once; the real service soft-deletes it for seven days, and `undelete` is not implemented. |
| `gcp/iam` `projects.locations.workloadIdentityPools.*` | Pools and providers are stored and returned. Their trust settings are not validated or used to exchange tokens, and deletion is immediate. |
| `gcp/iam` `projects.serviceAccounts.actAs` | A permission rather than a public REST method; `iam.serviceAccounts.actAs` itself is enforced where services take a service account. |
| `gcp/cloudscheduler` `projects.locations.jobs.run` | Returns the job; nothing executes job targets. |
| `gcp/secretmanager` `projects.secrets.create` | Accepts a secret without `replication`, which the real service requires; existing callers rely on it, so requiring it is the owner's call. |
| `oci/objectstorage` `ListRetentionRules` | No retention rule can be created (`CreateRetentionRule` is L0), so it only answers empty. |
| `oci/functions` `GetWorkRequest`, `ListWorkRequestErrors`, `ListWorkRequestLogs` | Functions operations record no work requests, so there is none to read. |
| `oci/artifacts` `UpdateContainerRepository` | `isImmutable` stops removing a version but not pushing over a tag, and `isPublic` does not open anonymous pulls under enforcement. |
| `ibm/appconfiguration` (all but `get_config`, 28 operations) | There is no official Python admin client; `ibm-appconfiguration-python-sdk` only reads configuration. Raising them needs another test dependency (the Go or Node admin SDK). |
| `ibm/clouddatabases` (25 operations) | No Cloud Databases client is among the test requirements. `ibm-cloud-databases` on PyPI (only 0.1.0) would be a new test dependency. |
| `ibm/cos` `get_bucket_protection_configuration`, `put_bucket_protection_configuration`, `get_object_lock_configuration`, `put_object_lock_configuration` | Stored and returned; retention periods do not stop objects being deleted or overwritten. |
| `ibm/cosconfig` `get_bucket_config`, `update_bucket_config` | No official Python client for the resource configuration API is available. |
| `ibm/iampolicymanagement` `list_roles` | Role names and CRNs are right, but no role lists its actions: MCLE has no IBM action catalogue per service. |
| `ibm/logs` `IngestSingles`, `Query` | No official Python client for Cloud Logs ingestion or query is available. |
| `ibm/monitoring` (8 operations) | The Prometheus protocol; IBM publishes no Python client for it, and Prometheus clients would be a new test dependency. |
