# mcletest

Go test helpers for [MCLE](https://github.com/sangmeshcp/MCLE). The `mcletest` package starts
the emulator and asserts on what it received. The `mcletf` package runs Terraform against it,
for [Terratest and module upgrade tests](../../docs/terraform.md#terratest). Both use only the
standard library; `testcontainers/` is a separate module. Tagged from MCLE 0.2.0 (`mcletf` needs
0.3.0):

```sh
go get github.com/sangmeshcp/MCLE/integrations/go@latest
```

The helpers start the `mcle` binary, so [install it](../../docs/installation.md) too. See
[Test libraries](../../docs/test-libraries.md).
