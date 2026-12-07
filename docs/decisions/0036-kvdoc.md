# 0036 — The kvdoc engine and DynamoDB items

Date: 2026-12-07 · Status: accepted

Key-value and document databases share one engine, `engines/kvdoc`. DynamoDB is its first
facade; Cosmos DB, Azure Tables, Firestore, Datastore, OCI NoSQL and Cloudant follow.

## Decision

- **Engine model.**
  - A container holds records keyed by a partition key and an optional sort key. Keys are
    strings, numbers or bytes. Numbers compare as decimals, not as strings or floats.
  - The engine keeps the document as JSON without interpreting it. The facade computes
    secondary index keys and the expiry time and hands them to the engine with each write.
  - Reads are by key, by partition with a sort-key range (`=`, `<`, `<=`, `>`, `>=`,
    between, prefix), or by full scan, on the base table or on an index.
- **Writes.** `write` takes a batch. Each entry has a function that sees the current record
  and decides to put, delete or keep it, or refuses the write. The batch is applied
  atomically under one lock: if any entry refuses, nothing is written and the refusal names
  the entry. Conditions, transactions and `ReturnValues` all use this path.
- **Change records.** When a container's stream is on, every write appends a record with
  its sequence number, kind, and old and new documents. Records older than 24 hours are
  trimmed. Rebuilding an index does not create records.
- **Time to live.** Expired records are removed when the container is next read, and the
  removals are recorded as changes marked `expired`. There is no background sweeper.
- **Table metadata.** Tables stay in the CRUD engine, so `CreateTable`, `DescribeTable` and
  `DeleteTable` and the Terraform provider's reads keep working. The DynamoDB facade reads a
  table's key schema, indexes, TTL and stream settings from the CRUD record. The container
  id is the table's record id.
- **Expressions.** Condition, key condition, filter, update and projection expressions are
  parsed in the DynamoDB facade. They are DynamoDB's language, not engine semantics.
- **DynamoDB Streams** is its own service, `services/aws/dynamodbstreams`, because it has
  its own API model. It reads the same change records. Each stream has one shard. A shard
  iterator encodes the stream ARN and the last sequence number read.
- **Error fields.** Some AWS errors carry extra members, such as `CancellationReasons` on
  `TransactionCanceledException` and `Item` on `ConditionalCheckFailedException`. The AWS
  adapter now copies `details.fields` from a `CloudError` into the JSON error body.

- **Azure Table storage** keeps each table's entities in a container keyed by
  `PartitionKey` and `RowKey`; the table names are records of their own container per
  account. Each write sets `Timestamp` later than the previous one, so ETags always change.
  An entity group transaction is one engine batch.
- **Cosmos DB for NoSQL** keeps databases and containers as the ARM control plane's
  `sql_database` and `sql_container` records, so ARM, Terraform and the SDK see one set. A
  container's items are keyed by the JSON of their partition key values and their id, in a
  kvdoc container named after the ARM record and its creation time, so a container that is
  deleted and created again starts empty. Every container has a single partition key range
  and the query plan asks for no client-side work: the emulator runs `ORDER BY`,
  aggregates, `GROUP BY` and `DISTINCT` itself and returns final results. Transactional
  batches use the engine's `write_sequential`, because one batch may touch an item more than
  once.
- **Firestore** keeps each database in one container. A document's partition key is its
  collection path and its sort key its id, so listing a collection is one partition read
  and collection group queries scan the database. Commit times only grow, so every write
  changes the update time. Server-streaming methods (`runQuery`, `batchGet`) answer with a
  JSON array, as the REST transport expects.
- **Datastore** keeps each namespace in one container. An entity's partition key is its kind
  and its sort key an encoding of its key path that sorts as Datastore orders keys (ids
  before names, ids numerically), so ancestor filters are prefix matches. Entity versions
  are commit times in microseconds.
- **Cloudant** keeps an account's database names in one container and each database's
  documents in their own, keyed by `_id`. Only the current revision of a document is kept,
  with its deletion as a tombstone, so `_changes` reports each document's latest change.
  Sequence numbers are commit times in microseconds. Mango selectors and CouchDB collation
  are in the facade.
- **OCI NoSQL** keeps tables as OCID records holding the parsed schema and index
  definitions; each table's rows are one container with the shard key as partition key
  and the full primary key as sort key, both as JSON. DDL and the SQL subset are parsed
  in the facade. Expired rows are filtered on read. Index work requests report as
  `UPDATE_TABLE`, the only operation types the API defines besides create and delete.
- **Gzip bodies.** The Cloudant SDKs compress request bodies. `flate2` is not on the list of
  approved crates, so the IBM adapter has its own small inflate decoder.
- **Enums.** Google's REST clients send enums as numbers (`$alt=json;enum-encoding=int`), so
  the facades accept both numbers and names.
- **Specs with `_overload`.** TypeSpec-generated Azure specs add `_overload=…` to query
  strings to keep paths unique. Clients never send it, so codegen drops it from routes.

## Spec

The DynamoDB Streams model comes from `aws/api-models-aws`, the Apache-2.0 source already
used for `dynamodb.json`, at the same ref. The Table service spec comes from
`Azure/azure-rest-api-specs` (MIT), at the ref the other Azure specs use. Both are recorded
in `specs/specs.lock`. Microsoft publishes no OpenAPI for the Cosmos DB for NoSQL data
plane, so `specs/azure/api/cosmos-nosql.json` is an MCLE-authored excerpt of operation names
and paths, tracking the `azure-cosmos` SDK. The Firestore and Datastore discovery documents
come from `googleapis/google-api-go-client` (BSD-3-Clause), the source the other GCP specs use.
IBM publishes no redistributable Cloudant spec, so `specs/ibm/api/cloudant.json` is an
MCLE-authored excerpt tracking the `ibmcloudant` SDK. `specs/oci/api/nosql.json` is likewise
an MCLE-authored excerpt tracking `oci-go-sdk`.

## Consequences

- Throughput, capacity units and partition limits are not modelled. Consumed capacity is
  not returned.
- PartiQL, backups, global tables and import/export are not implemented.
