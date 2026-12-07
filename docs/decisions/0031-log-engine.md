# 0031 — The log engine

Date: 2026-12-06 · Status: accepted

Streaming services share one engine, `engines/log`: partitioned, append-only logs. This record
covers the engine, Kinesis Data Streams and OCI Streaming messages. The Kafka and AMQP wire
protocols, which Event Hubs, Event Streams, MSK and Managed Kafka need, come in later changes on
the same engine.

## Decision

### The engine

- **Logs and partitions.** A log has partitions. Records in a partition get increasing
  offsets and an arrival time. A record holds an optional key, a value, headers and facade
  metadata.
- **Retention.** Records older than the log's retention are dropped when the log is read or
  written, and the partition's start offset moves forward. Time comes from the host clock.
- **Partitions change.** Partitions can be added and closed. A closed partition takes no more
  records but can still be read.
- **Reads.** From an offset, with a limit, or from the first record at or after a time.
  Reads report the high watermark and the newest record's time.
- **Groups.** Committed offsets per consumer group and partition, with facade metadata.
- **Storage.** Log metadata and each partition's records are separate state entries, so an
  append rewrites one partition.

### Facades

- **AWS Kinesis Data Streams (L2).**
  - Shards are partitions. Each shard's id, hash key range and parents are partition metadata.
  - Partition keys are routed by the MD5 hash of the key, or by `ExplicitHashKey`, to the open
    shard whose range holds it.
  - Sequence numbers are 56 digits that encode the shard and the offset.
  - Shard iterators are `TRIM_HORIZON`, `LATEST`, `AT_SEQUENCE_NUMBER`,
    `AFTER_SEQUENCE_NUMBER` and `AT_TIMESTAMP`. They expire after five minutes.
  - `GetRecords` reports `MillisBehindLatest`. A closed shard that has been read to its end
    returns `ChildShards` and no next iterator.
  - Resharding: `SplitShard`, `MergeShards` and `UpdateShardCount` close parent shards and
    add children.
  - Also covered: retention changes, stream modes, encryption settings, enhanced monitoring
    settings, tags, resource policies, stream consumers and `DescribeLimits`.
- **OCI Streaming messages (L2).**
  - A stream's log is created on first use with the stream's partitions and retention.
  - `PutMessages` routes keyed messages by a hash of the key, and spreads messages without a
    key across partitions.
  - Partition cursors are `TRIM_HORIZON`, `LATEST`, `AT_OFFSET`, `AFTER_OFFSET` and
    `AT_TIME`.
  - Group cursors read every partition from the group's committed offsets. With
    `commitOnGet`, a read commits. Without it, `ConsumerCommit` commits the offsets the cursor
    carries.
  - `GetGroup` and `UpdateGroup` show and reset the group's offsets.

## [VERIFY]

- **AWS.**
  - Sequence numbers do not use the real encoding. Clients treat them as opaque, ordered
    strings.
  - The stream is `ACTIVE` as soon as `CreateStream` returns. A registered consumer is
    `CREATING` in the `RegisterStreamConsumer` response and `ACTIVE` afterwards.
- **OCI.**
  - Which partition a key maps to is not OCI's hash.
  - `committedOffset` in `GetGroup` is the next offset the group reads.
  - Group reservations are not exclusive between instances.

## Not yet

- `SubscribeToShard` (HTTP/2 event streams), Kinesis Data Firehose, and Lambda event source
  mappings for Kinesis.
- Write throughput limits and `ProvisionedThroughputExceededException`.
- OCI Streaming's Kafka-compatible endpoint, which comes with the Kafka wire protocol.
