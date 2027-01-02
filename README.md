<div align="center">

# MCLE

**A local emulator for AWS, Azure, Google Cloud, Oracle Cloud and IBM Cloud.**

Run your cloud code, tests and Terraform against one fast local binary. Official SDKs,
CLIs and Terraform providers work unchanged, so there's no cloud account, cost or cleanup.

[![CI](https://github.com/sangmeshcp/MCLE/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/sangmeshcp/MCLE/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/sangmeshcp/MCLE?include_prereleases&sort=semver)](https://github.com/sangmeshcp/MCLE/releases)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

[Documentation](https://sangmeshcp.github.io/MCLE/) ·
[Getting started](docs/getting-started.md) ·
[Service coverage](STATUS.md) ·
[Contributing](CONTRIBUTING.md) ·
[Changelog](CHANGELOG.md)

</div>

> [!NOTE]
> MCLE is pre-1.0 (`0.2.0`). The cloud APIs it serves follow each cloud's own
> contract. MCLE's command-line flags and its `/_mcle` management API may change before 1.0,
> and each change is recorded in the [changelog](CHANGELOG.md).

## Why MCLE

- **Five clouds, one process.** AWS, Azure, Google Cloud, OCI and IBM Cloud are served on a
  single port (HTTP and HTTPS). The emulator starts in milliseconds and needs no Docker,
  network access or account.
- **Wire-compatible by design.** Routes, shapes and errors are generated from each provider's
  published API specifications. Official SDKs and providers see the responses they expect.
- **Terraform unchanged.** `mcle tf` runs `terraform` against the emulator with plain provider
  blocks. Common resource types of each provider have Terraform fixtures that CI runs
  ([which and how often](docs/terraform.md#supported-providers)).
- **Working data planes.** Objects, queues, topics, streams, functions, secrets, keys,
  document databases, container images, logs, metrics and DNS behave as in each cloud, backed
  by shared engines. Kafka, AMQP 1.0 (Event Hubs and Service Bus), the OCI distribution API and
  DNS are served on their own ports. Relational databases and caches run as optional Docker or
  Podman sidecars, or against a server you provide.
- **Real identity and access control.** STS, Entra ID, Google OAuth and STS, OCI instance and
  resource principals, and IBM IAM tokens all work. Policies from each cloud can be evaluated
  in `audit` or `enforce` mode.
- **Built for tests and CI.**
  - Deterministic IDs and clocks.
  - State snapshots.
  - Fault injection.
  - Isolated sandboxes for parallel tests.
  - A coverage report that flags any call your test relied on that MCLE doesn't fully emulate.

## Quick start

Install with Homebrew on macOS or Linux:

```sh
brew install sangmeshcp/mcle/mcle
```

Or use the install script, a [release](https://github.com/sangmeshcp/MCLE/releases) binary or the
container image (see [Installation](docs/installation.md)). MCLE is not on PyPI or npm yet.

Then start the emulator:

```sh
mcle start                      # runs in the foreground on localhost:4700
```

In another shell, export the endpoint, credential and CA variables every SDK reads, then use
your existing tools as usual:

```sh
eval "$(mcle env)"
aws s3 mb s3://demo
aws secretsmanager create-secret --name db-password --secret-string s3cr3t
aws secretsmanager get-secret-value --secret-id db-password --query SecretString
```

Or wrap a test run. MCLE starts, injects the environment, runs the command, writes a coverage
report and stops:

```sh
mcle run --artifacts-dir mcle-report -- pytest tests/
```

Terraform works with your configuration as written:

```sh
mcle tf -- init
mcle tf -- apply -auto-approve
```

The [getting started guide](docs/getting-started.md) shows how to connect each cloud's SDKs
and CLIs.

## Supported clouds

| Cloud | Identity | Terraform provider |
|---|---|---|
| AWS | STS, IMDSv2 | `hashicorp/aws` 5.x and 6.x |
| Azure | Entra ID, managed identity | `hashicorp/azurerm` 4.x and 5.x |
| Google Cloud | OAuth2, metadata server, STS, IAM Credentials | `hashicorp/google` 7.x and 8.x |
| Oracle Cloud (OCI) | API keys, instance and resource principals | `oracle/oci` 8.x and 9.x |
| IBM Cloud | IAM API keys, trusted profiles, VPC identity | `IBM-Cloud/ibm` 1.x and 2.x |

[STATUS.md](STATUS.md) lists every service and operation, with the fidelity level each one
has. That file is generated from the code and the tests that back each level.

| Level | Meaning |
|---|---|
| **L1 — CRUD** | Resources can be created, read, listed, updated and deleted with the cloud's native shapes and errors. |
| **L2 — Functional** | The service behaves as the cloud does, e.g. versions, states and lifecycles. Verified against the official SDKs. |
| **L3 — Parity** | Matches [recorded responses](docs/record-and-parity.md) from the real cloud. No operation is at L3 yet. |

The [fidelity report](docs/fidelity.md) counts, per service, how many operations work and
what proves it.

The documentation describes the `main` branch. What is listed under **Unreleased** in the
[changelog](CHANGELOG.md) is in no release yet; [build from source](docs/installation.md#from-source)
to use it.

## Documentation

The full documentation is at **<https://sangmeshcp.github.io/MCLE/>**.

| Guide | Contents |
|---|---|
| [Installation](docs/installation.md) | Binaries, container image, building from source, verifying releases |
| [Getting started](docs/getting-started.md) | Connecting each cloud's SDKs and CLIs |
| [Configuration](docs/configuration.md) | Flags, environment variables, HTTPS, IAM modes, determinism |
| [Testing and CI](docs/testing.md) | `mcle run`, coverage reports, sandboxes, fault injection, state snapshots, GitHub Actions |
| [Terraform](docs/terraform.md) | `mcle tf`, supported providers and versions |
| [Identity](docs/identity.md) | Token, metadata and federation endpoints for each cloud |
| [Compatibility](docs/compatibility.md) | Fidelity levels, supported client versions, how upstream API changes are tracked |
| [Services](docs/services/index.md) | Object storage, messaging, functions, containers, secrets and keys, databases, registries, telemetry, DNS and more |
| [Reference apps](docs/reference-apps.md) | One application per cloud, from Terraform to telemetry |
| [Known gaps](docs/known-gaps.md) | Operations that are missing or only partly emulated |
| [Architecture](DESIGN.md) | Design and extension model |
| [Decision records](docs/decisions/README.md) | Why things are the way they are |

## Contributing

Contributions are welcome, from a single operation to a new cloud service.
[CONTRIBUTING.md](CONTRIBUTING.md) covers the development setup, the project layout and how
to add a service. Please read the [Code of Conduct](CODE_OF_CONDUCT.md) before you take part.

To report a security issue, follow [SECURITY.md](SECURITY.md); please don't open a public
issue.

## License

Copyright 2026-2027 The MCLE Authors.

MCLE is licensed under the [Apache License 2.0](LICENSE). Vendored API specifications keep
their upstream licenses, which are recorded in [`specs/specs.lock`](specs/specs.lock).

MCLE is an independent project. It is not affiliated with or endorsed by Amazon Web Services,
Microsoft, Google, Oracle or IBM. All product names are trademarks of their respective owners.
