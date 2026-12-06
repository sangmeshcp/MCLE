# 0023 — The object engine

Date: 2026-12-05 · Status: accepted

## Context

P2 WS-Object (DESIGN §19) puts object semantics in one engine for the five object stores. Before
this, S3 kept each object as one JSON record in the `aws-s3-objects` namespace: no versions,
ranges, conditional requests or multipart uploads, and a bucket could be deleted with objects
in it.

## Decision

- **`engines/object` (`mcle-engine-object`).** A concrete `ObjectEngine` over the state store,
  in the same shape as the secrets engine (decision 0022): no SDK trait until a second
  implementation exists.
  - Namespace `objects`, keyed `{bucket}\0{key}`, holds every version of a key, oldest first.
    A version is data, an ETag, a modification time, part sizes and facade `meta`, or a
    delete marker.
  - Versioning is per call: unversioned, enabled or suspended. Unversioned and suspended
    writes replace the `null` version, as S3 does.
  - Conditional requests (`If-Match`, `If-None-Match`, `If-Modified-Since`,
    `If-Unmodified-Since`) with the RFC 9110 precedence. Writes check them under the store
    lock, so conditional puts are atomic.
  - Byte ranges (`bytes=a-b`, `a-`, `-n`) with unsatisfiable ranges reported.
  - Listings by prefix and delimiter with common prefixes, a start-after key and version, and
    a page size. Versions are listed newest first.
  - Multipart uploads in namespace `object-uploads`: parts by number, completion against a
    caller's part list with order and ETag checks, a facade-given minimum part size (except the
    last part) and a facade-given final ETag. Part sizes are kept so `partNumber` reads work.
  - The bucket is the facade's key; the engine does not store buckets. Bucket metadata stays in
    CRUD, so the bucket Terraform fixtures are unchanged.
- **S3 (L2).**
  - Objects, tagging, copies, `DeleteObjects`, `ListObjects`, `ListObjectsV2`,
    `ListObjectVersions` and the multipart operations (`CreateMultipartUpload`, `UploadPart`,
    `UploadPartCopy`, `CompleteMultipartUpload`, `AbortMultipartUpload`, `ListParts`,
    `ListMultipartUploads`) run on the engine.
  - The bucket's `VersioningConfiguration` decides versioning. Delete markers answer `404`
    (or `405` with a version id) with `x-amz-delete-marker`.
  - Multipart ETags are `"md5(part md5s)-N"`. Parts other than the last must be at least
    5 MiB (`EntityTooSmall`).
  - `encoding-type=url`, `response-*` overrides, `Range` (`206`/`416`), `partNumber` and
    `x-amz-copy-source-if-*` are honoured.
  - `DeleteBucket` on a bucket with objects or versions is `409 BucketNotEmpty`.
  - Objects written before this release are moved into the engine the first time their bucket
    is used, so existing `.mcle/state.json` files keep their objects.
- **SDK tests.** `tests/sdk/test_aws_s3_objects.py` runs every operation with boto3, path-style
  and virtual-hosted. Virtual-hosted requests go through the emulator as an HTTP proxy, since
  `<bucket>.localhost` does not resolve everywhere.

- **`crates/mcle-s3`.** The S3 object protocol (XML shapes, SigV4 chunked bodies, MD5 and every
  object operation) moved out of `services/aws/s3` so IBM COS can reuse it. A service may not
  depend on another service, so the shared code is a library crate. Each user supplies a
  `Buckets` implementation that resolves a bucket to its engine key and versioning.
- **Bucket keys.** Every facade uses its own prefix in the shared namespace: S3
  `{account}/{bucket}`, IBM COS `ibm-cos/{bucket}`, OCI `oci/{namespace}/{bucket}`, Cloud Storage
  `gcs/{bucket}` and Blob `azure/{account}/{container}`. Each facade adopts the objects it kept
  in its own records the first time a bucket is used.
- **IBM COS (L2).** The S3 operations through `mcle-s3`, with the bucket's versioning from its
  COS record. Deleting a bucket that still holds objects or versions is `409 BucketNotEmpty`.
  Errors are written without an XML namespace, since `ibm_botocore` read the namespaced
  `<Error>` as having an empty code.
- **OCI Object Storage (L2).**
  - Objects, `RenameObject`, `ListObjectVersions` and the multipart operations
    (`CreateMultipartUpload`, `UploadPart`, `CommitMultipartUpload`, `AbortMultipartUpload`,
    `ListMultipartUploads`, `ListMultipartUploadParts`) run on the engine.
  - ETags are UUIDs. Multipart objects carry `opc-multipart-md5`. No minimum part size is
    enforced.
  - `if-match` and `if-none-match` give `412 IfMatchFailed` and `IfNoneMatchFailed`; ranges
    give `206` or `416 InvalidRange`.
- **Cloud Storage (L2).**
  - Generations are the engine's version ids and the engine ETag, so `ifGenerationMatch` is
    checked atomically; `ifGenerationMatch=0` is `If-None-Match: *`. Metageneration
    conditions are checked in the facade.
  - Simple, multipart and resumable uploads. A resumable session is an engine upload and
    answers `308` with `Range` until it is complete.
  - `compose` (with `componentCount`), `copy`, `rewrite`, media downloads on
    `/download/storage/v1`, and listings with prefixes, `startOffset`, `endOffset` and
    versions.
- **Blob storage (L2).**
  - Put Blob, Put Block, Put Block List, Get Block List, ranged and conditional Get Blob, Get
    and Set properties, metadata and tier, Delete Blob, List Blobs (flat and hierarchical) and
    the three copy operations run on the engine. Copies finish synchronously with
    `x-ms-copy-status: success`.
  - Uncommitted blocks are one engine upload per blob, each part keyed by its block id. Put
    Block List builds the blob from those parts and the blob's committed blocks, then drops the
    upload.
  - The account's `blobServices/default` `isVersioningEnabled` decides versioning. Version ids
    are creation times to 100 ns, as Azure writes them. Set Metadata makes a new version.
  - The Azure adapter adds the route keys List Blobs and Copy Blob need, since clients send
    neither: `flat` or `hierarchy` depending on `delimiter`, and `comp=copy` for a copy
    source without a blob type.
- **SDK tests.** `test_ibm_cos_objects.py`, `test_oci_objects.py`,
  `test_gcp_storage_objects.py` and `test_azure_blob_objects.py` run with `ibm-cos-sdk`, `oci`,
  `google-cloud-storage` and `azure-storage-blob` at both the latest and the floor versions.

## [VERIFY]

- The IAM action names for the IBM COS operations added here (for example
  `cloud-object-storage.object.post_multi_delete`) follow the pattern of the existing ones. No
  public catalogue lists them.
- OCI documents a minimum part size for multipart uploads, but the service does not appear to
  enforce it on commit. No minimum is enforced until that is confirmed.

## Later

Presigned, SAS and PAR URLs; page and append blobs; data-plane container operations; removing a
container's blobs when the `storage` service deletes the container. Notifications and lifecycle are covered by decision 0027.
