# Guidance for coding agents

This page is for coding agents, and for the people who configure them, that test code with
MCLE. Copy the block below into your project's `AGENTS.md`, `CLAUDE.md` or equivalent.

````markdown
## Testing against MCLE

MCLE emulates AWS, Azure, Google Cloud, Oracle Cloud and IBM Cloud on one local port.

- Run tests with `mcle run --strict=L2 --artifacts-dir mcle-report -- <test command>`.
  It starts a fresh emulator on a free port, sets the client variables and stops afterwards.
  Do not hardcode a port or real cloud credentials.
- Exit code 10 means the tests relied on an operation MCLE does not fully emulate. Read
  `mcle-report/report.md`. Do not remove `--strict` to make the run pass: tell the user
  which operation is missing.
- A passing run is not proof that the code works in the real cloud.
- Check what exists before writing code: https://sangmeshcp.github.io/MCLE/coverage/coverage.json
  (`cloud`, `service`, `operation`, `level`). L0 is not implemented, L1 is CRUD only.
- Google Cloud serves gRPC for Firestore, Datastore, Pub/Sub, Secret Manager, KMS, Tasks, Logging, Monitoring,
  Trace and Cloud Storage only. For other services use
  `transport="rest"` (Python), `fallback: true` (Node.js) or the REST clients (Go).
````

## Google Cloud client settings

`mcle run` and `mcle env` set `PUBSUB_EMULATOR_HOST`, `FIRESTORE_EMULATOR_HOST` and
`DATASTORE_EMULATOR_HOST`, which is all those Python clients need, and `STORAGE_EMULATOR_HOST`. Some clients need more than that:

| Client | What to do |
|---|---|
| Python Secret Manager, KMS, Tasks, Logging, Monitoring, Trace | For gRPC, pass a transport with a channel to the emulator, as in [Getting started](getting-started.md#grpc). There is no emulator variable. |
| Node.js `@google-cloud/storage` | Nothing. With the variable set the client leaves out `/storage/v1`, and MCLE accepts those paths (tested with the paths, not with the client). |
| Go `cloud.google.com/go/storage` | Use `storage.NewGRPCClient`, or create the HTTP client with `storage.WithJSONReads()`, as MCLE serves the XML API on `storage.googleapis.com` (under `mcle run --proxy`) and for signed URLs, not for plain paths on the emulator host. |

The [examples](https://github.com/sangmeshcp/MCLE/tree/main/examples) show each of these in
working programs.

## Machine-readable references

| File | Contents |
|---|---|
| [llms.txt](https://sangmeshcp.github.io/MCLE/llms.txt) | An index of the documentation and services |
| [coverage.json](https://sangmeshcp.github.io/MCLE/coverage/coverage.json) | The level of every operation |
| [Known gaps](known-gaps.md) | Every operation at L0 or L1 |
| `GET /_mcle/info` | The services of a running instance |
| `GET /_mcle/report?format=json` | What the running instance has been asked to do |

Inside the repository the same files are `llms.txt` and `coverage/coverage.json`.
`cargo xtask status` regenerates them.
