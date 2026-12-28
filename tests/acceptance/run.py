"""Runs a pinned Terraform provider's own acceptance tests against MCLE.

Usage: python tests/acceptance/run.py <aws|google|azurerm> [service ...]
Env: MCLE_BIN, TERRAFORM (default `terraform`), ACC_SOURCE (an existing checkout of the provider at
     the pinned tag; default a shallow clone in ACC_WORK), ACC_WORK (default a temp dir), ACC_RUN
     (test name pattern, default the provider's pinned one, `_basic$` unless set in PROVIDERS), ACC_JOBS (tests at once, default 4), ACC_RESULTS
     (JSON results path), ACC_TIMEOUT (seconds per service, default 5400).
The provider's code is fetched, built and run; none of it is kept in this repository.
Exits 0 whatever the tests say, and non-zero when nothing could be run.
"""
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

# The proxy that sends the clouds' hosts to MCLE, and the CA bundle that goes with it.
_spec = importlib.util.spec_from_file_location(
    "fixtures", os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "terraform", "run.py"))
fixtures = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(fixtures)

# These first apply with an older provider from the registry, which the proxy does not reach.
SKIP = "ExistingResource"

PROVIDERS = {
    "aws": {
        "repo": "https://github.com/hashicorp/terraform-provider-aws",
        "tag": "v6.75.0",
        "package": "./internal/service/{}",
        "services": ["sqs", "sns", "dynamodb", "iam", "s3"],
        "env": {"AWS_ACCESS_KEY_ID": "test", "AWS_SECRET_ACCESS_KEY": "test", "AWS_DEFAULT_REGION": "us-west-2"},
    },
    "google": {
        "repo": "https://github.com/hashicorp/terraform-provider-google",
        "tag": "v8.12.0",
        "package": "./google/services/{}",
        "services": ["storage", "pubsub", "resourcemanager"],
        "run": {
            "pubsub": "(_basic|BasicExample)$",
            # IAM: service accounts and the project's policy. The rest of the package needs an organization.
            "resourcemanager": "^TestAcc(ServiceAccount|ServiceAccountKey|DatasourceGoogleServiceAccount|"
                               "ProjectIamMember|ProjectIamBinding|ProjectIamPolicy|ProjectIamCustomRole)_basic$",
        },
        "env": {"GOOGLE_OAUTH_ACCESS_TOKEN": "mcle", "GOOGLE_PROJECT": "mcle-project",
                "GOOGLE_REGION": "us-central1", "GOOGLE_ZONE": "us-central1-a", "GOOGLE_USE_DEFAULT_CREDENTIALS": "true"},
    },
    "azurerm": {
        "repo": "https://github.com/hashicorp/terraform-provider-azurerm",
        "tag": "v5.16.0",
        "package": "./internal/services/{}",
        "services": ["storage", "servicebus", "keyvault", "authorization", "managedidentity"],
        "run": {
            "authorization": "(_basic|TestAccRoleAssignment_(roleName|builtin|custom|resourceGroupScoped|subscriptionScoped))$",
            "managedidentity": "(_basic|TestAccFederatedIdentityCredential_sequential)$",
        },
        # The provider has one test package per resource: these are the pinned ones.
        "packages": {
            s: [f"{s}/resources/{r}" for r in resources.split()] for s, resources in {
                "storage": "storage_account storage_container storage_blob storage_queue storage_table",
                "servicebus": "servicebus_namespace servicebus_queue servicebus_topic servicebus_subscription",
                "keyvault": "key_vault key_vault_secret key_vault_key",
                "authorization": "role_assignment role_definition",
                "managedidentity": "user_assigned_identity federated_identity_credential",
            }.items()},
        # {host} is MCLE's address, which also serves the metadata and the tokens.
        "env": {"ARM_METADATA_HOSTNAME": "{host}", "ARM_SUBSCRIPTION_ID": "00000000-0000-0000-0000-000000000000",
                "ARM_TENANT_ID": "00000000-0000-0000-0000-000000000001",
                "ARM_CLIENT_ID": "00000000-0000-0000-0000-000000000002", "ARM_CLIENT_SECRET": "mcle",
                "ARM_RESOURCE_PROVIDER_REGISTRATIONS": "none", "ARM_TEST_LOCATION": "eastus",
                "ARM_TEST_LOCATION_ALT": "westus", "ARM_TEST_LOCATION_ALT2": "westus2"},
    },
}

# Downloads of Terraform and of the providers some tests use besides their own go direct.
DIRECT = "registry.terraform.io,releases.hashicorp.com,github.com,.githubusercontent.com"


def start(workdir):
    port_file = os.path.join(workdir, "port.json")
    if os.path.exists(port_file):
        os.remove(port_file)
    log = open(os.path.join(workdir, "mcle.log"), "w")
    p = subprocess.Popen([os.environ.get("MCLE_BIN", "mcle"), "start", "--port", "0", "--port-file", port_file,
                          "--kafka-port", "0"], stdout=log, stderr=log)
    for _ in range(300):
        if os.path.exists(port_file) and os.path.getsize(port_file):
            return p, json.load(open(port_file))["url"]
        if p.poll() is not None:
            break
        time.sleep(0.1)
    sys.exit(f"MCLE did not start: see {log.name}")


