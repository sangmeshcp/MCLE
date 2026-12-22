# Package wrappers

Sources for Homebrew, PyPI and npm packages that only carry the prebuilt release binary.
**None of them is published**: there is no tap repository and no registry account yet, and the
release workflow does not run these scripts. The package names are not reserved.

All three start from the assets of one release, in one directory:

```sh
TAG=v0.1.0
mkdir -p rel && cd rel
for f in SHA256SUMS mcle-0.1.0-{x86_64,aarch64}-unknown-linux-musl.tar.gz mcle-0.1.0-universal-apple-darwin.tar.gz; do
  curl -fsSLO "https://github.com/sangmeshcp/MCLE/releases/download/$TAG/$f"
done
cd ..
sh packaging/homebrew/generate.sh "$TAG" rel/SHA256SUMS >mcle.rb
python3 packaging/pypi/build_wheels.py --tag "$TAG" --dist rel --out wheels
node packaging/npm/build.mjs --tag "$TAG" --dist rel --out npm-packages
```

The wheel and npm builders verify every archive against `SHA256SUMS` and stop on a mismatch or
a missing entry.
