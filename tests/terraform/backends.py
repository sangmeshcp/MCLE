"""Keeps Terraform state in each cloud's remote backend on MCLE and applies concurrently.

Usage: python tests/terraform/backends.py [s3|azurerm|gcs|oci ...]
Env: TERRAFORM, MCLE_BIN and TF_STEP_TIMEOUT as for run.py. No provider is downloaded.

For each backend: init and apply a configuration whose provisioner waits for a file, so the
first apply holds the state lock; a second apply must fail to acquire it. Then the first apply
is released, the second directory applies after it, and its plan must be empty.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request

import run

SUBSCRIPTION = "00000000-0000-0000-0000-000000000000"
ACCOUNT_KEY = "bWNsZQ=="


def http(url, method, host, path, body=None, headers=None):
    req = urllib.request.Request(f"{url}{path}", data=body, method=method,
                                 headers={"Host": host, **(headers or {})})
    with urllib.request.urlopen(req) as r:
        return r.read()


def s3_setup(url, workdir):
    auth = "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=0"
    http(url, "PUT", "s3.us-east-1.amazonaws.com", "/mcle-tf-state", b"", {"Authorization": auth})
    return '''
    bucket       = "mcle-tf-state"
    key          = "backends/terraform.tfstate"
    region       = "us-east-1"
    access_key   = "test"
    secret_key   = "test"
    use_lockfile = true

    skip_credentials_validation = true
    skip_requesting_account_id  = true
    skip_metadata_api_check     = true
'''


def azurerm_setup(url, workdir):
    arm = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0.", "Content-Type": "application/json"}
    group = f"/subscriptions/{SUBSCRIPTION}/resourceGroups/tfstate"
    http(url, "PUT", "management.azure.com", f"{group}?api-version=2024-03-01",
         json.dumps({"location": "eastus"}).encode(), arm)
    account = f"{group}/providers/Microsoft.Storage/storageAccounts/mcletfstate?api-version=2023-05-01"
    http(url, "PUT", "management.azure.com", account,
         json.dumps({"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).encode(), arm)
    http(url, "PUT", "mcletfstate.blob.core.windows.net", "/tfstate?restype=container", b"",
         {"Authorization": "SharedKey mcletfstate:x", "x-ms-version": "2023-11-03"})
    return f'''
    storage_account_name = "mcletfstate"
    container_name       = "tfstate"
    key                  = "backends.tfstate"
    access_key           = "{ACCOUNT_KEY}"
'''


def gcs_setup(url, workdir):
    http(url, "POST", "storage.googleapis.com", "/storage/v1/b?project=mcle-project",
         json.dumps({"name": "mcle-tf-state"}).encode(),
         {"Authorization": "Bearer mcle", "Content-Type": "application/json"})
    return '''
    bucket       = "mcle-tf-state"
    prefix       = "backends"
    access_token = "mcle"
'''


def oci_setup(url, workdir):
    host = "objectstorage.us-ashburn-1.oraclecloud.com"
    auth = {"Authorization": 'Signature version="1",keyId="ocid1.tenancy.oc1..mcle/ocid1.user.oc1..mcle/00",'
                             'algorithm="rsa-sha256",headers="date (request-target) host",signature="AA=="'}
    namespace = json.loads(http(url, "GET", host, "/n/", headers=auth))
    http(url, "POST", host, f"/n/{namespace}/b",
         json.dumps({"name": "mcle-tf-state", "compartmentId": "ocid1.tenancy.oc1..mcle"}).encode(),
         {**auth, "Content-Type": "application/json"})
    return f'''
    bucket           = "mcle-tf-state"
    namespace        = "{namespace}"
    key              = "backends/terraform.tfstate"
    region           = "us-ashburn-1"
    auth             = "APIKey"
    tenancy_ocid     = "ocid1.tenancy.oc1..mcle"
    user_ocid        = "ocid1.user.oc1..mcle"
    fingerprint      = "00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff"
    private_key_path = "{run.signing_key(workdir)}"
'''


BACKENDS = {"s3": s3_setup, "azurerm": azurerm_setup, "gcs": gcs_setup, "oci": oci_setup}

CONFIG = '''
terraform {{
  backend "{backend}" {{{settings}  }}
}}

resource "terraform_data" "held" {{
  provisioner "local-exec" {{
    command = "touch '{work}/locked'; while [ ! -f '{work}/release' ]; do sleep 0.1; done"
  }}
}}

output "id" {{
  value = terraform_data.held.id
}}
'''


def terraform(args, cwd, env):
    p = subprocess.run([run.TF, *args, "-no-color"], cwd=cwd, env=env, capture_output=True, text=True,
                       timeout=int(os.environ.get("TF_STEP_TIMEOUT", "300")))
    return p.returncode, p.stdout + p.stderr


def check(code, out, what):
    if code != 0:
        raise AssertionError(f"{what} exited {code}:\n{out[-3000:]}")


def verify(backend, url, env, work):
    settings = BACKENDS[backend](url, work)
    dirs = []
    for name in ("first", "second"):
        d = os.path.join(work, name)
        os.makedirs(d)
        with open(os.path.join(d, "main.tf"), "w") as f:
            f.write(CONFIG.format(backend=backend, settings=settings, work=work))
        check(*terraform(["init", "-input=false"], d, env), f"init ({name})")
        dirs.append(d)
    first, second = dirs
    apply = ["apply", "-auto-approve", "-input=false"]
    log = open(os.path.join(work, "first.log"), "w+")
    holder = subprocess.Popen([run.TF, *apply, "-no-color"], cwd=first, env=env, stdout=log,
                              stderr=subprocess.STDOUT, start_new_session=True)
    try:
        deadline = time.time() + 120
        while not os.path.exists(os.path.join(work, "locked")):
            if holder.poll() is not None or time.time() > deadline:
                log.seek(0)
                raise AssertionError(f"first apply never held the lock:\n{log.read()[-3000:]}")
            time.sleep(0.05)
        code, out = terraform([*apply, "-lock-timeout=0s"], second, env)
        if code == 0 or "Error acquiring the state lock" not in out:
            raise AssertionError(f"second apply was not refused the lock (exit {code}):\n{out[-3000:]}")
    finally:
        open(os.path.join(work, "release"), "w").close()
        try:
            holder.wait(timeout=120)
        except subprocess.TimeoutExpired:
            os.killpg(holder.pid, 9)
    log.seek(0)
    check(holder.returncode, log.read(), "first apply")
    check(*terraform(apply, second, env), "apply after release")
    code, out = terraform(["plan", "-detailed-exitcode", "-input=false"], second, env)
    check(code, out, "plan from the second directory")
    check(*terraform(["destroy", "-auto-approve", "-input=false"], second, env), "destroy")


def main():
    wanted = sys.argv[1:] or list(BACKENDS)
    proc, url, d = run.start_mcle()
    proxy = run.tunnel(url)
    failed = []
    try:
        env = {**os.environ, "TF_IN_AUTOMATION": "1", "CHECKPOINT_DISABLE": "1",
               "SSL_CERT_FILE": run.ca_bundle(url, d), **run.proxy_env(proxy)}
        env["AWS_CA_BUNDLE"] = env["SSL_CERT_FILE"]
        for backend in wanted:
            work = tempfile.mkdtemp()
            try:
                verify(backend, url, env, work)
                print(f"PASS {backend}", flush=True)
                shutil.rmtree(work, ignore_errors=True)
            except (AssertionError, urllib.error.HTTPError, subprocess.TimeoutExpired) as e:
                detail = f"{e} {e.read().decode(errors='replace')}" if isinstance(e, urllib.error.HTTPError) else str(e)
                print(f"FAIL {backend}  {work}\n{detail}", flush=True)
                failed.append(backend)
    finally:
        proxy.shutdown()
        run.stop(proc)
        shutil.rmtree(d, ignore_errors=True)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
