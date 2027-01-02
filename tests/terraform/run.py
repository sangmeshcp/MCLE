"""Runs Terraform fixtures against MCLE: init, apply, plan (must be empty), destroy.

Usage: python tests/terraform/run.py [cloud] [resource ...]
Env: TERRAFORM (binary, default `terraform`), TF_CLI_CONFIG_FILE (e.g. a provider mirror),
     TF_PLUGIN_CACHE_DIR (shared provider cache; default a temp dir), MCLE_BIN,
     TF_RESULTS (JSON results path, default coverage/terraform/results-<cloud>.json),
     TF_KEEP (keep work dirs; by default only failing fixtures' logs are kept),
     TF_PROVIDER_VERSION (provider version constraint, e.g. `~> 5.0`; default the latest),
     TF_STEP_TIMEOUT (seconds per terraform command, default 600), TF_XFAIL (expected failures),
     TF_JOBS (fixtures run at once, default the CPU count).
Data-plane hosts (`<vault>.vault.azure.net`, …) reach the emulator through a local CONNECT
proxy that tunnels every host to it (HTTPS_PROXY for apply/plan/destroy; init downloads directly).
Each fixture `tests/terraform/<cloud>/<resource>.tf` runs in its own sandbox; the first fixture for
each set of providers runs alone so the plugin cache is filled before the others run at once. Its
`# verifies(L1): <cloud>/<service>: Op, …` markers must name operations the run actually called.
A fixture for a resource type that older providers lack says so with
`# needs: hashicorp/aws >= 6.23.0`; with TF_PROVIDER_VERSION set and an older provider installed,
it is reported as N/A after init. Without TF_PROVIDER_VERSION the marker is ignored.
Markers are checked against the latest provider only: with TF_PROVIDER_VERSION set, an older
provider may call other operations, so only the apply/plan/destroy cycle is checked.
"""
import concurrent.futures
import json
import os
import re
import shutil
import signal
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
HERE = os.path.dirname(os.path.abspath(__file__))
TF = os.environ.get("TERRAFORM", "terraform")

PROVIDERS = {
    "aws": '''
terraform {
  required_providers {
    aws = { source = "hashicorp/aws" }
  }
}
provider "aws" {
  region                      = "us-east-1"
  access_key                  = "{access_key}"
  secret_key                  = "test"
  skip_credentials_validation = true
  skip_requesting_account_id  = true
  skip_metadata_api_check     = true
}
''',
    "azure": '''
terraform {
  required_providers {
    azurerm = { source = "hashicorp/azurerm" }
  }
}
provider "azurerm" {
  features {}
  metadata_host                   = "{host}"
  use_msi                         = true
  msi_endpoint                    = "{url}/metadata/identity/oauth2/token"
  subscription_id                 = "00000000-0000-0000-0000-000000000000"
  tenant_id                       = "00000000-0000-0000-0000-000000000001"
  resource_provider_registrations = "none"
}
''',
    "gcp": '''
terraform {
  required_providers {
    google = { source = "hashicorp/google" }
  }
}
provider "google" {
  project                         = "mcle-project"
  region                          = "us-central1"
  zone                            = "us-central1-a"
  access_token                    = "mcle"
  add_terraform_attribution_label = false
}
''',
    "oci": '''
terraform {
  required_providers {
    oci = { source = "oracle/oci" }
  }
}
provider "oci" {
  region           = "us-ashburn-1"
  tenancy_ocid     = "ocid1.tenancy.oc1..mcle"
  user_ocid        = "ocid1.user.oc1..mcle"
  fingerprint      = "00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff"
  private_key_path = "{key_path}"
}
''',
    "ibm": '''
terraform {
  required_providers {
    ibm = { source = "IBM-Cloud/ibm" }
  }
}
provider "ibm" {
  ibmcloud_api_key = "mcle"
  region           = "us-south"
}
''',
}
# Providers that cannot name a sandbox (no access key, no custom header): each fixture gets its
# own emulator and uses the default sandbox.
OWN_EMULATOR = {"azure", "gcp", "oci", "ibm"}


