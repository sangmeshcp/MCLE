# RFC 0003: Request protocol and API version on `RequestContext`; path-pattern detection

- Status: proposed
- Author: Sangamesh patil
- Affects: `mcle-sdk` (`RequestContext`, `CloudAdapter`, `DetectionRule`), `mcle-gateway` pipeline,
  `xtask` codegen (multiple matchers per op), AWS and Azure adapters

## Motivation

Clients of one service do not all speak the same contract (docs/decisions/0015, 0016):

- **Protocol.** CloudWatch is served over rpcv2 CBOR (Go SDK, Terraform); botocore 1.44 sends
  `awsJson1_0`; older boto3 and the AWS CLI v1 send `awsQuery`. SQS has the same split
  (`awsJson1_0` vs `awsQuery`). A service answers exactly one today, because the manifest's
  protocol picks both the route matchers and the response encoding.
- **API version.** Azure clients pin `api-version` per request; GCP has `v1` and `v1beta`;
  IBM takes `version=` dates. Responses should match the version the client asked for, and a
  service should accept every version it ships specs for.
- **Detection.** `azure-identity` < 1.26 fetches `/{tenant}/v2.0/.well-known/openid-configuration`
  with no Azure header. `DetectionRule::PathPrefix` cannot match a tenant GUID, so the request
  reaches the AWS fallback.

## Design

1. `RequestContext` gains

   ```rust
   /// Wire protocol of this request (`awsJson1_0`, `rpcv2Cbor`, …); the manifest's when unknown.
   pub protocol: String,
   /// API version the client asked for (`api-version`, path version, date), if any.
   pub api_version: Option<String>,
   ```

   and `CloudAdapter` gains a defaulted `fn request_protocol(&self, head, manifest_protocol) -> String`.
   The gateway fills both before dispatch and passes `ctx.protocol` to `render_output` /
   `render_error` instead of the manifest's.
2. Codegen emits one route per (op, protocol) for every protocol the Smithy service declares,
   tagged with its protocol. `AwsShaper` reads `ctx.protocol` rather than its own, so one
   generic facade answers JSON, query and CBOR clients.
3. Versioned specs: `service.toml` may list `[[service.api.versions]]` (spec + version id).
   Codegen merges operations newest-first (as `extra_specs` does) and records, per version, the
   members of each output shape; the shaper projects responses onto the requested version's
   members. The stored record stays the superset.
4. `DetectionRule::PathPattern(&'static str)`: segments with `*` wildcards, for example
   `/*/v2.0/.well-known/openid-configuration`. Checked with the path prefixes, before headers.

## Alternatives

- **One crate per protocol or version**: duplicates semantics across facades (DESIGN §2).
- **Sniff the protocol inside each facade**: every facade re-implements negotiation, and errors
  still render in the manifest's protocol.
- **Leave detection as is and raise the client floor**: what 0016 does in the meantime.

## Migration

`RequestContext` literals (gateway, two tests) add the fields. Adapters inherit the default
`request_protocol`. Facades are unchanged unless they opt into version projection. SDK minor
version bump.
