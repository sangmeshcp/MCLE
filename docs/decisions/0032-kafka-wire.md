# 0032 — The Kafka wire server

Date: 2026-12-06 · Status: accepted

Kafka clients connect to a native Kafka protocol server, `wire/kafka`, which keeps topics in
the log engine ([0031](0031-log-engine.md)). This settles open decisions 2 and 3 in DESIGN.md
§22 for Kafka: the protocol runs natively in the emulator, without a broker sidecar, and
`mcle start` serves it on port 9092.

## Decision

- **Codec.** The `kafka-protocol` crate (MIT or Apache-2.0) decodes requests and encodes
  responses, built with only its broker-side messages and without compression codecs.
- **Listener.**
  - `mcle start` listens on 9092. If 9092 is taken and no port was asked for, the emulator
    starts without Kafka and says so.
  - With `--port 0`, and in `mcle run` and `mcle tf`, Kafka takes a free port. That keeps
    fixed ports out of CI.
  - `--kafka-port` (`MCLE_KAFKA_PORT`) sets the port and `--no-kafka` (`MCLE_NO_KAFKA`) turns
    Kafka off.
  - The port is listed in `/_mcle/info` under `ports.kafka` and in the `--port-file`
    document. `mcle run` exports `MCLE_KAFKA_BOOTSTRAP`.
- **TLS.** A connection that opens with a TLS handshake is served with the gateway's local CA
  certificate on the same port, so `SSL` and `SASL_SSL` clients work. This includes the Event
  Hubs Kafka setup, which signs in with `$ConnectionString`.
- **Brokers.** There is one broker, node 0. It leads every partition. Metadata and
  FindCoordinator give the address the client connected to, or `MCLE_PUBLIC_HOST` when set.
- **Topics.** A topic is the log `kafka/{topic}`. Metadata requests create missing topics
  when the client allows it, with one partition and seven days of retention. CreateTopics
  takes the partition count and `retention.ms`.
- **Records.**
  - Produce stores each record's key, value, headers, null value and producer timestamp.
  - Fetch returns uncompressed v2 record batches. It waits up to `max_wait_ms` (at most
    10 s) for new records.
  - ListOffsets finds the earliest offset, the latest offset, or the first record at or after
    a producer timestamp.
  - Retention uses arrival time, so records with old producer timestamps are not dropped on
    arrival.
- **Groups.**
  - Join, Sync, Heartbeat and Leave run the classic rebalance protocol. A rebalance waits for
    every known member to rejoin, up to the smaller of the session and rebalance timeouts, and
    then drops the members that did not rejoin.
  - Committed offsets are stored with the log engine's group offsets.
  - ListGroups lists the groups seen since start.
- **SASL.**
  - PLAIN and OAUTHBEARER accept any credentials.
  - A PLAIN user name that is a sandbox access key selects that sandbox. Other connections use
    the default sandbox.
- **APIs and versions.**

  | API | Versions |
  |---|---|
  | ApiVersions | 0–3 |
  | Metadata | 0–12 |
  | Produce | 3–9 |
  | Fetch | 4–12 |
  | ListOffsets | 1–7 |
  | FindCoordinator | 0–4 |
  | JoinGroup | 0–7 |
  | SyncGroup | 0–5 |
  | Heartbeat | 0–4 |
  | LeaveGroup | 0–4 |
  | OffsetCommit | 2–8 |
  | OffsetFetch | 1–8 |
  | ListGroups | 0–4 |
  | CreateTopics | 2–7 |
  | DeleteTopics | 1–6 |
  | InitProducerId | 0–4 |
  | SaslHandshake | 0–1 |
  | SaslAuthenticate | 0–2 |

  The version ranges stop before request shapes that name topics only by ID.
- **Tests.** The SDK tests drive the server with kafka-python and confluent-kafka
  (librdkafka) through:
  - plain connections, SASL PLAIN, and SASL over TLS;
  - two-member rebalances;
  - committed offsets and lookups by time.

## [VERIFY]

- Group membership expires only during a rebalance. A member that stops sending heartbeats
  keeps its partitions until another member joins or leaves.
- Group state is held in memory and is not saved in state snapshots. Committed offsets are
  saved.

## Not yet

- **SASL.**
  - SCRAM. The client checks a server signature, which can only be made from the user's
    password, so the server cannot accept every password.
  - No IAM checks on Kafka requests.
- **Records.**
  - Compressed batches are rejected with `UNSUPPORTED_COMPRESSION_TYPE`.
  - Idempotent and transactional producers: InitProducerId returns an ID, but sequence numbers
    and transactions are not checked.
- **Admin APIs.** DescribeGroups, DescribeConfigs, AlterConfigs and the KIP-848 consumer group
  protocol.
- **Cloud services.** The topics of MSK clusters, Event Hubs namespaces, Event Streams
  instances, Managed Kafka clusters and OCI streams are not shared with Kafka topics yet.
  Kafka topics are their own namespace.

## Authorized operations

Metadata v8+ returns `cluster_authorized_operations` and `topic_authorized_operations` only
when the request sets the matching `include_*` flag; otherwise the field stays `INT32_MIN`.
With no Kafka ACLs, every topic operation (read, write, create, delete, alter, describe,
describe and alter configs) and every cluster operation except the token ones is reported.
Delegation tokens are not served, and kafka-python 2.3 cannot decode bit 14.