def start_mcle():
    binary = os.environ.get("MCLE_BIN") or os.path.join(ROOT, "target", "debug", "mcle")
    d = tempfile.mkdtemp()
    port_file = os.path.join(d, "port.json")
    proc = subprocess.Popen([binary, "start", "--port", "0", "--port-file", port_file],
                            stdout=subprocess.DEVNULL, stderr=open(os.path.join(d, "mcle.log"), "w"))
    deadline = time.time() + 10
    while not os.path.exists(port_file) or os.path.getsize(port_file) == 0:
        if time.time() > deadline or proc.poll() is not None:
            raise RuntimeError("mcle did not start")
        time.sleep(0.05)
    with open(port_file) as f:
        return proc, f"http://127.0.0.1:{json.load(f)['http']}", d


class Skip(str):
    """Why a fixture does not apply to the installed provider."""


class Tunnel(socketserver.ThreadingMixIn, socketserver.TCPServer):
    """CONNECT proxy sending every tunnel to the emulator, which serves TLS by SNI."""
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, target):
        self.target = target
        super().__init__(("127.0.0.1", 0), TunnelHandler)


class TunnelHandler(socketserver.StreamRequestHandler):
    def handle(self):
        head = [self.rfile.readline()]
        while head[-1] not in (b"\r\n", b"\n", b""):
            head.append(self.rfile.readline())
        upstream = socket.create_connection(self.server.target)
        # Bytes that came with the headers are in rfile's buffer, out of the pump's reach.
        self.connection.setblocking(False)
        buffered = self.rfile.read1(65536) or b""
        self.connection.setblocking(True)
        if head[0].startswith(b"CONNECT "):
            self.wfile.write(b"HTTP/1.1 200 Connection established\r\n\r\n")
            self.wfile.flush()
        else:
            # Plain HTTP to a prefixed host name (`api.127.0.0.1`): the emulator takes the
            # absolute form as it is.
            upstream.sendall(b"".join(head) + buffered)

        def pump(src, dst):
            try:
                while data := src.recv(65536):
                    dst.sendall(data)
            except OSError:
                pass
            finally:
                for s in (src, dst):
                    try:
                        s.shutdown(socket.SHUT_RDWR)
                    except OSError:
                        pass

        t = threading.Thread(target=pump, args=(upstream, self.connection), daemon=True)
        t.start()
        pump(self.connection, upstream)
        t.join()
        upstream.close()


