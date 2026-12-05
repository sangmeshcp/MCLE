# 0024 — The queue and pub/sub engines

Date: 2026-12-05 · Status: accepted

## Context

P2 WS-Messaging (DESIGN §19) puts queue and topic semantics in shared engines. Before this, SQS
and SNS were generic CRUD facades: queues and topics could be created, but no message could be
sent, received or published.

## Decision

- **`engines/queue` (`mcle-engine-queue`).** A concrete `QueueEngine` over the state store, in
  the shape of the secrets and object engines (decisions 0022 and 0023).
  - Namespace `queues`, keyed by a facade-chosen queue key, holds the queue's configuration
    and its messages. Configuration covers visibility timeout, delay, retention, FIFO, the
    deduplication window, a dead-letter queue with its receive limit, and facade `meta`.
  - Each receive hides a message for the visibility timeout and hands out a new receipt. Only
    the latest receipt deletes the message or changes its visibility.
  - FIFO queues hand out one message group at a time, in send order. A group with a message
    in flight, or with a delayed message at its head, is skipped. Deduplication ids are
    remembered for the window.
  - A visible message that has reached the receive limit moves to the dead-letter queue, which
    records its origin. A redrive moves messages to a named queue or back to their origins.
  - Time comes from the host clock, so compressed and fixed clocks apply.
- **`engines/pubsub` (`mcle-engine-pubsub`).**
  - `filter`: the SNS and EventBridge pattern language. It covers exact values, `prefix`,
    `suffix`, `equals-ignore-case`, `anything-but`, `numeric`, `exists`, `cidr`, `$or`, and
    nested policies over message bodies.
  - `Pusher`: HTTP push delivery in the background. Any 2xx answer is success; anything else is
    retried three times with doubling delays from 500 ms. Recent outcomes are kept per sandbox.
    Only `http://` endpoints are reached.
  - Topics and subscriptions stay CRUD records in each facade. Pull subscriptions are queues in
    the queue engine.
- **SQS (L2).** Message operations run on the queue engine:
  - Sends, receives (with long polling), deletes and visibility changes, and their batch forms.
  - `PurgeQueue` and `ListDeadLetterSourceQueues`.
  - Message move tasks. They run to completion when started, so cancelling one is
    `ResourceNotFoundException`.
  - The queue's record attributes configure the engine on each call. Queues created before
    this release therefore work without migration.
  - MD5 digests of bodies and attributes match SQS, which boto3 verifies.
- **SQS errors.** JSON errors now name the model's error shape (`QueueDoesNotExist`) and put
  the query code in `x-amzn-query-error` (`AWS.SimpleQueueService.NonExistentQueue`), as SQS
  does. boto3 needs both to raise the modelled exception. A facade gives the query code in
  `CloudError::details["queryError"]`. The AWS adapter always sends `x-amzn-query-error` on
  JSON errors, and botocore ignores it for services that are not query compatible.
- **SNS (L2).**
  - `Publish` and `PublishBatch` deliver to confirmed subscriptions whose filter policy
    matches. Policies apply to message attributes, or to the body with
    `FilterPolicyScope=MessageBody`.
  - SQS endpoints receive the notification envelope, or the raw message and its attributes.
    FIFO topics pass the message group and deduplication id to FIFO queues.
  - HTTP endpoints first get a `SubscriptionConfirmation`. Messages reach them after
    `ConfirmSubscription`.
  - `MessageStructure=json` picks each protocol's message.
  - Deleting a topic deletes its subscriptions.
  - Lambda, email, SMS, mobile push and Firehose endpoints are accepted but not delivered to.

## [VERIFY]

- The SNS envelope's `Signature` and `SigningCertURL` are placeholders. Clients that verify SNS
  signatures need that check turned off.

## Later

- Azure Storage Queues, Cloud Tasks, OCI Queue and Notifications, IBM Event Notifications and
  EventBridge on these engines.
- Pub/Sub, which needs a gRPC front end, and Service Bus, which needs AMQP.
- Lambda subscriptions, with WS-Functions.
- HTTPS push.
- The query protocol's SQS message shapes, since boto3 uses JSON.
