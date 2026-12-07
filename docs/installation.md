# Installation

MCLE is a single static binary named `mcle`. There is no runtime to install.

| Platform | Release artifact |
|---|---|
| Linux x86_64 | `mcle-<version>-x86_64-unknown-linux-musl.tar.gz` (statically linked) |
| Linux arm64 | `mcle-<version>-aarch64-unknown-linux-musl.tar.gz` (statically linked) |
| macOS (Apple silicon and Intel) | `mcle-<version>-universal-apple-darwin.tar.gz` |
| Container | `ghcr.io/sangmeshcp/mcle:<version>` (distroless, `linux/amd64` and `linux/arm64`) |

Windows is not supported.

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
