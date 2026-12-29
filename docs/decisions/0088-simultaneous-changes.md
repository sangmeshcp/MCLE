# 0088: Simultaneous changes

Terraform and the SDKs change several parts of one resource at the same time. Most facades read a
record, change it and write it back, so two requests at once could keep only one change.

## Approach

**Record locks in `CrudEngine`.** A lock per (sandbox, type, id), reentrant on its thread, kept in a
host extension so that every engine over the same store shares it: two facades, or a clone, that
change one record exclude each other.

- `update(sb, type, id, |record| body)` reads, changes and writes under the lock. The generic
  Update and Upsert paths use it. `replace` and `delete` take the lock too, so an update cannot
  bring back a deleted record.
- `lock(sb, type, id)` returns a guard for a handler that reads and writes in separate steps. It is
  not `Send`, so it cannot be held across an `.await`.
- `rewrite(sb, read, body)` is for a writer that read a record and then waited: it applies only the
  members that differ between what was read and `body` to what is stored now, and reports
  `NotFound` if the record is gone. An array counts as one value.

**One turn per service** where a handler touches several records: a `std::sync::Mutex` held around
the synchronous part of the handler. The compiler refuses to hold it across an `.await`, so it is
never held over a call to another service, a function invocation or a long poll. Services with data
planes beside their records take it only for writes.

**Engines** already serialized their writes; the few deletes outside those locks now take them.
`GenericCrudFacade::serve_now` is the synchronous form of `serve`, for use under a turn.

**IAM policy etags** are compared and the policy stored under one lock (GCP `setIamPolicy`).

## Costs

- A turn is per process, not per sandbox: writes to one service queue across sandboxes. Handlers are
  in-memory and short, so a waiting request blocks its runtime worker.
- Services that make keys (KMS on every cloud, Key Vault, ACM, SSM) and EC2 take a `tokio` mutex
  instead: an RSA key can take seconds, and requests that wait for it leave the worker free.

## Left as it is

- A turn excludes only its own service. Two services changing one record are safe only through the
  record lock (`update`, `lock`, the generic path).
- Cognito user pool operations that invoke Lambda triggers (sign-up, confirmation, sign-in) are not
  serialized.
- CloudFormation relies on the stack engine's own gate. Data planes rely on their engines.
- Cloudant `_local` documents count revisions without a lock; each has one replicator.
- Not every locked handler has a test of its own: the SDK tests cover a sample per cloud
  (`tests/sdk/test_<cloud>_concurrency.py`).