def reason(lines):
    """The first line of a failure that says what went wrong."""
    text = "".join(lines)
    for pattern in (r"(?:api error|operation error)[^\n]*", r"Error: [^\n]*", r"Attribute '[^\n]*",
                    r"panic: [^\n]*", r"[^\n]*(?:not empty|unexpected)[^\n]*"):
        if m := re.search(pattern, text):
            return re.sub(r"\s+", " ", m.group(0))[:240]
    return "see the log"


def run(spec, service, source, url, workdir):
    """The results of a service's tests, or None if one of its packages did not build."""
    results = {}
    for package in spec.get("packages", {}).get(service, [service]):
        one = run_package(spec, service, package, source, url, workdir)
        if one is None:
            return None
        results.update(one)
    return results


def run_package(spec, service, name, source, url, workdir):
    file = name.replace("/", "-")
    binary = os.path.join(workdir, f"{file}.test")
    package = spec["package"].format(name)
    built = subprocess.run(["go", "test", "-c", "-o", binary, package], cwd=source)
    if built.returncode != 0 or not os.path.exists(binary):
        return None
    ca = fixtures.ca_bundle(url, workdir)
    proxy = fixtures.tunnel(url)
    provider_env = {k: v.replace("{host}", url.split("://", 1)[1]) for k, v in spec["env"].items()}
    pattern = os.environ.get("ACC_RUN") or spec.get("run", {}).get(service, "_basic$")
    env = {**os.environ, **provider_env, "TF_ACC": "1", "CHECKPOINT_DISABLE": "1", "SSL_CERT_FILE": ca,
           "AWS_CA_BUNDLE": ca, "HTTPS_PROXY": f"http://127.0.0.1:{proxy.server_address[1]}",
           "NO_PROXY": f"127.0.0.1,localhost,{DIRECT}", "TF_ACC_TERRAFORM_PATH": shutil.which(os.environ.get("TERRAFORM", "terraform"))}
    for name in ("HTTP_PROXY", "http_proxy", "https_proxy", "no_proxy"):
        env.pop(name, None)
    timeout = int(os.environ.get("ACC_TIMEOUT", "5400"))
    out = subprocess.run(
        ["go", "tool", "test2json", binary, "-test.v=test2json", f"-test.run={pattern}",
         f"-test.skip={SKIP}", f"-test.parallel={os.environ.get('ACC_JOBS', '4')}", f"-test.timeout={timeout}s"],
        cwd=os.path.join(source, package), env=env, capture_output=True, text=True)
    proxy.shutdown()
    os.remove(binary)
    with open(os.path.join(workdir, f"{file}.log"), "w") as f:
        f.write(out.stdout + out.stderr)
    output, results = {}, {}
    for line in out.stdout.splitlines():
        try:
            e = json.loads(line)
        except ValueError:
            continue
        test = e.get("Test")
        if not test or "/" in test:
            continue
        if e["Action"] == "output":
            output.setdefault(test, []).append(e["Output"])
        elif e["Action"] in ("pass", "fail", "skip"):
            results[test] = {"result": e["Action"]}
    for test in output:
        r = results.setdefault(test, {"result": "fail"})
        if r["result"] == "fail":
            r["reason"] = reason(output[test])
    return results


def main():
    if len(sys.argv) < 2 or sys.argv[1] not in PROVIDERS:
        sys.exit(__doc__)
    spec = PROVIDERS[sys.argv[1]]
    workdir = os.environ.get("ACC_WORK") or tempfile.mkdtemp(prefix="mcle-acc-")
    os.makedirs(workdir, exist_ok=True)
    source = os.environ.get("ACC_SOURCE")
    if not source:
        source = os.path.join(workdir, "source")
        subprocess.run(["git", "clone", "-q", "--depth", "1", "-b", spec["tag"], spec["repo"], source], check=True)
    mcle, url = start(workdir)
    all_results = {}
    try:
        for service in sys.argv[2:] or spec["services"]:
            results = run(spec, service, source, url, workdir)
            if results is None:
                print(f"{service}: the tests did not build", file=sys.stderr)
                continue
            all_results[service] = results
            count = lambda r: sum(v["result"] == r for v in results.values())
            print(f"\n{service}: {count('pass')} passed, {count('fail')} failed, {count('skip')} skipped")
            for name, r in sorted(results.items()):
                if r["result"] == "fail":
                    print(f"  FAIL {name}: {r['reason']}")
    finally:
        mcle.terminate()
        mcle.wait()
    if not any(all_results.values()):
        sys.exit("no test ran")
    if path := os.environ.get("ACC_RESULTS"):
        with open(path, "w") as f:
            json.dump({"provider": sys.argv[1], "version": spec["tag"], "services": all_results}, f, indent=2,
                      sort_keys=True)
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a") as f:
            f.write(f"### {sys.argv[1]} {spec['tag']}\n\n| Service | Passed | Failed | Skipped |\n|---|---|---|---|\n")
            for s, results in all_results.items():
                n = lambda r: sum(v["result"] == r for v in results.values())
                f.write(f"| {s} | {n('pass')} | {n('fail')} | {n('skip')} |\n")


if __name__ == "__main__":
    main()
