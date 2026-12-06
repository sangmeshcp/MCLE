# verifies(L2): azure/functions: Kudu_Publish, Functions_InvokePut, Functions_InvokePatch, Functions_InvokeDelete
# verifies(L2): azure/functions: Kudu_ZipDeploy, Kudu_GetLatestDeployment, Kudu_GetDeployment, Host_GetStatus
# verifies(L2): azure/functions: Functions_InvokeGet, Functions_InvokePost
# verifies(L2): azure/web: WebApps_ListFunctions, WebApps_GetFunction, WebApps_ListHostKeys, WebApps_ListFunctionKeys, WebApps_SyncFunctionTriggers
import io
import json
import uuid
import zipfile

import pytest
import requests
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.web import WebSiteManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-functions"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def package(files):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for name, body in files.items():
            z.writestr(name, body)
    return buf.getvalue()


PY_APP = '''
import json
import os
import azure.functions as func

app = func.FunctionApp(http_auth_level=func.AuthLevel.ANONYMOUS)

@app.route(route="hello", methods=["GET", "POST"])
def hello(req: func.HttpRequest) -> func.HttpResponse:
    name = req.params.get("name") or (req.get_json() or {}).get("name", "world")
    return func.HttpResponse(json.dumps({"hello": name, "setting": os.environ.get("GREETING"),
                                         "site": os.environ.get("WEBSITE_SITE_NAME")}),
                             status_code=201, mimetype="application/json")

@app.route(route="items/{id}", methods=["PUT", "PATCH", "DELETE"])
def items(req: func.HttpRequest) -> func.HttpResponse:
    return func.HttpResponse(f"{req.method} {req.route_params['id']}")
'''

NODE_FN = {
    "host.json": '{"version": "2.0"}',
    "echo/function.json": json.dumps({"bindings": [
        {"type": "httpTrigger", "direction": "in", "name": "req", "methods": ["post"], "authLevel": "function"},
        {"type": "http", "direction": "out", "name": "res"}]}),
    "echo/index.js": "module.exports = async function (context, req) {"
                     " context.res = { status: 200, body: { got: req.body, q: req.query.x } }; };",
}


@pytest.fixture
def web(mcle):
    return WebSiteManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())


def make_app(web, runtime, settings=None):
    name = f"fn{uuid.uuid4().hex[:8]}"
    web.web_apps.begin_create_or_update(RG, name, {"location": "eastus", "kind": "functionapp,linux"}).result()
    web.web_apps.update_application_settings(
        RG, name, {"properties": {"FUNCTIONS_WORKER_RUNTIME": runtime, **(settings or {})}})
    return name


def test_python_app_deploy_and_invoke(web, mcle):
    name = make_app(web, "python", {"GREETING": "hi"})
    scm = {"Host": f"{name}.scm.azurewebsites.net"}
    app = {"Host": f"{name}.azurewebsites.net"}

    bad = requests.post(f"{mcle}/api/zipdeploy", data=b"nope", headers=scm)
    assert bad.status_code == 400
    r = requests.post(f"{mcle}/api/zipdeploy?isAsync=true", headers=scm,
                      data=package({"function_app.py": PY_APP, "host.json": '{"version": "2.0"}'}))
    assert r.status_code == 202 and "/api/deployments/latest" in r.headers["Location"]
    latest = requests.get(f"{mcle}/api/deployments/latest", headers=scm).json()
    assert latest["complete"] is True and latest["status"] == 4
    assert requests.get(f"{mcle}/api/deployments/{latest['id']}", headers=scm).json()["id"] == latest["id"]
    assert requests.get(f"{mcle}/admin/host/status", headers=app).json()["state"] == "Running"

    got = requests.get(f"{mcle}/api/hello?name=azure", headers=app)
    assert got.status_code == 201 and got.headers["Content-Type"].startswith("application/json")
    assert got.json() == {"hello": "azure", "setting": "hi", "site": name}
    assert requests.post(f"{mcle}/api/hello", json={"name": "post"}, headers=app).json()["hello"] == "post"

    for method in ["PUT", "PATCH", "DELETE"]:
        assert requests.request(method, f"{mcle}/api/items/7", headers=app).text == f"{method} 7"

    fns = list(web.web_apps.list_functions(RG, name))
    assert sorted(f.name for f in fns) == [f"{name}/hello", f"{name}/items"]
    assert web.web_apps.get_function(RG, name, "hello").name == f"{name}/hello"
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.get_function(RG, name, "missing")
    keys = web.web_apps.list_host_keys(RG, name)
    assert keys.master_key and "default" in keys.function_keys
    web.web_apps.sync_function_triggers(RG, name)


def test_node_function_json_and_stopped_site(web, mcle):
    name = make_app(web, "node")
    requests.post(f"{mcle}/api/publish?type=zip", data=package(NODE_FN),
                  headers={"Host": f"{name}.scm.azurewebsites.net"}).raise_for_status()
    app = {"Host": f"{name}.azurewebsites.net"}
    r = requests.post(f"{mcle}/api/echo?x=1", json={"a": 1}, headers=app)
    assert r.status_code == 200 and r.json() == {"got": {"a": 1}, "q": "1"}
    assert "default" in web.web_apps.list_function_keys(RG, name, "echo").properties

    web.web_apps.stop(RG, name)
    assert requests.post(f"{mcle}/api/echo", json={}, headers=app).status_code == 403
    web.web_apps.start(RG, name)
    assert requests.post(f"{mcle}/api/echo", json={}, headers=app).status_code == 200
