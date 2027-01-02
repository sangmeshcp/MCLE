# MCLE with Bazel

Rules for tests, state snapshots and function packages. Bazel 9 is tested. The module is not in the
Bazel Central Registry, so point to a copy:

```python
# MODULE.bazel
bazel_dep(name = "mcle", version = "0.3.0")
local_path_override(module_name = "mcle", path = "path/to/MCLE/integrations/bazel")
```

```python
# BUILD.bazel
load("@mcle//:defs.bzl", "mcle_state", "mcle_test")

mcle_state(
    name = "infra",
    srcs = ["main.tf"],
    lock_file = ".terraform.lock.hcl",
)

mcle_test(
    name = "orders_test",
    clouds = ["aws"],
    iam = "enforce",
    state = ":infra",
    strict = "L2",
    test = ":orders_bin",      # any executable target or script
)
```

[`example`](example) uses every rule except `mcle_script_test`, and CI runs the
targets that do not need Terraform.

| Rule | What it does |
|---|---|
| `mcle_test` | Runs `test` in an MCLE of its own on free ports. `clouds`, `iam`, `strict`, `seed`, `state`, `faults` and `flags` are those of [`mcle run`](../../docs/testing.md). `functions` is `process` unless you say otherwise, so no Docker is needed. |
| `mcle_state` | Builds a snapshot from a `seed` file or by applying the Terraform module in `srcs`. Bazel caches it, so the module is applied once for all tests. |
| `mcle_function` | Zips `srcs` into a deployment package with the same bytes every time. Rules can read `McleFunctionInfo` for its `runtime` and `handler`. |
| `mcle_terraform_test` | Runs [`mcle tf check`](../../docs/terraform.md#check-a-configuration): apply, a second plan that must be empty, destroy. |
| `mcle_script_test` | Runs a script that starts MCLE itself, from `$MCLE_BIN`, as the [reference apps](../../examples/reference-app) do. |

Reports and the final state are in each test's `test.outputs/mcle`.

## The binary

The rules download the release above for Linux or macOS and check its sha256. For another release,
give its checksums from `SHA256SUMS`:

```python
mcle = use_extension("@mcle//:extensions.bzl", "mcle")
mcle.release(version = "X.Y.Z", sha256 = {"x86_64-unknown-linux-musl": "…"})
```

`MCLE_BIN=/path/to/mcle bazel test //...` uses a local binary instead.

## Terraform

Bazel does not fetch Terraform or providers. Give the binary as `terraform = "//tools:terraform"`, or
pass its path; a provider mirror in the CLI configuration avoids downloads:

```sh
bazel test //... --test_env=TERRAFORM --action_env=TERRAFORM \
    --test_env=TF_CLI_CONFIG_FILE --action_env=TF_CLI_CONFIG_FILE
```

Put the root module's directory in `module_dir` if it is not the package itself.
