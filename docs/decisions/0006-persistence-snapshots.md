# 0006 — Persistence: versioned snapshots (DESIGN.md §22.7)

Date: 2026-11-30 · Status: accepted

## Decision

State lives in memory during a run; persistence is a versioned JSON snapshot
(`mcle-state/v1`) via `mcle state export/import`, `--state-import` and `/_mcle/state/*`.
No embedded database for 1.0.

## Why

Comparable emulators converge on the same shape: in-memory by default (moto, the Pub/Sub
emulator), snapshot export/import for sharing and CI caching (LocalStack Cloud Pods,
Firebase emulators' `--import`/`--export-on-exit`), large payloads as plain files (Azurite
blobs, MinIO), and an embedded store only where crash durability or larger-than-memory state
is required (DynamoDB Local on SQLite). MCLE's primary use is CI, where portable, diffable,
content-addressable snapshots are what matter.

Engines only see the `StateStore` trait and disk formats sit behind `PersistenceBackend`, so an
embedded backend can be added later without touching services or engines.

## Rules

- **Compatibility:** a release must import every snapshot format version it has ever
  written. `crates/mcle-persist/tests/fixtures/state-v1.json` is a golden v1 snapshot (one
  resource per cloud); `golden_v1_snapshot_still_loads` reads each back through the native API.
  A breaking change to stored shapes needs a new format version plus an upgrader, not an
  edit to the fixture.
- **Large data (P2):** object, log and registry payloads are stored as content-addressed files
  next to the snapshot document, never inline in JSON (§8.4).

## Revisit when

State routinely exceeds memory, crash durability is required, or long-running shared instances
need incremental writes. Then add an optional `redb` `PersistenceBackend` (`--persist <dir>`).
`redb` over SQLite because it is pure Rust: SQLite would add C code and break the no-C
cross-compilation that produces the static arm64 and macOS binaries.
