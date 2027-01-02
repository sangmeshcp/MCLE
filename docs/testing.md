# Testing and CI

MCLE is built to be the cloud in your test suite. It starts in milliseconds, keeps state in
memory, and can be made fully deterministic.

## Running a test suite

`mcle run` starts the emulator on a free port, exports the client settings, runs your command
and stops. The exit code is your command's own:

```sh
mcle run -- pytest tests/
mcle run -- go test ./...
mcle run -- npm test
```

Because each `mcle run` uses its own port and state, parallel CI jobs on one machine don't
interfere.

For pytest, Go and Rust helpers that manage the emulator for you, see
[Test libraries](test-libraries.md).

## SDKs and CLIs with their default endpoints

Most Azure, Google Cloud, OCI and IBM SDKs read no endpoint variable. `mcle run --proxy` gives
your command the HTTPS proxy that `mcle tf` gives Terraform, so they call the cloud's real host
names and still reach MCLE, with no change to your code:

```sh
mcle run --proxy -- pytest tests/
mcle run --proxy -- python app.py
```

The command gets:

- `HTTPS_PROXY`, pointing at a proxy that MCLE runs on the loopback address. Hosts of the
  enabled clouds go to the emulator. Every other host is reached as before, through the proxy
  you already had (`http://` only) or directly.
- A certificate authority made for this run. Its key stays in memory, and the certificates are
  written to a directory only you can read, removed when the command exits. `SSL_CERT_FILE`,
  `REQUESTS_CA_BUNDLE`, `AWS_CA_BUNDLE`, `CURL_CA_BUNDLE`, `GRPC_DEFAULT_SSL_ROOTS_FILE_PATH`,
  `NODE_EXTRA_CA_CERTS` and the Google Cloud and OCI CLI settings name them. Pass `--ca-dir`
  to use a CA that you already trust instead.
- The variables `mcle tf` sets for each cloud's sign-in, such as `GOOGLE_OAUTH_ACCESS_TOKEN`,
  `IC_API_KEY` and `OCI_CONFIG_FILE` (a generated config and key).
- No `AWS_ENDPOINT_URL`: AWS clients use their real host names too.

A client that ignores `HTTPS_PROXY` is not redirected and tries the real cloud, with the dummy
credentials above if it reads them. Check the coverage report for the calls you expect. Node
reads the proxy variables only from version 22.21 and 24, where `NODE_USE_ENV_PROXY`, which
MCLE sets, is supported; some Node SDKs need the proxy set in code. A JVM does not read these
certificate variables: import the CA into a trust store. On macOS, Go uses the keychain.

`--proxy` needs TLS, so it cannot be used with `--no-tls`.

## Coverage report

MCLE records every operation your code calls, along with the fidelity level at which it is
emulated. A test that passes only because MCLE accepted a call it doesn't really emulate is a
gap worth knowing about.

```sh
mcle run --artifacts-dir mcle-report -- pytest tests/
```

`--artifacts-dir` writes these files:

| File | Contents |
|---|---|
| `report.md` | Operations called, by cloud and service, with their fidelity levels. |
| `report.json` | The same data, machine-readable. |
| `report.xml` | JUnit XML, for CI test-result viewers. |
| `state.json` | A snapshot of the emulator state when the command finished. |

`--artifacts on-failure` writes them only when the command fails. `MCLE_ARTIFACTS_DIR` sets
the directory too.

To fail the build on gaps, add `--strict`. MCLE then exits with code `10`:

| Option | Fails when |
|---|---|
| `--strict` or `--strict=L1` | Any operation called is not emulated (L0). |
| `--strict=L2` | Any data-plane operation is emulated only at L1 (CRUD). |

A call that fails because MCLE does not implement it counts as L0, whatever level its operation
has, for example an option it rejects. This includes calls to services MCLE does not have, and
gRPC calls. Errors you inject with fault rules do not count.

A running instance serves the same report at `mcle report --format md|json|junit`.

## Whole applications

[Reference apps](reference-apps.md) show one application per cloud, provisioned by Terraform and
tested end to end.

## Sandboxes

A sandbox is an isolated set of resources inside one emulator. Use one sandbox per test to run
tests in parallel against a shared instance:

