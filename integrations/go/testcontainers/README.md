# mcletc

Runs MCLE with Testcontainers for Go and returns an `mcletest` client. Needs Docker. From MCLE
0.2.0:

```sh
go get github.com/sangmeshcp/MCLE/integrations/go/testcontainers@latest
```

Call `mcletc.Start(t, "ghcr.io/sangmeshcp/mcle:<version>")`. See
[Test libraries](../../../docs/test-libraries.md).
