# AGENTS.md — MCLE

Instructions for any coding agent (and human) working in this repo.

Multi-cloud local emulator in Rust (AWS, Azure, GCP, OCI, IBM). Read DESIGN.md first; §2 principles and §6 extension model are binding.

## Golden rules
- Wire parity beats internal elegance. Official SDKs/CLIs/Terraform must work unchanged.
- Core is cloud-agnostic. Never add a cloud/service dependency to mcle-core, mcle-sdk, engines, or runtime (`cargo xtask check-deps`).
- New service/cloud/protocol = new crate + manifest. Never edit core to add one; if you think you must, write an RFC in rfcs/ and stop.
- Semantics live in engines; facades only map shapes. Don't duplicate engine logic per cloud.
- Every op declares iam_action, resource extractor, level, lro, emits. Undeclared fails CI.
- Never hand-edit generated code (`gen/`, STATUS.md, .github/CODEOWNERS, mcle-bundle, docs/known-gaps.md, docs/fidelity.md, llms.txt, coverage/coverage.json). Change specs/manifests and run xtask.
- Every L1+ claim needs a `verifies(Lx)` test marker; every L2 claim an SDK test; every L3 claim a parity recording of its `verifies(L3)` cases (`tests/parity`, docs/decisions/0072).
- CI contract (DESIGN.md §15.1) is non-negotiable: no Docker/egress/TTY/fixed port in core paths; respect the startup budget.
- Comments: only where logic is non-obvious or a parameter needs explaining. No design narration in code.
- [VERIFY] items: confirm before relying; record in docs/decisions/.

## Commands
- Build: `cargo build --workspace`
- Lint: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo xtask ci`
- Test: `cargo nextest run --workspace` (or `cargo test --workspace`)
- One service: `cargo test -p mcle-svc-<cloud>-<service>`
- SDK tests: `cargo build -p mcle-cli && pytest tests/sdk -k <cloud>`, or one file (deps: `tests/sdk/requirements.txt`; oldest supported SDKs: `requirements-floor.txt`). Uses `target/debug/mcle` unless `MCLE_BIN` is set.
- Terraform fixtures: `python3 tests/terraform/run.py <cloud> [type ...]` (needs `terraform`; a run of a whole cloud rewrites `coverage/terraform/results-<cloud>.json`)
- Provider acceptance tests: `python3 tests/acceptance/run.py aws <service>` (fetches the provider; nightly, never gates)
- Reference apps: `examples/reference-app/run.sh <cloud>`; examples: `examples/run.sh python|go|node`
- Parity: `mcle parity check tests/parity/<cloud>/<service>.jsonl`. `mcle record` uses a real cloud account: only the owner runs it (docs/record-and-parity.md).
- Codegen: `cargo xtask codegen [--check]` (routes and shapes, and `crates/mcle-parity/gen` from each `parity.toml`)
- Bundle: `cargo xtask bundle [--check]`
- New service: `cargo xtask new-service --cloud <c> --service <s>`
- Status: `cargo xtask status` (STATUS.md, CODEOWNERS, coverage.json, llms.txt, known gaps, fidelity report)
- Upstream specs: `cargo xtask spec-sync [--write]` (daily in `.github/workflows/upstream.yml`; docs/decisions/0016)
- Docs site: `pip install -r website/requirements.txt && mkdocs build --strict --config-file website/mkdocs.yml`
- Run: `cargo run -p mcle-cli -- start`

## Changes
- After editing a `service.toml` or spec: codegen, bundle, status, then `cargo xtask ci`.
- User-facing changes go in `docs/` and in CHANGELOG.md under Unreleased. New pages need a `nav` entry in `website/mkdocs.yml`.
- Releases named in docs are pinned (`DOC_RELEASE` in `xtask/src/pins.rs`). PyPI and npm packages are not published yet.
- Conventional commits, signed off (`git commit -s`). See CONTRIBUTING.md.

## Current phase
P2, Tier-0 depth: see the STATUS.md header and DESIGN.md §19.

## Ask before
- Adding dependencies outside DESIGN.md §20.
- Any change to mcle-sdk public API, Scope/ResourceId/LRO/OpMeta, or engine traits (RFC).
- Vendoring a new spec or IAM catalog source (licence check).
