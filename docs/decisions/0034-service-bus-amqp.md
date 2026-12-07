# 0034 — Service Bus over AMQP

Date: 2026-12-06 · Status: accepted

The Service Bus SDKs connect to the AMQP server of [0033](0033-amqp-wire.md). Queues, topics
and subscriptions are queues in the queue engine, so their semantics (visibility, receive
counts, dead-lettering) are the engine's.

## Decision

- **Which client.**
  - A connection is Service Bus when the bytes it opens with name `servicebus` and not
    `eventhub`.
  - Event Hubs management connections send no product name, so a `$management` request with
    operation `READ` always goes to Event Hubs.
- **Entities.**
  - A queue `q` is the engine queue `servicebus/q`, and its dead-letter queue is
    `servicebus/q/$deadletterqueue`.
  - A subscription is `servicebus/{topic}/subscriptions/{name}`.
  - An entity is created on first use. A queue or subscription created through Azure Resource
    Manager takes its `lockDuration` and `maxDeliveryCount`. The defaults are 60 seconds and
    ten deliveries.
  - A topic is an address with subscriptions, or with an ARM topic record. Sending to it
    copies the message to each subscription.
- **Messages.**
  - The full AMQP message is stored base64-encoded as the engine message body.
  - On delivery the broker adds:
    - `x-opt-sequence-number`, `x-opt-enqueued-time` and `x-opt-locked-until`;
    - `x-opt-deadletter-source` for dead-lettered messages;
    - `delivery-count`, which is receives minus one.
  - `x-opt-scheduled-enqueue-time` delays a message.
- **Locks.**
  - A peek-lock delivery carries a random 16-byte lock token. The token is sent both as the
    delivery tag and as `x-opt-lock-token`.
  - The SDK reads the tag as a little-endian GUID, so the management operations byte-swap the
    first three GUID fields to find the lock.
  - Outcomes are applied as follows:
    - `accepted` completes the message.
    - `modified` abandons it.
    - `rejected` dead-letters it, with the reason and description from the error info.
    - `released` returns it without counting a delivery.
  - An abandon that reaches `maxDeliveryCount` dead-letters with reason
    `MaxDeliveryCountExceeded`.
  - Locks still held when a link closes are released.
  - A receive-and-delete link (sender settle mode `settled`) deletes messages as they go out.
- **Management.** `$management` on an entity supports:
  - `renew-lock`
  - `update-disposition`
  - `peek-message`, which sees every message from a sequence number, locked or not
  - `schedule-message`
  - `cancel-scheduled-message`

  Replies carry both `statusCode` and `status-code` spellings.
- **Wire fixes.** These are in the stream wrapper of 0033:
  - fe2o3 uses 4-byte delivery tags. The wrapper replaces each Service Bus transfer's tag with
    its lock token, and pads the message header so `delivery-count` 0 is present.
  - Recent SDKs attach receivers with receiver settle mode `second` and wait for the broker to
    settle. fe2o3 does not send that settlement:
    - the wrapper rewrites the attach to mode `first`;
    - it marks the client's disposition settled;
    - it echoes a settled disposition itself.
  - Older SDKs settle dispositions without waiting. The wrapper counts the outcomes it sees,
    and a management request or link close on the connection first waits, for up to 500 ms,
    until they are applied.
- **Not supported yet.** These are refused or ignored:
  - Sessions: a session filter is refused with `amqp:not-implemented`.
  - Deferral.
  - Subscription filter rules.
  - Transactions.
  - Duplicate detection.

## Consequences

- The minimum tested `azure-servicebus` is 7.14.0, the first release that reads
  `UseDevelopmentEmulator`.
- Service Bus queues share the queue engine with SQS, Azure Storage queues and the other
  clouds' queues, but under their own keys.
