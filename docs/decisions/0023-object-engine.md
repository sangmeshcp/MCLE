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

## Later

Azure Blob (block blobs), Cloud Storage (resumable and compose), OCI Object Storage and IBM COS
on the same engine; lifecycle with compressed time; notifications; presigned, SAS and PAR URLs.
