# Contributing to MCLE

Thank you for your interest in contributing. MCLE welcomes contributions of every size: a bug
report, a missing operation, a new service or a fix to these docs. Everyone taking part is
expected to follow the [Code of Conduct](CODE_OF_CONDUCT.md).

## Ways to contribute

- **Report a bug.** If a client behaves differently against MCLE than against the real cloud,
  [open a bug report](https://github.com/sangmeshcp/MCLE/issues/new/choose) with the smallest
  reproduction you can.
- **Request coverage.** Ask for a service, operation or Terraform resource type.
  [STATUS.md](STATUS.md) shows what exists today.
- **Raise a fidelity level.** Most operations are L1 (CRUD). Bringing an operation to L2 with an
  SDK test is the most valuable kind of contribution.
- **Add a service or a Terraform resource type.** The steps are below. A new service at L1
  usually takes under an hour.

For larger changes, open an issue first so the approach can be agreed before you invest time.
Changes to the plugin SDK, core types or engine traits need an RFC (see [Rules](#rules)).

## Development setup

| Tool | Needed for |
|---|---|
| Rust, latest stable | Building and the Rust tests |
| Python 3.10 or newer | SDK tests (`tests/sdk/requirements.txt`) and the Terraform runner |
| Go 1.26 or newer (or 1.21 with toolchain downloads) | IBM's Go SDK tests (`tests/sdk/test_ibm_go_clients.py`) |
| Terraform 1.5 or newer, or OpenTofu | Terraform fixtures (optional) |

```sh
git clone https://github.com/sangmeshcp/MCLE.git && cd MCLE
cargo build --workspace
cargo test --workspace

python3 -m venv .venv && .venv/bin/pip install -r tests/sdk/requirements.txt
cargo build -p mcle-cli && .venv/bin/pytest tests/sdk -k aws
```

`cargo test -p mcle-svc-<cloud>-<service>` runs one service's tests. [AGENTS.md](AGENTS.md)
lists the other commands: Terraform fixtures, reference apps and parity checks.

Before you push, run the same checks as CI:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo xtask ci
```

## Pull requests

1. Fork the repository and create a branch from `main`.
2. Make your change with tests. Every fidelity level you claim needs a test marker (see
   [Add a service](#add-a-service)).
3. Document user-facing changes in `docs/` and add an entry to [CHANGELOG.md](CHANGELOG.md)
   under **Unreleased**.
4. Use [Conventional Commits](https://www.conventionalcommits.org/), e.g.
   `feat(services/gcp/pubsub): ...`. Sign off each commit for the
   [Developer Certificate of Origin](https://developercertificate.org/) (`git commit -s`).
5. Open a pull request and fill in the template. CI must pass. A maintainer from
   [CODEOWNERS](.github/CODEOWNERS) reviews it.

An automated review (`.github/workflows/claude-review.yml`) comments on each non-draft pull
request from a branch in this repository. Its comments are advisory; a maintainer's review
decides. Pull requests from forks are skipped, and so is every pull request while the
`CLAUDE_CODE_OAUTH_TOKEN` repository secret is unset (create one with `claude setup-token`).

By contributing, you agree that your contributions are licensed under the
[Apache License 2.0](LICENSE).

## Layout

| Path | What lives there |
|---|---|
| `crates/mcle-sdk` | The plugin API. The only crate plugins must depend on (plus engines they use). |
| `crates/mcle-core`, `mcle-gateway`, `mcle-iam`, `mcle-identity`, `mcle-persist`, `mcle-runtime` | Cloud-agnostic core. |
| `crates/mcle-cli`, `mcle-bundle` | The `mcle` binary; the generated registry of plugins. |
| `crates/mcle-grpc`, `mcle-s3`, `mcle-parity`, `mcle-embed`, `mcle-testkit` | The gRPC transport, the S3 API shared by S3 and IBM COS, parity recordings, the in-process Rust library and test helpers. |
| `engines/*` | Semantics shared across clouds, such as `crud` (generic resource lifecycle), `object`, `queue`, `pubsub`, `log`, `kms`, `secrets`, `stack` and `workflow`. |
| `wire/*` | Non-HTTP listeners: Kafka, AMQP, the OCI distribution API (registry) and DNS. |
| `clouds/<cloud>` | One `CloudAdapter` per cloud: detection, errors, LRO rendering, CRUD shaper. |
| `services/<cloud>/<svc>` | Service facades: `service.toml`, generated `gen/` (`mod.rs` routes + op metadata, `shapes.rs` serde types, `api.rs` typed trait), `src/`, `tests/`. |
| `specs/` | Vendored API specs and IAM catalogs (see `specs/specs.lock`). |
| `xtask/` | Codegen, bundle, status, lints, scaffolding. |
| `tests/sdk` | Official-SDK tests (pytest); `requirements-floor.txt` pins the oldest supported SDKs. `tests/sdk/go` holds IBM's Go SDKs, pinned in `go.mod`, run by `test_ibm_go_clients.py`. |
| `tests/terraform` | One fixture per Terraform resource type (`<cloud>/<type>.tf`), the runner `run.py` and published-module cases (`modules.py`). |
| `tests/parity` | Scenarios and recordings of the real clouds, the proof for L3 ([record and parity](docs/record-and-parity.md)). |
| `examples` | One flow per cloud with the official SDKs; `examples/reference-app` holds the [reference apps](docs/reference-apps.md). |
| `integrations` | CI connectors, Compose, Helm and the test libraries. |
| `tests/acceptance` | Runs a Terraform provider's own acceptance tests against MCLE (`run.py aws iam`); nightly in CI, reported but not required. |
| `coverage/terraform` | `top50.toml` (the tested resource types) and the runners' last results. |
| `docs/decisions` | Decision records ([index](docs/decisions/README.md)). |
| `rfcs` | Proposals for changes to the SDK, core types or engine traits. |

## Add a service

```sh
cargo xtask new-service --cloud gcp --service pubsub --tier T0
```

This creates `services/gcp/pubsub/` (manifest, facade, smoke test), a stub spec, and regenerates
`gen/`, the plugin bundle and STATUS.md. Then:

1. Replace the stub spec with the upstream spec (Smithy JSON AST for AWS, OpenAPI for
   Azure/OCI/IBM, Discovery for GCP) and add it to `specs/specs.lock` (licence check first).
2. Declare CRUD resources in `service.toml` so lifecycle ops get generic L1:
   ```toml
   [crud.resources.topic]
   parent_template = "projects/{projectsId}"
   collection = "topics"
   id_param = "topicsId"
   ```
   Hint keys per cloud are listed on each shaper in `clouds/<cloud>/src`.
3. Override ops where inference is wrong:
   ```toml
   [ops."projects.topics.publish"]
   plane = "data"
   level = "L2"
   custom = true          # requires facade = "custom"
   emits = ["MessagePublished"]
   iam_action = "pubsub.topics.publish"
   ```
4. `cargo xtask codegen && cargo xtask bundle && cargo xtask status`
5. Add tests with markers backing every claimed level:
   - Rust: `// verifies(L1): CreateTopic, GetTopic` in `services/<cloud>/<svc>/tests/*.rs`
   - SDK: `# verifies(L2): gcp/pubsub: projects.topics.publish` in `tests/sdk/*.py`
6. Add a CRUD conformance driver (`tests/conformance.rs`) implementing
   `mcle_testkit::conformance::CrudDriver` for each CRUD resource; `conformance::crud` checks
   create/duplicate/read/list/update/delete/re-delete invariants.
7. For L2 work, implement the generated `gen::api::Api` trait (typed inputs/outputs from
   `gen/shapes.rs`; unimplemented methods default to `NotImplemented`) and route to it with
   `gen::api::dispatch`.
8. `cargo xtask ci` must pass.

## Extension points

Implement a trait from `mcle-sdk` in a new crate; never edit core crates:

| Trait | Use |
|---|---|
| `ServiceFacade` | a cloud service |
| `CloudAdapter` | a whole cloud (detection, errors, LRO, CRUD shaping) |
| `CrudShaper` | native shapes for generic L1 CRUD of a protocol family |
| `Engine` | shared semantics used by many facades |
| `WireServer` | a non-HTTP protocol listener |
| `IdentityProvider` | a credential/token type |
| `AuthzEvaluator` | a cloud's policy language |
| `LroRenderer` | a cloud's LRO shape |
| `TriggerSource` / `TriggerSink` | event sources/targets |
| `FunctionRuntime` / `ExecutionBackend` | function and container execution |
| `PersistenceBackend` | state store |
| `PipelineLayer` | a request pipeline layer |

Removing a service: delete its directory, then `git checkout crates/mcle-bundle` (or delete
its lines there) before running `cargo xtask bundle`, since cargo must load the workspace first.

A new cloud: add `clouds/<name>` exposing `pub fn adapter(host: &Host) -> Arc<dyn CloudAdapter>`,
then `cargo xtask bundle`.

## Add a Terraform resource type

1. Write `tests/terraform/<cloud>/<type>.tf` with the smallest configuration that creates the
   resource, plus a marker naming every operation the provider calls:
   `# verifies(L1): <cloud>/<service>: CreateX, GetX, DeleteX`. The runner fails the fixture if a
   named operation was not called successfully. The provider block comes from `run.py`.
2. `python3 tests/terraform/run.py <cloud> <type>` runs init → apply → plan (must be empty) →
   destroy. On failure the work directory and `terraform.log` are kept; `/_mcle/report` shows
   what the provider called.
3. Run the whole provider (`run.py <cloud>`) to refresh `coverage/terraform/results-<cloud>.json`.
4. If the type needs provider-specific behaviour (polling states, tags, LRO shapes), record it in
   that provider's decision (`docs/decisions/0017`–`0020`).

## Specs and upstream changes

- Vendored specs are synced daily by `cargo xtask spec-sync` (decision 0016); never edit them by
  hand. A dropped operation is kept as a retained spec, so do not delete those either.
- Hand-written excerpts (`status = "excerpt"` in `specs/specs.lock`) record the client SDK they
  were checked against in `tracks` and `tracks_ref`. When the `spec-excerpt` issue lists one,
  compare the SDK releases (the issue links the diff), update the excerpt and bump `tracks_ref`.
- A change a client floor cannot handle needs either a fix or an entry in the canary's
  `TF_XFAIL` with the reason in decision 0016.
- Several protocols: for Smithy services codegen emits a route per RPC protocol the model
  declares (`awsJson1_0`/`1_1`, `awsQuery`, `rpcv2Cbor`); the adapter detects each request's
  protocol and the shaper encodes in it (`ctx.protocol`). Facades return JSON-shaped values and
  never pick an encoding themselves.
- An older API version a supported client still calls: add its spec next to the current one
  (`specs/<cloud>/api/<name>.<version>.json`), record it in `specs/specs.lock` and list it in
  the service's `extra_specs`. Operations with the same name keep the old route as an
  alternate. If the versions' request shapes differ, the facade accepts both (see
  `services/oci/functions`); `ctx.api_version` says which version the client asked for.

## Documentation

Guides live in `docs/` and are published at <https://sangmeshcp.github.io/MCLE/> from `main`.
To preview the site:

```sh
pip install -r website/requirements.txt
mkdocs serve --config-file website/mkdocs.yml
```

The build runs with `--strict` in CI, so broken links fail it. New pages need an entry in the
`nav` of `website/mkdocs.yml`. See [0042](docs/decisions/0042-docs-site.md).

## Rules

- `cargo fmt`, `cargo clippy -- -D warnings`, `cargo xtask ci` must pass.
- No `unwrap()`/`expect()` outside tests and startup. `#![forbid(unsafe_code)]`.
- Never hand-edit generated files (`gen/`, `STATUS.md`, `.github/CODEOWNERS`, `crates/mcle-bundle`).
- Comments only for non-obvious logic or parameters.
- Changes to `mcle-sdk`, core types or engine traits need an RFC (`rfcs/0000-template.md`).
- Conventional commits (`feat(services/gcp/pubsub): ...`), DCO sign-off (`git commit -s`).

## Issue labels

| Label | Meaning |
|---|---|
| `good-first-op` | A self-contained operation, suitable for a first contribution. |
| `tier:T0`, `tier:T1` | The service's priority tier (see DESIGN.md). |
| `cloud:<cloud>` | The cloud concerned. |
| `level:L1→L2` | Raising an operation's fidelity level. |

[STATUS.md](STATUS.md) doubles as the backlog: every L0 operation is open for contribution.
