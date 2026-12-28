# 0083 — Open items of the release gate

Date: 2026-12-28 · Status: accepted

## Provider acceptance tests for `google` and `azurerm`

Extends [0071](0071-fidelity-evidence.md). `tests/acceptance/run.py` now also builds
`hashicorp/terraform-provider-google` v8.12.0 and `terraform-provider-azurerm` v5.16.0, and the
nightly workflow runs them. It reports and never gates.

- Both providers are MPL-2.0. They are fetched, built and run; nothing of them is copied here.
- Google: storage, Pub/Sub, and IAM (service accounts, keys, the project's policy and custom roles).
  Azure: storage, Service Bus, Key Vault, authorization and managed identity, one package per
  pinned resource.
- The azurerm tests authenticate with a client secret against MCLE's Entra endpoints.

## A service built out of tree

`examples/external-plugin` is its own Cargo workspace. It registers a service by adding it to
`mcle_gateway::Plugins`, so no MCLE crate changes and no RFC is needed. `mcle-testkit` gained
`TestServer::start_plugins`, so that its conformance kit can run with IAM evaluators. CI builds and
tests the example.

This is not DESIGN §6.6, whose plugins are separate processes that the `mcle` binary forwards to.
That needs configuration, a protocol and a callback API, and remains unbuilt.

## `mcle-sdk` 1.0

[The review](../sdk-1.0-review.md) lists what has to change first. No code changed.

## Reference apps on other CI systems

- `.circleci/config.yml` and `.buildkite/pipeline.yml` run `examples/reference-app/ci/run.sh`.
  `integrations/bazel` gives the rules `mcle_test` and `mcle_script_test`, and
  `examples/reference-app` is a Bazel module that uses the second.
- **None has run on its system.** No CircleCI or Buildkite account was used. The Bazel registry
  (`bcr.bazel.build`) and `releases.bazel.build` were refused by the network policy, so Bazel was
  never run; no other source was tried for the registry. The module depends on nothing from it.
- Checked instead: the YAML and Starlark parse; `ci/run.sh aws` passed with a local PostgreSQL,
  downloading Terraform itself; and the launcher that `defs.bzl` writes, produced by evaluating it
  with stand-ins for Bazel's objects, ran the AWS app from a tree of links (database step skipped).
- Release gate 5 stays open until the three have run.

## Smaller fixes

- Two instances creating the shared CA at once could leave one's certificate with the other's key.
  The CA is now read and created under a file lock, and its files are replaced atomically. A
  directory that cannot be locked behaves as before.
- `rust-version` is inherited by `mcle-cli`, `mcle-embed` and `mcle-sdk`; the unused `dashmap`
  entry is gone.
- The container tests take AWS's Lambda images from its Docker Hub repositories
  (`amazon/aws-lambda-*`). Users still get `public.ecr.aws` by default.

## To verify

**[VERIFY]**

- That the workspace builds with Rust 1.90, the highest version any dependency asks for.
- The image tags `cimg/rust:1.90` and `rust:1.90-bookworm`, and that the second has `python3`.
- That the Bazel rules load and run with a current Bazel.
- That the container tests pass with the Docker Hub images (no Docker here; the tags exist).
