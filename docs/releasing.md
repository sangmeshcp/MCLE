# Releasing

A tag `v<version>` or `v<version>-rc.N` runs
[`release.yml`](https://github.com/sangmeshcp/MCLE/blob/main/.github/workflows/release.yml),
where `<version>` is `workspace.package.version` in `Cargo.toml`. It builds the binaries,
publishes and verifies the GitHub release and container image, and then copies the release to
the package registries. [Decision 0005](decisions/0005-release-pipeline.md) explains the design.

## Before tagging

1. Set the version in `Cargo.toml`.
2. In `integrations/go/testcontainers/go.mod`, require `integrations/go` at the same version
   (`v0.2.0`). A stable tag fails at once if it does not.
3. Move the `CHANGELOG.md` entries under the version.

After the release is out, raise `DOC_RELEASE` in `xtask/src/pins.rs` and the pins it reports,
and put the new archives' checksums (`SHA256SUMS`) in `integrations/bazel/extensions.bzl`.

## What goes where

| Target | Name | When |
|---|---|---|
| PyPI | `mcle`, `mcle-testing` | `PUBLISH_PYPI` is `true` |
| npm | `mcle`, `mcle-linux-x64`, `mcle-linux-arm64`, `mcle-darwin` | `PUBLISH_NPM` is `true` |
| Go | tags `integrations/go/v<version>` and `integrations/go/testcontainers/v<version>` | stable releases |
| Homebrew | `sangmeshcp/mcle/mcle` | the tap updates itself daily from the latest stable release |

Release candidates are PyPI pre-releases (`0.2.0rc1`), which `pip` installs only when asked
for, and npm versions under the `next` tag (`0.2.0-rc.1`), never `latest`.

No registry token is stored anywhere: PyPI and npm trust the workflow's OpenID Connect identity.

## One-time account setup

Until a package is published, nothing holds its name, so no page may tell users to install it. After
the first upload, add the `pip` and `npm` commands to `README.md`, `docs/installation.md`,
`docs/test-libraries.md` and `integrations/python/README.md`.

### PyPI

1. Create an account at <https://pypi.org> and turn on two-factor authentication.
2. Under *Your account → Publishing → Add a new pending publisher → GitHub*, add two:

   | Field | First | Second |
   |---|---|---|
   | PyPI Project Name | `mcle` | `mcle-testing` |
   | Owner | `sangmeshcp` | `sangmeshcp` |
   | Repository name | `MCLE` | `MCLE` |
   | Workflow name | `release.yml` | `release.yml` |
   | Environment name | `pypi` | `pypi-testing` |

   The environments differ because PyPI holds only one pending publisher for a given
   repository, workflow and environment.

3. In the GitHub repository, create the environments `pypi` and `pypi-testing`
   (*Settings → Environments*).
4. Set the repository variable `PUBLISH_PYPI` to `true`
   (*Settings → Secrets and variables → Actions → Variables*).

### npm

npm can only be told to trust a workflow for a package that exists, so publish the first
version of each by hand. Use a stable release, because a package's first
version becomes `latest` whatever tag it is given. From a clone, on Linux or macOS (Windows loses the
executable bit), with Node 24:

```sh
VERSION=...   # the stable release, without the v
mkdir -p rel && cd rel
for f in SHA256SUMS mcle-$VERSION-{x86_64,aarch64}-unknown-linux-musl.tar.gz mcle-$VERSION-universal-apple-darwin.tar.gz; do
  curl -fsSLO "https://github.com/sangmeshcp/MCLE/releases/download/v$VERSION/$f"
done
cd ..
node packaging/npm/build.mjs --tag "v$VERSION" --dist rel --out npm-packages
npm login
for p in mcle-linux-x64 mcle-linux-arm64 mcle-darwin mcle; do
  npm publish "./npm-packages/$p" --access public
done
```

Then, for each of the four packages, open *Package → Settings → Trusted Publisher → GitHub
Actions*:

| Field | Value |
|---|---|
| Organization or user | `sangmeshcp` |
| Repository | `MCLE` |
| Workflow filename | `release.yml` |
| Environment name | `npm` |
| Allowed actions | include `npm publish` (direct publishing) |

Finally create the GitHub environment `npm` and set the repository variable `PUBLISH_NPM` to
`true`.

## When a registry job fails

The GitHub release and image are already out and stay as they are. Fix the cause and choose
**Re-run failed jobs**: published versions are skipped. Do not use *Re-run all jobs*, which
rebuilds and replaces the release assets.

Registries do not let a version be uploaded twice, and the Go module proxy keeps the first
content it sees for a tag. To correct a published package, release a new version.
