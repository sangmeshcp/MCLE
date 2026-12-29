# MCLE Gradle plugin

Starts a private MCLE for a build, gives it to the tasks that need it and stops it when the
build ends. Not on the Gradle Plugin Portal: include it from a clone. Tried with Gradle 8.14
through an `Exec` task ([sample](sample/build.gradle)); **not yet run with a `Test` task or with
the configuration cache.**

```groovy
// settings.gradle
pluginManagement {
    includeBuild 'path/to/MCLE/integrations/gradle'
}

// build.gradle
plugins {
    id 'java'
    id 'io.github.sangmeshcp.mcle'
}

mcle {
    args = ['--iam', 'enforce']   // extra `mcle start` flags
}
```

Every `Test` task then runs with the settings of `mcle env` (`AWS_ENDPOINT_URL` and the rest).
`mcle { tests = false }` turns that off; `mcle.use(task)` gives them to an `Exec` or `JavaExec`
task. The `mcle` binary comes from `mcle { binary = ... }`, `MCLE_BIN` or `PATH`;
`MCLE_ENDPOINT` shares a running server instead. Linux and macOS.

For assertions on messages, mail and coverage inside a test, use
[mcle-testing](../java/README.md).
