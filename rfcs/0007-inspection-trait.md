# RFC 0007: Inspection trait for messages and invocations

- Status: accepted in principle
- Author: MCLE maintainers
- Affects: `mcle-sdk` (new `inspect` module; one default method on `ServiceFacade` and on
  `WireServer`), `mcle-runtime`, `mcle-gateway`, the queue and log engines, messaging and
  functions facades, the Kafka and AMQP wire servers, `service.toml`. Principle: the core stays
  cloud-agnostic.

## Motivation

Tests need to ask what the code under test published or invoked without going through cloud
APIs, and without changing the outcome: reading a queue through `ReceiveMessage` hides the
message and counts a receive. The data lives behind facades and wire servers that the gateway
must not know about.

## Design

```rust
pub trait Inspector: Send + Sync {
    fn containers(&self, sandbox: &SandboxId) -> Vec<Container> { Vec::new() }
    fn messages(&self, sandbox: &SandboxId, id: &str, limit: usize) -> Vec<InspectedMessage> { Vec::new() }
    fn invocations(&self, sandbox: &SandboxId) -> Vec<(String, InspectedInvocation)> { Vec::new() }
    fn forget(&self, sandbox: Option<&SandboxId>) {}
}

// Added to ServiceFacade and WireServer:
fn inspector(&self) -> Option<&dyn Inspector> { None }
```

Every method has a default, so existing plugins compile unchanged. No existing trait method,
`Scope`, `ResourceId`, LRO type, `OpMeta` or `ServiceManifest` changes. The new structs are
`#[non_exhaustive]`, so fields can be added later.

### Rules for implementations

- **Non-destructive.** No consuming, and no change to visibility timeouts, receive counts,
  cursors, group offsets or acknowledgements. Queue reads do not run dead-letter moves, so a
  message due to move shows in its source queue until the next receive.
- **Sandbox-scoped** and bounded.
- Message bodies and function payloads, results and logs are returned as stored: they are test
  data and can contain whatever the code sent. Where MCLE stores an envelope of its own (a
  Service Bus AMQP message, a Pub/Sub REST message), the producer's payload is taken out of it.
- **Never secrets.** No implementation may report the secrets or KMS engines' contents.
  Receipt handles, lock tokens, sender identities and function environment variables are left
  out. Captured invocations have credentials redacted (see Invocations).
- `forget` drops captured history after a reset. It never touches resources.

### Response shapes

Both endpoints take `cloud`, `service`, `name`, `limit` (default 100) and the sandbox header,
and reject other parameters. They return arrays, oldest first, of at most 1000 rows; a cut
`messages` response carries `x-mcle-truncated: true`.

- `GET /_mcle/messages`: `cloud`, `service`, `kind` (`queue` or `stream`), `name`, `id`,
  `body`, `body_encoding` (`utf-8` or `base64`), `attributes`, `time`; `key`; for queues
  `state` (`visible`, `in_flight`, `delayed`) and `receives`; for streams `partition` and
  `offset`. `limit` is per queue or stream. `cloud` is null for Kafka topics.
- `GET /_mcle/invocations`: `cloud`, `service`, `name`, `function`, `request_id`, `time`,
  `payload`, `result` (each with `_encoding`), `error`, `logs`, `duration_ms`, `truncated`.

### Per-engine mapping

| Engine key | Reported as | By |
|---|---|---|
| queue `sqs/` | `aws/sqs` | SQS facade |
| queue `azure-queue/` | `azure/queue` | Queue Storage facade (includes Event Grid deliveries) |
| queue `oci-queue/` | `oci/queue` | OCI Queue facade |
| queue `pubsub/` | `gcp/pubsub` (per subscription) | Pub/Sub facade |
| queue `servicebus/` | `azure/servicebus` | AMQP server |
| log `kinesis/` | `aws/kinesis` | Kinesis facade |
| log `ocistream/` | `oci/streaming` | Streaming facade |
| log `kafka/` | `kafka` (no cloud) | Kafka and AMQP servers, listed once |

The queue and log engines gain an `inspect(sandbox, key, limit)` read. The pubsub engine keeps
no messages (topics fan out to queues or push), so SNS, Event Grid and other topics show only
what reached a queue. Its push delivery records carry no body and are not exposed.

### Invocations

The runtime keeps the last 200 finished calls, 64 KiB of each payload, result and log.
`Functions::invoke_in(origin, invocation)` records a call under a sandbox, cloud and service;
`invoke_target_in` does the same for calls made through a registered target.

The captured copy, never what the function receives, is redacted by default, before the
64 KiB clip. In HTTP events and responses the values of credential headers (`Authorization`,
`Proxy-Authorization`, `Cookie`, `Set-Cookie`, API, function and subscription keys, tokens,
signatures and assertions; names match in any case), of `cookies` lists, and of signature, key
and token query parameters (in parameter maps, query strings and URLs) become `redacted`.
Values of 8 bytes or more that were removed are also removed from the result, error and logs.
Bodies are otherwise untouched: a credential the caller puts in a body, or one a function
obtains or transforms itself and prints, is captured. `invoke` and
`invoke_target` are unchanged and record nothing, so external facades opt in. `Invocation` is
unchanged. Like `Functions` itself the history is process-wide: two gateways in one process
share it.

### `known_gaps` in `service.toml`

`[service] known_gaps = ["..."]` is an optional list, empty by default, of behaviour that
differs from the cloud and that fidelity levels do not show. `cargo xtask` parses it and
rejects empty entries. It is not part of `ServiceManifest`; generating `docs/known-gaps.md`
from it is separate work (W1.6).

## Alternatives

- **A trait on the engines.** Engine keys are neutral; only their owner knows the cloud,
  service and resource name behind them.
- **The gateway reading state partitions.** Ties it to every facade's storage format.
- **Recording at publish time.** A second copy that drifts from what is really queued.
- **A sandbox field on `Invocation`.** Breaks external struct literals.
- **History in the state store.** Would put payloads into snapshots and Terraform state checks.

## Migration

None: additive. Not covered, and reported by neither endpoint until a later change: Cloud
Tasks queues, scheduled Service Bus messages not yet due (they show as `delayed`), and calls
made through `invoke` by out-of-tree facades.
