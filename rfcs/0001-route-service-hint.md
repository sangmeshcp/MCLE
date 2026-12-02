# RFC 0001: Service hint on `RouteRequest`

- Status: accepted (2026-12-02)
- Author: Sangamesh patil
- Affects: `mcle-sdk` (`RouteRequest`, `CloudAdapter::route_request` default), `mcle-gateway` pipeline, AWS adapter

## Motivation

All AWS services share one endpoint (`AWS_ENDPOINT_URL`). For `awsJson` the `X-Amz-Target`
names the service, but the REST and query protocols do not:

- restXml/restJson1 routes overlap: S3's `GET /{Bucket}` matches nearly any one-segment path
  that another REST service (Route 53, Lambda, API Gateway, …) also serves.
- awsQuery/ec2Query dispatch on `Action` alone; IAM, SNS, EC2, ELB and RDS share action names
  (`AddTags`, `CreateTags`, `DescribeTags`, `ListTagsForResource`, …).

Real AWS separates them by host; under a single local endpoint the SigV4 credential scope
(`Credential=AKID/date/region/<service>/aws4_request`) is the reliable signal. The manifest
already carries `signing_name`, but the router cannot see the request's.

## Design

Add one field:

```rust
pub struct RouteRequest<'a> {
    // existing fields …
    /// Service the client addressed, when the protocol says (AWS: SigV4 signing name).
    pub service_hint: Option<&'a str>,
}
```

- `RouteRequest` already derives `Default`; adapters that build it with `..Default::default()`
  are unaffected. The default `CloudAdapter::route_request` sets `None`.
- AWS `route_request` fills it from the SigV4 header or presigned-URL `X-Amz-Credential`.
- Gateway: when `service_hint` is `Some(h)` and at least one service of the detected cloud has
  `manifest.signing_name == h`, only those services are routed. Otherwise routing is unchanged
  (best score across the cloud), so unsigned and non-AWS requests behave as today.

## Alternatives

- **Route by score only:** ambiguous for query actions; S3 shadows other REST services.
- **Encode the hint in `target`:** overloads a field with other semantics; invisible to REST
  matchers.
- **Per-service host aliases** (`s3.localhost`): needs DNS or per-service endpoint env vars and
  breaks the single-endpoint CI contract.

## Migration

Additive. Struct literals of `RouteRequest` outside the workspace need `..Default::default()`
(none known). SDK minor version bump.
