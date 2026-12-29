# MCLE with Bazel

Not yet run with Bazel (the registry was not reachable where this was written, see
[decision 0083](../../docs/decisions/0083-release-gate-items.md)).

```python
# MODULE.bazel: the module is not in the Bazel Central Registry.
bazel_dep(name = "mcle", version = "0.2.0")
local_path_override(module_name = "mcle", path = "path/to/MCLE/integrations/bazel")

# BUILD.bazel
load("@mcle//:defs.bzl", "mcle_test")

mcle_test(
    name = "orders_test",
    test = ":orders_bin",      # any executable target or script
    flags = ["--strict=L2"],
)
```

```sh
bazel test //... --test_env=MCLE_BIN=$(command -v mcle)
```

`mcle_test` wraps the test in `mcle run` on free ports, so tests run side by side.
`mcle_script_test` is for a script that runs `mcle` itself, as the
[reference apps](../../examples/reference-app) do.
