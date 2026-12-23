# MCLE

A local emulator for AWS, Azure, Google Cloud, OCI and IBM Cloud. Official SDKs, CLIs and
Terraform work against it unchanged.

This package installs the prebuilt `mcle` binary for Linux (x86_64 and arm64) and macOS. It
contains no Python code.

```sh
pip install mcle
mcle start                  # listens on localhost:4700
eval "$(mcle env)"          # in another shell: endpoints and test credentials
```

For pytest fixtures, also install `mcle-testing`.

- [Documentation](https://sangmeshcp.github.io/MCLE/)
- [Source and issues](https://github.com/sangmeshcp/MCLE)
- [Changelog](https://github.com/sangmeshcp/MCLE/blob/main/CHANGELOG.md)

Licensed under Apache-2.0.
