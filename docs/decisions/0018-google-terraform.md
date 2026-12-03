# 0018 — Running the google provider against MCLE

Date: 2026-12-03 · Status: accepted

## Decision

- **Endpoints.** The provider keeps its public `*.googleapis.com` endpoints. The harness's
  CONNECT proxy (0017) tunnels them to the emulator and the gateway serves TLS for each SNI
  name, so no `*_custom_endpoint` settings are needed. The provider block sets
  `access_token = "mcle"` and `add_terraform_attribution_label = false`.
- **Routing by host.** The GCP adapter turns the host label before `.googleapis.com` into the
  service hint (`run.googleapis.com` → `run`), and only services whose `signing_name` (the
  discovery `name`) matches answer. Several APIs share path shapes (`/v1/projects/...`,
  `/v1/operations/...`), so the host is what tells them apart. A hint that no service carries
  falls back to every GCP service. Two crates may share a signing name. `run` (v2) and `runv1`
  both answer `run.googleapis.com`, on disjoint `/v2` and `/v1` paths.
- **Sandboxes.** As with azurerm, the provider cannot send `x-mcle-sandbox`, so the harness
  starts one emulator per fixture and uses the default sandbox.
- **AIP resources.** `AipShaper` (protocol `gcpRest`) serves resource-oriented APIs through the
  generic CRUD engine. Hints cover the differences between APIs:
  - `lro`: create, update and delete answer a finished `Operation` whose `response` carries the
    resource.
  - `id_query`, `id_body`, `generate_id`: where the new id comes from.
  - `defaults`: computed fields.
  - `update_wrapper`: patch bodies like `{topic: {...}, updateMask}`.
  - `query()`: accepts snake_case query spellings.
- **Custom facades.** APIs that predate AIP get custom facades:
  - Storage, Cloud DNS and BigQuery.
  - Compute: its own `compute#operation`, with `selfLink` URLs that clients follow, and lookup
    by numeric id.
  - Cloud SQL: `sql#operation` and query-addressed users.
  - GKE: node pools live inside the cluster document.
  - Service Networking: connections are matched by network name, so `projects/{number}` and
    `projects/{id}` agree.
  - Every mutation answers with an operation that is already `DONE` and stays readable, so
    pollers return on their first read.
- **Images, machine types, zones.** Compute synthesizes public images (`debian-cloud`
  families), machine types, zones and regions instead of storing them.
- **GKE node counts.** The provider reads a node pool's `node_count` from Compute's
  `instanceGroupManagers.get`. GKE writes one `instanceGroupManager` record per pool zone into
  the shared CRUD store, with the pool's size, and Compute serves it. This shares a record
  shape between two services without either crate depending on the other.
- **Uploads.** `/upload/storage/v1/` bodies are not parsed as JSON. Discovery `mediaUpload`
  paths become separate `<op>.media` operations.

## Coverage

`coverage/terraform/results-gcp.json` records the 50 types in `coverage/terraform/top50.toml`.
Each fixture carries `verifies(L1)` markers for the operations it exercised.
