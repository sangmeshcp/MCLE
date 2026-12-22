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
- `--strict` misses calls to some services MCLE does not model, because another service
  answers them (on AWS, usually S3 with `404 NoSuchBucket`). If the report shows S3
  operations your code never makes, the service you called is not emulated.
- Check what exists before writing code: https://sangmeshcp.github.io/MCLE/coverage/coverage.json
  (`cloud`, `service`, `operation`, `level`). L0 is not implemented, L1 is CRUD only.
- Google Cloud is REST only. Use `transport="rest"` (Python), `fallback: true` (Node.js) or
  the REST clients (Go). gRPC fails.
````

## Google Cloud client settings

`mcle run` and `mcle env` set `PUBSUB_EMULATOR_HOST` and `STORAGE_EMULATOR_HOST`. Some
clients need more than that:

| Client | What to do |
|---|---|
| Python `google-cloud-pubsub` | Remove `PUBSUB_EMULATOR_HOST` from the environment and pass `transport="rest"` with `api_endpoint`. With the variable set, the client opens a gRPC channel. |
| Node.js `@google-cloud/storage` | Remove `STORAGE_EMULATOR_HOST` and pass `apiEndpoint`. With the variable set, the client leaves out `/storage/v1`. |
| Go `cloud.google.com/go/storage` | Create the client with `storage.WithJSONReads()`. MCLE does not serve the XML API on the emulator host. |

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
