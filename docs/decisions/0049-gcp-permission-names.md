# 0049: Google Cloud permission names

## Context

Codegen derives `iam_action` from the REST method name. Google's permissions often differ
(`pull` needs `pubsub.subscriptions.consume`), so under `--iam enforce` the predefined roles
refused calls that Google Cloud allows.

## Decision

Every L2 operation of the GCP services names Google's permission, set in `service.toml`.
`testIamPermissions` needs none. `clouds/gcp/src/iam.rs` models the common predefined roles of
these services, abbreviated; any other role, custom roles included, grants nothing and is named
in the denial's explanation.

`OpMeta` holds one permission. Where Google checks several, or a different one by request:

| Operation | MCLE checks | Google Cloud also checks, or checks instead |
|---|---|---|
| Datastore `commit`, Firestore `commit`, `batchWrite`, `write` | `datastore.entities.update` | `.create` for inserts, `.delete` for deletes |
| Datastore `runQuery`, Firestore `runQuery` | `datastore.entities.list` | `datastore.entities.get` |
| Firestore `listen` | `datastore.entities.get` | `.list` for query targets |
| Firestore `patch` | `datastore.entities.update` | `.create` when the document is new |
| Storage `objects.insert`, `compose`, `copy`, `rewrite` | `storage.objects.create` | `.delete` to overwrite; `.get` on sources |
| Pub/Sub `subscriptions.create` | `pubsub.subscriptions.create` | `pubsub.topics.attachSubscription` |
| KMS `import` | `cloudkms.cryptoKeyVersions.create` | `cloudkms.importJobs.useToImport` |

So a custom grant of only `.create` or only `.delete` behaves differently from Google Cloud.

## Sources

docs.cloud.google.com could not be fetched from the machine that made the change, so the names
were checked against web search summaries of Google's pages.

Confirmed that way: Pub/Sub `consume` for pull, acknowledge and modifyAckDeadline; Datastore
`databases.get` for beginTransaction and rollback, the `entities.*` names, and `runQuery`;
the KMS `useToEncrypt`, `useToDecrypt`, `useToSign` and `viewPublicKey` names; the Logging
`logEntries` and `logMetrics` names; `cloudtrace.traces.patch` for `patchTraces`; GKE node pool
update; Cloud SQL create and restart; `cloudscheduler.jobs.enable`;
`iam.workloadIdentityPoolProviders.create`; `storage.objects.create`;
`servicenetworking.services.addPeering` and `deleteConnection` exist.

**Not confirmed** (from knowledge of the API, to be checked against the reference):
`consume` for StreamingPull; Datastore `lookup`, `allocateIds` and `reserveIds`; KMS
`useToVerify`, `updatePrimaryVersion`, `import` and `generateRandomBytes`; Trace `batchWrite`
and `createSpan`; Cloud Functions `sourceCodeGet` and `sourceCodeSet`; Compute `insert`,
operation `wait`, `projects.get` and `getRouterStatus`; GKE node pool reads,
`setResourceLabels` and `getServerConfig`; the remaining Cloud SQL names; which Service
Networking permission each connection method needs; Service Usage batch methods; BigQuery
dataset and table names; Artifact Registry's lower-case `dockerimages`; service account keys;
and the contents of the predefined roles.

## Consequences

Coverage, the request log and denial messages show the new names. A custom policy or test that
relied on a method-derived name must be updated.
