# RFC 0008: GCP gRPC transport

- Status: accepted
- Implemented: Pub/Sub, Firestore, Secret Manager, Logging, Monitoring, Trace, KMS, Tasks,
  Datastore. Not implemented: Storage v2.
- Author: Sangamesh patil
- Affects: `mcle-sdk` (`CloudAdapter`, `ServiceFacade`), `mcle-gateway` (`server.rs`,
  `pipeline.rs`), new `crates/mcle-grpc`, `clouds/gcp`, `services/gcp/*`, `xtask`, `specs/`.
  Principles 1, 3, 4 and 8 (DESIGN §2). Plan item W2.1.

## Motivation

Most Google client libraries default to gRPC, and several (Pub/Sub, Firestore) offer little else.
`mcle env` exports `PUBSUB_EMULATOR_HOST`, but the default client fails because the gateway only
speaks JSON over HTTP. DESIGN §7.1 plans gRPC on the same listener. W0.3 makes the failure
clear; this RFC replaces it with support.

Order: Pub/Sub (including `StreamingPull`) and Firestore (including `Listen`), then Secret
Manager, Logging, Monitoring, Trace, KMS, Tasks and Datastore. Storage v2 is last (see below).

## Design

### Principle: transcode into the REST request

The `googleapis` protos annotate most methods with `google.api.http`: verb, path template and
body field. MCLE applies that rule to turn a unary gRPC call into the REST request the facade
already serves. The route tables, `OpMeta`, facade and engines are then the same code for both
transports. No facade gains a second implementation of an operation.

```
h2 request, content-type application/grpc*
  → mcle-grpc: find method in the adapter's descriptor set, decode protobuf → proto3 JSON
  → apply google.api.http → RequestHead + JSON body
  → the existing pipeline: identity → route → IAM → faults → dispatch → coverage
  → mcle-grpc: OpOutput JSON → protobuf, or the adapter's error → grpc-status
```

A server-streaming method that has an HTTP rule (Firestore `RunQuery`, `BatchGetDocuments`,
`RunAggregationQuery`) takes the same path: its REST form answers a JSON array, and each
element goes out as one message.

