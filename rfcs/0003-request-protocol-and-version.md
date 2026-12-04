# RFC 0003: Request protocol and API version on `RequestContext`; path-pattern detection

- Status: accepted (implemented; see Implementation)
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

## Implementation

Accepted 2026-12-04. Differences from the design above:

- `CloudAdapter` also gains a defaulted `api_version(&self, head)`: Azure reads `api-version`,
  IBM `version`, OCI the date path segment, GCP the `v1`/`v1beta` path segment.
- AWS protocol detection (`request_protocol`) only switches between RPC protocols
  (`awsJson1_0`, `awsJson1_1`, `awsQuery`, `rpcv2Cbor`); REST, `ec2Query` and custom protocols
  keep the manifest's. JSON bodies from facades are encoded as query XML for query clients.
- Versions reuse `extra_specs` instead of a new `[[service.api.versions]]` table: when an
  operation of an extra spec has a different route, codegen keeps it as an alternate route of
  the same operation. `spec-sync` now retains the previous spec when a route changes, not only
  when an operation is removed.
- Response projection onto the requested version's members is not implemented. Responses stay
  the stored superset, which the SDKs tested ignore. `ctx.api_version` is available for it.
