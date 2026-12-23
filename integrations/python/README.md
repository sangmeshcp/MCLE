# mcle-testing

pytest fixtures and a test client for [MCLE](https://github.com/sangmeshcp/MCLE), the local
emulator for AWS, Azure, Google Cloud, OCI and IBM Cloud. On PyPI from MCLE 0.2.0:

```sh
pip install mcle mcle-testing
```

`mcle` is the emulator itself; `mcle-testing` finds it on `PATH`, or uses `MCLE_BIN`,
`MCLE_ENDPOINT` or a container image. See
[Test libraries](https://sangmeshcp.github.io/MCLE/test-libraries/) for the fixtures.

Licensed under Apache-2.0.
