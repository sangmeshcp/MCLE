# mcle-testing for Java

A JUnit 5 extension and test client for [MCLE](https://github.com/sangmeshcp/MCLE), the local
emulator for AWS, Azure, Google Cloud, OCI and IBM Cloud. Java 11 or later, Linux or macOS.
Not on Maven Central yet; from a clone:

```sh
mvn -f integrations/java/pom.xml install -DskipTests
```

Then depend on `io.github.sangmeshcp:mcle-testing:0.1.0` with test scope.
`mcle-testing-testcontainers` runs MCLE in a container instead.

The library finds the `mcle` binary on `PATH`, or uses `MCLE_BIN` or `MCLE_ENDPOINT`. See
[Test libraries](https://sangmeshcp.github.io/MCLE/test-libraries/#java).

Licensed under Apache-2.0.
