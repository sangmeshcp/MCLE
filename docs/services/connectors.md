# Event connectors

Not in 0.2.0: this is in [Unreleased](../../CHANGELOG.md#unreleased).

Services that move events between other services. Each delivery is an ordinary call made as the
role the resource names, so IAM modes, faults, `--strict` and the coverage report apply to it,
and the request log shows which schedule caused it.

## EventBridge Scheduler

Schedules and schedule groups, with `at`, `rate` and `cron` expressions. Schedules run on the
MCLE clock, so a test can move them forward with `POST /_mcle/clock/advance` instead of
waiting.

```sh
aws scheduler create-schedule --name tick --schedule-expression "rate(5 minutes)" \
  --flexible-time-window Mode=OFF \
  --target '{"Arn":"arn:aws:sqs:us-east-1:000000000000:q","RoleArn":"arn:aws:iam::000000000000:role/r"}'
```

- **Targets:** Lambda (asynchronous invoke), SQS, SNS, Step Functions, Kinesis, an EventBridge
  event bus, and universal targets (`arn:aws:scheduler:::aws-sdk:<service>:<operation>`) for
  the writing operations MCLE serves for that service.
- **Retries and dead letters:** `RetryPolicy` and an SQS `DeadLetterConfig` are honoured. Retry
  delays double from 2 seconds to 5 minutes, on the MCLE clock.
- **Context attributes:** `<aws.scheduler.schedule-arn>`, `scheduled-time`, `execution-id` and
  `attempt-number` are filled into `Input`.
- **Completion:** `ActionAfterCompletion: DELETE` removes a schedule with no occurrences left.
- **Clock jumps:** after the clock moves forward, up to 100 missed occurrences of a schedule
  are delivered and the rest are skipped.
- **IAM:** creating or updating a schedule needs `iam:PassRole` on the execution role, and a
  role that exists must trust `scheduler.amazonaws.com`.

Not supported, and rejected: time zones other than `UTC` (MCLE has no time zone database), ECS
and SageMaker pipeline targets, and customer KMS keys. A flexible time window is stored, and the
target is invoked at the start of it.

## EventBridge Pipes

A running pipe polls its source and delivers each batch, calling the source, the enrichment and
the target as the pipe's role.

- **Sources:** SQS, Kinesis and DynamoDB Streams, with `FilterCriteria`, batch size and batching
  window.
- **Enrichment:** a Lambda function or an express Step Functions state machine.
- **Targets:** Lambda, Step Functions, SQS, SNS, Kinesis, an EventBridge event bus and a
  CloudWatch log stream. Functions and state machines take the whole batch as an array; other
  targets take one call per record.
- **Input templates:** `<$.path>` and the `<aws.pipes.*>` variables, for the enrichment and the
  target.
- **Failures:** an SQS message that was not delivered is left to return after the queue's
  visibility timeout, and a function may report `batchItemFailures`. A stream pipe retries from
  the first failed record with a growing delay on the MCLE clock, until `MaximumRetryAttempts`
  or `MaximumRecordAgeInSeconds`, then writes the batch description to `DeadLetterConfig` and
  moves on. `DescribePipe` gives the last failure in `StateReason`.

Start and stop take effect at once. A new pipe's `LATEST` position on a Kinesis stream is its
creation time. Broker and Kafka sources, other enrichments and targets, log configuration,
customer KMS keys, partial-batch bisection and parallelization are rejected.

## EventBridge API destinations and connections

A connection holds how to authorize (`BASIC`, `API_KEY` or `OAUTH_CLIENT_CREDENTIALS`, with
extra header, query and body parameters); an API destination is a URL and method that uses it.
EventBridge rules and pipes can target a destination, and a pipe can enrich from one. The role
of the rule target or pipe needs `events:InvokeApiDestination`.

MCLE does not send requests off your machine: the endpoint and the token endpoint must be a
loopback address, a `localhost` name or one of MCLE's own endpoints, the same rule as API
Gateway HTTP integrations. Other addresses are rejected when the destination or connection is
created. Secrets are stored in MCLE's state and never returned; no Secrets Manager secret is
made, so there is no `SecretArn`.

## Data Firehose

A delivery stream takes records from `PutRecord`/`PutRecordBatch` or from a Kinesis stream and
writes them to S3 as the destination's role, once `SizeInMBs` or `IntervalInSeconds` is met on
the MCLE clock. Object names are the prefix, `yyyy/MM/dd/HH/` when the prefix has no
`!{timestamp:...}` expression, and the stream name, version, time and a UUID, all in UTC.
Prefixes accept `!{timestamp:...}` (`yyyy MM dd DDD HH mm ss` and quoted text),
`!{firehose:random-string}` and, in the error prefix, `!{firehose:error-output-type}`.

A Lambda processor transforms records; those it rejects, and whole batches when the function
keeps failing, are written as JSON lines under the error prefix. `AppendDelimiterToRecord` adds
newlines. If S3 refuses a write the records stay buffered and are retried with backoff.

Destinations other than S3, format conversion, dynamic partitioning, S3 backup, customer KMS
keys, CloudWatch logging and compression other than GZIP are rejected. GZIP objects are valid
but written uncompressed (stored blocks).

## Google Eventarc

Triggers deliver Pub/Sub publishes and Cloud Storage object changes (finalized, deleted,
archived, metadata updated) as binary-mode CloudEvents to a Cloud Function, named directly or
as its Cloud Run service. Each delivery is made as the trigger's `serviceAccount`, which needs
`run.routes.invoke`; creating or updating a trigger needs `iam.serviceAccounts.actAs` on that
account, and the account must exist. A Pub/Sub trigger without a topic of its own gets one,
removed with the trigger. A failed delivery is tried five times.

Firestore, audit log and channel triggers, path-pattern filters, protobuf event data and other
destinations (containers, GKE, workflows, HTTP endpoints) are rejected.

## Amazon MSK

The `kafka` service records provisioned clusters and tags. `GetBootstrapBrokers` returns the
address of MCLE's own Kafka listener (the plaintext string, and the TLS string when the
listener takes TLS), so every cluster shares its topics. Clients in a sandbox other than the
default sign in with SASL, using the sandbox's access key as the user name. Serverless clusters,
client authentication, public access, configurations, monitoring, broker logs and cluster
updates are not modelled, and `--no-kafka` leaves no brokers to return.

## Resource Groups Tagging API

`GetResources`, `GetTagKeys` and `GetTagValues` read the tags of S3 buckets, SQS queues, SNS
topics, Lambda functions, DynamoDB tables, Kinesis streams, secrets, KMS keys, state machines,
EventBridge rules, log groups, pipes, delivery streams, MSK clusters and schedule groups, and
need only the `tag:` permission. Resources of other services are not listed, and filtering on
one of them is an error. `TagResources` and `UntagResources` also need the service's tagging
permission and report failures per resource. An ARN has to be the resource's own: one of another
account or region, or of another shape, is refused.

## OCI Connector Hub

A service connector moves messages from a Streaming stream to another stream, a Notifications
topic, an Object Storage bucket (gzipped, one JSON record per line, under
`{prefix}/{connectorId}/`) or a function (a JSON list of records). It reads from `LATEST` or
`TRIM_HORIZON`, and a deactivated connector carries on where it stopped when activated again.

- Only Streaming sources are moved. Other sources, function tasks, and Logging Analytics and
  Monitoring targets are refused.
- Batches are moved as soon as they are read. Batch size and time settings are recorded and do
  not hold data back.
- A target that fails does not stop the connector.
- The connector's own policies (`request.principal.type='serviceconnector'`) are not checked
  when data moves.
