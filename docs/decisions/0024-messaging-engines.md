# 0024 — The queue and pub/sub engines

Date: 2026-12-05 · Status: accepted

## Context

P2 WS-Messaging (DESIGN §19) puts queue and topic semantics in shared engines. Before this, the
messaging services were CRUD facades: queues and topics could be created, but no message could
be sent, received or published.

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

- **EventBridge (L2).** `PutEvents` builds each event and matches it against the enabled
  rules on its bus with the engine's pattern filter. SQS targets receive the event, a constant
  `Input`, an `InputPath` selection or an input transformer's template. Other target types
  are accepted and not invoked. `PutRule` rejects patterns the filter cannot evaluate.
- **GCP Pub/Sub (L2, REST transport).**
  - Each pull subscription is a queue under `pubsub/{subscription}`. Its ack deadline,
    retention and message ordering come from the subscription on every call.
  - Messages without an ordering key are not held back by ordered ones; the queue engine
    now orders only messages that carry a group.
  - Filters cover `attributes.k = "v"`, `!=`, `attributes:k`, `hasPrefix`, `AND`, `OR`, `NOT`
    and parentheses.
  - A message pulled more often than its subscription's `maxDeliveryAttempts` is published
    to the dead-letter topic.
  - Push subscriptions are POSTed the wrapped message, or the raw data with `noWrapper`.
  - Deleting a topic detaches its subscriptions to `_deleted-topic_`.
- **Cloud Tasks (L2).** Tasks are stored by name. A background dispatcher sends each one to
  its HTTP target at its schedule time, with the `X-CloudTasks-*` headers. Failures are
  retried with the queue's `minBackoff`, `maxBackoff`, `maxDoublings` and `maxAttempts`. A
  paused queue holds its tasks, and `run` dispatches a task at once. Dispatch is in-process:
  tasks scheduled before a restart are not resumed.
- **OCI Queue (L2).** This is a new service on an MCLE-authored excerpt of the Queue API. Each
  queue has a main queue and a dead-letter queue in the engine. Message ids are numeric, and
  `GetMessages` long-polls up to the queue's timeout. Channels are kept in message metadata
  but not filtered on.
- **OCI Notifications (L2).** `PublishMessage` POSTs the body to the topic's `HTTPS` and
  `CUSTOM_HTTPS` subscriptions, with `X-OCI-NS-*` headers.
- **IBM Event Notifications (L2).**
  - Sources, topics and subscriptions are records next to destinations.
  - `send_notifications` routes a CloudEvents notification from its `ibmensourceid` through
    every topic whose source rules match it to that topic's webhook destinations.
  - Rule filters compare `$.notification_event_info.*` and `$.notification.*` paths with
    `==`, `!=`, `<`, `<=`, `>` and `>=`, joined by `&&` and `||`.
- **Azure Queue storage (L2).** This is a new data-plane service on
  `<account>.queue.core.windows.net`, for accounts that the `storage` service manages. It
  uses the vendored 2018-03-28 Queue spec, from the same MIT-licensed repository as Blob.
  - Messages carry their own time-to-live.
  - A pop receipt from Put Message deletes the message until its first dequeue.
  - Update Message can replace the text.
- **Azure Event Grid (L2).**
  - `eventgrid` is the ARM control plane on the vendored 2025-02-15 spec. It covers topics and
    topic event subscriptions, keys, full webhook URLs and delivery attributes.
  - `eventgriddata` is the publishing endpoint on `<topic>.<region>-1.eventgrid.azure.net`.
    Upstream models the three schemas as `?overload=` paths, but clients send all of them to
    `POST /api/events`. The data plane therefore uses an MCLE-authored excerpt with that one
    operation and tells the schemas apart by content type.
  - Events are filtered by event type, subject and advanced filters. They are delivered to
    webhooks (a one-event array, or a single CloudEvent) and to storage queues as JSON text.
  - Topic keys are stable per topic. Publishing accepts any key.

## [VERIFY]

- The SNS envelope's `Signature` and `SigningCertURL` are placeholders. Clients that verify SNS
  signatures need that check turned off.
- OCI Notifications' HTTPS delivery headers, and the confirmation flow that we do not model.
- Whether Event Grid writes storage-queue messages as plain JSON or base64.
- Event Grid's webhook validation handshake is not sent. Subscriptions are provisioned at once.

## Later

- Service Bus and Event Hubs data planes need AMQP 1.0 (with SASL and CBS), which is a
  separate front end like gRPC.
- Pub/Sub's StreamingPull, which needs gRPC. REST pull, as used here, is the supported path
  for now.
- Lambda, Azure Functions and OCI Functions targets, with WS-Functions.
- HTTPS push, and EventBridge SNS and API destination targets.
- The query protocol's SQS message shapes, since boto3 uses JSON.
