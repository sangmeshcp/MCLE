"""The real Azure Functions host running a PowerShell app. It runs only where you name the image,
since its terms are yours to accept (decision 0066):

    MCLE_TEST_SIDECARS=docker \\
    MCLE_RUNTIME_IMAGE_AZURE_POWERSHELL=mcr.microsoft.com/azure-functions/powershell:4-powershell7.4 \\
    pytest tests/sdk/test_azure_functions_host_real.py"""
import json
import os

import pytest
import requests

from conftest import start
from test_azure_functions import make_app, package
from test_azure_functions_host import web_client
from test_kubernetes_real import LABELLED, cli, diagnose

REAL = os.environ.get("MCLE_TEST_SIDECARS")
IMAGE = os.environ.get("MCLE_RUNTIME_IMAGE_AZURE_POWERSHELL")
pytestmark = pytest.mark.skipif(not (REAL and IMAGE), reason="set MCLE_TEST_SIDECARS and the host image")
APP = {
    "host.json": '{"version": "2.0"}',
    "hello/function.json": json.dumps({"bindings": [
        {"type": "httpTrigger", "direction": "in", "name": "Request", "methods": ["get"], "authLevel": "function"},
        {"type": "http", "direction": "out", "name": "Response"}]}),
    "hello/run.ps1": "param($Request)\nPush-OutputBinding -Name Response -Value "
                     "@{ StatusCode = 200; Body = \"hello $($Request.Query.name) $env:GREETING\" }\n",
}


def test_a_powershell_app():
    for url in start({"MCLE_SIDECARS": REAL, "MCLE_SIDECAR_TIMEOUT": "300"}):
        name = make_app(web_client(url), "powershell", {"GREETING": "there"})
        requests.post(f"{url}/api/zipdeploy", data=package(APP),
                      headers={"Host": f"{name}.scm.azurewebsites.net"}).raise_for_status()
        r = requests.get(f"{url}/api/hello?name=you", headers={"Host": f"{name}.azurewebsites.net"}, timeout=400)
        assert (r.status_code, r.text) == (200, "hello you there"), f"{r.status_code} {r.text}\n{diagnose()}"
    assert cli(*LABELLED).strip() == "", f"containers were left behind\n{diagnose()}"
