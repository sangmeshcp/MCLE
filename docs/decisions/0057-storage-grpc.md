# 0057: Cloud Storage over gRPC

Status: decided. Extends [RFC 0008](../../rfcs/0008-gcp-grpc.md), which left
`google.storage.v2` to a follow-up. The protos come from the googleapis commit RFC 0008 pinned.

## Mapping onto the JSON API

`google.storage.v2` has no HTTP rules, so it cannot be transcoded. The storage facade builds the
JSON API request for each method and runs it through the gateway's invoker. Behaviour, IAM,
fault rules, coverage, notifications and `--strict` are therefore those of the JSON API
operation, and there is one implementation of each. Consequences:

- Coverage and the request log name the JSON API operation; the log's `via` names the gRPC
  method. Fault rules are written against the JSON API operation.
- The inner request's source address is `127.0.0.1`.
- Every method is declared by one operation, `grpc.delegate`, whose IAM action `none:delegated`
  tells the gateway to leave IAM, faults and coverage to the inner requests. The gateway now
  offers any gRPC method to the facade's stream handlers, not only client-streaming ones. No
  `mcle-sdk` API changes.
- A method that is not listed answers `UNIMPLEMENTED` and is recorded as L0: `MoveObject`,
  `RestoreObject`, `LockBucketRetentionPolicy`. A request option that is not supported is
  refused the same way, and never ignored.

## Permissions for copies

`objects.copy`, `rewrite` and `compose` declare their permissions (RFC 0018): create on the
destination object and get on each source, for both transports. `xtask` now checks declared paths
against Discovery specs and accepts Google's `service.resource.verb` permission names.

`objects.insert` was still judged on the bucket, over both transports; decision 0075 judges it on
the object's name.

## Uploads

- A resumable upload is a JSON API resumable session; its `upload_id` is
  `{bucket}/{session}`. Data is stored in parts of 8 MiB, so `persisted_size` advances during a
  stream, and what was buffered is stored when the stream breaks.
- A single-shot write that does not finish is discarded.
- Data sent again below the persisted size is skipped; a gap is `OUT_OF_RANGE`.
- At most 1 GiB is buffered across all uploads; past that, `RESOURCE_EXHAUSTED`.
- Messages larger than the service's 2 MiB are accepted, and a chunk need not be a multiple of
  256 KiB.

## Reads

Reads return at most 2 MiB per message, each with its CRC32C. `BidiReadObject` takes up to
1,000 ranges per message; its read handle holds only the generation.

## Not checked against the real service [VERIFY]

The status codes for a failed precondition on a create, for `CreateBucket` on an existing name,
for a bad range and for a gap in an upload follow the published API documentation and the
client libraries, not a live bucket. The real service returns the object for `QueryWriteStatus`
on a finalized upload; MCLE has discarded the session and answers `NOT_FOUND`.
