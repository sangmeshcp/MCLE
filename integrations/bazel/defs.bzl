"""Tests, state snapshots and function packages with MCLE under Bazel."""

_FREE_PORTS = "--port 0 --kafka-port 0"
_MCLE = {
    "mcle": attr.label(
        doc = "The MCLE binary.",
        default = "@mcle_bin//:mcle",
        allow_single_file = True,
        cfg = "exec",
    ),
}
_SETTINGS = {
    "clouds": attr.string_list(doc = "Clouds to enable; all of them if empty."),
    "iam": attr.string(values = ["", "off", "audit", "enforce"]),
    "flags": attr.string_list(doc = "Other flags of the `mcle` command."),
}

McleFunctionInfo = provider(
    doc = "A packaged function.",
    fields = {
        "zip": "The deployment package.",
        "runtime": "The runtime it was written for, as the cloud names it.",
        "handler": "Its entry point, as the cloud names it.",
    },
)

def _quote(value):
    return "'" + value.replace("'", "'\\''") + "'"

def _settings(ctx):
    flags = []
    if ctx.attr.clouds:
        flags += ["--clouds", ",".join(ctx.attr.clouds)]
    if ctx.attr.iam:
        flags += ["--iam", ctx.attr.iam]
    return " ".join([_quote(f) for f in flags + ctx.attr.flags])

def _path(file):
    return _quote("./" + file.short_path)

def _launcher(ctx, body, files, targets = []):
    script = ctx.actions.declare_file(ctx.label.name + ".mcle.sh")
    header = [
        "#!/bin/sh",
        "set -eu",
        'export HOME="$TEST_TMPDIR"',
        'export MCLE_BIN="$PWD/"' + _quote(ctx.file.mcle.short_path),
    ]
    ctx.actions.write(script, "\n".join(header + body) + "\n", is_executable = True)
    runfiles = ctx.runfiles(files = [ctx.file.mcle] + files)
    runfiles = runfiles.merge_all([t[DefaultInfo].default_runfiles for t in targets])
    return [DefaultInfo(executable = script, runfiles = runfiles)]

def _mcle_test_impl(ctx):
    command = ['exec "$MCLE_BIN" run', _FREE_PORTS, _settings(ctx)]
    if ctx.attr.strict:
        command.append("--strict=" + ctx.attr.strict)
    if ctx.file.seed:
        command.append("--seed-file " + _path(ctx.file.seed))
    if ctx.file.state:
        command.append("--state-import " + _path(ctx.file.state))
    if ctx.file.faults:
        command.append("--faults " + _path(ctx.file.faults))
    command.append('--artifacts always --artifacts-dir "$TEST_UNDECLARED_OUTPUTS_DIR/mcle"')
    command += ["--", _path(ctx.executable.test), '"$@"']
    files = [f for f in [ctx.executable.test, ctx.file.seed, ctx.file.state, ctx.file.faults] if f]
    body = ["export MCLE_FUNCTIONS=" + ctx.attr.functions, " ".join(command)]
    return _launcher(ctx, body, files + ctx.files.data, [ctx.attr.test] + ctx.attr.data)

_TEST = {
    "test": attr.label(mandatory = True, executable = True, cfg = "target", allow_files = True),
    "data": attr.label_list(allow_files = True),
}

mcle_test = rule(
    doc = "Runs `test` against an MCLE of its own, with the client settings in its environment.",
    implementation = _mcle_test_impl,
    test = True,
    attrs = _MCLE | _SETTINGS | _TEST | {
        "seed": attr.label(allow_single_file = [".yaml", ".yml", ".json"]),
        "state": attr.label(allow_single_file = [".json"], doc = "A snapshot, such as an `mcle_state`."),
        "faults": attr.label(allow_single_file = [".json"], doc = "Fault rules, as a JSON list."),
        "strict": attr.string(values = ["", "L1", "L2"]),
        "functions": attr.string(default = "process", values = ["auto", "container", "process", "mock"]),
    },
)

def _mcle_script_test_impl(ctx):
    body = ["exec " + _path(ctx.executable.test) + ' "$@"']
    return _launcher(ctx, body, [ctx.executable.test] + ctx.files.data, [ctx.attr.test] + ctx.attr.data)

mcle_script_test = rule(
    doc = "Runs a script that starts MCLE itself, from $MCLE_BIN.",
    implementation = _mcle_script_test_impl,
    test = True,
    attrs = _MCLE | _TEST,
)

# Sources are links into the source tree, and Terraform writes next to them. `$@` holds
# pairs of a source and its path under the module.
_COPY_MODULE = """copy() {
  while [ $# -gt 0 ]; do
    mkdir -p "$(dirname "$work/$2")"
    cp -L "$1" "$work/$2"
    chmod u+w "$work/$2"
    shift 2
  done
}"""

def _under(ctx, directory):
    repo = "../" + ctx.label.repo_name if ctx.label.repo_name else ""
    parts = [p for p in [repo, ctx.label.package, directory.strip("/")] if p]
    return "/".join(parts) + "/" if parts else ""

def _relative(file, prefix):
    if not file.short_path.startswith(prefix):
        fail("{} is not under {}".format(file.short_path, prefix))
    return file.short_path.removeprefix(prefix)

def _module(ctx, path):
    prefix = _under(ctx, ctx.attr.module_dir)
    pairs = [(f, _relative(f, prefix)) for f in ctx.files.srcs]
    if ctx.file.lock_file:
        pairs.append((ctx.file.lock_file, ".terraform.lock.hcl"))
    return "copy " + " ".join([path(f) + " " + _quote(to) for f, to in pairs])

