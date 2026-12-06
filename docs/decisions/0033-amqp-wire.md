# 0033 — The AMQP wire server for Event Hubs

Date: 2026-12-06 · Status: accepted

The Event Hubs SDKs connect over AMQP 1.0 to `wire/amqp`, which keeps each event hub in the
log engine ([0031](0031-log-engine.md)) under the same key as the Kafka topic of that name
([0032](0032-kafka-wire.md)).

## Decision

- **Codec and state machines.** `fe2o3-amqp` 0.14 (MIT or Apache-2.0), built with only its
  `acceptor` feature, runs connections, sessions and links. DESIGN.md §20 lists it as
  [VERIFY]; it is confirmed here.
- **Wire fixes for client compatibility.** These are applied in a stream wrapper, outside the
  library:
  - AMQP allows trailing null fields to be left off a performative. The Python SDK reads
    fields by position and fails on short lists, so outgoing performatives are padded to
    their full length. Omitted fields that have defaults get the default, not null.
  - Clients send `attach` right after `begin`, before the server has answered. The library
    rejects an attach for a session it has not accepted yet, so incoming frames after a
    client `begin` wait until the server's `begin` has gone out.
- **Listener.** `mcle start` listens on 5672, with the same rules as Kafka for free ports and
  busy ports. `--amqp-port` (`MCLE_AMQP_PORT`) and `--no-amqp` (`MCLE_NO_AMQP`) control it.
  A connection that opens with a TLS handshake gets the local CA certificate on the same port.
- **Auth.**
  - SASL PLAIN, ANONYMOUS, MSSBCBS and EXTERNAL are accepted.
  - The `$cbs` node accepts every `put-token` with status 202.
  - A SAS key name, or a PLAIN user name, that is a sandbox access key selects that sandbox.
- **Sending.**
  - Senders attach to `{hub}` or `{hub}/Partitions/{n}`.
  - Batched messages (format `0x80013700`) are split into their events.
  - The `x-opt-partition-key` annotation picks the partition by hash. Otherwise events go
    round-robin.
  - Each event's full AMQP message is stored with the record. Its body and application
    properties are also stored as the record value and headers, for Kafka clients.
- **Receiving.**
  - Receivers attach to `{hub}/ConsumerGroups/{group}/Partitions/{n}`.
  - The selector filter gives the starting offset, sequence number or enqueued time, inclusive
    or not, or `@latest`.
  - Events carry `x-opt-sequence-number`, `x-opt-offset`, `x-opt-enqueued-time` and
    `x-opt-partition-key`.
  - Records produced over Kafka arrive as a data body with application properties from the
    headers.
  - Transfers are not waited on, since Event Hubs consumers do not settle.
- **Management.** `$management` answers READ for `com.microsoft:eventhub` (name, creation
  time, partition IDs) and `com.microsoft:partition` (sequence numbers, last offset and
  enqueue time, emptiness).
- **Partitions.** A hub created through the Event Hubs ARM API takes its `partitionCount`.
  Other hubs are created on first use with four partitions and seven days of retention.
- **Service Bus.** Service Bus clients are recognised by the product name they send, and
  their links are refused with `amqp:not-implemented` until the queue engine is served over
  AMQP.

## Consequences

- The minimum tested `azure-eventhub` is 5.12.0, the first release that reads
  `UseDevelopmentEmulator`.
- Consumer groups are not tracked over AMQP. Checkpoints belong to the SDK's checkpoint store.
