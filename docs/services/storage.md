# Object storage

S3, Azure Blob storage, Cloud Storage, OCI Object Storage and IBM Cloud Object Storage keep
their objects in one object engine. Each cloud's SDK sees its own API; underneath, the same
rules apply. See [0023](../decisions/0023-object-engine.md).

## What works

- Uploads, downloads, copies, deletes and listings by prefix and delimiter, with paging.
- Versioning, where the cloud has it: S3 and COS bucket versioning, Blob versions, Cloud
  Storage generations and OCI object versions. Delete markers and noncurrent versions behave
  as in each cloud.
- Conditional requests (`If-Match`, `If-None-Match`, `If-Modified-Since`,
  `If-Unmodified-Since`, and Cloud Storage's generation preconditions). Conditional writes are
  atomic.
- Byte ranges, including unsatisfiable ranges (`416`).
- Multipart uploads: S3 and COS multipart uploads, Blob blocks and block lists, Cloud
  Storage multipart and resumable uploads, and OCI multipart uploads. Part-size rules and
  multipart ETags follow each cloud.
- Copies, including S3 `UploadPartCopy`, Blob copy operations, and Cloud Storage `compose`
  and `rewrite`; OCI `RenameObject`.
- Object metadata, tags and content headers.
- Blob containers created, read, given metadata and deleted through the data plane are the ones
  the management plane lists. Anonymous public access, encryption scopes and container leases
  are refused.

## S3 object lock, archives and access points

- Object lock: retention (governance and compliance), legal holds and the bucket's default
  retention protect versions from permanent deletion, also by lifecycle rules. Bypassing
  governance retention needs `s3:BypassGovernanceRetention`.
- `GLACIER` and `DEEP_ARCHIVE` objects answer `InvalidObjectState` until restored; a restore
  completes at once.
- Object ACLs are stored and returned. They grant no access.
- Access points and multi-region access points: S3 requests naming their ARN or alias reach the
  bucket, judged by the access point's policy and any explicit deny of the bucket's. A VPC
  access point denies every request. A multi-region access point does not replicate.
- Storage Lens configurations are stored; no metrics are computed.
- `RenameObject` works on directory buckets with S3 Express session authentication off
  (`disable_s3_express_session_auth`). `SelectObjectContent` is not implemented.

## S3 Select

`SelectObjectContent` queries CSV and JSON objects, plain or GZIP, and answers with the event
stream the SDKs read (`Records`, `Progress` when asked, `Stats`, `End`). The SQL subset is:

```text
SELECT * | expr [AS name], … FROM S3Object[*][.path] [[AS] alias] [WHERE condition] [LIMIT n]
```

- Columns: a name, a `"Quoted Name"` (case matters), `_1`, `_2`, … for CSV, and `a.b[0]` for JSON.
- Conditions: `AND`, `OR`, `NOT`, `=`, `!=`, `<>`, `<`, `<=`, `>`, `>=`, `LIKE` with `ESCAPE`, `IN`,
  `BETWEEN`, `IS [NOT] NULL`, `IS [NOT] MISSING`.
- Arithmetic `+ - * / %`, `CAST(x AS INT | FLOAT | STRING | BOOL)`, `LOWER`, `UPPER`, `TRIM`,
  `CHAR_LENGTH`, `COALESCE`, `NULLIF`.
- Aggregates `COUNT`, `SUM`, `MIN`, `MAX`, `AVG`, not mixed with other columns.

Values of different types are not compared: CSV values are strings, so write
`CAST(s.age AS INT) > 30`. Parquet, BZIP2, `ScanRange`, and any other SQL are refused.

## Other listings

`ListDirectoryBuckets` returns the directory buckets and `ListBuckets` the others. The older
`GetBucketLifecycle`, `PutBucketLifecycle`, `GetBucketNotification` and `PutBucketNotification`
calls answer as their `…Configuration` forms do.

## Cloud Storage over gRPC

`google.storage.v2.Storage` is served on the same port, over the same buckets, objects,
notifications and IAM policies as the JSON API
([0057](../decisions/0057-storage-grpc.md)). Each call is checked, faulted and reported as the
JSON API operation it stands for. Buckets, objects, single-shot, resumable and bidirectional
writes, streaming and multi-range reads, compose, rewrite and the IAM methods work. What does not
is listed in [Known gaps](../known-gaps.md).

## Addressing

S3 and COS accept path-style (`http://localhost:4700/bucket/key`) and virtual-hosted
requests (`bucket.s3.amazonaws.com` routed to MCLE, or `bucket.localhost` signed for S3).
Blob storage is reached at `<account>.blob.core.windows.net`, which
[`mcle tf`](../terraform.md) and an HTTPS proxy route to MCLE. `mcle env` exports the
endpoint variables each SDK reads; see [Getting started](../getting-started.md).

## Notifications and lifecycle

| Cloud | Notifications | Lifecycle |
|---|---|---|
| AWS | SQS, SNS, Lambda and EventBridge, filtered by event and prefix or suffix | `Expiration`, `NoncurrentVersionExpiration` and `AbortIncompleteMultipartUpload`, with prefix, tag and size filters |
| Azure | Event Grid system topics (`Microsoft.Storage.BlobCreated`, `BlobDeleted`) | Management policies: `baseBlob.delete` and `version.delete` rules |
| Google Cloud | Pub/Sub notification configs (`OBJECT_FINALIZE`, `OBJECT_METADATA_UPDATE`, `OBJECT_DELETE`, `OBJECT_ARCHIVE`) | `Delete` rules on age, dates, versions, live state, prefix, suffix and storage class |
| OCI | Object events to Events rules, which publish to Notifications topics | `DELETE` rules for objects and previous versions, `ABORT` rules for multipart uploads |
| IBM Cloud | Not yet | The S3 lifecycle rules |

Lifecycle rules run against the emulator clock each time the bucket is used. To test them,
start with `--clock fixed:<time>` and move time forward with `POST /_mcle/clock/advance`.
With the real clock that call is refused with `409`; `{"ms": 0}` reads the current time on either.
See [0027](../decisions/0027-object-events-lifecycle.md).

## Elastic File System

Control plane only: there is no NFS server, so a file system cannot be mounted and holds no
data. File systems, mount targets (each with a network interface in EC2), access points, file
system policies, lifecycle and backup settings, replication configuration and tags are kept and
returned. Policies are not enforced, no backups are taken, and replication creates the
destination file system without copying anything.

## AWS Backup

Vaults, access policies, plans, selections, tags, and on-demand backup and restore jobs of
DynamoDB tables. A job takes a real DynamoDB backup and a restore creates a real table from it;
jobs for other resource types are refused. Plans and selections are stored but never run, so no
schedule starts, copies or expires a backup.

## Filestore

Google Filestore instances, snapshots and backups are a control plane: tiers, capacity limits,
zonal and regional placement, deletion protection, restore and revert are checked, and every
write is a finished long-running operation. No NFS server runs, so nothing can be mounted and no
data is kept. Networks are recorded as given. Replication, directory services, customer-managed
keys, custom performance, shares and volume pools are refused or not implemented.

## OCI File Storage

File systems, mount targets, export sets, exports and snapshots are a control plane, with the
`file-family` policy verbs. A mount target needs an existing subnet and gets its export set; no
NFS server runs and it has no private IP. Cloning, KMS keys, snapshot policies, replication and
LDAP or Kerberos are refused or not implemented.

## IBM VPC file storage

Shares, mount targets and share snapshots of the `dp2` profile. In the default
`access_control_mode`, security_group, a mount target makes a virtual network interface with an
address of its subnet; in the deprecated vpc mode it names a VPC.
A share with mount targets, and a VPC a mount target uses, cannot be deleted. Nothing is served
over NFS, so no mount path is reported; replication, accessor bindings and creating a share from a snapshot are refused or not implemented.
