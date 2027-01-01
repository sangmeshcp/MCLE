# Messaging and streaming

Queues, topics and streams are served over each cloud's REST API. Kafka and AMQP 1.0 clients
connect to the wire servers below.

## Queues and topics

A queue engine and a pub/sub engine back every cloud's queues and topics. See
[0024](../decisions/0024-messaging-engines.md).

- **Queues.** SQS, Azure Queue storage, Service Bus queues and subscriptions, Pub/Sub pull
  subscriptions and OCI Queue run on one engine with visibility timeouts, delays, retention,
  FIFO ordering with deduplication, receive limits and dead-letter queues with redrive. Each
  cloud exposes the features its own API has.
- **Topics.** SNS, EventBridge, Event Grid, Pub/Sub, OCI Notifications and Events, and IBM
  Event Notifications fan out to their subscribers. SNS and EventBridge patterns, Pub/Sub
  filters, Event Grid filters and Event Notifications rules are applied.
- **Tasks.** Cloud Tasks dispatches each task to its HTTP target at its schedule time,
  retrying with the queue's backoff settings.
- **Delivery.** Topics deliver to queues, functions and other topics inside MCLE, and push to
  `http://` endpoints, retrying failures three times.

An EventBridge archive keeps the events its bus receives that match its pattern, and a replay
sends those of a time window through the bus's rules again, marked with `replay-name`.

SNS mobile push has platform applications and device endpoints; notifications are kept for
`GET /_mcle/mailbox` (`channel` `push`) and never sent.

## Streams

Kinesis `SubscribeToShard` returns the records there are and ends the event stream, waiting up
to a second for one; a consumer subscribes again from the continuation sequence number, as it
does when AWS ends a subscription.

Kinesis Data Streams, Event Hubs, OCI Streaming and Kafka topics are logs with partitions,
offsets, retention and consumer groups in one log engine. Kinesis shard iterators,
resharding and stream consumers, and OCI cursors and groups, work as in each cloud. Event
hubs and Kafka topics share their logs (see below). See
[0031](../decisions/0031-log-engine.md).

## Kafka

`mcle start` serves the Kafka protocol on port 9092. With `--port 0`, and under `mcle run` and
`mcle tf`, it uses a free port, given as `ports.kafka` in `/_mcle/info` and as
`MCLE_KAFKA_BOOTSTRAP` in the command's environment. See
[0032](../decisions/0032-kafka-wire.md).

Clients are given the address they connected to as the broker address. Set
`MCLE_PUBLIC_HOST` to give another host name instead. When MCLE listens on all interfaces, as
the container image does, the default is `localhost`.

TLS clients (`SSL`, `SASL_SSL`) use the same port and trust the local CA. SASL `PLAIN` and
`OAUTHBEARER` accept any credentials. A `PLAIN` user name that is a sandbox access key selects
that sandbox.

Kafka admin clients can create and delete topics, add partitions, and read and change topic
settings. Only `retention.ms` changes what a topic does; the others are stored.

An IBM Event Streams instance's service credentials name this broker in `kafka_brokers_sasl`,
with `token` and the API key as the login, so a client set up for Event Streams connects
unchanged (with the local CA). All instances share the broker's topics, and the Kafka protocol
does not check IAM.

The admin REST API (`/admin/topics`: list, create, get, update, delete) and the REST producer
(`POST /v2/topics/{topic}/records`) answer at `kafka_http_url`, the `kafka_admin_url` of the
service credentials. That host reaches MCLE under `mcle run --proxy` or with your own name
resolution; MCLE's own address serves the same paths. Under `--iam enforce` they check
`messagehub.topic.read`, `.write` and `.manage` on the instance and topic named by a policy.
Deleting records before an offset, quotas, the schema registry and consumer group operations
are not implemented.

Google's Managed Service for Apache Kafka serves clusters, topics and consumer groups. A
cluster's `bootstrapAddress` is this broker's host and port, and every cluster of a sandbox
lists the same topics and groups. See
[0090](../decisions/0090-azure-google-catalogue.md).

## Event Hubs and Service Bus over AMQP

`mcle start` serves AMQP 1.0 on port 5672, for the Event Hubs and Service Bus SDKs. Like Kafka, it uses a free
port with `--port 0` and under `mcle run` and `mcle tf`. The port is `ports.amqp` in
`/_mcle/info`. `mcle run` exports `MCLE_AMQP_ENDPOINT` and ready-made
`MCLE_EVENTHUB_CONNECTION_STRING` and `MCLE_SERVICEBUS_CONNECTION_STRING`, which are the same:

```
Endpoint=sb://localhost:5672;SharedAccessKeyName=RootManageSharedAccessKey;SharedAccessKey=mcle;UseDevelopmentEmulator=true
```

`UseDevelopmentEmulator=true` makes the SDKs use plain AMQP on the given port. Clients that
need TLS can use `amqps` on the same port, trusting the local CA. Any key is accepted; a key
name that is a sandbox access key selects that sandbox.

Event hubs and Kafka topics are the same logs, so events sent over AMQP can be read with a
Kafka client and the other way round. A hub created through Azure Resource Manager takes its
`partitionCount`; other hubs are created on first use with four partitions. See
[0033](../decisions/0033-amqp-wire.md).

Service Bus queues, topics and subscriptions run on the queue engine. Peek-lock and
receive-and-delete, complete, abandon, dead-letter, lock renewal, peek, and scheduled messages
work. A queue or subscription created through Azure Resource Manager takes its `lockDuration`
and `maxDeliveryCount`; others are created on first use with a 60-second lock and ten
deliveries. A topic's messages go to its subscriptions, which are read at
`{topic}/Subscriptions/{name}`. Sessions, deferral and filter rules are not supported yet. See
[0034](../decisions/0034-service-bus-amqp.md).