The pipeline is split in three so that other callers (RFC 0012's `Invoker`) can reuse it:
`execute` detects the cloud from a request head, `execute_for` takes a known adapter, and
`invoke` runs IAM, faults, dispatch and recording for an already routed call. None of them
renders.

The request's host is the proto's `google.api.default_host` when that routes to an installed
service, and the client's authority otherwise, so routing never guesses and needs no header.

### Core stays cloud-agnostic

`crates/mcle-grpc` knows gRPC framing, proto3 JSON and `google.api.http`, and no service. The
adapter supplies the data:

```rust
// mcle-sdk
pub struct GrpcDescriptors {
    /// Serialized `FileDescriptorSet`, including `google.api.http` options.
    pub file_set: &'static [u8],
    /// HTTP rules that replace the protos', where REST serves an operation differently
    /// (`IAMPolicy.GetIamPolicy` is a `GET` in the Discovery documents).
    pub http_overrides: &'static [HttpOverride],
}
pub trait CloudAdapter {
    fn grpc(&self) -> Option<&'static GrpcDescriptors> { None }
}
```

A request with a gRPC content type skips cloud detection: its `/package.Service/Method` path is
looked up in each enabled adapter's set. An unknown method answers `UNIMPLEMENTED` and records
L0 under the gRPC method name (the W0.3 behaviour). `annotations.proto` is a widely used public
convention, so reading it in a core crate does not tie the core to one cloud.

The adapter renders errors as it does for REST, and `mcle-grpc` reads the canonical status
name, message and `details` from that JSON, so the two transports cannot disagree. The result
goes out as `grpc-status`, `grpc-message` and `google.rpc.Status` in `grpc-status-details-bin`.

`mcle-grpc` implements the protocol on hyper directly, without `tonic`: length-prefixed frames,
trailers, `grpc-timeout` and gzip-compressed requests through `mcle-wire-gzip`. Responses are
not compressed, which the protocol allows.

### Streaming

Streaming methods have no REST equivalent that can be transcoded, so facades implement them:

```rust
// mcle-sdk
pub struct StreamOp {
    pub method: &'static str, // "google.pubsub.v1.Subscriber/StreamingPull"
    pub op: OpId,             // declares iam_action, resource, level, lro, emits
}
#[async_trait] pub trait MessageSource: Send {
    async fn recv(&mut self) -> Option<Result<Value, CloudError>>;
}
#[async_trait] pub trait MessageSink: Send {
    async fn send(&mut self, message: Value) -> Result<(), CloudError>;
}
#[async_trait] pub trait ServiceFacade {
    fn stream_ops(&self) -> &'static [StreamOp] { &[] }
    async fn dispatch_stream(&self, ctx: &RequestContext, op: OpId,
        input: &mut dyn MessageSource, output: &mut dyn MessageSink)
        -> Result<(), CloudError> { /* not_implemented */ }
}
```

For gRPC only, `server.rs` passes the `Incoming` body through and returns a streaming body with
trailers. A stream's outbound channel is bounded, so a slow client slows the facade. REST is
unchanged.

Semantics are shared by moving logic below both entry points:

- **Pub/Sub.** `services/gcp/pubsub/src/messages.rs` gains `lease(ctx, sub, max)`,
  `ack(ctx, sub, ids)` and `modify_deadline(ctx, sub, ids, secs)`, extracted from `data_op`
  and `pull`. REST `pull` and `StreamingPull` both call them; both keep using `QueueEngine`.
  Waiting polls the queue, as `pull` does now. Flow-control limits from the first request are
  honoured; exactly-once delivery options are rejected.
- **Firestore.** `Listen` runs each query target with the existing `run`, every 100 ms, and
  sends the difference from what the client already holds. That also covers resets and imports,
  which a change stream would not. No history is kept: a resume token is answered with `RESET`
  and the full result. `Write` calls the same `apply` as `commit`. `PartitionQuery` and
  `ExecutePipeline` are not served.
- `StreamingPull`, `Listen` and `Write` are not in the Discovery REST surface or cannot be
  transcoded. `StreamingPull` is declared with `extra_ops` (method `GRPC`); `listen` and `write`
  exist in Discovery and only needed an `[ops]` entry. Codegen needed no change.

### Not covered by transcoding

Storage v2 has no HTTP annotations and a different resource model from the JSON API. It needs a
hand-written mapping onto the `object` engine and gets its own follow-up after the others.

### IAM, coverage, faults, sandboxes

- **IAM.** Unary calls pass through the same `authorize`. A stream is authorized once, when its
  first message names the resource; a later message naming another resource ends the stream. A
  change of policy does not end an open stream.
- **Coverage.** Unary calls record as today, with the REST op name, so `--strict` behaves the
  same. A stream records one entry when it closes.
- **Faults.** Unary as today. For streams the rule is checked at open and before each outbound
  message; an injected error ends the stream with its status, latency delays the message.
- **Sandboxes.** `x-mcle-sandbox` works as gRPC metadata. Emulator-mode clients cannot always
  add metadata; see open question 2.

### Security

No new listener or port; loopback defaults are unchanged. TLS already advertises `h2`
(`tls.rs`); emulator-mode clients use cleartext h2c. Limits: 20 MiB per inbound message (above
Pub/Sub's 10 MB publish request), 128 concurrent HTTP/2 streams per connection (REST over h2
included), 100 targets per `Listen` stream; open streams end on shutdown. Descriptors are
compiled in; no reflection service and no egress.

## Specs, dependencies, licences

- Protos from `googleapis/googleapis`, **Apache-2.0** (LICENSE file checked). Vendor only the
  served services and their imports under `specs/gcp/proto/`, with a `specs.lock` entry and
  `specs/LICENSES/googleapis.Apache-2.0.txt`. `spec-sync` must track them.
- `xtask codegen` compiles them into `clouds/gcp/gen/descriptors.binpb`, checked by `--check`.
- `prost` (Apache-2.0) is in DESIGN §20. Approved and added there: `prost-reflect` (runtime;
  dynamic messages and proto3 JSON) and `protox` (xtask only; compiles protos without
  `protoc`), both MIT OR Apache-2.0. `tonic` is not used.

## Cost against DESIGN §1.4

Measured with release builds on a 4-core Linux machine, before and after these changes:

| | Before | After |
|---|---|---|
| `mcle run -- true`, median of 40 | 26.8 ms | 27.2 ms |
| Binary | 43.5 MB | 45.2 MB |
| Idle RSS, all clouds | 29 MB | 29 MB |
| RSS after the first gRPC call | | 37 MB |
| First gRPC call | | about 10 ms |

The RSS cost of first use (8 MB) is above the 5 MB first estimated, and within the 80 MB target.
These were measured with Secret Manager, Pub/Sub and Firestore. The later services add 164 kB
of descriptors (102 kB to 266 kB); they were not measured again.

The descriptor pool is built on the first gRPC request, so start-up does not pay for it.
`mcle-grpc` is not feature-gated: the gateway always depends on it, and the descriptors are part
of `clouds/gcp`.

## Testing

All without Docker or egress, on port 0:

- `mcle-grpc` unit tests: framing, path-template expansion, status mapping, round trips.
- A generated test over every served method: its HTTP rule matches a route, or it is on an
  explicit unsupported list. This catches protos and Discovery drifting apart.
- A conformance test that fails if a JSON response field is dropped on protobuf encoding.
- SDK tests with default clients, both requirement sets: publish/subscribe callbacks, snapshot
  listeners, Secret Manager access. Each L2 op gets `verifies(L2)` for gRPC.
- IAM allow/deny, fault and sandbox tests run once per transport.

## Alternatives

- **tonic-generated service traits** calling facades: typed, but a second mapping per method
  that can drift from REST, plus much generated code and compile time.
- **The official Google emulators as sidecars:** Java and Docker; breaks principle 8, shares no
  state, IAM or coverage.
- **A second port for gRPC:** breaks the one-port contract.
- **`tonic` for the transport:** its compression needs `flate2`, which is not approved, and its
  typed services are not used by transcoding. MCLE needs a small part of the protocol, so it is
  written against hyper.

## Migration

Additive; REST behaviour is unchanged. `mcle env` also sets `FIRESTORE_EMULATOR_HOST`. The W0.3 note in
`docs/getting-started.md` changes per service.

## PR breakdown

1. Protos, lock entry, codegen of descriptors, size measurement. *Accept:* `codegen --check`.
2. `mcle-grpc`, `execute` split, unary Secret Manager. *Accept:* the default client passes its
   SDK test; IAM deny returns `PermissionDenied`; unknown method exits `--strict` with `10`.
3. Pub/Sub unary. *Accept:* default publisher and `pull` pass with `PUBSUB_EMULATOR_HOST`.
4. Streaming traits and `StreamingPull`. *Accept:* `subscribe()` callback receives and acks;
   no redelivery; faults end the stream.
5. Firestore unary, then `Write` and `Listen`. *Accept:* `on_snapshot` sees add, change, delete.
6. Logging, Monitoring, Trace, KMS, Tasks, Datastore. *Accept:* one default-client test per op
   raised to L2.
7. Storage v2 (may become its own RFC).

## Decisions

1. `prost-reflect` and `protox` are approved.
2. Emulator clients send no credential, so `--iam enforce` denies them once a policy applies,
   on both transports.
3. No gRPC-Web and no server reflection until requested.
4. Coverage does not distinguish transports; a level claimed for both is tested on both.