def _terraform(ctx, path):
    if ctx.file.terraform:
        return '"$PWD/"' + path(ctx.file.terraform)
    return '"${TERRAFORM:-terraform}"'

_TERRAFORM = {
    "module_dir": attr.string(doc = "The root module's directory in the package, if not the package itself."),
    "lock_file": attr.label(allow_single_file = True, doc = "The module's .terraform.lock.hcl."),
    "terraform": attr.label(
        allow_single_file = True,
        cfg = "exec",
        doc = "The Terraform or OpenTofu binary; else $TERRAFORM, else `terraform` on PATH.",
    ),
}

def _terraform_files(ctx):
    return ctx.files.srcs + [f for f in [ctx.file.lock_file, ctx.file.terraform] if f]

def _mcle_terraform_test_impl(ctx):
    command = ['exec "$MCLE_BIN" tf', _FREE_PORTS, _settings(ctx), "--terraform", '"$terraform"']
    if ctx.attr.strict:
        command.append("--strict=" + ctx.attr.strict)
    command.append('--artifacts always --artifacts-dir "$TEST_UNDECLARED_OUTPUTS_DIR/mcle"')
    command.append('check --dir "$work" "$@"')
    body = [
        'work="$TEST_TMPDIR/module"',
        _COPY_MODULE,
        _module(ctx, _path),
        "terraform=" + _terraform(ctx, _path),
        " ".join(command),
    ]
    return _launcher(ctx, body, _terraform_files(ctx) + ctx.files.data)

mcle_terraform_test = rule(
    doc = "Runs `mcle tf check` on a Terraform root module: apply, an empty second plan, destroy.",
    implementation = _mcle_terraform_test_impl,
    test = True,
    attrs = _MCLE | _SETTINGS | _TERRAFORM | {
        "srcs": attr.label_list(mandatory = True, allow_files = True),
        "data": attr.label_list(allow_files = True),
        "strict": attr.string(values = ["", "L1", "L2"]),
    },
)

def _mcle_state_impl(ctx):
    if bool(ctx.file.seed) == bool(ctx.files.srcs):
        fail("give either `seed` or the `srcs` of a Terraform module")
    out = ctx.actions.declare_file(ctx.label.name + ".json")
    path = lambda f: _quote(f.path)
    lines = [
        "set -eu",
        "tmp=$(mktemp -d)",
        "trap 'rm -rf \"$tmp\"' EXIT",
        'export HOME="$tmp" MCLE_BIN="$PWD/"' + path(ctx.file.mcle),
        'out="$PWD/"' + path(out),
    ]
    if ctx.file.seed:
        lines.append(" ".join([
            '"$MCLE_BIN" run',
            _FREE_PORTS,
            _settings(ctx),
            "--seed-file",
            path(ctx.file.seed),
            "-- \"$MCLE_BIN\" state export --file \"$out\"",
        ]))
    else:
        lines += [
            'work="$tmp/module"',
            _COPY_MODULE,
            _module(ctx, path),
            "terraform=" + _terraform(ctx, path),
            " ".join([
                '"$MCLE_BIN" tf',
                _FREE_PORTS,
                _settings(ctx),
                '--terraform "$terraform" check --dir "$work" --keep --export-state "$out"',
            ]),
        ]
    ctx.actions.run_shell(
        inputs = _terraform_files(ctx) + ([ctx.file.seed] if ctx.file.seed else []),
        tools = [ctx.file.mcle],
        outputs = [out],
        command = "\n".join(lines),
        mnemonic = "McleState",
        progress_message = "Building MCLE state %{label}",
        use_default_shell_env = True,
        # Terraform fetches the providers that its CLI configuration does not find locally.
        execution_requirements = {} if ctx.file.seed else {"requires-network": "1"},
    )
    return [DefaultInfo(files = depset([out]))]

mcle_state = rule(
    doc = "A state snapshot, built once from a seed file or by applying a Terraform module.",
    implementation = _mcle_state_impl,
    attrs = _MCLE | _SETTINGS | _TERRAFORM | {
        "seed": attr.label(allow_single_file = [".yaml", ".yml", ".json"]),
        "srcs": attr.label_list(allow_files = True, doc = "A Terraform root module."),
    },
)

def _mcle_function_impl(ctx):
    package = ctx.actions.declare_file(ctx.label.name + ".zip")
    prefix = _under(ctx, ctx.attr.strip_prefix)
    args = ctx.actions.args()
    args.add("cC", package)
    for f in ctx.files.srcs:
        args.add("{}={}".format(_relative(f, prefix), f.path))
    ctx.actions.run(
        executable = ctx.executable._zipper,
        arguments = [args],
        inputs = ctx.files.srcs,
        outputs = [package],
        mnemonic = "McleFunction",
    )
    return [
        DefaultInfo(files = depset([package]), runfiles = ctx.runfiles(files = [package])),
        McleFunctionInfo(zip = package, runtime = ctx.attr.runtime, handler = ctx.attr.handler),
    ]

mcle_function = rule(
    doc = "A function's deployment package: a zip whose bytes depend only on its sources.",
    implementation = _mcle_function_impl,
    attrs = {
        "srcs": attr.label_list(mandatory = True, allow_files = True),
        "strip_prefix": attr.string(doc = "A directory of the package to leave out of paths."),
        "runtime": attr.string(mandatory = True),
        "handler": attr.string(mandatory = True),
        "_zipper": attr.label(default = "@bazel_tools//tools/zip:zipper", executable = True, cfg = "exec"),
    },
)
