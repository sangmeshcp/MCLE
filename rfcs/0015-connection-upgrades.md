# RFC 0015: Connection upgrades for data-plane facades

- Status: accepted 2026-12-24 (implemented; additions recorded in decision 0061)
- Author: MCLE
- Affects: `mcle-sdk` (`ServiceFacade`, new types), `mcle-gateway` (server and pipeline), AWS API Gateway WebSocket APIs

## Motivation

API Gateway WebSocket APIs need the gateway to answer `101 Switching Protocols` and then keep
the connection open: each frame invokes a route integration, and the `@connections` management
API (`apigatewaymanagementapi`) sends, inspects and closes connections from a separate request.

The gateway cannot do this today:

- the server already serves connections with upgrades, but `Gateway::handle` reads the whole
  request body and returns a `Response<Full<Bytes>>`, dropping hyper's upgrade handle;
- a facade returns an `OpOutput`, whose `Body` is complete data, so it has no way to ask for,
  or take over, the connection.

## Design

Cloud- and service-agnostic additions:

1. `mcle-sdk`: a `Duplex` trait for a message stream (`recv() -> Option<Message>`,
   `send(Message)`, `close(code)`), with `Message` being text or binary. The SDK has no hyper
   or WebSocket library types.
2. `mcle-sdk`: a provided method on `ServiceFacade`,
   `async fn upgrade(&self, ctx, op, input) -> Result<Upgrade, CloudError>`, defaulting to
   `NotImplemented`. `Upgrade` holds the accepted subprotocol, response headers and a boxed
   session future that receives the `Duplex`.
3. `mcle-gateway`: a request with `Connection: upgrade` and `Upgrade: websocket` runs the same
   detection, routing and authorization as any other, then calls `upgrade`. On success the
   gateway performs the handshake and framing and drives the session in a task that is tracked
   for graceful shutdown and bounded by idle time, lifetime, frame size and connection count.

Connection state stays in the facade: WebSocket APIs keep a registry of connection id to
sender, per sandbox, which the `@connections` operations use. Connections do not survive a
restart and are not part of snapshots.

Once this exists, the service work is: `WEBSOCKET` protocol APIs, route selection
expressions, `$connect`, `$disconnect` and `$default` routes, Lambda proxy events with a
connection id, `REQUEST` authorizers on `$connect`, and an `apigatewaymanagementapi` facade
(its spec is already vendored).

The WebSocket framing crate is `tokio-tungstenite`, approved for `mcle-gateway` only (DESIGN §20).

## Alternatives

- A separate listener for WebSocket APIs inside the facade: breaks the single endpoint that
  SDKs and `<api-id>.execute-api` hosts rely on, and adds a port.
- Passing hyper's upgrade handle through `OpInput`: ties the SDK to the server library.

## Migration

None. The trait method has a default, so existing facades are unchanged.
