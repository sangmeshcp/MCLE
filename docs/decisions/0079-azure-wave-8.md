# 0079: Azure wave 8

Blob and Key Vault data planes, the operations still at L1, and the most used control-plane
operations that were L0. Behaviour is taken from Microsoft's REST reference and the Azure SDKs.

## Blob data plane

- Leases, snapshots, tags, soft delete and immutability are records beside the object engine;
  append and page blobs are objects rewritten on each block or page write. Copies complete at once.
- Blob Batch takes Delete Blob and Set Blob Tier. Each sub-request goes through the gateway, so
  it is authenticated and authorized on its own. For this an internal call now takes the request
  host from a `host` header when one is given.
- Headers MCLE does not implement are refused: `x-ms-if-tags`, `x-ms-source-if-tags`, customer
  keys and encryption scopes, structured bodies and seal-on-copy.
- Shared access signatures are still not verified.
- Immutability policies are accepted without blob versioning or a version-level WORM container
  [VERIFY]. Soft delete applies to unversioned containers. `Get Blob Service Stats` on a
  non-RA account answers `InsufficientAccountPermissions` [VERIFY].
- Still L0: `Query`, `Get Layout`, `Set Expiry` (hierarchical namespace), Arrow listings and
  `Create Session`.

## Key Vault

- Certificates are made with `rcgen`. Only the `Self` and `Unknown` issuers issue; a certificate's
  key and secret share its name and version and cannot be changed on their own.
- Import takes PEM with a PKCS#8 key, or PKCS#12 that is not encrypted: there is no approved
  PKCS#12 cryptography. `reuse_key` is refused.
- A backup is an opaque handle to a copy kept by the server, usable only against the sandbox
  that made it. Real backups are encrypted blobs that move between vaults of a geography.
- `release` stays L0: it needs an attestation service.
- `GET`/`PATCH /certificates/{name}/` were added to MCLE's spec excerpt: the SDKs send an empty
  version that way.

## Control plane

- Cosmos DB throughput is kept for every API and not enforced. A resource without throughput
  answers `NotFound` when asked for it [VERIFY].
- App Service slots swap configuration, app settings and connection strings (honouring sticky
  names), deployed code and nothing else. A slot's host name serves no traffic.
- Azure OpenAI images are a 1x1 placeholder (a `data:` URL where the service gives a download
  URL) and transcriptions a stub, marked `x-mcle-stub`.
- Event Grid event subscriptions named by scope are those of the topic or domain. On other
  resources they receive the events MCLE's services raise; on a subscription or resource group
  they are refused. Namespaces and their topics are not implemented.
- File shares, encryption scopes, Log Analytics workspace children, on-demand backups, virtual
  endpoints and Redis access policies are records: nothing acts on them.
- A MySQL or PostgreSQL server loaded from a state snapshot has no password, so it gets its
  container, with its databases empty, when the password is set again.

## Consumption budgets

`azure-mgmt-consumption` is a test dependency, never one of the product. The repository owner
approved adding it, for tests only, on 2026-12-28, as an exception to the rule of no new
dependencies. It is published by Microsoft (`Azure/azure-sdk-for-python`) under the MIT licence
(11.1.0 and 8.0.0 checked). The floor is 8.0.0, the first release built on `azure-core`; 3.0.0
would need `msrestazure` and `adal`.

- The four budget operations are L2. A budget is checked as the API description says: category,
  amount, time grain and start date, at most five notifications and their fields, and a stale
  `eTag` is refused.
- `currentSpend` is 0, as nothing meters cost. No forecast and no notification is made.
- The other Consumption operations stay as they were: usage details, charges, price sheets,
  forecasts and reservation reports would have to invent usage or cost data.
- Management group and billing scopes are not served: routes wide enough for them lose to the
  generic ARM resource routes.
- **[VERIFY]** the 412 answer to a stale `eTag`, the `Forecasted` threshold type (not in this
  version's description) and that a past start date is accepted: the description asks for one
  within the current period.

## Left at L1 or L0

`Track_V2` (Application Insights) and Log Analytics queries have no official SDK among the test
dependencies, so they cannot be shown at L2 without adding one.
