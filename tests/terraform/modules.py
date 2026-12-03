"""Runs published Terraform module examples, unchanged, against MCLE: init, apply, plan (must be
empty), destroy.

Usage: python tests/terraform/modules.py <cloud> [case ...]
Each case is `tests/terraform/<cloud>/modules/<case>.tfvars`; its first line names the example,
`# example: <repo>/<path>`. A second line `# skip: <reason>` records an example that fails
before any API call (an upstream bug) without running it. `{key_path}` in it becomes the API signing key's path. The
example runs inside a copy of its repo, with its own `*.auto.tfvars`. `modules.lock` pins every
repo the cases may reach to a commit. Module sources on GitHub or the registry are rewritten to local checkouts of those commits, so a
run never follows a moving branch. Env as for run.py, plus TF_MODULES_CACHE (checkouts; default
~/.cache/mcle/tf-modules) and TF_MODULES_RESULTS (default coverage/terraform/modules-<cloud>.json).
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

import run

ORGS = {"oci": "oracle-terraform-modules"}
REGISTRY_SUFFIX = {"oci": "oci"}

SOURCE = re.compile(r'source(\s*)=(\s*)"([^"]+)"')


def lock(cloud):
    pins = {}
    with open(os.path.join(run.HERE, cloud, "modules", "modules.lock")) as f:
        for line in f:
            line = line.split("#", 1)[0].strip()
            if line:
                repo, commit = line.split()
                pins[repo] = commit
    return pins


def checkout(cloud, key, pins):
    """A checkout of the commit pinned for `key` (`repo`, or `repo@ref` for a source with `?ref=`)."""
    if key not in pins:
        raise RuntimeError(f"{key} is not pinned in modules.lock")
    repo = key.split("@", 1)[0]
    cache = os.environ.get("TF_MODULES_CACHE") or os.path.expanduser("~/.cache/mcle/tf-modules")
    d = os.path.join(cache, f"{repo}@{pins[key]}")
    if not os.path.isdir(d):
        os.makedirs(cache, exist_ok=True)
        tmp = tempfile.mkdtemp(dir=cache)
        git = lambda *a: subprocess.run(["git", *a], cwd=tmp, check=True, capture_output=True)
        git("init", "-q")
        git("fetch", "-q", "--depth", "1", f"https://github.com/{ORGS[cloud]}/{repo}", pins[key])
        git("checkout", "-q", "FETCH_HEAD")
        shutil.rmtree(os.path.join(tmp, ".git"))
        try:
            os.rename(tmp, d)
        except OSError:
            shutil.rmtree(tmp, ignore_errors=True)
    return d


def resolve(cloud, source):
    """`(lock key, subdir)` for a module source in the cloud's org, else None."""
    org = ORGS[cloud]
    m = re.match(rf"^(?:git::)?(?:https://)?github\.com/{org}/([\w.-]+?)(?:\.git)?(?://([^?]*))?(?:\?ref=([^&]*).*)?$", source)
    if m:
        return m.group(1) + (f"@{m.group(3)}" if m.group(3) else ""), m.group(2) or ""
    m = re.match(rf"^(?:registry\.terraform\.io/)?{org}/([\w-]+)/{REGISTRY_SUFFIX[cloud]}(?://(.*))?$", source)
    if m:
        return f"terraform-{REGISTRY_SUFFIX[cloud]}-{m.group(1)}", m.group(2) or ""
    return None


def rewrite(cloud, path, root, pins, copied):
    """Points org module sources in `path` at copies under `root/.modules`; drops their `version`."""
    text = open(path).read()
    out, in_module, local = [], False, False
    for line in text.splitlines(keepends=True):
        s = line.strip()
        if re.match(r'^module\s+"', s):
            in_module, local = True, False
        elif in_module and s == "}" and not line.startswith((" ", "\t")):
            in_module = False
        m = SOURCE.search(line) if in_module and not s.startswith(("#", "//")) else None
        if m and (hit := resolve(cloud, m.group(3))):
            key, sub = hit
            if key not in copied:
                dest = os.path.join(root, ".modules", key)
                shutil.copytree(checkout(cloud, key, pins), dest)
                copied.add(key)
                rewrite_tree(cloud, dest, root, pins, copied)
            target = os.path.join(root, ".modules", key, sub)
            rel = os.path.relpath(target, os.path.dirname(path))
            line = line[: m.start(3)] + (rel if rel.startswith("../") else "./" + rel) + line[m.end(3):]
            local = True
        elif in_module and local and re.match(r"^version\s*=", s):
            continue
        out.append(line)
    open(path, "w").write("".join(out))


