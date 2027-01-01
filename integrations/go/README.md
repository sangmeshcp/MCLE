# mcletest

Go test helpers for [MCLE](https://github.com/sangmeshcp/MCLE). The `mcletest` package starts
the emulator and asserts on what it received. The `mcletf` package runs Terraform against it,
for [Terratest and module upgrade tests](../../docs/terraform.md#terratest). Both use only the
standard library; `testcontainers/` is a separate module. Tagged from MCLE 0.2.0:

```sh
go get github.com/sangmeshcp/MCLE/integrations/go@latest
```

`mcletf` comes with 0.3.0. Until that is released, `@latest` does not have it: use a clone of this
repository, as described in [Test libraries](../../docs/test-libraries.md), and a `mcle` built from it.

The helpers start the `mcle` binary, so [install it](../../docs/installation.md) too. See
[Test libraries](../../docs/test-libraries.md).
