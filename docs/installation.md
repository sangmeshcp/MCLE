# Installation

MCLE is a single static binary named `mcle`. There is no runtime to install.

| Platform | Release artifact |
|---|---|
| Linux x86_64 | `mcle-<version>-x86_64-unknown-linux-musl.tar.gz` (statically linked) |
| Linux arm64 | `mcle-<version>-aarch64-unknown-linux-musl.tar.gz` (statically linked) |
| macOS (Apple silicon and Intel) | `mcle-<version>-universal-apple-darwin.tar.gz` |
| Container | `ghcr.io/sangmeshcp/mcle:<version>` (distroless, `linux/amd64` and `linux/arm64`) |

Windows is not supported.

## Package managers

Available from 0.2.0. Each installs the binary of the matching GitHub release.

```sh
pip install mcle                        # Python 3.8+; add mcle-testing for pytest fixtures
npm install -g mcle                     # Node 18+; or run it once with: npx mcle start
brew install sangmeshcp/mcle/mcle       # the tap follows the latest stable release within a day
```

A release candidate is installed only when asked for: `pip install mcle==<version>rc<N>` or
`npm install -g mcle@next`. Do not pass `--omit=optional` to npm: the binary is an optional
dependency, one per platform. For the Go test helpers, see [Test libraries](test-libraries.md#go).

## Install script

On Linux and macOS, [`install.sh`](https://github.com/sangmeshcp/MCLE/blob/main/install.sh)
downloads a release, checks it against the release's `SHA256SUMS` and puts `mcle` in
`~/.local/bin`. It stops without installing anything if the checksum is missing or wrong. It
does not use `sudo` or edit your shell profile.

```sh
curl -fsSL https://raw.githubusercontent.com/sangmeshcp/MCLE/main/install.sh |
  sh -s -- --version v0.1.0
```

| Option | Meaning |
|---|---|
| `--version VERSION` | Release tag to install. The default is the latest stable release. |
| `--dir DIR` | Install directory. The default is `~/.local/bin`. |

The checksum proves the download is intact, not who built it. For that, see
[Verifying a release](#verifying-a-release).

## cargo binstall

[`cargo binstall`](https://github.com/cargo-bins/cargo-binstall) downloads the same release
binary. MCLE is not on crates.io, so name the repository and a release tag:

```sh
cargo binstall --git https://github.com/sangmeshcp/MCLE --tag v0.1.0 mcle-cli
```

## Release binary

Download an archive from [GitHub Releases](https://github.com/sangmeshcp/MCLE/releases) and put
`mcle` on your `PATH`. Archives are named after the crate version (`0.1.0`). Releases are
tagged `v<version>` (`v0.1.0`); release candidates carry an `-rc.N` suffix.

```sh
TAG=v0.1.0
TARGET=x86_64-unknown-linux-musl      # or aarch64-unknown-linux-musl, universal-apple-darwin
curl -fsSLO "https://github.com/sangmeshcp/MCLE/releases/download/${TAG}/mcle-0.1.0-${TARGET}.tar.gz"
tar -xzf "mcle-0.1.0-${TARGET}.tar.gz"
sudo install "mcle-0.1.0-${TARGET}/mcle" /usr/local/bin/mcle
mcle --version
```

## Container image

```sh
docker run --rm -p 4700:4700 ghcr.io/sangmeshcp/mcle:0.1.0
```

The image listens on `0.0.0.0:4700`, serves Kafka on `0.0.0.0:9092` and AMQP (Event Hubs) on
`0.0.0.0:5672`, and has a `HEALTHCHECK` that runs `mcle healthcheck`. Add `-p 9092:9092` or
`-p 5672:5672` to reach them from the host.
Any `mcle start` flag can follow the image name, e.g. `... ghcr.io/sangmeshcp/mcle start --iam enforce`.

When your clients reach the emulator under another hostname, such as a Compose or CI service
alias, set `--public-host` so the URLs MCLE generates use that name. Examples are S3 object
URLs, long-running operation links, OIDC issuers and the Kafka broker address.

```yaml
services:
  mcle:
    image: ghcr.io/sangmeshcp/mcle:0.1.0
    command: ["start", "--public-host", "mcle"]
    ports: ["4700:4700", "9092:9092"]
```

## Docker Compose

[`integrations/compose`](https://github.com/sangmeshcp/MCLE/tree/main/integrations/compose)
runs the image as a non-root, read-only container with its ports published on the loopback
interface only:

```sh
cd integrations/compose
docker compose up -d --wait
eval "$(curl -fsS 'http://localhost:4700/_mcle/env?format=sh')"
```

Set `MCLE_PUBLIC_HOST=mcle` when the clients are other services in the same Compose project.
Adding `-f docker-compose.databases.yml` also starts PostgreSQL, MySQL and Valkey and points
the [managed database services](services/databases.md) at them. Those addresses resolve inside
the Compose network, not from the host.

## Kubernetes

The Helm chart in
[`integrations/helm/mcle`](https://github.com/sangmeshcp/MCLE/tree/main/integrations/helm/mcle)
runs one instance with a `ClusterIP` service, so nothing is exposed outside the cluster:

```sh
git clone https://github.com/sangmeshcp/MCLE.git
helm install mcle MCLE/integrations/helm/mcle
kubectl port-forward svc/mcle 4700:4700
```

Pods in the cluster use `http://mcle.<namespace>.svc:4700`. If clients only reach MCLE through
`kubectl port-forward`, install with `--set publicHost=localhost` so the URLs it generates work.
The chart refuses other service types unless `service.allowExternal=true`: anyone who can
reach MCLE can read and change its state.

Kubernetes sets `MCLE_PORT` in other pods of the namespace of a service named `mcle`. If those
pods run the `mcle` binary, set `enableServiceLinks: false` on them.

## From source

You need the latest stable Rust toolchain ([rustup](https://rustup.rs/)).

```sh
git clone https://github.com/sangmeshcp/MCLE.git
cd MCLE
cargo build --release -p mcle-cli
./target/release/mcle --version
```

To build only some clouds, select them with features:

```sh
cargo build --release -p mcle-cli --no-default-features --features cloud-aws,cloud-gcp
```

## Verifying a release

Each release publishes:

- `SHA256SUMS`, with checksums of every archive.
- A keyless [Sigstore](https://www.sigstore.dev/) signature for each archive and for
  `SHA256SUMS` (`*.sigstore.json`).
- [SLSA](https://slsa.dev/) build provenance, stored as GitHub artifact attestations.
- A signed container image with its own provenance.

```sh
FILE=mcle-0.1.0-${TARGET}.tar.gz
sha256sum --ignore-missing -c SHA256SUMS
gh attestation verify "$FILE" --repo sangmeshcp/MCLE
cosign verify-blob --bundle "$FILE.sigstore.json" \
  --certificate-identity "https://github.com/sangmeshcp/MCLE/.github/workflows/release.yml@refs/tags/${TAG}" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  "$FILE"
cosign verify ghcr.io/sangmeshcp/mcle:${TAG#v} \
  --certificate-identity "https://github.com/sangmeshcp/MCLE/.github/workflows/release.yml@refs/tags/${TAG}" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

How releases are built and signed is described in
[decision 0005](decisions/0005-release-pipeline.md).
