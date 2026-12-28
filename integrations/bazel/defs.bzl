"""Tests against MCLE under `bazel test`.

MCLE is not built by Bazel: pass the binary with `--test_env=MCLE_BIN=/path/to/mcle`, or keep
`mcle` on PATH. Each test gets its own HOME in TEST_TMPDIR.
"""

_HEADER = """#!/bin/sh
set -eu
export HOME="$TEST_TMPDIR"
export MCLE_BIN="${MCLE_BIN:-mcle}"
"""

def _quote(value):
    return "'" + value.replace("'", "'\\''") + "'"

def _launcher(ctx, command):
    script = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(script, _HEADER + command + ' "$@"\n', is_executable = True)
    runfiles = ctx.runfiles(files = [ctx.executable.test] + ctx.files.data)
    runfiles = runfiles.merge(ctx.attr.test[DefaultInfo].default_runfiles)
    return [DefaultInfo(executable = script, runfiles = runfiles)]

def _mcle_test_impl(ctx):
    words = ['exec "$MCLE_BIN" run --port 0 --kafka-port 0'] + [_quote(f) for f in ctx.attr.flags]
    words += ["--", _quote("./" + ctx.executable.test.short_path)]
    return _launcher(ctx, " ".join(words))

def _mcle_script_test_impl(ctx):
    return _launcher(ctx, "exec " + _quote("./" + ctx.executable.test.short_path))

_ATTRS = {
    "test": attr.label(mandatory = True, executable = True, cfg = "target", allow_files = True),
    "data": attr.label_list(allow_files = True),
}

mcle_test = rule(
    doc = "Runs `test` under `mcle run`, with the client settings of a private instance.",
    implementation = _mcle_test_impl,
    test = True,
    attrs = dict(_ATTRS, flags = attr.string_list(doc = "Flags of `mcle run`, e.g. --strict=L2.")),
)

mcle_script_test = rule(
    doc = "Runs a script that starts MCLE itself, from $MCLE_BIN.",
    implementation = _mcle_script_test_impl,
    test = True,
    attrs = _ATTRS,
)
