"""The MCLE binary the rules run: a release, or the one MCLE_BIN names."""

_VERSION = "0.3.0"
_SHA256 = {
    "aarch64-unknown-linux-musl": "1a35940a494c291682ffe463d6ae212c1a3880f1b5bde0ff5bfb9b782f7f7ab8",
    "universal-apple-darwin": "2fab673b338606027cc8fc4ce3b22f580d1e784f0fdec45b021f40624fe49666",
    "x86_64-unknown-linux-musl": "e9543f9ef6e9bff370ccfad79639dcef9ebaafe03700fc90ad1ed29c193c5447",
}

def _triple(os):
    if os.name.startswith("mac"):
        return "universal-apple-darwin"
    if os.name.startswith("linux"):
        cpu = {"aarch64": "aarch64", "amd64": "x86_64", "arm64": "aarch64", "x86_64": "x86_64"}.get(os.arch)
        if cpu:
            return cpu + "-unknown-linux-musl"
    fail("MCLE has no release for {} on {}".format(os.name, os.arch))

def _binary_impl(ctx):
    local = ctx.getenv("MCLE_BIN")
    if local:
        ctx.watch(local)
        ctx.symlink(local, "mcle")
    else:
        triple = _triple(ctx.os)
        sha256 = ctx.attr.sha256.get(triple)
        if not sha256:
            fail("give the sha256 of the {} archive of MCLE {}".format(triple, ctx.attr.version))
        name = "mcle-{}-{}".format(ctx.attr.version, triple)
        ctx.download_and_extract(
            url = "https://github.com/sangmeshcp/MCLE/releases/download/v{}/{}.tar.gz".format(ctx.attr.version, name),
            sha256 = sha256,
            strip_prefix = name,
        )
    ctx.file("BUILD.bazel", 'exports_files(["mcle"], visibility = ["//visibility:public"])\n')

_binary = repository_rule(
    implementation = _binary_impl,
    attrs = {"version": attr.string(), "sha256": attr.string_dict()},
)

def _mcle_impl(ctx):
    # The root module chooses; without a tag it gets the release these rules were written for.
    version, sha256 = _VERSION, _SHA256
    for module in ctx.modules:
        if module.is_root:
            for tag in module.tags.release:
                version, sha256 = tag.version, tag.sha256
    _binary(name = "mcle_bin", version = version, sha256 = sha256)

mcle = module_extension(
    implementation = _mcle_impl,
    tag_classes = {
        "release": tag_class(
            doc = "Another release than the default one.",
            attrs = {
                "version": attr.string(mandatory = True),
                "sha256": attr.string_dict(
                    mandatory = True,
                    doc = "By target triple, from the release's SHA256SUMS.",
                ),
            },
        ),
    },
)
