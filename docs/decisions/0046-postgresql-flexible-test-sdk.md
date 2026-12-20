# 0046: PostgreSQL Flexible Server SDK for Entra administrator tests

## Context

`azure-mgmt-rdbms` has no client for the Microsoft Entra administrator operations of
PostgreSQL Flexible Server, so those four operations could not reach L2.

## Decision

- Add `azure-mgmt-postgresqlflexibleservers` to the test requirements, with a floor pin of
  2.0.0, the oldest release that exposes `administrators_microsoft_entra`.
- It is a CI-only Python test dependency. No Rust dependency is added, and nothing in core,
  sdk, engines or runtime changes.

## Consequences

- The four Entra administrator operations are promoted when the SDK tests pass on both pins.
- The two SDK majors model the response differently, so the tests send plain dict bodies and
  read results through a helper that accepts either shape.
