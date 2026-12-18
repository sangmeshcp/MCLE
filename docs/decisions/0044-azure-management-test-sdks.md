# 0044: Azure management SDKs added for the remaining Azure L2 promotions

## Context

API Management, Container Apps, Cognitive Services and Key Vault management had no official
SDK in `tests/sdk/requirements*.txt`, so their operations stayed at L1. Decision 0043 allows
further SDKs when a promotion needs them.

## Decision

- Add `azure-mgmt-apimanagement`, `azure-mgmt-appcontainers`, `azure-mgmt-cognitiveservices`
  and `azure-mgmt-keyvault` to the test requirements, with floor pins `4.0.0`, `3.0.0`,
  `13.6.0` and `10.3.0` next to the unpinned latest entries.
- They are CI-only Python test dependencies. No Rust dependency is added, and nothing in core,
  sdk, engines or runtime changes.
- Floor pins are the oldest releases that expose the operations under test and install next to
  the existing `azure-core` and `azure-mgmt-core` pins.

## Consequences

- Operations in these families are promoted only when an SDK test covers them on both pins.
