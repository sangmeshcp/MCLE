# 0061 — WebSocket upgrades and API Gateway WebSocket APIs

Date: 2026-12-24 · Status: accepted

RFC 0015 gives the design. These are the choices it left open, and where the implementation
differs from it.

## Dependency

`tokio-tungstenite` 0.30 (MIT) frames the messages, with only its `handshake` feature (for
`Sec-WebSocket-Accept`), so it brings no TLS or client code: hyper performs the upgrade and the
library wraps the upgraded stream in the server role. It is approved for `mcle-gateway` only.
It adds `tungstenite` and `sha1` 0.11 to the build. `futures-util`, which it depends on, is
declared for its `Sink` and `Stream` methods.

Frames and messages over the limits are refused from their headers, before they are buffered.
The read buffer is 8 KB a connection instead of the library's 128 KB.

## Additions to RFC 0015

- `Upgrade` carries `UpgradeLimits` (frame, message, idle, lifetime), so that each service sets
  its cloud's quotas and the gateway stays cloud-agnostic.
- `Duplex::close_code` reports how a connection closed, which `$disconnect` is told.
- Idle time and lifetime are measured on the emulator's clock, so that a fixed clock can be
  advanced to expire connections. Any frame, pings included, counts as activity.
- `ServiceFacade::upgrade` refuses with a `CloudError`; its HTTP status is the client's.

## API Gateway

- A `$connect` refusal answers with the integration's own status, a failed function with 502.
- The `executeapi` facade holds the sessions; the connection registry in `mcle_cloud_aws` is
  shared with the `apigatewaymanagementapi` facade, per emulator and sandbox.
- A management request is recognised by its path (`.../<stage>/@connections/<id>` on an invoke
  host) and its `execute-api` signature. The AWS adapter names the API and stage in the query,
  replacing anything the client sent, so that IAM judges the same ARN the facade acts on.
- `AWS_IAM` on `$connect` is judged by the AWS evaluator. An unsigned request is denied, which
  blocks under `--iam enforce` only, like every other decision.
- The Lambda permission is needed for every route's function. The upgrade covers `$connect`;
  for a message or `$disconnect` the session asks through the `Invoker`, as an `ExecPostPath`
  call on `POST <api host> /<stage>/<routeKey>`, so IAM judges, records and explains it as it
  does a request. Integration credentials are rejected at creation, so there is no role to check.
- A reset removes state before it closes connections, so no `$disconnect` runs for them.
- One emulator holds at most 1024 connections; AWS has no such per-API figure.
