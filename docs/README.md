# MCLE documentation

## Using MCLE

| Guide | Contents |
|---|---|
| [Installation](installation.md) | Release binaries, container image, building from source, verifying releases |
| [Getting started](getting-started.md) | Start the emulator and connect each cloud's SDKs and CLIs |
| [Configuration](configuration.md) | Flags, environment variables, HTTPS, IAM modes, determinism, management API |
| [Testing and CI](testing.md) | `mcle run`, coverage reports, sandboxes, fault injection, state snapshots, GitHub Actions |
| [Terraform](terraform.md) | `mcle tf`, supported providers and versions, the fixture suite |
| [Identity](identity.md) | Token, metadata and federation endpoints; CI identity tokens |
| [Compatibility](compatibility.md) | Fidelity levels, supported client versions, upstream API tracking |

## Reference

| Document | Contents |
|---|---|
| [STATUS.md](../STATUS.md) | Every service and operation with its fidelity level (generated) |
| [CHANGELOG.md](../CHANGELOG.md) | Notable changes in each release |

## Developing MCLE

| Document | Contents |
|---|---|
| [CONTRIBUTING.md](../CONTRIBUTING.md) | Development setup, project layout, adding services and Terraform resource types |
| [DESIGN.md](../DESIGN.md) | Architecture, principles and the extension model |
| [Decision records](decisions/README.md) | Why things are the way they are |
| [RFCs](../rfcs) | Proposals for changes to the plugin SDK, core types and engine traits |
