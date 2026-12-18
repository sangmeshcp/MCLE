# 0043: Test SDKs added for the Phase B promotions

## Context

An operation reaches L2 only when an unchanged official SDK drives it in a test. Several large
service families (storage accounts, managed clusters, Compute Engine) had no
SDK in `tests/sdk/requirements*.txt`, so their operations could not be promoted.

## Decision

- Add `azure-mgmt-storage`, `azure-mgmt-containerservice` and `google-cloud-compute` to the test requirements, with a floor pin for each next to the
  unpinned latest entry.
- They are CI-only Python test dependencies, like the other SDKs. No Rust dependency is added,
  and nothing in core, sdk, engines or runtime changes.
- Floor pins are the oldest releases that still expose the operations under test and install next
  to the existing `azure-core`, `azure-mgmt-core` and `google-api-core` pins.

## Consequences

- Operations in these families can be promoted when an SDK test covers them on both pins.
- Further SDKs (BigQuery, GKE, API Management, Container Apps, Cognitive Services, Key Vault
  management) follow the same rule when a promotion needs them.