def tunnel(url):
    host, port = url.split("://", 1)[1].split(":")
    server = Tunnel((host, int(port)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def sandbox(url, name):
    if name is None:
        return {"id": "default", "access_key": "", "env": {}}
    req = urllib.request.Request(f"{url}/_mcle/sandboxes", data=json.dumps({"id": name}).encode(), method="POST")
    return json.load(urllib.request.urlopen(req))


def called_ops(url, sandbox_id):
    """`cloud/service` -> operations called in the sandbox (from the coverage report)."""
    req = urllib.request.Request(f"{url}/_mcle/report?format=json", headers={"x-mcle-sandbox": sandbox_id})
    report = json.load(urllib.request.urlopen(req))
    ops = {}
    for e in report.get("entries", []):
        if e.get("status", 500) < 500:
            ops.setdefault(f"{e['cloud']}/{e['service']}", set()).add(e["op"])
    return ops


def unexercised(fixture, ops):
    """Markers in `fixture` naming operations the run did not call successfully."""
    missing = []
    for line in open(fixture):
        m = re.search(r"verifies\((L\d)\):\s*([a-z]+/[a-z0-9]+):(.*)", line)
        if m:
            for op in (o.strip() for o in m.group(3).split(",")):
                if op and op not in ops.get(m.group(2), set()):
                    missing.append(f"{m.group(2)}/{op}")
    return missing


def tf(args, cwd, env, log):
    p = subprocess.Popen([TF, *args, "-no-color"], cwd=cwd, env=env, stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, text=True, start_new_session=True)
    try:
        out, _ = p.communicate(timeout=int(os.environ.get("TF_STEP_TIMEOUT", "600")))
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL)
        out, _ = p.communicate()
        out += "\ntimed out"
    log.write(f"$ terraform {' '.join(args)}\n{out}\n")
    return 124 if out.endswith("timed out") else p.returncode


def ca_bundle(url, workdir):
    """System roots plus the emulator's CA, for providers that only speak HTTPS."""
    path = os.path.join(workdir, "ca-bundle.pem")
    system = next((p for p in ("/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt") if os.path.exists(p)), None)
    with open(path, "w") as f:
        if system:
            f.write(open(system).read())
        f.write(urllib.request.urlopen(f"{url}/_mcle/ca.pem").read().decode())
    return path


def signing_key(workdir):
    """A throwaway RSA key for providers that sign requests; MCLE reads the signature, not checks it."""
    path = os.path.join(workdir, "signing-key.pem")
    if not os.path.exists(path):
        subprocess.run(["openssl", "genrsa", "-out", path, "2048"], check=True, capture_output=True)
    return path


def outputs_only(d, env):
    """True when a plan changes only output values. Providers can store an empty collection as null
    at create and as empty on refresh; that reaches outputs but changes no resource."""
    p = subprocess.run([TF, "show", "-json", "mcle.tfplan"], cwd=d, env=env, capture_output=True, text=True)
    if p.returncode != 0:
        return False
    changes = json.loads(p.stdout).get("resource_changes") or []
    return all(c["change"]["actions"] in (["no-op"], ["read"]) for c in changes)


def version_tuple(v):
    return tuple(int(x) for x in re.findall(r"\d+", v.split("-")[0]))


def too_old(d, fixture):
    """Why the installed provider predates the fixture's `# needs:` marker, or None."""
    with open(os.path.join(d, ".terraform.lock.hcl")) as f:
        lock = f.read()
    for source, minimum in re.findall(r"^# needs: (\S+) >= ([\d.]+)\s*$", fixture, re.M):
        m = re.search(rf'provider "[^"]*/{re.escape(source)}" \{{\s*version\s*=\s*"([^"]+)"', lock, re.I)
        if not m:
            raise RuntimeError(f"`# needs: {source}` names a provider the fixture does not use")
        if version_tuple(m.group(1)) < version_tuple(minimum):
            return f"needs {source} >= {minimum}, has {m.group(1)}"
    return None


def proxy_env(proxy):
    """Sends a child through `proxy`. Both spellings: some SDKs prefer the lowercase ones."""
    url = f"http://127.0.0.1:{proxy.server_address[1]}"
    local = "127.0.0.1,localhost"
    return {"HTTPS_PROXY": url, "https_proxy": url, "HTTP_PROXY": url, "http_proxy": url,
            "NO_PROXY": local, "no_proxy": local}


def cycle(url, d, sb_env, workdir, after_init=None):
    """init, apply, an empty plan, destroy in `d`; returns the failed step's name, or None.
    `after_init` can stop the cycle after init; its non-None result is returned as `Skip`."""
    # Without a lock file Terraform ignores the plugin cache and downloads every provider again.
    env = {**os.environ, **sb_env, "AWS_ENDPOINT_URL": url, "TF_IN_AUTOMATION": "1", "CHECKPOINT_DISABLE": "1",
           "TF_PLUGIN_CACHE_DIR": os.environ.get("TF_PLUGIN_CACHE_DIR") or os.path.join(workdir, ".plugins"),
           "TF_PLUGIN_CACHE_MAY_BREAK_DEPENDENCY_LOCK_FILE": "true", "SSL_CERT_FILE": ca_bundle(url, d)}
    # AWS-derived SDKs (IBM COS) replace the default roots with this bundle when it is set.
    env["AWS_CA_BUNDLE"] = env["SSL_CERT_FILE"]
    os.makedirs(env["TF_PLUGIN_CACHE_DIR"], exist_ok=True)
    proxy = tunnel(url)
    proxied = {**env, **proxy_env(proxy)}
    steps = [
        ("init", ["init", "-input=false"]),
        ("apply", ["apply", "-auto-approve", "-input=false"]),
        ("plan", ["plan", "-detailed-exitcode", "-input=false", "-out=mcle.tfplan"]),
        ("destroy", ["destroy", "-auto-approve", "-input=false"]),
    ]
    try:
        with open(os.path.join(d, "terraform.log"), "w") as log:
            for name, args in steps:
                code = tf(args, d, env if name == "init" else proxied, log)
                if name == "plan" and code == 2 and outputs_only(d, proxied):
                    code = 0
                if code != 0:
                    if name == "plan" and code == 2:
                        name = "plan (not empty)"
                    if name in ("apply", "plan", "plan (not empty)"):
                        with open(os.path.join(d, "cleanup.log"), "w") as cleanup_log:
                            tf(["destroy", "-auto-approve", "-input=false"], d, proxied, cleanup_log)
                    return name
                if name == "init" and after_init and (reason := after_init()):
                    return Skip(reason)
        return None
    finally:
        proxy.shutdown()


def provider_config(cloud, url, sb, workdir):
    cfg = (PROVIDERS[cloud].replace("{access_key}", sb["access_key"]).replace("{key_path}", signing_key(workdir))
           .replace("{url}", url).replace("{host}", url.split("://", 1)[1]))
    if os.environ.get("TF_PROVIDER_VERSION"):
        cfg = re.sub(r'(source = "[^"]+")', rf'\1, version = "{os.environ["TF_PROVIDER_VERSION"]}"', cfg, count=1)
    return cfg


def merge_required_providers(cfg, fixture):
    """A module may declare required_providers once: a fixture that needs another provider
    (e.g. azapi) declares its own block, and the default provider's entry moves into it."""
    if "required_providers {" not in fixture:
        return cfg, fixture
    block = re.search(r"terraform \{\s*required_providers \{\n(.*?)\n\s*\}\s*\}\n", cfg, re.S)
    cfg = cfg[:block.start()] + cfg[block.end():]
    return cfg, fixture.replace("required_providers {\n", "required_providers {\n" + block.group(1) + "\n", 1)


def run_fixture(url, cloud, resource, workdir):
    sb = sandbox(url, None if cloud in OWN_EMULATOR else f"tf-{resource.replace('_', '-')}")
    d = os.path.join(workdir, resource)
    os.makedirs(d, exist_ok=True)
    cfg = provider_config(cloud, url, sb, workdir)
    with open(os.path.join(HERE, cloud, f"{resource}.tf")) as f:
        fixture = f.read()
    cfg, fixture = merge_required_providers(cfg, fixture)
    files = os.path.join(HERE, cloud, "files", resource)
    if os.path.isdir(files):
        shutil.copytree(files, d, dirs_exist_ok=True)
    with open(os.path.join(d, "provider.tf"), "w") as f:
        f.write(cfg)
    with open(os.path.join(d, "main.tf"), "w") as f:
        f.write(fixture)
    log_path = os.path.join(d, "terraform.log")
    older = os.environ.get("TF_PROVIDER_VERSION")
    check = (lambda: too_old(d, fixture)) if older else None
    failed = cycle(url, d, sb["env"], workdir, check)
    if isinstance(failed, Skip):
        cleanup(d, keep_log=False)
        return {"resource": resource, "ok": True, "skipped": str(failed), "log": log_path}
    if failed:
        cleanup(d, keep_log=True)
        return {"resource": resource, "ok": False, "failed": failed, "log": log_path}
    ops = called_ops(url, sb["id"])
    missing = [] if os.environ.get("TF_PROVIDER_VERSION") else unexercised(os.path.join(HERE, cloud, f"{resource}.tf"), ops)
    if missing:
        cleanup(d, keep_log=True)
        return {"resource": resource, "ok": False, "failed": f"markers not exercised: {', '.join(missing)}", "log": log_path}
    cleanup(d, keep_log=False)
    return {"resource": resource, "ok": True, "log": log_path, "ops": {k: sorted(v) for k, v in sorted(ops.items())}}


def cleanup(d, keep_log):
    if os.environ.get("TF_KEEP"):
        return
    if keep_log:
        shutil.rmtree(os.path.join(d, ".terraform"), ignore_errors=True)
    else:
        shutil.rmtree(d, ignore_errors=True)


def stop(proc):
    proc.terminate()
    proc.wait(timeout=5)


def providers(cloud, resource):
    with open(os.path.join(HERE, cloud, f"{resource}.tf")) as f:
        return tuple(sorted(re.findall(r'source\s*=\s*"([^"]+)"', f.read())))


def failure_excerpt(log, limit=40):
    """Terraform's error block, so a CI log shows why a fixture failed without the work dir."""
    try:
        with open(log) as f:
            lines = f.read().splitlines()
    except OSError:
        return ""
    start = next((i for i, line in enumerate(lines) if line.startswith("Error:")), max(len(lines) - limit, 0))
    return "\n".join("    " + line for line in lines[start:start + limit])


def main():
    cloud = sys.argv[1] if len(sys.argv) > 1 else "aws"
    wanted = sys.argv[2:] or sorted(f[:-3] for f in os.listdir(os.path.join(HERE, cloud)) if f.endswith(".tf"))
    # Known failures (TF_XFAIL=a,b): reported, not fatal; an unexpected pass is fatal so the list shrinks.
    xfail = {x for x in os.environ.get("TF_XFAIL", "").split(",") if x}
    jobs = int(os.environ.get("TF_JOBS") or os.cpu_count() or 1)
    d = tempfile.mkdtemp()
    signing_key(d)
    shared = None if cloud in OWN_EMULATOR else start_mcle()
    out_lock = threading.Lock()

    def one(r):
        if shared:
            res = run_fixture(shared[1], cloud, r, d)
        else:
            proc, url, _ = start_mcle()
            try:
                res = run_fixture(url, cloud, r, d)
            finally:
                stop(proc)
        tag = ("XPASS " if r in xfail else "PASS ") if res["ok"] else ("XFAIL" if r in xfail else "FAIL") + f" ({res['failed']}) "
        if "skipped" in res:
            tag = f"N/A ({res['skipped']}) "
        with out_lock:
            print(tag + r + ("" if res["ok"] else f"  {res['log']}"), flush=True)
            if not res["ok"]:
                print(failure_excerpt(res["log"]), flush=True)
        return res

    seen, first, rest = set(), [], []
    for r in wanted:
        key = providers(cloud, r)
        (rest if key in seen else first).append(r)
        seen.add(key)
    try:
        done = {r: one(r) for r in first}
        with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as pool:
            done.update(zip(rest, pool.map(one, rest)))
    finally:
        if shared:
            stop(shared[0])
        shutil.rmtree(os.path.join(d, ".plugins"), ignore_errors=True)
    results = [done[r] for r in wanted]
    out = os.environ.get("TF_RESULTS") or os.path.join(ROOT, "coverage", "terraform", f"results-{cloud}.json")
    if not sys.argv[2:] or os.environ.get("TF_RESULTS"):
        with open(out, "w") as f:
            json.dump({"cloud": cloud, "results": [{k: v for k, v in x.items() if k != "log"} for x in results]}, f, indent=2)
            f.write("\n")
    sys.exit(0 if all("skipped" in x or x["ok"] != (r in xfail) for r, x in zip(wanted, results)) else 1)


if __name__ == "__main__":
    main()
