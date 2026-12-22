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

`--artifacts on-failure` writes them only when the command fails.

To fail the build on gaps, add `--strict`. MCLE then exits with code `10`:

| Option | Fails when |
|---|---|
| `--strict` or `--strict=L1` | Any operation called is not emulated (L0). |
| `--strict=L2` | Any data-plane operation is emulated only at L1 (CRUD). |

A call that fails because MCLE does not implement it counts as L0, whatever level its operation
has, for example an option it rejects. This includes calls to services MCLE does not have, and
gRPC calls. Errors you inject with fault rules do not count.

A running instance serves the same report at `mcle report --format md|json|junit`.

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
| `times` | Apply the rule this many times, then stop. Without it, the rule applies to every matching request. |

The first matching rule applies. `PUT /_mcle/faults` replaces all rules and `DELETE` clears
them. `--faults <file>` loads rules at startup.

## State snapshots

Export the emulator's state and load it again later to start tests from a known setup:

```sh
mcle state export --file seed.json
mcle start --state-import seed.json
```

Snapshots are versioned. A snapshot from an older MCLE release loads in newer releases
([decision 0006](decisions/0006-persistence-snapshots.md)).

## Deterministic runs

`--seed` fixes generated identifiers and `--clock fixed:<time>` freezes time. Together, they
make identical runs produce identical responses, which suits snapshot and golden-file tests:

```sh
mcle run --seed 1 --clock fixed:2030-01-01T00:00:00Z -- pytest tests/
```

## GitHub Actions

```yaml
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Install MCLE
        run: |
          curl -fsSL https://github.com/sangmeshcp/MCLE/releases/download/v0.1.0/mcle-0.1.0-x86_64-unknown-linux-musl.tar.gz \
            | sudo tar -xz --strip-components=1 -C /usr/local/bin --wildcards '*/mcle'
      - name: Test
        run: mcle run --strict --artifacts-dir mcle-report -- pytest tests/
      - uses: actions/upload-artifact@v4
        if: always()
        with:
          name: mcle-report
          path: mcle-report
```

To run MCLE as a service container instead, use the image with `--public-host` set to the
service alias ([Installation](installation.md#container-image)), and `mcle wait` to block
until it is ready.
