# 0020 — Running the IBM-Cloud/ibm provider against MCLE

Date: 2026-12-03 · Status: accepted

## Decision

- **Endpoints.** The provider keeps its public `*.cloud.ibm.com` and `*.appdomain.cloud`
  endpoints, and the harness's CONNECT proxy (0017) tunnels them to the emulator. The
  provider block uses the API key `mcle`, which the IAM token endpoint exchanges for a token.
- **Routing by host.** Several IBM APIs share paths: `/v2/...` and `/v1/...` mean different
  things on different hosts. `mcle_cloud_ibm::api_host` names the service a host addresses:
  the first label that is not a region, an instance id or a qualifier such as `api`. For
  example, `us-south.kms.cloud.ibm.com` is `kms`. A service declares that name as its
  `signing_name`, and the gateway then routes the host's requests only among those services.
  Requests with no host the adapter recognizes still route by path.
- **Spec excerpts.** IBM publishes no redistributable OpenAPI, so each service is an
  MCLE-authored excerpt in `specs/ibm/api/<service>.json`. Its operation ids follow the IBM
  Go SDK the provider uses.
- **Records.** `mcle_cloud_ibm::records` stores JSON documents per kind and id, with a locked
  read-modify-write (as for OCI in 0019). Services shape their own bodies; IBM APIs differ
  too much for one shape.
- **Platform services the provider needs first.**
  - Resource Manager: resource groups. Every account has a `Default` group.
  - Global Catalog: the services MCLE provisions, with their plans and deployments, in
    `mcle_cloud_ibm::catalog`. Ids are readable (`kms-tiered-pricing`).
  - Resource Controller: instances and keys. A deleted instance or key stays readable with
    `state: removed`, as on IBM Cloud. The provider waits for that state, and treats a 404 as
    a pending delete. Instances that earlier versions stored as generic CRUD records move to
    the new store when the service is first used.
  - Global Tagging and Global Search: the provider attaches tags by CRN and reads them back
    through search.
  - IAM Policy Management: `/v2/policies` and `/v2/roles`. A policy is stored once and served
    in both the v1 and v2 shapes.
  - User Management: an empty user list. MCLE callers are service IDs and trusted profiles.

## Coverage

- `coverage/terraform/results-ibm.json`: one fixture per resource type, each with
  `verifies(L1)` markers.
