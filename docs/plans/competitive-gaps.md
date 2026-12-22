# Competitive gaps: handoff plan

State as of `main` @ 8beebc1 (#111), 2026-12-22. This is a working plan for an implementing
agent. It is not product documentation and is not meant to be merged.

Sources: the [awesome-cloud-emulators](https://github.com/upgundecha/awesome-cloud-emulators)
list and its selection guide, plus the READMEs of AWS Emulator, fakecloud, Floci (AWS, Azure,
GCP, OCI), MiniStack, LocalEmu, LocalStack, cloudemu, Topaz, miniblue, Hiraeth and the Key Vault
emulator. Competitor claims below are self-reported and were not tested. Claims about MCLE were
checked against the code or a running build, unless marked *(unverified)*.

## 1. Where MCLE stands

**Ahead, keep it that way.** Five clouds on one port (nobody else has IBM); IAM audit and
enforce on all five; unmodified Terraform providers through `mcle tf`; per-run coverage report
and `--strict`; server-mode fault injection; deterministic clock; signed releases; no telemetry;
no Docker needed for the core.

**Behind.** Four themes, in order of how much they hurt:

1. **Trust.** Our pitch is honest fidelity, and section 2 shows cases where it is not honest.
2. **Reach.** GCP's default gRPC clients do not work, and common application services are absent
   (Step Functions, API Gateway, SES, Cognito, CloudFormation).
3. **First five minutes.** No package-manager install, no background mode, no CI action, no
   Testcontainers module, no examples.
4. **Test ergonomics.** Users cannot ask "what email was sent, what message was published, what
   function was invoked?" without going through cloud APIs.

### Gap matrix

| Capability | Who has it | MCLE today | Item |
|---|---|---|---|
| Unknown service reported as unknown | cloudemu, AWS Emulator publish coverage | **Wrong**: falls through to S3/GKE and counts as L2 | W0.1 |
| GCP gRPC transport | Floci GCP | None; `PUBSUB_EMULATOR_HOST` fails | W0.3, W2.1 |
| 12-digit access key selects the account | Floci, MiniStack | Always `000000000000` | W0.5 |
| Background `start` / `stop` / `status` / `logs` | cloudemu, LocalEmu, Floci (part) | Foreground only | W1.1 |
| Run any command against a live instance (`awslocal`, `awsemu`, `azlocal`) | LocalStack, LocalEmu, miniblue | Only `eval "$(mcle env)"` | W1.1 |
| Homebrew, install script, pip | fakecloud, cloudemu, LocalEmu, MiniStack, Topaz | Tarball or container only | W1.2 |
| CI action, Helm chart, compose file | Topaz, LocalStack, miniblue, Floci | YAML to copy from the docs | W1.3 |
| Assertion API (emails, messages, invocations) | fakecloud (7 languages), MiniStack | None; `/_mcle/mailbox` is in DESIGN §7.5 but returns 404 | W1.4 |
| Testcontainers and test helpers | LocalStack, Floci, MiniStack, cloudemu | None | W1.5 |
| Embedded in-process mode | AWS Emulator (Rust), Moto (Python), cloudemu (Go) | None for users | W1.5 |
| LocalStack migration path | Floci, fakecloud, MiniStack | None | W1.6 |
| `llms.txt`, machine-readable coverage | cloudemu, Topaz, fakecloud | None | W1.6 |
| Runnable examples per language | cloudemu, miniblue, LocalEmu | None; docs are Python only | W1.6 |
| Continuous persistence, named snapshots | Floci, cloudemu, miniblue | Manual export/import and `mcle tf` | W1.7 |
| Email / SMS | fakecloud, MiniStack, Floci | None | W2.2 |
| API Gateway (AWS, GCP) | fakecloud, Floci, MiniStack | OCI and Azure APIM only | W2.3 |
| Step Functions / Workflows | fakecloud, Floci, MiniStack, cloudemu | None | W2.4 |
| Scheduler, Pipes, Firehose, Eventarc | Floci, MiniStack | None | W2.5 |
| Cognito / Firebase Auth | fakecloud, Floci, MiniStack | None | W2.6 |
| CloudFormation, ARM/Bicep | fakecloud, MiniStack, Topaz, cloudemu | ARM templates **succeed without deploying** | W0.4, W2.7 |
| Containers and Kubernetes that really run | Floci, MiniStack, LocalEmu, miniblue | Control plane only; Lambda runs Python, Node and `provided.*` | W2.8 |
| Bedrock / Azure OpenAI / Vertex | fakecloud, MiniStack, cloudemu | Azure account CRUD only | W2.9 |
| Published fidelity score and known gaps | AWS Emulator, fakecloud | STATUS.md levels only | W3.1 |
| Record/replay | cloudemu, Moto | None | W3.3 |
| Web console | Floci, LocalEmu, Hiraeth, Topaz | DESIGN §1.3 non-goal | D3 |
| Windows binaries | Floci, cloudemu | Declined until requested (decision 0005) | D4 |

## 2. Defects found while checking (reproduced on this build)

Run `mcle start`, then use boto3 or curl.

1. **Unmodelled services are answered by a neighbour, and `--strict` passes.**
   boto3 `apigateway`, `apigatewayv2`, `scheduler`, `pipes`, `kafka`, `opensearch`, `athena`,
   `bedrock` and `efs` calls return S3's `404 NoSuchBucket`, recorded as L2 `s3` operations. A GET to
   `managedkafka.googleapis.com/v1/projects/p/locations/us-central1/clusters` returns `200` from
   GKE. boto3 `elb` (classic) is answered by `elbv2`. A program making only the `apigateway`,
   `elb` and `managedkafka` calls exits `0` under both `--strict=L1` and `--strict=L2`.
   Cause: `crates/mcle-gateway/src/pipeline.rs:233` discards `service_hint` when no installed
   service matches and routes across the whole cloud. RFC 0001 specified that on purpose.
2. **`NotImplemented` has the wrong wire format for query/XML clients.** boto3 `cloudformation`
   and `ses` raise `ResponseParserError` because the unrouted reply is JSON.
3. **`mcle env` exports `PUBSUB_EMULATOR_HOST`, but the default Pub/Sub client fails** with
   `500 Received http2 header with status: 400`. Only `transport="rest"` works, and most Pub/Sub
   client libraries offer gRPC only.
4. **ARM template deployments return success and create nothing.** `PUT
   .../Microsoft.Resources/deployments/d` with a storage account in the template returns `200`;
   a GET of that storage account returns `404`.
5. **Flaky test:** `otlp::tests::exports_to_collector` (`engines/telemetry/src/otlp.rs:325`)
   assumes `/v1/logs` arrives before `/v1/metrics`.

## 3. How to work

- Read `AGENTS.md` and DESIGN.md §2, §6, §12, §15, §20 first. They are binding.
- **One PR per batch**, not per item. Batches inside a wave are independent and can run in
  parallel; waves are ordered. Do not open two PRs that both touch `mcle-bundle` or
  `STATUS.md`: put those batches in one PR or run them one after the other.
- Branch `claude/<topic>-<epoch>` from fresh `origin/main`. Never force-push. **Never merge or
  approve; the owner merges.** PR headings: Summary / Changes / Testing / Checklist.
- No co-author, session or tool-attribution trailers in commits or PR bodies. No company or
  internal names anywhere.
- Never hand-edit `gen/`, `STATUS.md`, `.github/CODEOWNERS` or `crates/mcle-bundle`.
- New L1+ claims need `verifies(Lx)`; L2 needs a test with the official SDK in `tests/sdk/`.
- Core, SDK, engines and runtime stay free of cloud names (`cargo xtask check-deps`).
- Behaviour comes from vendor docs and SDKs. **Do not copy competitor code**; fakecloud is AGPL.
- Write the RFC first where an item says so, commit it on the batch's branch, and get it
  approved before building on it.
- Before every push:

  ```sh
  export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
  cargo fmt --all --check
  cargo clippy -q --workspace --all-targets -- -D warnings
  touch xtask/src/main.rs && cargo xtask ci
  cargo xtask codegen --check && cargo xtask bundle --check && cargo xtask status --check
  cargo test -q --workspace
  cargo build -q -p mcle-cli && pytest -q tests/sdk   # latest and floor requirement sets
  ```

- Anything that needs Docker goes in the existing Docker CI job, never in the default jobs.

## 4. Wave 0: make the honesty claim true (one PR, do first)

**W0.1 Unmodelled services report L0.** Needs **RFC 0006**, amending RFC 0001: a hint that
matches no installed service must not fall through.
- `pipeline.rs`: if the adapter supplied a hint and nothing matches, take the existing
  "no service handles" path and label the call with the hint, not `<unknown>`.
- Hazard: some calls may rely on the fallthrough today. First log every unmatched hint while
  running all SDK and Terraform tests, on every cloud. Fix each legitimate one by correcting
  `signing_name` or by mapping the alias in that cloud's adapter, never in the gateway.
- Shared signing names need the API version. `elasticloadbalancing` serves classic (`Version`
  2012-06-01) and v2 (2015-12-01): return L0 for classic. DocumentDB and Neptune sign as `rds`;
  keep them working and note it in the docs.
- *Accept:* a parametrised SDK test calls one operation on each service in defect 1 and expects
  a native not-implemented error; `mcle run --strict=L1` on that script exits `10`; the report
  names the service. No regression in existing tests.

**W0.2 Not-implemented errors in the caller's protocol.** In `clouds/aws`, choose the error
format from the request when no service matched: form-encoded bodies get query XML. Unsigned or
unrecognised requests keep JSON.
*Accept:* boto3 `cloudformation.list_stacks()` raises `ClientError` with code
`NotImplementedException` or the family's native equivalent, not a parser error.

**W0.3 gRPC requests fail clearly.** Until W2.1, answer `content-type: application/grpc` with
HTTP 200 and `grpc-status: 12` (UNIMPLEMENTED), a message naming the REST transport, and an L0
report entry named after the gRPC method. Say so beside `PUBSUB_EMULATOR_HOST` in
`docs/getting-started.md`.
*Accept:* the default Python Pub/Sub client raises `MethodNotImplemented`; `--strict` exits `10`.

**W0.4 ARM deployments stop faking success.** A template with a non-empty `resources` array
returns a native error saying template deployment is not implemented. Empty templates still
succeed. Check `tests/terraform` for `azurerm_*_template_deployment` first; if a fixture depends
on the old answer, keep it passing with an empty template and note it. W2.7 replaces this.

**W0.5 12-digit access key selects the AWS account.** In `clouds/aws/src/lib.rs` `authenticate`,
an unknown access key ID of exactly 12 digits becomes the account ID. Known keys and `test`
behave as before. *Accept:* two keys cannot see each other's queues; `GetCallerIdentity` returns
the key; region isolation is unchanged. Document in `docs/configuration.md`.

**W0.6 Housekeeping.** Make the OTLP test order-independent. Replace the `v0.1.0-rc.6` pins in
`docs/testing.md` and `docs/terraform.md`, and add an `xtask ci` check that documented version
pins match one constant.

## 5. Wave 1: first five minutes and test ergonomics

### Batch 1A: CLI and inspection API (one PR)

**W1.1 Lifecycle and exec.** In `crates/mcle-cli`:
- `mcle start -d` waits until ready, then prints the endpoint and PID. State goes under
  `$XDG_DATA_HOME/mcle/run/<name>/` (port file, PID, log); `--name` allows several.
- `mcle stop | status | logs [-f]`. `stop` must verify the PID is an MCLE process before
  signalling it.
- `mcle exec -- <cmd>` runs a command with the `mcle env` variables against a running instance.
  This replaces per-cloud wrappers: `mcle exec -- aws s3 ls`.
- `mcle services [cloud/service] [--json]` lists levels per operation from the bundled manifests.
- `mcle doctor` checks port clashes, CA trust, proxy variables, clock, container CLI, `python3`
  and `node`, and prints the fix for each failure.
- *Accept:* an integration test for start/exec/stop using `--port 0`, and no zombie process.
  `mcle start` without `-d` is unchanged.

**W1.4 Inspection API.** Read-only, scoped by the sandbox header, with cloud-neutral shapes:
- `GET /_mcle/requests`: last N calls (operation, level, status, principal, resource, duration),
  filterable. Bounded ring buffer; never record bodies, credentials or secret values.
- `GET /_mcle/messages?cloud=&service=&name=`: queue, topic and stream contents without
  consuming them or touching visibility timeouts.
- `GET /_mcle/invocations`: function calls with payload, result, error and logs reference.
- `GET /_mcle/mailbox`: returns `[]` until W2.2 fills it.
- `POST /_mcle/seed`, and `POST /_mcle/reset?init=1` to re-run seed files and init hooks.
- `mcle inspect requests|messages|invocations|mailbox [--json]`.
- The gateway must stay cloud-agnostic, so engines expose inspection through a small trait.
  That is an engine/SDK addition: **RFC 0007**.
- *Accept:* reading messages does not change a later `ReceiveMessage`; sandboxes do not leak.

### Batch 1B: install and CI connectors (one PR; blocked parts listed in D1)

**W1.2 Install.**
- `install.sh`: detect OS and architecture, download the pinned or latest release, verify against
  `SHA256SUMS` (fail closed), install to `~/.local/bin`. No sudo, no profile edits.
- `cargo binstall` metadata in `crates/mcle-cli/Cargo.toml`.
- Homebrew formula generated by `release.yml` from the release checksums. Needs D1.
- PyPI and npm packages that only carry the prebuilt binary, so `pip install` and `npx` work.
  Needs D1.

**W1.3 CI and deployment connectors.** Each gets an end-to-end job:
- `action/`: composite `setup-mcle` for GitHub Actions per DESIGN §15.8 (version, sha256 check,
  cache, `start -d`, `$GITHUB_ENV`, report to `$GITHUB_STEP_SUMMARY`). Pass inputs through `env:`,
  never interpolate them into shell.
- `integrations/gitlab/`, `integrations/circleci/` and `integrations/buildkite/`.
- `integrations/compose/docker-compose.yml`, with and without database sidecars.
- `integrations/helm/mcle`: Deployment, Service and probes; loopback-safe defaults; `helm lint`
  and `helm template` in CI.
- Terraform and Pulumi: a short Pulumi guide with one tested example. *(Pulumi support itself is
  unverified: test it before claiming it.)*

### Batch 1C: test libraries (one PR, after 1A)

**W1.5** Thin clients over the management API, in `integrations/<lang>/`:

| Language | Deliverable | Testcontainers |
|---|---|---|
| Python | pytest plugin: `mcle` fixture (binary or container), `mcle_sandbox` per test, assertion client | yes |
| Node/TS | `startMcle()` for Jest and Vitest, plus assertion client | yes |
| Go | `mcletest.Start(t)` with cleanup | yes |
| Java | JUnit 5 extension | yes |
| .NET | xUnit fixture | yes |
| Rust | `mcle-embed`: start the gateway in process on port 0, one instance per test | no |

- Start with Python, Go and `mcle-embed`. Add the others only when these three are stable.
- Common API: `reset()`, `sandbox()`, `messages()`, `invocations()`, `mailbox()`, `requests()`,
  `advance_clock()`, `faults()`, `assert_no_gaps(level)`. The last one is our differentiator:
  a unit test that fails when code calls something MCLE does not really emulate.
- `mcle-embed` hazard: `Functions::global()` and `DbServers::global()` are process-wide.
  Document the limit or lift it with an RFC; do not hide it.
- Publishing needs D1. Until then, support installs from the repository path.

### Batch 1D: docs and migration (one PR; no code except the compat flag)

**W1.6**
- `docs/migrating-from-localstack.md`: endpoint, environment variables, init hooks, IDs,
  persistence, and an honest table of what is missing.
- `mcle start --compat localstack`: listens on 4566, serves `/_localstack/health`, and accepts
  `*.localhost.localstack.cloud`. Off by default. Host handling belongs in `clouds/aws`.
- `cargo xtask status` also writes `coverage/coverage.json` (cloud, service, operation, level) and
  `llms.txt`. Publish both on the docs site and check them with `--check`.
- `docs/agents.md`: copy-paste guidance for coding agents that test with MCLE.
- `docs/known-gaps.md`, generated from L0/L1 operations plus hand-written behavioural notes kept
  in each `service.toml`. A new manifest field is an SDK change: put it in RFC 0007.
- `examples/<cloud>/<language>`: start with one queue → function → object flow per cloud, in
  Python, Go and Node, run in CI with `--strict=L2`.

### Batch 1E: persistence (one PR, after 1A)

**W1.7** `mcle start --state-dir DIR` loads on start and saves on shutdown and every few seconds
when dirty (write to a temporary file, then rename). `mcle state save|load|list <name>` for named
snapshots. Reuse the format from decision 0006; do not add a database.
*Accept:* `kill -9` loses at most one interval and never leaves an unreadable file.

## 6. Wave 2: reach

T1 services are P4 work in DESIGN §19, so this wave needs **D2**. New engines follow DESIGN §6:
new crates, thin facades. AWS specs come from the already approved `aws/api-models-aws`
(Apache-2.0); use `cargo xtask new-service`. Suggested order is top to bottom; 2.1, 2.2, 2.3 and
2.5 are independent of each other.

| Item | Deliver | Reuse | RFC / approval |
|---|---|---|---|
| **W2.1 GCP gRPC** | `tonic` on the same port. First Pub/Sub (incl. StreamingPull) and Firestore (incl. Listen), then Secret Manager, Logging, Monitoring, Trace, KMS, Tasks, Datastore, Storage v2 | existing engines and REST facades; one semantic path per service | **RFC**; vendoring `googleapis` protos (Apache-2.0) |
| **W2.2 Mail** | `engines/mail`; SES v1/v2, SNS SMS, Azure Communication Email, OCI Email Delivery. Nothing leaves the machine; all visible in `/_mcle/mailbox` | pubsub for bounce/delivery events | **RFC**; specs |
| **W2.3 API Gateway** | AWS v2 HTTP APIs, then v1 REST, then v2 WebSocket; GCP API Gateway. Lambda proxy, HTTP proxy and mock integrations, JWT and Lambda authorizers | `services/aws/httpendpoints`, runtime | specs |
| **W2.4 Workflows** | `engines/workflow`; Step Functions (all states, Retry/Catch, JSONPath, then JSONata, `.sync` and callback tokens), GCP Workflows. Uses the MCLE clock so waits can be advanced | runtime, queue, kvdoc | **RFC**; specs |
| **W2.5 Event connectors** | EventBridge Scheduler and Pipes, API destinations; Firehose → S3; Eventarc; MSK control plane on the Kafka listener; Resource Groups Tagging API | pubsub, queue, log, object | specs |
| **W2.6 User identity** | Cognito user and identity pools with real JWKS and tokens; Identity Platform compatible with the Firebase Auth emulator; Entra app registrations through Microsoft Graph | `mcle-identity` keys, mail | **RFC** (not in DESIGN §12.3) |
| **W2.7 Stacks** | `engines/stack`: dependency graph, create/update/delete, rollback, change sets. CloudFormation (intrinsics, custom resources), then ARM/Bicep output JSON. Resources are created by calling MCLE's own operations, so IAM and coverage apply. Unsupported types fail the stack | all facades | **RFC**; specs. Unlocks CDK, SAM and `az deployment` |
| **W2.8 Real containers** | Opt-in with `--sidecars`: Lambda images and Java/.NET/Ruby/Go runtimes, ECS tasks, Cloud Run, Container Apps, Container Instances, Code Engine apps, OCI Functions; then k3s for EKS/AKS/GKE/OKE/IKS with a working kubeconfig | `mcle-runtime` (`FunctionsMode::Container` exists, no backend), `engines/dbserver` container lifecycle, registry | **RFC**; Docker CI job; D5 |
| **W2.9 AI gateway** | Bedrock Converse/InvokeModel, Azure OpenAI, Vertex, OCI Generative AI, watsonx. Deterministic stub by default, or an OpenAI-compatible server via `MCLE_AI_URL`. Streaming, tool calls, fault injection | — | **RFC**; specs |
| **W2.10 Engine-backed** | OpenSearch, MemoryDB, Azure MySQL Flexible, Spanner/Bigtable/BigQuery, only as sidecars or external URLs | `engines/dbserver` | specs; licence check per image |

*Accept, for every item:* an SDK test per operation raised to L2; IAM allow and deny tests under
`--iam enforce`; a cross-service test (for example API Gateway → Lambda → DynamoDB, or Step
Functions → SQS callback); Terraform fixtures for the main resource types; a page in
`docs/services/`; and unsupported options rejected instead of ignored.

If only three can be done, do **W2.1, W2.3 and W2.7**: the first fixes a whole cloud, and the
other two decide whether serverless and CDK/Bicep projects can use MCLE at all.

## 7. Wave 3: prove it

- **W3.1 Fidelity report per release.** Publish per service: operations by level, SDK test count,
  Terraform types passing, IAM coverage. Define the score in a decision record. Look at whether
  AWS Emulator's published evaluation suite (CC0) can run against us, and publish the result
  whatever it is.
- **W3.2 Provider acceptance tests.** Run a pinned subset of upstream `TestAcc*` for `aws`,
  `azurerm` and `google` nightly, starting with S3, SQS, SNS, IAM and DynamoDB. Report only at
  first; gate once stable. Check each provider's licence for running its tests (no vendoring).
- **W3.3 Record/replay.** `mcle record` proxies to a real cloud with explicit opt-in and
  redaction, producing the L3 parity fixtures DESIGN §18 already wants. **RFC**, with a security
  review: recordings can hold secrets.
- **W3.4 Benchmarks.** CI check of the DESIGN §1.4 budgets (start time, idle memory), published
  next to the fidelity report.

## 8. Do not chase

- Total service or operation counts. Moving generated operations to a high count at L1 is what
  makes competitors' numbers hard to trust.
- Analytics engines (Athena, Glue, Synapse): L1 only, DESIGN §1.3.
- Cost estimation, enterprise tenancy features, or a hosted service.
- Separate CLI wrappers per cloud: `mcle exec` covers them.

## 9. Decisions for the owner

Work that does not depend on an open decision should continue.

| # | Decision | Recommendation | Blocks |
|---|---|---|---|
| D1 | Create a Homebrew tap repository, PyPI/npm/NuGet/Maven names and publishing credentials, and cut a stable release newer than v0.1.0 | Yes; use trusted publishing (OIDC), no stored tokens | Publishing in W1.2, W1.3, W1.5 |
| D2 | Start T1 services (Wave 2) before the remaining P2/P4 work | Yes, after Waves 0 and 1 | Wave 2 |
| D3 | Web console, currently a 1.0 non-goal | Keep out of 1.0. `mcle inspect` first; reconsider a read-only page on the same API if users ask | — |
| D4 | Windows binaries | Keep declined; document WSL and the container | — |
| D5 | Containers and k3s as an opt-in backend | Yes, off by default, so the no-Docker core stands | W2.8 |
| D6 | Vendoring: `googleapis` protos and more AWS, Azure and GCP specs from sources already used | Yes | Wave 2 |