def rewrite_tree(cloud, d, root, pins, copied):
    for dirpath, dirs, files in os.walk(d):
        dirs[:] = [x for x in dirs if x not in (".git", ".terraform", ".modules")]
        for f in files:
            if f.endswith(".tf"):
                rewrite(cloud, os.path.join(dirpath, f), root, pins, copied)


def has_provider_block(d, name):
    pat = re.compile(rf'^provider\s+"{name}"\s*\{{', re.M)
    for f in os.listdir(d):
        if f.endswith(".tf") and not f.endswith("_override.tf"):
            body = open(os.path.join(d, f)).read()
            for block in pat.finditer(body):
                if "alias" not in body[block.end(): body.find("\n}", block.end())]:
                    return True
    return False


def cli_env(cloud, workdir):
    """Credentials in the environment, for modules that configure their own provider."""
    if cloud != "oci":
        return {}
    return {"OCI_TENANCY_OCID": "ocid1.tenancy.oc1..mcle", "OCI_USER_OCID": "ocid1.user.oc1..mcle",
            "OCI_FINGERPRINT": "00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff",
            "OCI_PRIVATE_KEY_PATH": run.signing_key(workdir), "OCI_REGION": "us-ashburn-1"}


def run_case(url, cloud, case, workdir, pins):
    tfvars = os.path.join(run.HERE, cloud, "modules", f"{case}.tfvars")
    lines = open(tfvars).read().splitlines() + [""]
    m = re.match(r"#\s*example:\s*([\w.-]+)/(\S+)", lines[0])
    if not m:
        raise RuntimeError(f"{tfvars}: first line must be `# example: <repo>/<path>`")
    repo, example = m.groups()
    skip = re.match(r"#\s*skip:\s*(.+)", lines[1])
    if skip:
        return {"case": case, "example": f"{repo}/{example}", "ok": None, "skipped": skip.group(1).strip()}, ""
    top = os.path.join(workdir, case)
    shutil.copytree(checkout(cloud, repo, pins), os.path.join(top, repo))
    d = os.path.join(top, repo, example)
    for f in os.listdir(d):
        if f in ("terraform.tfvars", "terraform.tfvars.json", ".terraform.lock.hcl") or f.startswith("terraform.tfstate"):
            os.remove(os.path.join(d, f))
    copied = set()
    rewrite_tree(cloud, os.path.join(top, repo), top, pins, copied)
    with open(os.path.join(d, "terraform.tfvars"), "w") as f:
        f.write(open(tfvars).read().replace("{key_path}", run.signing_key(workdir)))
    provider = run.provider_config(cloud, url, run.sandbox(url, None), workdir)
    provider = re.sub(r"(?s)^\s*terraform\s*\{.*?\n\}\n", "", provider)
    name = "mcle_override.tf" if has_provider_block(d, cloud) else "mcle_provider.tf"
    with open(os.path.join(d, name), "w") as f:
        f.write(provider)
    failed = run.cycle(url, d, cli_env(cloud, workdir), workdir)
    log = os.path.join(d, "terraform.log")
    run.cleanup(d, keep_log=bool(failed))
    res = {"case": case, "example": f"{repo}/{example}", "commit": pins[repo],
           "modules": {r: pins[r] for r in sorted(copied)}, "ok": not failed}
    if failed:
        res["failed"] = failed
    return res, log


def main():
    cloud = sys.argv[1]
    cases_dir = os.path.join(run.HERE, cloud, "modules")
    wanted = sys.argv[2:] or sorted(f[:-7] for f in os.listdir(cases_dir) if f.endswith(".tfvars"))
    pins = lock(cloud)
    results = []
    for case in wanted:
        proc, url, d = run.start_mcle()
        try:
            res, log = run_case(url, cloud, case, d, pins)
        except (RuntimeError, OSError, subprocess.CalledProcessError) as e:
            res, log = {"case": case, "ok": False, "failed": f"setup: {e}"}, ""
        finally:
            proc.terminate()
            proc.wait(timeout=5)
        results.append(res)
        if res["ok"] is None:
            print(f"SKIP {case} ({res['skipped']})", flush=True)
        else:
            print(("PASS " if res["ok"] else f"FAIL ({res['failed']}) ") + case + ("" if res["ok"] else f"  {log}"), flush=True)
    out = os.environ.get("TF_MODULES_RESULTS") or os.path.join(run.ROOT, "coverage", "terraform", f"modules-{cloud}.json")
    if not sys.argv[2:] or os.environ.get("TF_MODULES_RESULTS"):
        with open(out, "w") as f:
            json.dump({"cloud": cloud, "results": results}, f, indent=2)
            f.write("\n")
    sys.exit(0 if all(r["ok"] is not False for r in results) else 1)


if __name__ == "__main__":
    main()
