# verifies(L2): azure/functions: Kudu_ZipDeploy, Functions_InvokeGet, Functions_InvokePost
"""Workers that need the Azure Functions host (RFC 0009) against a stand-in container CLI. The real
host image runs in test_azure_functions_host_real.py."""
import uuid

import requests
from azure.mgmt.web import WebSiteManagementClient

from compute_fake import emulator, free_port, linux, until
from test_azure_functions import SUB, _Bearer, _UnusedCredential, make_app, package

pytestmark = linux
IMAGE = "mcr.example/azure-functions/powershell:test"


def web_client(url):
    return WebSiteManagementClient(_UnusedCredential(), SUB, base_url=url, authentication_policy=_Bearer())


def on(**env):
    return {"MCLE_RUNTIME_IMAGE_AZURE_POWERSHELL": IMAGE, **env}


def app_of(url, port, **settings):
    name = make_app(web_client(url), "powershell", {"WEBSITES_PORT": str(port), **settings})
    requests.post(f"{url}/api/zipdeploy", data=package({"host.json": "{}", "f/run.ps1": "x"}),
                  headers={"Host": f"{name}.scm.azurewebsites.net"}).raise_for_status()
    return name, {"Host": f"{name}.azurewebsites.net"}


def test_the_host_runs_the_package_and_is_removed_with_the_app(tmp_path):
    for e in emulator(tmp_path, on()):
        name, host = app_of(e.url, free_port(), GREETING="hi")
        r = requests.get(f"{e.url}/api/hello?x=1", headers=host, timeout=30)
        assert r.status_code == 200, r.text
        assert r.json() == {"path": "/api/hello?x=1", "files": [".ready", "f", "host.json"], "worker": "powershell",
                            "greeting": "hi"}
        assert requests.post(f"{e.url}/api/hello", headers=host, data="b", timeout=30).status_code == 200
        (run,) = e.commands("run ")
        assert IMAGE in run.split() and "--privileged" not in run
        assert "--security-opt=no-new-privileges" in run and " -p " not in run

        # The master key MCLE adds opens nothing to a caller.
        for path in ["/admin/functions", "/%61dmin/functions", "/runtime/webhooks/x"]:
            assert requests.get(f"{e.url}{path}", headers=host, timeout=30).status_code in (404, 501), path

        # A new deployment replaces the host.
        requests.post(f"{e.url}/api/zipdeploy", data=package({"host.json": "{}", "g/run.ps1": "y"}),
                      headers={"Host": f"{name}.scm.azurewebsites.net"}).raise_for_status()
        r = requests.get(f"{e.url}/api/hello", headers=host, timeout=30)
        assert r.json()["files"] == [".ready", "g", "host.json"], r.text
        assert len(e.commands("run ")) == 2

        web_client(e.url).web_apps.delete("rg-functions", name)
        until(lambda: len(e.removed()) == 2, "both containers to go")


def test_without_an_image_or_sidecars(tmp_path):
    from conftest import start

    for e in emulator(tmp_path):
        _, host = app_of(e.url, 1)
        r = requests.get(f"{e.url}/api/hello", headers=host, timeout=30)
        assert r.status_code == 501 and "MCLE_RUNTIME_IMAGE_AZURE_POWERSHELL" in r.text, r.text
        assert e.commands("run ") == []
    for url in start(on()):
        _, host = app_of(url, 1)
        assert requests.get(f"{url}/api/hello", headers=host, timeout=30).status_code == 500