```sh
curl -X POST http://localhost:4700/_mcle/sandboxes -d '{"id": "test-42", "ttl": 600}'
```

The response holds the sandbox's `id`, a dedicated `access_key` and an `env` map with the
client variables. To send requests to a sandbox:

- **Any cloud:** add the header `x-mcle-sandbox: <id>`.
- **AWS:** use the sandbox's access key as `AWS_ACCESS_KEY_ID`, with no code changes.
  Credentials that `AssumeRole` returns do not carry the sandbox: requests signed with them go to
  the default sandbox unless they also send the header.

`POST /_mcle/reset` with the header clears only that sandbox. A sandbox with a `ttl` (in
seconds) expires on its own.

## Fault injection

Fault rules make chosen operations fail or slow down, so you can test retries, timeouts and
error handling.

```sh
curl -X POST http://localhost:4700/_mcle/faults -d '[
  {"cloud": "aws", "service": "secretsmanager", "op": "GetSecretValue",
   "error": {"code": "ThrottlingException", "status": 400, "message": "Rate exceeded"},
   "times": 2},
  {"cloud": "gcp", "service": "secretmanager", "latency_ms": 1500}
]'
```

| Field | Meaning |
|---|---|
| `cloud`, `service`, `op`, `resource`, `principal` | What to match. Each is optional and accepts `*` wildcards. |
| `error` | Fail with this `code`, HTTP `status` (default `500`) and `message`, in the cloud's native error format. |
| `latency_ms` | Delay the response. |
| `reset` | `true` closes the connection without answering (HTTP/2 resets the one stream). |
| `truncate_page` | `{"param": "<page-size parameter>", "size": 1}` lowers the page size a list request asks for, so it gets a short page and a continuation token. |
| `lro_error` | The long-running operation the call starts ends `Failed` with this `code` and `message`. |
| `function` | `"timeout"` or `"throttle"`: a function invocation fails this way without running. |
| `broker_down` | `true`: the Kafka broker drops the connection. |
| `times` | Apply the rule this many times, then stop. Without it, the rule applies to every matching request. |

The first matching rule applies. `PUT /_mcle/faults` replaces all rules and `DELETE` clears
them. `--faults <file>` loads rules at startup.

### Short pages

Name the parameter as the request spells it: `MaxResults`, `Limit`, `MaxItems` or `max-keys` on
AWS, `pageSize` or `maxResults` on Google Cloud, `maxresults` or `$top` on Azure, `limit` on OCI
and IBM Cloud. It works for operations that honour that parameter; others answer as usual.

### Long-running operations

`lro_error` applies to Azure Resource Manager operations that MCLE runs as long-running ones
(create, update, delete and actions on many resource types). The resource is still stored, and
resource types that report it show `provisioningState` `Failed`. Google Cloud, OCI and IBM Cloud
operations are answered as finished, so there the rule has no effect.

### Functions

A `function` rule acts in the function runtime, so it also reaches invocations that come from a
queue, stream or event trigger. It matches `op` `Invoke` and `resource` (the function's ARN or
ID); leave `cloud`, `service` and `principal` out. `latency_ms` passes before the failure.
A direct `Invoke` reports either failure as a function error. To get the API's own throttling
response instead, use an `error` rule with status `429`.

### Kafka

`broker_down` rules match only Kafka requests: `op` is the Kafka API name (`Metadata`,
`Produce`, `Fetch`, and so on) and `principal` the SASL user. Without `op`, every request fails,
as when the broker is down. `resource` (a topic) is not matched.

## State snapshots

Export the emulator's state and load it again later to start tests from a known setup:

```sh
mcle state export --file seed.json
mcle start --state-import seed.json
```

Named snapshots are kept in `$XDG_DATA_HOME/mcle/snapshots` (default
`~/.local/share/mcle/snapshots`), readable only by you, so you can return to a known state
between tests:

```sh
mcle state save baseline     # from the running instance `default`, or --name / --url
mcle state load baseline     # replaces all state in that instance
mcle state list
```

Names use letters, digits, `-`, `_` and `.`. Saving under an existing name replaces it.
Snapshots contain secrets and keys in clear text.

