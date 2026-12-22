# RFC 0017: Resuming background work after state is restored

- Status: draft
- Author: MCLE contributors
- Affects: `mcle-sdk` (`ServiceFacade`), `mcle-gateway` (snapshot import), services with
  background tasks

## Motivation

`--state-dir` and snapshot import restore everything in the state store, but not the tasks
that act on it. A service only starts such a task while handling a request, so after a restart:

- Lambda event source mappings are not polled until some Lambda API call arrives. A test that
  only sends to SQS sees its function never run, with no error.
- Cloud Tasks are not dispatched until some Cloud Tasks call arrives.

The host cannot fix this: `ServiceFacade` has no way to be told that state was replaced, and
the gateway must not depend on a service (DESIGN.md §2).

## Design

Add a method with a default that does nothing:

```rust
pub trait ServiceFacade {
    /// State was replaced. Restart the background work that stored records call for.
    fn restored(&self, sandboxes: &[SandboxId]) {}
}
```

`Gateway::import_snapshot` calls it on every service after the import, with the sandboxes the
snapshot holds. It must return at once, spawn what it needs and be idempotent. Lambda calls
`ensure_pollers` and Cloud Tasks `resume` for each sandbox. It runs only on an import, so it
adds nothing to startup otherwise.

## Alternatives

- The host sends a request to each affected service after a restore. This puts cloud-specific
  calls in the binary and shows up in the coverage report and request log.
- Services scan the store when they are built. State is imported after that, and importing
  into a running instance would still be missed.

## Migration

None: the default keeps existing services unchanged.
