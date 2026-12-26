# Packages

Each package carries, or goes with, the prebuilt binary of one GitHub release. From 0.2.0 the
[release workflow](../.github/workflows/release.yml) publishes them after the release itself is
verified; [releasing](../docs/releasing.md) has the account setup and the steps.

| Directory | Builds |
|---|---|
| `pypi/` | the `mcle` platform wheels and the `mcle-testing` wheel and sdist |
| `npm/` | `mcle` and its platform packages, and the script that publishes them |
| `go/` | the script that tags the Go modules under `integrations/go` |
| `homebrew/` | a formula generator; the published formula lives in `sangmeshcp/homebrew-mcle` |

To build everything from a release, without publishing:

```sh
TAG=v0.2.0
mkdir -p rel && cd rel
for f in SHA256SUMS mcle-0.2.0-{x86_64,aarch64}-unknown-linux-musl.tar.gz mcle-0.2.0-universal-apple-darwin.tar.gz; do
  curl -fsSLO "https://github.com/sangmeshcp/MCLE/releases/download/$TAG/$f"
done
cd ..
python3 packaging/pypi/build_wheels.py --tag "$TAG" --dist rel --out wheels
python3 packaging/pypi/build_testing.py --tag "$TAG" --out testing    # pip install build
node packaging/npm/build.mjs --tag "$TAG" --dist rel --out npm-packages
sh packaging/homebrew/generate.sh "$TAG" rel/SHA256SUMS >mcle.rb
```

The wheel and npm builders verify every archive against `SHA256SUMS` and stop on a mismatch or
a missing entry.
