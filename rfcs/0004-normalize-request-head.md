# RFC 0004: Adapter request normalization

- Status: accepted
- Author: Sangamesh patil
- Affects: `mcle-sdk` (`CloudAdapter::normalize_head`, default method), `mcle-gateway` pipeline,
  AWS adapter, `mcle tf`

## Motivation

S3 clients address buckets in one of two ways:

- Path style: `https://s3.us-east-1.amazonaws.com/<bucket>/<key>`.
- Virtual-hosted style: `https://<bucket>.s3.us-east-1.amazonaws.com/<key>`. This is the
  default in every current AWS SDK, in the AWS CLI, in the `hashicorp/aws` provider and in
  Terraform's `s3` backend.

S3's route table, generated from the Smithy model, is written in path style
(`GET /{Bucket}/{Key+}`). A virtual-hosted request is routed by its path alone, so the
gateway resolves the wrong operation:

| Request | Routed as | Should be |
|---|---|---|
| `GET /` on `b.s3.amazonaws.com` | `ListBuckets` | `ListObjects` on `b` |
| `GET /k` on `b.s3.amazonaws.com` | `ListObjects` on bucket `k` | `GetObject` `b/k` |

IAM evaluation, fault injection and coverage all see that wrong operation too.

Today, MCLE relies on clients choosing path style: `s3_use_path_style` in the Terraform
fixtures, and an IP endpoint for S3 under `mcle tf`. Neither holds for unmodified
configurations. With an IP endpoint, Terraform's `s3` backend still builds
`<bucket>.127.0.0.1`, which doesn't resolve, so `terraform init` fails for any configuration
that keeps state in S3. A plain `provider "aws"` block under `mcle tf` sends virtual-hosted
requests through the proxy, and they are misrouted as described above.

Only the cloud adapter knows how its hostnames encode routing information, so it must be able
to rewrite the request before it is routed.

## Design

Add one default method to `CloudAdapter`:

```rust
/// Rewrites a request into the form the route tables use, before anything else reads it
/// (AWS: a virtual-hosted S3 bucket becomes the first path segment).
fn normalize_head(&self, head: RequestHead) -> RequestHead {
    head
}
```

The gateway calls it once, right after detection and before `principal`, `parse_body`,
`route_request` and `scope`. Every later stage sees the same normalized request, so the
resolved operation, IAM action, resource, fault matching and coverage agree.

The AWS adapter rewrites a request when its host is `<bucket>.s3[.-]<rest>.amazonaws.com`
(including the `dualstack` and legacy `s3-<region>` forms), or `<bucket>.localhost` signed
for `s3`:

- `path` becomes `/<bucket><path>`, and `host` becomes the host without the bucket label.
- Bucket names that contain dots are kept whole: the bucket is everything before the
  `.s3.` / `.s3-` label.
- `s3-control`, `s3-accesspoint` and `s3-object-lambda` hosts are not buckets and are left
  alone.

Facades see an ordinary path-style request. URLs MCLE generates keep the path style they
already use.

`mcle tf` then stops pinning S3 to an IP endpoint. S3 traffic reaches its real hostnames
through the existing CONNECT proxy, the same way as other services.

## Alternatives

- **Re-route inside the S3 facade.** The facade sees the virtual host and dispatches to
  the right handler itself. IAM, faults and coverage would still record the operation the
  gateway chose, so this repeats the problem instead of fixing it.
- **Make `RouteRequest.path` an owned or `Cow` string.** This fixes routing only. Path
  parameters, `scope` and resource extraction would still read the original request, and
  the field change would break every adapter.
- **Require path style.** That contradicts the goal that SDKs, CLIs and Terraform work
  unchanged.

## Migration

The method is additive with a no-op default. No other adapter or facade changes. Snapshots
are unaffected.
