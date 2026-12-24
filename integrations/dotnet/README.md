# Mcle.Testing for .NET

A test fixture and client for [MCLE](https://github.com/sangmeshcp/MCLE), the local emulator
for AWS, Azure, Google Cloud, OCI and IBM Cloud. .NET 8, Linux or macOS. Not on NuGet yet;
from a clone, reference the project:

```sh
dotnet add reference /path/to/MCLE/integrations/dotnet/Mcle.Testing
```

`Mcle.Testing.Testcontainers` runs MCLE in a container instead.

The library finds the `mcle` binary on `PATH`, or uses `MCLE_BIN` or `MCLE_ENDPOINT`. See
[Test libraries](https://sangmeshcp.github.io/MCLE/test-libraries/#net).

Licensed under Apache-2.0.
