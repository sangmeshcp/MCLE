# 0027 — Object notifications and lifecycle on every cloud

Date: 2026-12-06 · Status: accepted

Each cloud's object store can now notify other services when objects change, and can apply
lifecycle rules. Both are built on two shared pieces, so that no facade depends on another.

## Decision

### Shared pieces

- **Relay** (`engines/pubsub/src/relay.rs`). A facade that produces events for another
  service's resources sends a request with `relay::send`. The target facade registers a
  handler for that kind with `relay::on` when it is built. Requests travel on the event bus,
  so delivery is asynchronous and gets the bus's retries and dead letters. The kinds are:
  - `aws:sns:Publish`
  - `aws:events:PutEvents`
  - `gcp:pubsub:Publish`
  - `azure:eventgrid:SystemEvent`
  - `oci:events:Emit`
  - `oci:ons:Publish`
- **Lifecycle sweep** (`ObjectEngine::expire`, `expire_uploads`). Each facade turns its rule
  format into a test on a `Candidate`. A candidate is one version of a key, with these facts:
  - whether it is current;
  - how many newer versions and newer objects it has;
  - when it became noncurrent;
  - whether it is a delete marker with nothing behind it.

  The engine applies the deletes. A current version is deleted under the bucket's versioning.
  A noncurrent version or a lone delete marker is removed for good.
- **When lifecycle runs.** Rules are applied lazily, on each object request to the bucket,
  against the emulator clock. Tests set `MCLE_CLOCK=fixed:…` and move time forward with
  `POST /_mcle/clock/advance`.

### AWS S3 (L2)

- **Notifications.**
  - Queue and topic configurations are matched by event pattern (`s3:ObjectCreated:*`) and
    by prefix and suffix filter rules.
  - Records use `eventVersion` 2.1.
  - `PutBucketNotificationConfiguration` sends `s3:TestEvent` to every queue and topic.
  - With `EventBridgeConfiguration`, events reach the default bus with source `aws.s3` and
    these detail types: `Object Created`, `Object Deleted`, `Object Tags Added` and
    `Object Tags Deleted`.
- **Lifecycle.** Supported elements:
  - `Expiration` with `Days`, `Date` or `ExpiredObjectDeleteMarker`;
  - `NoncurrentVersionExpiration` with `NoncurrentDays` and `NewerNoncurrentVersions`;
  - `AbortIncompleteMultipartUpload`.

  Filters can use a prefix, tags, `And`, and object size. Day counts round up to the next
  midnight UTC, as S3 does. Expirations are announced as `LifecycleExpiration:*` events.

### IBM Cloud Object Storage (L2)

- **Lifecycle.** COS shares the S3 code, and lifecycle runs from the configuration stored on
  the bucket.

### Google Cloud Storage (L2)

- **Notifications.**
  - The `notifications.*` operations are supported. Messages are published to Pub/Sub with
    the standard attributes, including `overwrittenByGeneration` and `overwroteGeneration`.
  - Custom attributes are supported, and the `JSON_API_V1` payload is the object resource.
  - Events: `OBJECT_FINALIZE`, `OBJECT_METADATA_UPDATE`, `OBJECT_DELETE` and
    `OBJECT_ARCHIVE`.
- **Lifecycle.** `Delete` rules support these conditions:
  - `age`, `createdBefore`, `isLive`, `numNewerVersions`;
  - `daysSinceNoncurrentTime`, `noncurrentTimeBefore`, `daysSinceCustomTime`;
  - `matchesPrefix`, `matchesSuffix`, `matchesStorageClass`.

### Azure Blob Storage (L2)

- **Event Grid system topics** (`SystemTopics_*`, `SystemTopicEventSubscriptions_*`).
  - Blob writes and deletes raise `Microsoft.Storage.BlobCreated` and `BlobDeleted` on the
    storage account. The `api` field is `PutBlob`, `PutBlockList`, `PutBlobFromUrl`,
    `CopyBlob` or `DeleteBlob`.
  - Subscriptions on a system topic whose source is that account receive the event, through
    the same filters and webhook and storage-queue delivery as custom topics.
  - Subscriptions with `CloudEventSchemaV1_0` receive CloudEvents.
  - Event subscription `Update` now nests its parameters under `properties` and answers 201,
    as the API declares.
- **Lifecycle management policies** (`ManagementPolicies_*`). Supported:
  - `baseBlob.delete` with `daysAfterModificationGreaterThan`, `daysAfterCreationGreaterThan`
    and `daysAfterLastAccessTimeGreaterThan`. Last access counts from the last modification.
  - `version.delete` with `daysAfterCreationGreaterThan`.
  - The `blockBlob` blob type and `prefixMatch` filters.

  "Greater than" is strict, so a blob exactly one day old is kept by a one-day rule.

### OCI Object Storage (L2)

- **Object events.**
  - Buckets with `objectEventsEnabled` send these event types to the Events service:
    - `com.oraclecloud.objectstorage.createobject` (new object, or rename target);
    - `updateobject` (overwrite);
    - `deleteobject` (delete, rename source, lifecycle).
  - Events rules in the bucket's compartment match each event against their `condition`:
    - every attribute named must match;
    - a list matches if any value does;
    - `*` is a wildcard;
    - an empty condition matches everything.
  - `ONS` actions publish the event to the Notifications topic.
- **Lifecycle policies** (`PutObjectLifecyclePolicy`, `GetObjectLifecyclePolicy`,
  `DeleteObjectLifecyclePolicy`). Supported rules:
  - `DELETE` rules for `objects` and `previous-object-versions`;
  - `ABORT` rules for `multipart-uploads`.

  `timeUnit` is `DAYS` or `YEARS`. Name filters use inclusion prefixes and inclusion and
  exclusion patterns (`*` and `?`). The operations are in the excerpt spec and the IAM
  catalogue.

## [VERIFY]

- **S3 event fields.** `sourceIPAddress` is always `127.0.0.1`. Notification destinations are
  not validated when the configuration is set.
- **Azure Blob events.** The fields of `Microsoft.Storage.BlobCreated` and `BlobDeleted` follow
  the documented schema; `sequencer` and `storageDiagnostics` are opaque values.
- **OCI object events.**
  - The envelope follows the examples in the OCI Events documentation (`cloudEventsVersion`
    0.1, `eventTypeVersion` 2.0). `compartmentName` is not included.
  - Whether an overwrite is `updateobject` or a second `createobject` has not been confirmed.
- **OCI lifecycle policies.**
  - The IAM actions follow the Object Storage policy reference: `BUCKET_UPDATE` for put and
    delete, and `BUCKET_READ` for get.
  - The 404 code for a bucket without a policy (`LifecyclePolicyNotFound`) has not been
    confirmed.

## Not yet

- Lambda destinations in S3 notification configurations are stored but not invoked.
- IBM COS notifications to IBM Event Notifications. The COS integration could not be checked
  against its documentation.
- Events rule actions for OCI Streaming and Functions are stored but not invoked. Rules match
  only events in their own compartment, not in child compartments.
- Transition, `SetStorageClass`, tiering and archive actions are accepted and change nothing.
- Azure lifecycle filters on blob index tags never match. Append and page blobs are not
  emulated.
