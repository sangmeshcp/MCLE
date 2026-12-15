# Next builds: handoff plan

State as of `main` @ 2088308 (after PRs #54–#59). Work top to bottom; each numbered item is one branch and one PR unless noted.

## How to work

- Read `AGENTS.md` and DESIGN.md §2, §6, §12, §19 first. They are binding.
- Gates before every push:
  ```
  export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
  cargo fmt --all
  cargo clippy -q --workspace --all-targets -- -D warnings
  touch xtask/src/main.rs && cargo xtask ci
  cargo xtask codegen --check && cargo xtask bundle --check && cargo xtask status --check
  cargo test -q --workspace
  cargo build -q -p mcle-cli && pytest -q tests/sdk/<file touched>
  ```
- Terraform fixtures: `python3 tests/terraform/run.py <cloud>` (needs the provider binaries; CI runs them in the canary jobs).
- Never hand-edit `gen/`, `STATUS.md`, `.github/CODEOWNERS` or `crates/mcle-bundle`; change `service.toml` / specs and run xtask.
- Every op you promote to L2 needs a `verifies(L2)` marker and an SDK test; `cargo xtask ci` fails otherwise.
- New dependencies: only from DESIGN.md §20. Changes to `mcle-sdk` public API or engine traits need an RFC in `rfcs/` first. Stop and ask.
- One branch per item, named `claude/<topic>-<epoch>`. Never force-push. PR body headings: Summary / Changes / Testing / Checklist.
- Verify bot review findings against the code before acting; one CI re-run at most for a flaky job.

## Phase A: get CI green (do first, small PRs)

### A1. `deny` job: yanked crate
- Failure: `error[yanked]: detected yanked crate (try cargo update -p ecdsa)` on `main` (run 48436364793).
- Fix: `cargo update -p ecdsa`, commit `Cargo.lock`, re-run `cargo deny check` if available.

### A2. `sdk` job: OCI Functions `UpdateApplication` returns no body
- Failure: `tests/sdk/test_oci_functions.py::test_oci_functions_lifecycle_and_invoke`, `update_application(...).data` is `None` (line 58). Reproduces locally.
- Regressed in df63046 (#58), which rewired `services/oci/functions/src/lib.rs`.
- Look at: `clouds/oci/src/ocid.rs` `Ocids::serve` ("Update" branch returns `one(v)` with a work-request header) and how the functions facade/versioned spec (`specs/oci/api/functions.20181201.json` vs `functions.json`) routes `UpdateApplication`. Check the status code and body the SDK actually receives (`curl -i` against `mcle start`). Likely the matched op or response shape changed (202/empty vs 200 + Application).
- Add an assertion in `services/oci/functions/tests/l2.rs` that `UpdateApplication` returns the updated application, so the Rust suite catches it too.

### A3. Floor canary: IBM `VPCInstanceTokenManager.set_service_version`
- Failure (floor only): `tests/sdk/test_ibm_identity.py::test_vpc_instance_identity[...]` → `AttributeError: ... no attribute 'set_service_version'` (line 27).
- The floor pin of `ibm-cloud-sdk-core` (see `tests/sdk/requirements-floor.txt`) predates that method. Either skip the version parametrization when the method is missing (`pytest.importorskip`-style `hasattr` guard with a reason), or raise the floor pin to the first release that has it. Prefer the guard; record the choice in `docs/decisions/`.

### A4. Both canaries: `google_cloudfunctions2_function` apply fails
- `FAIL (apply) google_cloudfunctions2_function` in latest and floor canaries (run 49389002600). Every other GCP fixture passes.
- Run `python3 tests/terraform/run.py gcp` (or just that fixture) and read `terraform.log`; likely a response field or LRO shape the newest provider now reads. Fix in `services/gcp/cloudfunctions` (facade or `service.toml`), not in the fixture.

### A5. `upstream` spec-sync: bad tracked URL
- Failure: `git ls-remote --tags --refs https://github.com/Azure/azure-sdk-for-python/tree/main/sdk/cosmos/azure-cosmos` → repository not found. Daily job has failed since 2026-12-08.
- `specs/specs.lock` line ~1483: `tracks` must be a git repo URL. Change it to `https://github.com/Azure/azure-sdk-for-python` and keep `tracks_ref = "azure-cosmos_4.9.0"`. Then make `xtask/src/sync.rs` reject a `tracks` value containing `/tree/` or `/blob/` with a clear error, plus a unit test. Run `cargo xtask spec-sync --report /tmp/r.md` locally to confirm.

### A6. Release `v0.1.1-rc.1` tag rejected
- `tag v0.1.1-rc.1 does not match workspace version 0.1.0`. The tag check works as designed.
- Fix: bump `[workspace.package] version` to `0.1.1`, regenerate whatever xtask derives from it (bundle/status/CHANGELOG), merge, then the owner re-tags. Do not move or delete the existing tag; ask the owner.

## Phase B: P2 exit, remaining T0 rows at L2

P2 exit (DESIGN.md §19.1): every T0 row in §12.3 at L2 on all five clouds, and the §12.4 cross-service behaviours pass. These T0 services still have **zero L2 ops** (from `STATUS.md`):

| cloud | service (crate under `services/<cloud>/`) | engine to reuse | first ops to promote |
|---|---|---|---|
| azure | keyvault (control plane) | secrets/kms | vault create/get/delete, soft-delete + purge, access policies feeding keyvaultdata authorization |
| azure | servicebus (control plane) | queue / pubsub | namespace, queue, topic, subscription CRUD wired so data plane (AMQP) sees them |
| azure | eventhub (control plane) | log | namespace/hub/consumer group CRUD wired to the log engine partitions |
| azure | cosmosdb (control plane) | kvdoc | account/database/container CRUD that creates the kvdoc containers used by cosmosdata |
| azure | dns, privatedns | dns | zone + record set CRUD served by the DNS wire server (see oci/ibm DNS done in #58) |
| azure | redis, postgresql | dbserver | server CRUD that provisions the sidecar / external endpoint (as RDS does) |
| azure | loganalytics, appinsights (control) | telemetry | workspace/component CRUD bound to the ingest/query data planes |
| azure | msi (user-assigned identities) | identity | identity CRUD + federated credentials usable by the token endpoint |
| azure | arm (generic) | crud | deployments (§17.6 ARM/Bicep) can wait; start with resource groups, tags, `providers` |
| gcp | dns | dns | managed zones + record sets served by the DNS server |
| gcp | cloudscheduler | pubsub / runtime | jobs that fire Pub/Sub or HTTP targets on the engine clock |
| gcp | run (v2 and v1 admin) | runtime | services/jobs that run containers via `mcle-runtime` (`process`/`mock` in CI) |
| gcp | sqladmin | dbserver | instances that provision Postgres/MySQL sidecars |
| aws | elasticache | dbserver (Valkey) | replication groups/clusters that provision the cache sidecar |
| aws | ec2, ecs, elbv2 | crud / runtime | ELB → function/container routing already exists (`httpendpoints`); promote target groups/listeners; ECS RunTask via runtime |
| oci | logging, database, mysql | telemetry / dbserver | log groups bound to ingestion/search; DB systems provisioning sidecars |
| ibm | resourcecontroller, clouddatabases, dns, logs, monitoring, cos config | various | resource instances that back the matching data planes |

Suggested order (§19.2): messaging and secrets first (Service Bus, Event Hubs, Key Vault control planes), then DNS (Azure/GCP, reuse the engine from #58), then data (Cosmos control, Redis/Postgres/Cloud SQL/ElastiCache sidecars), then compute (Cloud Run, Scheduler, ECS), then telemetry control planes.

Per service: one PR. Pattern to copy: the most recent L2 promotions in df63046 (#58) for OCI/IBM (facade wiring an engine, `verifies(L2)` tests in `tests/l2.rs`, SDK test in `tests/sdk/`).

Then close §12.4 for OCI and IBM: object events via OCI Events / COS notifications to queue/function, KMS-gated decrypt under `--iam enforce`, registry image runnable by functions. Add one SDK test per behaviour per cloud.

## Phase C: P3 integrations (can run in parallel with B)

Already on main: `mcle tf`, `mcle tf check` (`crates/mcle-cli/src/tf_check.rs`), seeding (`seed.rs`), fault injection, `state export/import`, `report --strict`.

1. **GitHub Action** `setup-mcle` (DESIGN.md §15.8): new top-level `action/` (composite action): download release binary by version + sha256, cache, `mcle start` in background, wait, export env via `mcle env` to `$GITHUB_ENV`, post-step uploads `report.md` to `$GITHUB_STEP_SUMMARY`. Add an e2e workflow that uses the action from the repo path.
2. **Bazel `rules_mcle` MVP** (§16.1): `bazel/` module with `mcle_test` macro and prebuilt-binary repository rule (sha256 from release SHA256SUMS). Hermetic: loopback only, `$TEST_TMPDIR`, JUnit to `$XML_OUTPUT_FILE`. CI job runs one `bazel test` example.
3. **Remote-state locking tests** (§17.2): concurrent `terraform apply` against `s3` (DynamoDB lock), `azurerm` (blob lease), `gcs` (generation) backends; assert the second waits/fails with a lock error.
4. Then Buildkite plugin, CircleCI orb, GitLab template (each with an e2e job), then Helm chart and Testcontainers modules.

## Phase D: 1.0 gate items (after B)

1. `examples/reference-app/<cloud>` (§19.3 reference app paragraph), provisioned by Terraform, passing `mcle run --iam enforce --strict`. Start with AWS, then reuse the shape for the others.
2. Benchmarks for §1.4 design targets as a CI job (startup budget, memory).
3. IAM allow/deny matrices for every T0 service (`--iam enforce`).
4. Distribution: macOS universal binary, distroless image, cosign signing, SLSA provenance in `release.yml`.
5. Missing T1 catalog services (API Gateway, Step Functions, SES, Bedrock-style AI gateway, Logic Apps, Workflows, ...) via `cargo xtask new-service`; these need the workflow/mail/AI engines and an RFC each.

## Open review follow-ups carried from #54/#55

- ElastiCache: built-in `default` user's `UserGroupIds` should reflect groups that list it.
- Logs delivery: update/tag racing `DeleteDelivery` can resurrect a delivery.
- APIM: retrying a successful restore PUT becomes a plain upsert and can reset config; named-value PUT does not require a live parent service.
- All of these want a conditional write (generation check) in `CrudEngine`. That is an engine-trait change: write an RFC before implementing.
