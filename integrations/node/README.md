# mcle-testing for Node.js

A test client and Jest, Vitest and `node:test` hooks for
[MCLE](https://github.com/sangmeshcp/MCLE), the local emulator for AWS, Azure, Google Cloud,
OCI and IBM Cloud. ESM and CommonJS, with types; Node 18 or later, Linux or macOS. Not on npm
yet; from a clone:

```sh
(cd integrations/node && npm ci && npm pack)
npm install --save-dev /path/to/MCLE/integrations/node/mcle-testing-0.1.0.tgz
```

`testcontainers/` is a separate package that runs MCLE in a container.

The library uses `MCLE_ENDPOINT` or `MCLE_BIN` if set, else the binary of the `mcle` package
if your project has it, else `mcle` on `PATH`. See
[Test libraries](https://sangmeshcp.github.io/MCLE/test-libraries/#nodejs).

Licensed under Apache-2.0.
