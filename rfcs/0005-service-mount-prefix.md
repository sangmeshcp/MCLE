# RFC 0005: Service mount prefix for ambiguous GCP routes

- Status: accepted (implemented)
- Author: Sangamesh patil
- Affects: `clouds/gcp` (detection rule, `CloudAdapter::normalize_head`), `mcle-gateway`
  (`pipeline.rs`: strict handling of a pinned service), docs. No change to `mcle-sdk`, engines or
  runtime.

## Motivation

GCP clients are pointed at MCLE with a single endpoint, so the request's `Host` is `localhost`
and `api_host` (RFC 0001) has no service to hint. Routing then falls back to the best route
score across every GCP service. Several services publish the same path shape, so the winner
is whichever registered first:

| Shape | Services that serve it |
|---|---|
| `GET /v1/operations/{name}` | Service Networking, Cloud Resource Manager, Artifact Registry |
| `GET /v1/projects/{p}/locations/{l}/operations/{name}` | Kubernetes Engine, Cloud Run, Cloud Functions, VPC Access, Artifact Registry |
| `GET /v1/projects/{p}/locations/{l}/operations` (list) | the same set |

Three operations cannot be reached by their own service from an unmodified client, and so stay
at L1 although their handlers exist and are tested directly:

- `container: projects.locations.operations.get`, `projects.locations.operations.list`
- `servicenetworking: operations.get`

Operation ids are opaque to clients, so the id cannot reliably be used alone, and a list call
carries no id at all.

## Design

Accept an optional path prefix that names the service, and turn it back into the host hint the
router already understands. `/_mcle/` is reserved for the internal API (the gateway sends every
such path to `internal::handle` before detection), so the prefix is `/_gcp/`.

1. **Detection.** The GCP adapter gains `DetectionRule::PathPrefix("/_gcp/")`. Detection runs
   before `normalize_head`, and a localhost request with no GCP header would otherwise reach the
   AWS fallback.
2. **Normalization.** A path of the form `/_gcp/<service>/<rest>`, where `<service>` is the
   Google API hostname label (`container`, `servicenetworking`, …), is rewritten by the GCP
   adapter's `normalize_head` (RFC 0004) to:
   - `path = /<rest>`
   - `host = <service>.googleapis.com`
   - an internal header `x-mcle-pinned-service: <service>`

   `api_host` then returns `<service>` and routing is restricted to that service.
3. **Unknown services.** Today the pipeline discards a hint that names no installed service and
   routes by score across the cloud, so a pinned request to an uninstalled service could land on
   a different one. The pipeline therefore changes in one place: when the request carries
   `x-mcle-pinned-service` and no installed service of the cloud has that signing name, it
   answers 404 `no service "<service>" is installed`. Unpinned requests keep the discard
   behavior. The header is set only by `normalize_head`, which strips any client-supplied copy
   first.
4. **Clients opt in** by putting the prefix in the endpoint they already configure. The
   endpoint ends with a slash so relative request paths keep the prefix:
   - Python GAPIC clients (REST transport): `api_endpoint="http://127.0.0.1:PORT/_gcp/container"`,
     without a trailing slash, because request paths already start with `/`.
   - Python discovery clients: `api_endpoint="http://127.0.0.1:PORT/_gcp/servicenetworking/"`.
   - Go: `option.WithEndpoint("http://127.0.0.1:PORT/_gcp/container/")`. Generated Go media
     upload calls use a leading-slash path and drop the prefix, so uploads are out of scope;
     the three target operations are not uploads.
   - Terraform `google` provider: the per-service `container_custom_endpoint`,
     `service_networking_custom_endpoint`, … arguments, also with a trailing slash.
5. Requests without the prefix behave exactly as today.

## Alternatives

- **Per-service ports:** breaks the single-endpoint CI contract (DESIGN §15.1).
- **Per-service host aliases (`container.localhost`):** needs DNS or `/etc/hosts` changes,
  which CI sandboxes do not allow.
- **Operation-id ownership.** Each service stamps its operation ids with a manifest-declared
  prefix and the gateway breaks ties on it. This fixes the two `get` operations without any
  client change, but needs a new manifest field and gateway tie-break (an `mcle-sdk` and
  `mcle-gateway` change), and cannot help list calls. It can be proposed separately if the
  explicit prefix proves too much friction.
- **Fan-out and merge** across tied services: wrong for mutations and for `get`, and hides
  ownership errors.

## Migration

Additive and opt-in; unprefixed traffic is unchanged. After acceptance:

1. Implement the detection rule, `normalize_head` and the gateway 404 with tests for the prefix,
   an unknown service, and a client-supplied `x-mcle-pinned-service`.
2. Add SDK tests for the three operations that use the prefixed endpoint, with `verifies(L2)`
   markers, passing on both SDK pins.
3. Set `level = "L2"` for those operations in `services/gcp/container/service.toml` and
   `services/gcp/servicenetworking/service.toml`, then run `cargo xtask codegen` and
   `cargo xtask status` to refresh the generated files and `STATUS.md`.
