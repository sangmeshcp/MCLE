# RFC 0008: GCP gRPC transport

- Status: draft
- Author: Sangamesh patil
- Affects: `mcle-sdk` (`CloudAdapter`, `ServiceFacade`), `mcle-gateway` (`server.rs`,
  `pipeline.rs`), new `crates/mcle-grpc`, `clouds/gcp`, `services/gcp/*`, `xtask`, `specs/`.
  Principles 1, 3, 4 and 8 (DESIGN §2). Plan item W2.1.

## Motivation

Most Google client libraries default to gRPC, and several (Pub/Sub, Firestore) offer little else.
`mcle env` exports `PUBSUB_EMULATOR_HOST`, but the default client fails because the gateway only
speaks JSON over HTTP. DESIGN §7.1 already plans `tonic` on the same listener. W0.3 makes the
failure clear; this RFC replaces it with support.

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
  → apply google.api.http → RequestHead + JSON body (host = the service's default_host)
  → the existing pipeline: identity → route → IAM → faults → dispatch → coverage
  → mcle-grpc: OpOutput JSON → protobuf, or CloudError → grpc-status
```

`pipeline::handle` is split so both transports call one function and render separately:

```rust
pub(crate) struct Executed {
    pub ctx: RequestContext,
    pub result: Result<OpOutput, CloudError>, // not yet rendered by the adapter
}
pub(crate) async fn execute(gw: &Arc<Gateway>, head: RequestHead, raw: Bytes,
                            secure: bool, peer: IpAddr) -> Executed;
```

The transcoder sets the service hint from the proto `google.api.default_host`
(`pubsub.googleapis.com`) with the pinned-service header of RFC 0005, so routing never guesses.

### Core stays cloud-agnostic

`crates/mcle-grpc` knows gRPC framing, proto3 JSON and `google.api.http`, and no service. The
adapter supplies the data:

```rust
// mcle-sdk
pub struct GrpcDescriptors {
    /// Serialized `FileDescriptorSet`, including `google.api.http` options.
    pub file_set: &'static [u8],
}
pub trait CloudAdapter {
    fn grpc(&self) -> Option<&'static GrpcDescriptors> { None }
}
```

A request with a gRPC content type skips cloud detection: its `/package.Service/Method` path is
looked up in each enabled adapter's set. An unknown method answers `UNIMPLEMENTED` and records
L0 under the gRPC method name (the W0.3 behaviour). `annotations.proto` is a widely used public
convention, so reading it in a core crate does not tie the core to one cloud.

Status codes come from `ErrorKind` in `mcle-grpc`. An explicit `CloudError.code` that names a
canonical status (`ABORTED`, `FAILED_PRECONDITION`) wins, matching `clouds/gcp::canonical`.
IAM details go in `grpc-status-details-bin` as `google.rpc.Status` with `ErrorInfo`.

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

`server.rs` today collects the whole body and returns `Full<Bytes>`. For gRPC only, it passes
the `Incoming` body through and returns a boxed streaming body with trailers. REST is unchanged.

Semantics are shared by moving logic below both entry points:

- **Pub/Sub.** `services/gcp/pubsub/src/messages.rs` gains `lease(ctx, sub, max)`,
  `ack(ctx, sub, ids)` and `modify_deadline(ctx, sub, ids, secs)`, extracted from `data_op`
  and `pull`. REST `pull` and `StreamingPull` both call them; both keep using `QueueEngine`.
  Waiting polls the queue, as `pull` does now. Flow-control limits from the first request are
  honoured; exactly-once delivery options are rejected.
- **Firestore.** `Listen` evaluates query targets with the existing `run`, and reads changes
  from the kvdoc change stream (`KvdocEngine::set_stream` / `changes`), whose sequence number
  is the resume token. `Write` calls the same `apply` as `commit`.
- `StreamingPull` is absent from the Discovery document, so it is declared in `service.toml`.
  Codegen must accept a proto-only op [VERIFY xtask/src/gen.rs].

### Not covered by transcoding

Storage v2 has no HTTP annotations and a different resource model from the JSON API. It needs a
hand-written mapping onto the `object` engine and gets its own follow-up after the others.

### IAM, coverage, faults, sandboxes

- **IAM.** Unary calls pass through the same `authorize`. A stream is authorized once, when its
  first message names the resource; a later message naming another resource ends the stream.
- **Coverage.** Unary calls record as today, with the REST op name, so `--strict` behaves the
  same. A stream records one entry when it closes.
- **Faults.** Unary as today. For streams the rule is checked at open and before each outbound
  message; an injected error ends the stream with its status, latency delays the message.
- **Sandboxes.** `x-mcle-sandbox` works as gRPC metadata. Emulator-mode clients cannot always
  add metadata; see open question 2.

### Security

No new listener or port; loopback defaults are unchanged. TLS already advertises `h2`
(`tls.rs`); emulator-mode clients use cleartext h2c. Set explicit limits: 20 MB inbound message
[VERIFY Pub/Sub publish limit], 128 concurrent streams per connection, and end idle streams on
shutdown within the 2 s budget (DESIGN §15.1). Descriptors are compiled in; no reflection
service and no egress.

## Specs, dependencies, licences

- Protos from `googleapis/googleapis`, **Apache-2.0** (LICENSE file checked). Vendor only the
  served services and their imports under `specs/gcp/proto/`, with a `specs.lock` entry and
  `specs/LICENSES/googleapis.Apache-2.0.txt`. `spec-sync` must track them.
- `xtask codegen` compiles them into `clouds/gcp/gen/descriptors.binpb`, checked by `--check`.
- `tonic` (MIT) and `prost` (Apache-2.0) are in DESIGN §20.
- **Need approval:** `prost-reflect` (runtime; dynamic messages and proto3 JSON) and `protox`
  (xtask only; compiles protos without `protoc`). Both are MIT OR Apache-2.0 per crates.io.

## Cost against DESIGN §1.4

Estimates, all [VERIFY] by measurement in PR 1:

- Start-up: none expected; the descriptor pool is built on the first gRPC request.
- Binary: +1 to 3 MB. Idle RSS: under +2 MB; under +5 MB after first use.
- Compile time: moderate; `mcle-grpc` sits behind the `cloud-gcp` feature.

The existing `startup-budget` CI job gates start-up. PR 1 records size and RSS before and after.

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
- **Hand-written framing without tonic:** small, but departs from DESIGN §7.1 for little gain.

## Migration

Additive; REST behaviour is unchanged. `mcle env` adds `FIRESTORE_EMULATOR_HOST` when Firestore
lands. The W0.3 note in `docs/getting-started.md` is removed per service.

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

## Open questions

1. New dependencies? **Recommend** approving `prost-reflect` and `protox`.
2. Emulator clients send no credential (or `Bearer owner`), so `--iam enforce` denies them.
   **Recommend** keeping one rule for both transports (deny) and documenting how to attach a
   token. Sandbox users who cannot set metadata use REST until there is a concrete need.
3. gRPC-Web and server reflection? **Recommend** neither until requested.
4. Must coverage distinguish transports? **Recommend** not at first; an entry field would
   change `mcle-core`. But a level claimed for both must be tested on both.
