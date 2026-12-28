# A service built outside MCLE

`acme-notes` stands for an internal API that only your company has. It is its own Cargo workspace
and adds itself to MCLE without a change to any MCLE crate
([decision 0083](../../docs/decisions/0083-release-gate-items.md)).

```sh
cargo test                 # MCLE's conformance kit, and allow/deny under IAM enforce
cargo run -- 4700          # MCLE's AWS services and acme-notes on port 4700
curl -H 'Content-Type: application/json' \
  -H 'Authorization: AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/acme-notes/aws4_request, SignedHeaders=host, Signature=0' \
  -d '{"name":"a","text":"hi"}' http://127.0.0.1:4700/notes
```

## What a service is

- `src/lib.rs` depends on `mcle-sdk` only: a `ServiceFacade` with its manifest, route table and one
  `OpMeta` per operation. State goes through `Store`, so sandboxes, reset and snapshots apply to it.
- `src/main.rs` adds the service to `Plugins` and serves them. It also needs `mcle-gateway`,
  `mcle-core` and `mcle-bundle`.
- IAM, faults, `--strict`, coverage and `/_mcle` work as for MCLE's own services.

## Limits

- You run your own program. The `mcle` binary cannot load a plugin, and the program above has none of
  the `mcle` commands, TLS or wire protocol ports (the gateway can do TLS; the example leaves it off).
- The crates are not on crates.io and `mcle-sdk` is before 1.0, so pin a release tag: its API can
  change between releases ([review](../../docs/sdk-1.0-review.md)).
- Plugins in other languages (DESIGN.md §6.6, over a socket) are not built.