To keep state across restarts without saving by hand, use `--state-dir`
([Persistence](configuration.md#persistence)).

Snapshots are versioned. A snapshot from an older MCLE release loads in newer releases
([decision 0006](decisions/0006-persistence-snapshots.md)).

## Deterministic runs

`--seed` fixes generated identifiers and `--clock fixed:<time>` freezes time. Together, they
make identical runs produce identical responses, which suits snapshot and golden-file tests:

```sh
mcle run --seed 1 --clock fixed:2030-01-01T00:00:00Z -- pytest tests/
```

## GitHub Actions

The `action` directory of the MCLE repository holds `setup-mcle`. It installs a release
(checked against its checksums), starts it in the background on free ports, waits for it, and
exports the variables `mcle env` prints to the following steps. The `action/report` step adds
the coverage report to the job summary, uploads it and stops the instance. Pin both actions to
a commit SHA.

```yaml
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: sangmeshcp/MCLE/action@main
        with:
          version: v0.3.0
      - run: pytest tests/
      - uses: sangmeshcp/MCLE/action/report@main
        if: always()
        with:
          strict: L1
```

| `setup-mcle` input | Default | Meaning |
|---|---|---|
| `version` | `latest` | Release tag. |
| `port` | `0` | HTTP port; `0` picks free ports, the wire protocols included. |
| `args` | | Extra `mcle start` flags, such as `--clouds aws --iam enforce`. |
| `timeout` | `30` | Seconds to wait for readiness. |

The `endpoint` output holds the URL. `action/report` takes `strict` (`L1`, `L2` or empty) and
`artifact-name` (empty skips the upload); give each job of a matrix its own name. The runner
must be Linux or macOS.

## Other CI systems

Each of these starts MCLE either as a service container or as a background process. The
background form runs
[`integrations/mcle-ci.sh`](https://github.com/sangmeshcp/MCLE/blob/main/integrations/mcle-ci.sh),
which you can also use in any other shell-based CI:

```sh
curl -fsSLO https://raw.githubusercontent.com/sangmeshcp/MCLE/main/integrations/mcle-ci.sh
MCLE_CI_VERSION=v0.3.0 sh mcle-ci.sh start
. .mcle-ci/env.sh
pytest tests/
MCLE_CI_STRICT=L1 sh mcle-ci.sh report mcle-report   # exit code 10 on coverage gaps
sh mcle-ci.sh stop
```

| CI system | What to use |
|---|---|
| GitLab CI | [`integrations/gitlab/mcle.gitlab-ci.yml`](https://github.com/sangmeshcp/MCLE/blob/main/integrations/gitlab/mcle.gitlab-ci.yml): `include:` it and `extends:` `.mcle-service` or `.mcle-binary`. |
| CircleCI | [`integrations/circleci`](https://github.com/sangmeshcp/MCLE/tree/main/integrations/circleci): orb source (paste it into your config; it is not in the orb registry) and a secondary-container example. |
| Buildkite | [`integrations/buildkite`](https://github.com/sangmeshcp/MCLE/tree/main/integrations/buildkite): a plugin to vendor. Copy the directory to `.buildkite/plugins/mcle` and add `plugins: [{ ./.buildkite/plugins/mcle: { version: v0.3.0 } }]` to a command step. |
| Jenkins | [`integrations/jenkins`](https://github.com/sangmeshcp/MCLE/tree/main/integrations/jenkins): a shared library with `withMcle { }`. Not yet run on a Jenkins controller. |
| Tekton | [`integrations/tekton`](https://github.com/sangmeshcp/MCLE/tree/main/integrations/tekton): a `Task`. Not yet run on a Tekton cluster. |

For build tools there is a [Gradle plugin](https://github.com/sangmeshcp/MCLE/tree/main/integrations/gradle),
[Bazel rules](https://github.com/sangmeshcp/MCLE/tree/main/integrations/bazel) and
[recipes](https://github.com/sangmeshcp/MCLE/tree/main/examples/build-tools) for Make, Just,
Turborepo, Nx, Pants and Buck2.

To run MCLE as a service container yourself, use the image with `--public-host` set to the
service alias ([Installation](installation.md#container-image)). A job can fetch its client
variables from `http://<alias>:4700/_mcle/env?format=sh` and the CA certificate from
`/_mcle/ca.pem`.
