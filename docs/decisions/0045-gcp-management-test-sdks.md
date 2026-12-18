# 0045: GCP management SDKs for the remaining GCP L2 promotions

## Context

BigQuery, Kubernetes Engine, Service Usage and Serverless VPC Access operations can only reach
L2 when an unchanged official SDK drives them in a test. None of these client libraries was in
`tests/sdk/requirements*.txt`. Service Networking has no Python client library; it is driven
through the discovery client that is already a test dependency.

## Decision

- Add `google-cloud-bigquery`, `google-cloud-container`, `google-cloud-service-usage` and
  `google-cloud-vpc-access` to the test requirements, each with a floor pin next to the unpinned
  latest entry (3.25.0, 2.50.0, 1.10.0 and 1.10.0).
- They are CI-only Python test dependencies. No Rust dependency is added, and nothing in core,
  sdk, engines or runtime changes.
- Floor pins were installed beside the existing `google-api-core` and `protobuf` floor pins.

## Consequences

- Operations in these services can be promoted when an SDK test covers them on both pins.
- Service Networking operations are verified through the discovery client.
