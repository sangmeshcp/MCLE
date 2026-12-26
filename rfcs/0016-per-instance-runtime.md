# RFC 0016: Function host and database sidecars per instance

- Status: accepted 2026-12-24; implemented (additions: [decision 0060](../docs/decisions/0060-per-instance-runtime.md))
- Author: MCLE maintainers
- Affects: `mcle-sdk` (`Host`), `mcle-runtime`, `engines/dbserver`, the compute and database
  facades, `mcle-cli`, `mcle-embed`

## Motivation

`mcle-embed` can run several emulators in one test process, and their resources are separate.
`Functions::global()` and `DbServers::global()` are not:

- function invocation history is shared, so `/_mcle/invocations` on one instance lists calls
  made through another, and `reset` on one forgets them for all;
- `register_target` keeps one resolver per kind, so a function invoked by another service or
  through a function URL resolves against the Lambda facade created last, and fails once that
  instance has stopped;
- warm workers are pooled by sandbox and function name, so instances with a function of the
  same name replace each other's workers;
- sidecar settings and containers are fixed by whichever instance used them first.

## Design

`Host` gains a type map for process-like state that belongs to one instance:

```rust
impl Host {
    /// The instance's `T`, created by `init` on first use.
    pub fn extension<T: Send + Sync + 'static>(&self, init: impl FnOnce() -> T) -> Arc<T>;
}
```

`mcle-runtime` and `engines/dbserver` add `Functions::of(&Host)` and `DbServers::of(&Host)`
on top of it and remove `global()`. Facades already hold a `Host`, so each call site changes
from `global()` to `of(&self.host)`. `mcle-cli` installs its `--sidecars` configuration on the
host it builds. `mcle-sdk` learns nothing about functions or databases.

Mock responses (`MockRuntime::set_response`) become per instance too. Settings read from the
environment (`MCLE_FUNCTIONS`, `MCLE_SIDECARS`, `MCLE_OIDC_JWKS`) stay process-wide.

## Alternatives

- Key the global registries by an instance id. Smaller, but every new piece of shared state has
  to remember to do it, and nothing is freed when an instance stops.
- Leave it, and tell users to run one instance per process. This is the current behaviour,
  documented in `mcle-embed`.

## Migration

No change to the wire or management API. `Functions::global()` and `DbServers::global()` are
in-tree APIs. The `mcle-embed` test `invocation_history_is_process_wide` is inverted.
