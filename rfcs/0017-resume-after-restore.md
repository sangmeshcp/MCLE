# RFC 0017: Resuming background work after state is restored

- Status: accepted
- Author: MCLE contributors
- Affects: `mcle-sdk` (`ServiceFacade`), `mcle-gateway` (snapshot import), services with
  background tasks, `mcle-engine-pubsub`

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

`Gateway::import_snapshot` calls it on every service after the import and after the sandbox
list, ids and clock are restored, with the sandboxes that hold state. An import made before
the listener is up (at startup) is announced by `Gateway::serve` once it has bound, so that
resumed work which calls the emulator finds it answering. The method must return at once,
spawn what it needs and be idempotent. It runs only on an import, so it adds nothing to
startup otherwise.

An import can also reach a running instance, so implementing the hook means two things:
start the work of the new state, and stop the work of the old one. Spawned loops remember a
generation number, which `restored` raises, and stop when theirs is out of date. Without this
a loop would go on acting for replaced state, or a second one would join it.

- Lambda restarts its event source mapping pollers. A batch being processed when the state is
  replaced is not deleted from the new state.
- Cloud Tasks restarts its dispatchers.
- SNS, Pub/Sub, Event Grid, OCI Notifications and IBM Event Notifications had nothing to
  restart: a push lived only in memory. The push engine now stores each push until it
  finishes, and `restored` sends the stored ones again. Delivery is at least once: a push on
  the wire when the state is saved or loaded can arrive twice.

Work that no task drives needs no hook. Alarms, lifecycle rules, expiries, delayed messages
and scheduled key or secret deletion are evaluated when the resource is next read, in a
restored instance as in one that never stopped.

## Alternatives

- The host sends a request to each affected service after a restore. This puts cloud-specific
  calls in the binary and shows up in the coverage report and request log.
- Services scan the store when they are built. State is imported after that, and importing
  into a running instance would still be missed.

## Migration

None: the default keeps existing services unchanged.
