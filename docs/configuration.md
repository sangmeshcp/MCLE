# Configuration

Each setting can be passed as a flag or an environment variable. A flag takes precedence over
its variable. `mcle start`, `mcle run` and `mcle tf` share the server settings below.
Settings for individual services, such as the Kafka, AMQP, registry and DNS servers, are
described with each service under [Services](services/index.md).

## Server settings

| Flag | Environment variable | Default | Description |
|---|---|---|---|
| `--bind` | `MCLE_BIND` | `127.0.0.1` | Address to listen on. The container image sets `0.0.0.0`. |
| `--compat` | `MCLE_COMPAT` | — | `localstack`: `start` listens on `4566` and `/_localstack/health` is served (see [Migrating from LocalStack](migrating-from-localstack.md)). |
| `--port` | `MCLE_PORT` | `4700` (`start`); a free port (`run`, `tf`) | Port for HTTP and HTTPS. `0` picks a free port. |
| `--port-file` | `MCLE_PORT_FILE` | — | Once listening, write `{"http": <port>, "url": ..., "kafka": <port>, "amqp": <port>, "registry": <port>, "dns": <port>}` to this file. |
| `--public-host` | `MCLE_PUBLIC_HOST` | `localhost` | Hostname used in URLs MCLE generates, such as a Compose or CI service alias. |
| `--clouds` | `MCLE_CLOUDS` | all compiled in | Comma-separated clouds to enable: `aws,azure,gcp,oci,ibm`. |
| `--iam` | `MCLE_IAM` | `audit` | Access control mode: `off`, `audit` or `enforce` (see [IAM](#iam)). |
| | `MCLE_VERIFY_SIGNATURES` | off | `1` refuses wrong signatures made with keys MCLE knows (see [Identity](identity.md#signature-verification)). |
| `--seed` | `MCLE_SEED` | `0` | Seed for generated IDs. The same seed and the same calls give the same IDs. |
| `--clock` | `MCLE_CLOCK` | `real` | `real`, or `fixed:<RFC 3339 time>` to freeze time. |
| `--lro-delay-ms` | `MCLE_LRO_DELAY_MS` | `0` | How long long-running operations stay in progress, to exercise client polling. |
| `--functions` | `MCLE_FUNCTIONS` | `auto` | How functions run: `auto`, `container`, `process` or `mock`. |
| `--state-import` | `MCLE_STATE_IMPORT` | — | Load a state snapshot at startup (see [State snapshots](testing.md#state-snapshots)). |
| `--state-dir` | `MCLE_STATE_DIR` | — | Keep state in this directory across restarts (see [Persistence](#persistence)). |
| `--state-interval-ms` | `MCLE_STATE_INTERVAL_MS` | `5000` | Pause between saves to `--state-dir`. Minimum `10`. |
| `--init-on-restore` | `MCLE_INIT_ON_RESTORE` | off | Run `--state-import`, `--seed-file` and `--init-dir` even when `--state-dir` restored state. |
| `--faults` | `MCLE_FAULTS` | — | JSON file of fault rules to load at startup (see [Fault injection](testing.md#fault-injection)). |
| `--log-format` | `MCLE_LOG_FORMAT` | `text` | `text` or `json`. |
| `--no-tls` | `MCLE_NO_TLS` | off | Serve plain HTTP only. |
| `--ca-dir` | `MCLE_CA_DIR` | `$XDG_DATA_HOME/mcle/ca` or `~/.local/share/mcle/ca` | Where the local certificate authority is kept. |
| `--kafka-port` | `MCLE_KAFKA_PORT` | `9092` (`start`); a free port (`run`, `tf`, `--port 0`) | Port for the Kafka protocol. `0` picks a free port. |
| `--no-kafka` | `MCLE_NO_KAFKA` | off | Do not serve the Kafka protocol. |
| `--amqp-port` | `MCLE_AMQP_PORT` | `5672` (`start`); a free port (`run`, `tf`, `--port 0`) | Port for AMQP 1.0 (Event Hubs and Service Bus). `0` picks a free port. |
| `--no-amqp` | `MCLE_NO_AMQP` | off | Do not serve AMQP. |
| `--registry-port` | `MCLE_REGISTRY_PORT` | `5000` (`start`); a free port (`run`, `tf`, `--port 0`) | Port for the container registry (OCI distribution API). `0` picks a free port. |
| `--no-registry` | `MCLE_NO_REGISTRY` | off | Do not serve the container registry. |
| `--dns-port` | `MCLE_DNS_PORT` | `5353` (`start`); a free port (`run`, `tf`, `--port 0`) | UDP and TCP port for the DNS server. `0` picks a free port. |
| `--no-dns` | `MCLE_NO_DNS` | off | Do not serve DNS. |
| `--otlp-endpoint` | `MCLE_OTLP_ENDPOINT` | — | Export ingested logs, metrics and traces over OTLP/HTTP (JSON) to this `http://` collector (see [Logs, metrics and alarms](services/telemetry.md#logs-metrics-and-alarms)). |
| `--sidecars` | `MCLE_SIDECARS` | off | Container CLI that runs database servers, and from 0.3.0 also functions and containers (see [Databases](services/databases.md#databases-and-caches)). |
| `--kubernetes` | `MCLE_KUBERNETES` | off | Real clusters as privileged containers; needs `--sidecars`. From 0.3.0 (see [Kubernetes](services/kubernetes.md)). |
| `--seed-file` | `MCLE_SEED_FILE` | — | Create the resources of a seed file at startup (see [Seed files](seeding.md)). |
| `--init-dir` | `MCLE_INIT_DIR` | — | Run the files of a directory, in sorted order, once listening (see [Init hooks](migrating-from-localstack.md#init-hooks)). |
| — | `MCLE_AI_URL` | — | Local OpenAI-compatible server for model calls, with `MCLE_AI_MODEL_MAP`, `MCLE_AI_API_KEY`, `MCLE_AI_ALLOW_REMOTE` and `MCLE_AI_CAPTURE` (see [Model APIs](services/ai.md#a-local-server)). |

## Background instances

`mcle start -d` takes the server settings above, plus:

| Flag | Default | Description |
|---|---|---|
| `-d`, `--detach` | off | Run in the background and return once ready. |
| `--name` | `default` | Instance name, used by `stop`, `status`, `logs`, `exec` and `inspect`. |
| `--wait-timeout` | `60` | Seconds to wait for readiness before giving up (exit code `4`). |

Each instance keeps its process ID, ports, client variables and log in
`$XDG_DATA_HOME/mcle/run/<name>/` (default `~/.local/share/mcle/run/<name>/`), readable only
by you. `mcle stop` signals a process only when its command line shows it is that instance, so
state left behind by a crash never affects a process that reused the ID. `mcle status` exits
`0` only when the instance answers; `--json` prints its state and ports.

`mcle exec` and `mcle inspect` choose their instance in this order: `--url`, `--name`,
`MCLE_ENDPOINT`, the running instance `default`, then `http://localhost:4700`.

## Other commands

`mcle run` and `mcle tf` add coverage settings ([Testing and CI](testing.md)). `mcle run --proxy`
adds the HTTPS proxy and a temporary CA ([details](testing.md#sdks-and-clis-with-their-default-endpoints)). `mcle tf` also
adds Terraform settings ([Terraform](terraform.md)).

The client commands (`mcle env`, `wait`, `healthcheck`, `report`) find a running instance
through `--url` or `MCLE_ENDPOINT` (default `http://localhost:4700`).

## Persistence

State is kept in memory and lost when MCLE stops, unless you name a directory:

```sh
mcle start -d --state-dir ~/.mcle-state
```

MCLE loads the directory at start, saves it at shutdown (`Ctrl-C`, `SIGTERM` or `mcle stop`)
and, while running, again after each `--state-interval-ms` when something changed. Nothing is
written while nothing changes. Without the option, persistence adds no cost.

**Crashes.** A save writes a temporary file, forces it to disk and renames it over
`state.json`, so a killed process leaves a complete file. It loses at most the changes made
since the last finished save began: one interval plus the time of up to two saves. The save before is kept as `state.json.prev`. If
`state.json` cannot be read, MCLE warns, moves it to `state.json.corrupt` and loads the
previous one. If neither can be read, or the file is in a newer format, MCLE does not start,
so that nothing is overwritten.

**One instance per directory.** A second instance on the same directory fails to start (exit
code `2`). The operating system releases the lock when the process ends, however it ends. Do
not share a directory over a network file system that does not support file locks.

**Secrets.** The files hold secret values, keys and object contents unencrypted. Files are
created with mode `0600`, and directories MCLE creates with mode `0700`. An existing
directory keeps its own mode. The same applies to named snapshots and exported files.

**Seeds and init hooks.** When the directory restores any resource, `--state-import`,
`--seed-file` and `--init-dir` (scripts included) are skipped, so that they do not overwrite
or duplicate what you changed. Pass `--init-on-restore` to run them anyway. They run again
after a reset left the state empty, and `POST /_mcle/reset?init=1` runs them on request.
Nothing is saved until they have finished, so a start that fails part way is repeated in full.

**Large states.** A save copies the key index while holding the store's lock, then serializes
and writes in the background. The whole file is rewritten on every save that has a change, so
with hundreds of megabytes of state, raise the interval. The file is built in memory before it
is written.

Measured with a release build on 4 cores, saving every second while a client created and read
secrets:

| State | Added to the slowest request | Longest lock | One save |
|---|---|---|---|
| 100,000 entries, 109 MB | about 20 ms (99th percentile 5 ms, from 2 ms) | 26 ms | 0.3 s |
| 2,000 entries, 204 MB | about 10 ms (99th percentile unchanged) | 2 ms | 0.5 s |

### What is saved

Resources and their data in every sandbox, long-running operations, the sandbox list with
access keys, the position of the ID generator (a restored instance never reissues an ID),
and, with `--clock fixed:`, the current time.

### What is not saved

| Not saved | After a restart |
|---|---|
| Fault rules, the IAM mode set through the API, IAM explain history | Pass `--faults` and `--iam` again. |
| Coverage report, `/_mcle/requests`, `/_mcle/invocations`, dead letters of the event bus | They start empty. |
| Kafka group membership | Consumers rejoin. Committed offsets are saved. |
| Service Bus message locks and open AMQP links | Locked messages are delivered again when their lock expires. |
| Function processes, warm workers, asynchronous invocations in progress | Function code and settings are saved; invocations in progress are lost. |
| Events between services still on the event bus | They are normally delivered within milliseconds; one in progress is lost. |
| Database and cache sidecars (`--sidecars`) | The containers and the data inside them are removed at shutdown; only the resource records remain. |
| Signing keys and certificates issued per process (such as IBM IAM tokens) | Clients request new tokens. The CA in `--ca-dir` is kept separately. |

Lambda event source mappings are polled again, Cloud Tasks are dispatched again and
unfinished push deliveries (Pub/Sub, SNS, Event Grid, OCI Notifications, IBM Event
Notifications) are sent again, with their retries starting over, as soon as the state is
loaded. So are unfinished CloudFormation and ARM deployment operations and running workflow
executions (Step Functions, Google Workflows). A request that was on the wire when the state
was saved can arrive twice.

Saved timestamps are not shifted. With the real clock, timeouts and expiries that passed
while MCLE was stopped take effect at once.

## HTTPS

The same port serves HTTP and HTTPS. MCLE creates a local certificate authority on first start
and issues certificates for any hostname a client asks for, using TLS SNI. A client can then
connect to a real cloud hostname, such as `management.azure.com`, routed to the emulator.

The CA's private key never leaves `--ca-dir`. To trust the CA:

- `mcle env` and `mcle run` point the common trust variables at a bundle of the system roots
  plus the MCLE CA: `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`,
  `AWS_CA_BUNDLE` and `CURL_CA_BUNDLE`.
- `mcle ca export --out mcle-ca.pem` writes the CA certificate for anything else, such as a
  JVM trust store or the macOS keychain.
- `GET /_mcle/ca.pem` serves the same certificate from a running instance.

`mcle env` also exports `MCLE_CA_CERT`, the path of the certificate, for your own scripts.

The Azure identity libraries require HTTPS. Use `--no-tls` only when no client needs it.

## IAM

Each cloud's own policy language is evaluated: AWS IAM policies, Azure RBAC role assignments,
Google Cloud IAM policies, OCI policy statements and IBM IAM access policies.

| Mode | Behavior |
|---|---|
| `off` | Requests are not evaluated. |
| `audit` (default) | Requests are evaluated and every decision is recorded, but nothing is denied. Use it to find out which permissions your code needs. |
| `enforce` | Requests that policy does not allow are denied with the cloud's native access-denied error. |

Every response carries the cloud's usual request ID header, such as `x-amzn-RequestId` or
`x-ms-request-id`. To see why a request was allowed or denied, look up its ID:

```sh
mcle iam explain --request-id <id>
# or
curl "http://localhost:4700/_mcle/iam/explain?request_id=<id>"
```

`mcle iam mode enforce` switches the mode of a running instance.

An operation that needs several permissions (a copy, a batch, handing a role to a service) is
judged on each: see [Permissions per operation](permissions.md).

In `enforce` mode each cloud denies a request with its own error:

| Cloud | Status | Error |
|---|---|---|
| AWS | 403 | `AccessDenied` (query and XML protocols, S3) or `AccessDeniedException` (JSON protocols) |
| Azure | 403 | `AuthorizationFailed` |
| Google Cloud | 403 | `PERMISSION_DENIED`, with an `IAM_PERMISSION_DENIED` error detail |
| OCI | 404 | `NotAuthorizedOrNotFound` |
| IBM Cloud | 403 | `forbidden` (`AccessDenied` for Cloud Object Storage) |

On AWS, the resource policies of S3 buckets, SQS queues, SNS topics, KMS keys and Secrets
Manager secrets are evaluated with the caller's identity policies.

Guardrails and conditions are evaluated too:

| Cloud | Evaluated |
|---|---|
| AWS | Service control policies (AWS Organizations), permissions boundaries, session policies and session tags |
| Azure | Deny assignments (`DenyAssignmentAuthorizationFailed`), and ABAC conditions on role and deny assignments, including blob container and path conditions |
| Google Cloud | IAM conditions (a CEL subset) on version 3 policies, and IAM v2 deny policies on projects |
| OCI | Dynamic-group matching rules for instance and resource principals, and `where` clauses with request, target and tag variables |
| IBM Cloud | Context-based restrictions: rules allow a request only from an IP in one of their network zones |

The caller's IP, used by IBM context-based restrictions, is the first `X-Forwarded-For` hop,
or else the connection's address. Set the header to test a call from a particular network.

The decision records describe how each cloud is evaluated:

- AWS: [0010](decisions/0010-aws-iam-evaluation.md)
- Azure: [0011](decisions/0011-azure-rbac.md)
- Google Cloud: [0012](decisions/0012-gcp-iam.md)
- OCI: [0013](decisions/0013-oci-iam.md)
- IBM Cloud: [0014](decisions/0014-ibm-iam.md)
- Enforcement and resource policies: [0025](decisions/0025-iam-enforce.md)
- Guardrails and conditions: [0026](decisions/0026-iam-guardrails.md)

## AWS accounts

Requests act in account `000000000000`. An access key id of exactly 12 digits, with any secret,
acts in that account instead, so two such keys see separate resources:

```sh
AWS_ACCESS_KEY_ID=111111111111 aws sqs create-queue --queue-name jobs
```

Keys created with IAM and `AssumeRole` credentials keep the account they were issued in.

## Determinism

Use `--seed` and `--clock fixed:...` together for reproducible tests. Generated IDs, ARNs,
OCIDs, ETags and timestamps then repeat exactly from run to run:

```sh
mcle start --seed 42 --clock fixed:2030-01-01T00:00:00Z
```

## Management API

A running instance has a management API under `/_mcle`. Except for `ready`, `health`,
`ca.pem` and `env`, the requests act on the sandbox named in the `x-mcle-sandbox` header, or
on the default sandbox ([Sandboxes](testing.md#sandboxes)).

| Method and path | Purpose |
|---|---|
| `GET /_mcle/health` | Liveness. |
| `GET /_mcle/ready` | `200` once the emulator accepts requests and the seed file and init scripts have finished, `503` before. |
| `GET /_mcle/info` | Enabled clouds, services with their fidelity levels, and settings. |
| `GET /_mcle/env?format=sh\|json&cloud=<cloud>` | The variables `mcle env` prints. |
| `GET /_mcle/ca.pem` | The local CA certificate. |
| `POST /_mcle/reset` | Delete all resources (in the sandbox, or everywhere). |
| `POST /_mcle/reset?init=1` | The same, then run the startup seed files and init hooks again (see [Seeding](#seeding-and-resetting)). |
| `POST /_mcle/seed` | Apply a seed document (JSON or YAML) to the sandbox. |
| `GET /_mcle/requests` | Recent API calls (see [Inspection](#inspection)). |
| `GET /_mcle/messages` | Contents of queues, subscriptions and streams, without consuming them. |
| `GET /_mcle/invocations` | Function calls with payloads, results and errors. |
| `GET /_mcle/mailbox` | Email and SMS the emulator captured and did not send ([Email and SMS](services/mail.md)). `DELETE` clears them. |
| `GET /_mcle/state/export`, `POST /_mcle/state/import` | Export or import a state snapshot. |
| `POST /_mcle/sandboxes`, `GET /_mcle/sandboxes`, `DELETE /_mcle/sandboxes/<id>` | Manage sandboxes. |
| `GET`, `POST`, `PUT`, `DELETE /_mcle/faults` | Read, add, replace or clear fault rules. |
| `GET`, `POST`, `DELETE /_mcle/ai/rules` | Scripted model replies ([Model APIs](services/ai.md)). |
| `GET`, `DELETE /_mcle/ai/calls` | The model requests captured for assertions. |
| `GET /_mcle/report?format=md\|json\|junit` | Coverage report. |
| `GET /_mcle/lro`, `GET /_mcle/lro/<id>` | Long-running operations. |
| `POST /_mcle/iam/mode` | Change the IAM mode, for example `{"mode": "enforce"}`. |
| `POST /_mcle/clock/advance` | Move a `fixed:` clock forward, for example `{"ms": 60000}`. `{"ms": 0}` reads the time. With the real clock a move is refused (`409`; in 0.2.0 it did nothing). |
| `GET /_mcle/dlq` | Events between services that could not be delivered. |
| `GET /_mcle/iam/explain?request_id=<id>` | The IAM decision for a request. |

### Seeding and resetting

`POST /_mcle/seed` takes the same document as `--seed-file` ([Seed files](seeding.md)). It cannot
name local files, and its `requests` cannot call `/_mcle`:

```sh
curl --data-binary @mcle.seed.yaml http://localhost:4700/_mcle/seed
```

With `--state-dir`, see [Persistence](#persistence) for when startup seeds run.

`POST /_mcle/reset?init=1` without a sandbox header resets everything, then repeats
`--state-import`, `--seed-file` and `--init-dir`, including its shell scripts. With the header
it resets one sandbox and applies only the declarative seeds to it. State snapshots and shell
scripts are listed under `init.skipped`, because they cannot be confined to a sandbox.

### Inspection

`GET /_mcle/requests` returns the sandbox's newest calls, oldest first, each with `time`,
`request_id`, `cloud`, `service`, `op`, `level`, `status`, `outcome`, `principal`, `resource`
and `duration_ms`. Filter with `cloud`, `service`, `op`, `level`, `status`, `outcome`,
`principal` or `request_id`; `limit` defaults to 100. MCLE keeps the last 5000 calls across
all sandboxes. It records no bodies, headers, query strings, credentials or secret values.
Calls on the Kafka, AMQP, registry and DNS ports are not recorded.

```sh
mcle inspect requests --service sqs
mcle inspect requests --sandbox "$MCLE_SANDBOX" --json
```

Without a sandbox header this shows the default sandbox only.

`GET /_mcle/messages` reads queues (SQS, Azure Queue Storage, Service Bus, Pub/Sub
subscriptions, OCI Queue) and streams (Kinesis, Kafka and Event Hubs, OCI Streaming). Reading
consumes nothing: visibility timeouts, receive counts, consumer offsets and acknowledgements
stay as they are. Each row has `cloud`, `service`, `kind`, `name`, `id`, `body`,
`body_encoding` (`utf-8` or `base64`), `attributes` and `time`; queue rows add `state`
(`visible`, `in_flight` or `delayed`) and `receives`, stream rows add `partition` and `offset`.
Topics keep no messages, so look at the queue or subscription they deliver to. Cloud Tasks
queues are not listed.

`GET /_mcle/invocations` lists Lambda, Cloud Functions, Azure Functions, OCI Functions and
Code Engine function calls: `name`, `function`, `request_id`, `time`, `payload`, `result`,
`error`, `logs` and `duration_ms`. The last 200 calls are kept, up to 64 KiB of each field.

Both filter with `cloud`, `service`, `name` and `limit` (default 100; for messages, per queue
or stream), return at most 1000 rows, and are cleared or emptied by `reset`. **Message bodies,
payloads, results and function logs are returned as stored**, so they hold whatever your code
sent or printed. Secrets, KMS keys and function environment variables are never included.
Credential headers (`Authorization`, cookies, API keys, tokens and the like) and signature
query parameters in captured HTTP events and responses read `redacted`; the function still
receives them. Credentials in a message or request body are not detected. `name` is the function's id for OCI Functions and Code Engine.

```sh
mcle inspect messages --service sqs --resource jobs
mcle inspect invocations --json
mcle logs fn my-function            # what it wrote, per call; --follow keeps watching
```

`mcle logs fn` takes a function's name, ARN or ID, and `--cloud` when two clouds have the same
name. It reads the calls the running instance keeps: the newest 200 across all functions, at most
64 KiB of log each, listed when each call ends.

The management API is stable in shape but may gain fields before 1.0. Breaking changes are
listed in the [changelog](../CHANGELOG.md).

## Addressing one Google Cloud service

Several Google Cloud services serve the same request paths, for example
`GET /v1/projects/{p}/locations/{l}/operations/{name}`. All Google clients reach MCLE at one
endpoint, so MCLE cannot tell which service a request is for. Clusters and operations go to Google
Kubernetes Engine, jobs to Cloud Scheduler, triggers to Eventarc and instances to Memorystore for
Redis. AlloyDB, Batch, Certificate Manager, Cloud Build, Filestore and Managed Service for Apache Kafka
need the prefix below (or their own hostname, through `mcle run --proxy`). To pin a client to one service,
add `/_gcp/<service>` to its endpoint, where `<service>` is the API hostname label such as
`container` or `servicenetworking`.

| Client | Setting |
|---|---|
| Python GAPIC client (REST transport) | `api_endpoint="http://127.0.0.1:PORT/_gcp/container"`, no trailing slash |
| Python discovery client | `api_endpoint="http://127.0.0.1:PORT/_gcp/servicenetworking/"`, trailing slash |
| Terraform `google` provider | the service's `*_custom_endpoint` argument, with a trailing slash |

A request pinned to a service that is not installed returns `404`. Requests without the prefix
are routed as before. See [RFC 0005](../rfcs/0005-service-mount-prefix.md).
