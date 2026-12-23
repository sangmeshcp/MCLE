# MCLE

A local emulator for AWS, Azure, Google Cloud, OCI and IBM Cloud. Official SDKs, CLIs and
Terraform work against it unchanged.

This package runs the prebuilt `mcle` binary on Linux (x64 and arm64) and macOS. The binary
comes from an optional dependency for your platform, so do not install with `--omit=optional`.

```sh
npx mcle start              # listens on localhost:4700
npm install -g mcle         # or install the command
eval "$(mcle env)"          # in another shell: endpoints and test credentials
```

- [Documentation](https://sangmeshcp.github.io/MCLE/)
- [Source and issues](https://github.com/sangmeshcp/MCLE)
- [Changelog](https://github.com/sangmeshcp/MCLE/blob/main/CHANGELOG.md)

Licensed under Apache-2.0.
