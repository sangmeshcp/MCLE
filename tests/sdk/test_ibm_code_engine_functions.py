# verifies(L2): ibm/codeengine: create_function, list_functions, get_function, update_function, delete_function, list_function_runtimes
# verifies(L2): ibm/codeengine: invoke_function_get, invoke_function_post, invoke_function_put, invoke_function_patch, invoke_function_delete
# verifies(L2): ibm/codeengine: invoke_function_get_root, invoke_function_post_root, invoke_function_put_root, invoke_function_patch_root, invoke_function_delete_root
import base64
import io
import zipfile
from urllib.parse import urlparse

import pytest
import requests
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_code_engine_sdk.code_engine_v2 import CodeEngineV2

NODE = """
function main(params) {
  return { statusCode: 200, headers: { "x-ce": process.env.CE_FUNCTION },
           body: { hi: params.name || "world", method: params.__ce_method, path: params.__ce_path, color: process.env.COLOR } };
}
module.exports.main = main;
"""

PY = """
def main(params):
    return {"sum": params["a"] + params["b"]}
"""


def data_url(src, mime="text/plain"):
    return f"data:{mime};base64," + base64.b64encode(src.encode() if isinstance(src, str) else src).decode()


@pytest.fixture
def ce(mcle):
    c = CodeEngineV2(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    c.set_service_url(f"{mcle}/v2")
    c.set_default_headers({"Host": "api.us-south.codeengine.cloud.ibm.com"})
    return c


def call(mcle, endpoint, method="GET", path="/", **kw):
    host = urlparse(endpoint).hostname
    return requests.request(method, f"{mcle}{path}", headers={"Host": host}, **kw)


def test_functions_deploy_invoke_update(ce, mcle):
    runtimes = {r["id"] for r in ce.list_function_runtimes().get_result()["function_runtimes"]}
    assert {"nodejs-20", "python-3.11"} <= runtimes
    pid = ce.create_project(name="fn-proj").get_result()["id"]

    with pytest.raises(ApiException) as e:
        ce.create_function(project_id=pid, name="bad", runtime="cobol-1", code_reference=data_url(NODE))
    assert e.value.code == 400

    f = ce.create_function(project_id=pid, name="hello", runtime="nodejs-20", code_reference=data_url(NODE),
                           run_env_variables=[{"type": "literal", "name": "COLOR", "value": "blue"}]).get_result()
    assert f["status"] == "ready" and f["resource_type"] == "function_v2" and f["code_binary"] is False
    assert f["endpoint"].endswith(".us-south.codeengine.appdomain.cloud")
    with pytest.raises(ApiException) as e:
        ce.create_function(project_id=pid, name="hello", runtime="nodejs-20", code_reference=data_url(NODE))
    assert e.value.code == 409

    r = call(mcle, f["endpoint"], path="/?name=ce")
    assert r.status_code == 200 and r.headers["x-ce"] == "hello"
    assert r.json() == {"hi": "ce", "method": "GET", "path": "/", "color": "blue"}
    r = call(mcle, f["endpoint"], "POST", "/some/path", json={"name": "body"})
    assert r.json()["hi"] == "body" and r.json()["path"] == "/some/path"
    for method in ["PUT", "PATCH", "DELETE"]:
        for path in ["/", "/x"]:
            assert call(mcle, f["endpoint"], method, path).json()["method"] == method

    got = ce.get_function(project_id=pid, name="hello")
    updated = ce.update_function(project_id=pid, name="hello", if_match=got.get_headers()["etag"],
                                 function={"run_env_variables": [{"type": "literal", "name": "COLOR", "value": "red"}]})
    assert updated.get_result()["entity_tag"] != got.get_result()["entity_tag"]
    assert call(mcle, f["endpoint"]).json()["color"] == "red"

    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("__main__.py", PY)
    py = ce.create_function(project_id=pid, name="adder", runtime="python-3.11",
                            code_reference=data_url(buf.getvalue(), "application/zip"), code_binary=True).get_result()
    assert call(mcle, py["endpoint"], "POST", json={"a": 2, "b": 3}).json() == {"sum": 5}

    assert sorted(x["name"] for x in ce.list_functions(project_id=pid).get_result()["functions"]) == ["adder", "hello"]
    ce.delete_function(project_id=pid, name="hello")
    assert call(mcle, f["endpoint"]).status_code == 404
    ce.delete_project(id=pid)
