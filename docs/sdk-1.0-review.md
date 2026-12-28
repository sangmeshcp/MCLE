# `mcle-sdk` 1.0 readiness

What must be decided before `mcle-sdk` can promise semantic versioning (DESIGN.md §6.1, §19.3
item 7). A review only: no code changed. Each change listed here needs an RFC.

**Decided 2026-12-28:** 0.3.0 ships without a stability promise for `mcle-sdk`. The changes below go
into an RFC for approval after 0.3.0.

The crate is about 2,700 lines: 19 public modules, everything also re-exported from the root.

## Blockers

1. **The SDK is not the only crate a plugin needs.** DESIGN §6.1 says it exports "engine client
   handles as traits". It exports none: engines are concrete structs in `engines/*` (`ObjectEngine`,
   `QueueEngine`, …) that facades depend on directly, and most facades also depend on their cloud
   crate for shaping. A plugin that only stores its own state needs the SDK alone
   ([example](../examples/external-plugin)); one that shares a queue or an object store needs APIs
   this review does not cover. Recommendation: state that 1.0 covers `mcle-sdk` only, and that engine
   and cloud crates stay unstable.
2. **Serving a plugin needs unstable crates.** `Plugins` and `Gateway` are in `mcle-gateway`,
   `build_host` in `mcle-core`. Recommendation: one small stable entry point, for example in
   `mcle-embed`: `builder().service(|host| …)`.
3. **A 0.x type is in the public API.** `time::OffsetDateTime` appears in `Clock`, `CloudEvent`,
   `LroOperation`, `CrudRecord` and the inspector types. A new `time` 0.x is a breaking change of
   the SDK. Recommendation: accept `time` 0.3 as part of the contract and say so. `bytes`,
   `serde_json` and `uuid` are 1.x. `async-trait` (0.1) is a macro that shapes every trait's
   signature; native `async fn` cannot replace it while the traits are used as `dyn`.
4. **Nothing can grow.** Outside the inspector types and one upgrade type, no struct or enum is
   `#[non_exhaustive]` and fields are public, so each new field is a major release. `OpMeta` gained
   `permissions` this way.

## Seal or make non-exhaustive

| Item | Change |
|---|---|
| `OpMeta`, `ServiceManifest`, `CrudBinding`, `Permission` | `const fn new(..)` with `const` setters, then `#[non_exhaustive]`. They are built in `static`s, and generated code must use the same constructors. |
| `ErrorKind`, `DetectionRule`, `RouteMatch`, `Body`, `Idempotency`, `LroBehavior`, `LroState`, `Check`, `ResourceExtractor`, `ResourceId`, `Scope`, `Message` | `#[non_exhaustive]` |
| `RequestContext`, `Principal`, `OpInput`, `OpOutput`, `RequestHead`, `CloudError`, `InternalCall`, `HostConfig`, `ContainerSpec` and the other container types | `#[non_exhaustive]` with constructors |
| `Host` | Accessors instead of public fields |
| `StateStore`, `EventBus`, `LroManager`, `Clock`, `IdGen`, `Invoker` | Sealed: MCLE implements them, plugins only call them. A new method must not break anyone. Tests of plugins use `mcle-core`'s host, so they need no implementation of their own. |

`ServiceFacade`, `CloudAdapter`, `AuthzEvaluator` and `Inspector` stay open. They already give new
methods a default, which must stay the rule.

## Remove or move out before 1.0

| Item | Why |
|---|---|
| `IdentityProvider`, `TriggerSource`, `TriggerSink` | No implementation and no caller |
| `PipelineLayer` | The gateway calls it; nothing implements it. Keep only with a test that does, or remove. |
| `FunctionRuntime`, `FunctionSpec`, `PersistenceBackend`, `ExecutionBackend` | Each has one user, in `mcle-runtime` or `mcle-persist`. Move next to it. |
| `util` (`glob_match`, `parse_query`, `percent_*`, `form_decode`, `snake_case`) | Helpers, not a contract. Keep private or in an unstable crate; the last two have no user outside the SDK. |
| `route::match_path`, `RouteTable::find`, `RouteRequest`, `RouteHit`, `io::walk`, `Found` | Used by the gateway. Hidden or moved, so the matching and scoring can change. |
| The `traits` glob (`pub use traits::*`) and the double paths (`mcle_sdk::X` and `mcle_sdk::module::X`) | One path per item: private modules, explicit re-exports. |

## Behaviour that becomes contract

Write these down in the crate docs first: route scoring between services; how `signing_name` picks a
service; that `Store::get` and `list` silently skip a record that no longer deserializes; what a
`CloudError` with an empty `code` renders as; that `ServiceFacade::restored` is idempotent and
returns at once.

## Smaller items

- `SDK_VERSION` is written by hand. Use `env!("CARGO_PKG_VERSION")`.
- `CloudError::not_implemented` names `STATUS.md`, a file a plugin's user does not have.
- No item-level documentation on much of the crate: turn on `missing_docs`.
- `publish = false` on every crate. Publishing needs crate metadata, a name check on crates.io, and
  the path dependencies to carry versions.
- Add `cargo semver-checks` to CI once 1.0 is out (a new tool: ask first).
- `rust-version` is 1.90; `mcle-cli` was checked with that toolchain on 2026-12-28. No CI job repeats it.

## Suggested order

Remove and move (mechanical), then constructors and `#[non_exhaustive]` (touches the code
generator), then the entry point of blocker 2, then one release as 0.9 with the external example
built against it, then 1.0.
