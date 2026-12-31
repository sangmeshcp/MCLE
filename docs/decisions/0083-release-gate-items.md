# 0083 — Open items of the release gate

Date: 2026-12-28 · Status: accepted

## Provider acceptance tests for `google` and `azurerm`

Extends [0071](0071-fidelity-evidence.md). `tests/acceptance/run.py` now also builds
`hashicorp/terraform-provider-google` v8.12.0 and `terraform-provider-azurerm` v5.16.0, and the
nightly workflow runs them. It reports and never gates.

- Both providers are MPL-2.0. They are fetched, built and run; nothing of them is copied here.
- Google: storage, Pub/Sub, and IAM (service accounts, keys, the project's policy and custom roles).
  Azure: storage, Service Bus, Key Vault, authorization and managed identity, one package per
  pinned resource.
- The azurerm tests authenticate with a client secret against MCLE's Entra endpoints.

First results, 2026-12-28, on Linux with Go 1.27.5, Terraform 1.17.3 and a build of MCLE's `main`
before this wave. The Terraform registry was refused here, so the few other providers the azurerm
tests use came from `releases.hashicorp.com`, checksums checked, through a local mirror.

| Provider | Service | Passed | Failed | Skipped |
|---|---|---|---|---|
| google | storage | 6 | 3 | 2 |
| google | pubsub | 4 | 1 | 0 |
| google | resourcemanager | 3 | 1 | 3 |
| azurerm | storage | 8 | 2 | 0 |
| azurerm | servicebus | 8 | 0 | 0 |
| azurerm | keyvault | 6 | 0 | 0 |
| azurerm | authorization | 4 | 2 | 1 |
| azurerm | managedidentity | 2 | 1 | 0 |

The skipped Google tests want a billing account, an organization or a project number.

Defects found, left to the services' owners:

| Defect in MCLE | Reproduction |
|---|---|
| Compute names a project looked up by number after the number, so a bucket reads back with `project` = `986803206916` | `GET compute.googleapis.com/compute/v1/projects/986803206916`: `name` should be the project id |
| `storage.objectAccessControls.list` is L0 | `google_storage_object_acl` |
| `storage.defaultObjectAccessControls.get` is L0 | `google_storage_default_object_acl` |
| Creating a Pub/Sub schema answers 404 `resource=mcle-project` | `POST pubsub.googleapis.com/v1/projects/mcle-project/schemas?schemaId=s1` with an Avro definition |
| A service account key has no `publicKeyData` | create a key, then `GET …/keys/{id}?publicKeyType=TYPE_X509_PEM_FILE` |
| `storage.EncryptionScopes_Get` is L0 | `GET …/storageAccounts/{a}/encryptionScopes/{s}` answers 501 |
| Role definitions at tenant scope are routed to Blob storage (404 `ContainerNotFound`) | `GET management.azure.com/providers/Microsoft.Authorization/roleDefinitions`, also with `//providers` as the SDK sends it |
| Built-in role `Log Analytics Reader` is missing | list role definitions with `$filter=roleName eq 'Log Analytics Reader'` |
| A managed identity's `principalId` is a version 5 UUID; Azure's are version 4 and the provider checks it | `PUT …/userAssignedIdentities/{name}` |

### Rerun after the fixes

2026-12-28, the same providers, tags and tools, against this wave's integration branch with the
defects above fixed. Servicebus and Key Vault had no failure and were not rerun.

| Provider | Service | Passed | Failed | Skipped |
|---|---|---|---|---|
| google | storage | 9 | 0 | 2 |
| google | pubsub | 5 | 0 | 0 |
| google | resourcemanager | 4 | 0 | 3 |
| azurerm | storage | 9 | 1 | 0 |
| azurerm | authorization | 6 | 0 | 1 |
| azurerm | managedidentity | 2 | 1 | 0 |

- Creating a Pub/Sub schema and `EncryptionScopes_Get` were already fixed on the integration
  branch; a schema id shorter than three characters is refused, as the service does.
- `authorization` also needed the built-in role `Site Recovery Reader`, added with the two other
  Site Recovery roles. Its role assignment tests spend minutes in the provider's own consistency
  waits, so allow the package more than ten minutes (the run used 1500 seconds).

Still failing:

| Defect in MCLE | Test |
|---|---|
| A blob upload with `x-ms-encryption-scope` is refused (`UnsupportedHeader`): encryption scopes are records and blobs do not take one | `TestAccDataSourceStorageBlob_basic` |
| MCLE's fixed tenant id, `00000000-0000-0000-0000-000000000001`, is not a version 4 UUID, which the test asks of `tenant_id` | `TestAccDataSourceAzureRMUserAssignedIdentity_basic` |

## A service built out of tree

`examples/external-plugin` is its own Cargo workspace. It registers a service by adding it to
`mcle_gateway::Plugins`, so no MCLE crate changes and no RFC is needed. `mcle-testkit` gained
`TestServer::start_plugins`, so that its conformance kit can run with IAM evaluators. CI builds and
tests the example.

This is not DESIGN §6.6, whose plugins are separate processes that the `mcle` binary forwards to.
That needs configuration, a protocol and a callback API, and remains unbuilt.

## `mcle-sdk` 1.0

[The review](../sdk-1.0-review.md) lists what has to change first. No code changed. The owner decided on
2026-12-28 to leave the stable interface until after 0.3.0, starting with an RFC.

## Reference apps on other CI systems

- `.circleci/config.yml` and `.buildkite/pipeline.yml` run `examples/reference-app/ci/run.sh`.
  `integrations/bazel` gives the rules `mcle_test` and `mcle_script_test`, and
  `examples/reference-app` is a Bazel module that uses the second.
- **None has run on its system.** No CircleCI or Buildkite account was used. The Bazel registry
  (`bcr.bazel.build`) and `releases.bazel.build` were refused by the network policy, so Bazel was
  never run; no other source was tried for the registry. The module depends on nothing from it.
- Checked instead: the YAML and Starlark parse; `ci/run.sh aws` passed with a local PostgreSQL,
  downloading Terraform itself; and the launcher that `defs.bzl` writes, produced by evaluating it
  with stand-ins for Bazel's objects, ran the AWS app from a tree of links (database step skipped).
- **Bazel has run since** (2026-12-31, Bazel 9.4.0 from conda-forge, with the registry's GitHub
  repository in place of `bcr.bazel.build`): all five apps passed `bazel test` with real databases.
- Release gate 5 stays open until CircleCI and Buildkite have run.

## Smaller fixes

- Two instances creating the shared CA at once could leave one's certificate with the other's key.
  The CA is now read and created under a file lock, and its files are replaced atomically. A
  directory that cannot be locked behaves as before.
- `rust-version` is inherited by `mcle-cli`, `mcle-embed` and `mcle-sdk`; the unused `dashmap`
  entry is gone. `mcle-cli` was checked with Rust 1.90 on 2026-12-28.
- All 63 built-in Azure roles were compared with Microsoft's reference on 2026-12-28; seven older ones,
  `Contributor` among them, were corrected.
- The container tests take AWS's Lambda images from its Docker Hub repositories
  (`amazon/aws-lambda-*`). Users still get `public.ecr.aws` by default.

## To verify

**[VERIFY]**

- The image tags `cimg/rust:1.90` and `rust:1.90-bookworm`, and that the second has `python3`.
- That the container tests pass with the Docker Hub images (no Docker here; the tags exist).
- That `TYPE_RAW_PUBLIC_KEY` is a `BEGIN PUBLIC KEY` PEM block, as MCLE returns it.
- That any member of an Azure tenant may read role definitions at tenant scope, as MCLE allows under
  `--iam enforce`. Terraform's `azurerm_role_definition` data source relies on it.

Known differences left by these fixes:

- Object and bucket ACLs are kept and returned but grant no access.
- The `notDataActions` of a built-in role are not modelled. Of the roles MCLE has, only `Cognitive
  Services OpenAI User` has one, for stored completions, which MCLE does not serve.
