# RFC 0005: Service mount prefix for ambiguous GCP routes

- Status: draft
- Author: Sangamesh patil
- Affects: `clouds/gcp` (`CloudAdapter::normalize_head`), docs. No change to `mcle-sdk`,
  `mcle-gateway`, engines or runtime.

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
router already understands.

1. A request path of the form `/_mcle/<service>/<rest>`, where `<service>` is the Google API
   hostname label (`container`, `servicenetworking`, …), is normalized by the GCP adapter's
   `normalize_head` (RFC 0004) to:
   - `path = /<rest>`
   - `host = <service>.googleapis.com`

   `api_host` then returns `<service>` as today and `route_request` restricts routing to that
   service. Nothing else in the pipeline changes.
2. Clients opt in by putting the prefix in the endpoint they already configure:
   - Python and Go client libraries: `api_endpoint="http://127.0.0.1:PORT/_mcle/container"`.
   - Discovery clients: `rootUrl`/`api_endpoint` with the prefix.
   - Terraform `google` provider: the per-service `container_custom_endpoint`,
     `service_networking_custom_endpoint`, … arguments.
3. Requests without the prefix behave exactly as today.
4. `mcle` documents the prefix in the client-configuration guide. A request whose `<service>`
   names no installed service is a 404 from the router, as for an unknown host label.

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

Additive and opt-in. No client changes unless it wants one of the three operations at L2. After
acceptance the three operations are promoted by tests that use the prefixed endpoint, with the
usual `verifies(L2)` markers on both SDK pins. No manifest, spec or generated-file changes.
