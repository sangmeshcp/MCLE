# MCLE in Jenkins pipelines

A [shared library](https://www.jenkins.io/doc/book/pipeline/shared-libraries/) with one step,
`withMcle`. **Not yet run on a Jenkins controller.** Its script is tested with stand-ins for the
pipeline steps it uses ([test](test/build.gradle)).

Add the library under *Manage Jenkins > System > Global Pipeline Libraries*: Git repository
`https://github.com/sangmeshcp/MCLE`, library path `integrations/jenkins` (the *Library Path*
field of the Git retrieval method). Then:

```groovy
@Library('mcle') _

node('linux') {
    checkout scm
    withMcle(strict: 'L1') {
        sh 'pytest tests'
    }
}
```

In a declarative pipeline, call it inside a `script` block.

The block runs with `AWS_ENDPOINT_URL` and the other settings of `mcle env`. Afterwards a report
is written to `mcle-report/`, archived, and the instance is stopped. With `strict`, a run that
used an operation below that level fails.

| Option | Default | Meaning |
|---|---|---|
| `version` | `latest` | MCLE release tag |
| `args` | none | extra `mcle start` flags |
| `strict` | off | `L1` or `L2` |
| `ref` | `main` | git ref the scripts are downloaded from |
| `artifacts` | `true` | archive the report |

The agent needs a POSIX shell, `curl` and `tar`.
