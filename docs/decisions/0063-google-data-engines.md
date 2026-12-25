# 0063 — Bigtable, Spanner and BigQuery on emulators

Date: 2026-12-24 · Status: accepted

## Context

Rows and queries need real engines. Decision [0059](0059-engine-image-licences.md) chose the
images, and the owner accepted Google's Cloud CLI emulators image for Bigtable.

## Decisions

- MCLE is the server clients talk to. It keeps administration as its own state and forwards
  data calls to the emulator, so IAM, faults, coverage and the request log apply.
- `engines/upstream` is the client side: gRPC from the vendored descriptors (JSON in and out,
  errors and their details kept) and plain HTTP for BigQuery. Streaming replies are forwarded
  one message at a time.
- Emulators are addressed through `engines/dbserver` (`Engine::Bigtable`, `Spanner`,
  `Bigquery`), which gained no new lifecycle.
- Separation: Bigtable and Spanner instances get a random name on the emulator, rewritten in
  requests, responses and errors. BigQuery names appear inside SQL and cannot be rewritten, so
  it gets an emulator per sandbox and project; an external one is claimed by the first caller
  until MCLE stops.
- State is recreated on the emulator when needed, so a restarted emulator needs no repair.
- Spanner permissions that depend on the request (a read-write or partitioned DML
  transaction), and BigQuery's read and write permissions for queries, are checked by calling
  an internal operation through the `Invoker` (RFC 0012).
- BigQuery queries are judged on the project: MCLE does not parse SQL. This is stricter than
  BigQuery, which checks each table named.
- Protos come from `googleapis` and `spanner.v1.json` from `google-api-go-client`, both at the
  pinned revisions in `specs/specs.lock`. The official Python clients are test dependencies.
- `cargo xtask` changes: permissions of gRPC-only Google operations are checked without a
  Discovery request shape, and a schema named `Send` no longer breaks generated code.

## Verification

The data tests run against `cbtemulator` (built from google-cloud-go `bigtable/v1.60.1`),
the Spanner emulator 1.5.63 release binaries and `goccy/bigquery-emulator` v0.8.1 (built from
its Go module), with the latest and the floor client libraries. The container images
themselves were not pulled here; the CI job `sidecars` runs the same tests with Docker.
