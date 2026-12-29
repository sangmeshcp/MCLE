# verifies(L2): gcp/apigateway: projects.locations.apis.create, projects.locations.apis.get, projects.locations.apis.list, projects.locations.apis.patch, projects.locations.apis.delete
# verifies(L2): gcp/apigateway: projects.locations.apis.configs.create, projects.locations.apis.configs.get, projects.locations.apis.configs.list, projects.locations.apis.configs.patch, projects.locations.apis.configs.delete
# verifies(L2): gcp/apigateway: projects.locations.gateways.create, projects.locations.gateways.get, projects.locations.gateways.list, projects.locations.gateways.patch, projects.locations.gateways.delete
# verifies(L2): gcp/apigateway: projects.locations.apis.getIamPolicy, projects.locations.apis.setIamPolicy, projects.locations.apis.testIamPermissions
# verifies(L2): gcp/apigateway: projects.locations.apis.configs.getIamPolicy, projects.locations.apis.configs.setIamPolicy, projects.locations.apis.configs.testIamPermissions
# verifies(L2): gcp/apigateway: projects.locations.gateways.getIamPolicy, projects.locations.gateways.setIamPolicy, projects.locations.gateways.testIamPermissions
# verifies(L2): gcp/apigateway: invoke.get, invoke.post, invoke.put, invoke.patch, invoke.delete, invoke.getRoot, invoke.postRoot, invoke.putRoot, invoke.patchRoot, invoke.deleteRoot, invoke.head, invoke.headRoot, invoke.options, invoke.optionsRoot
# verifies(L2): gcp/cloudfunctions: invoke.head, invoke.headRoot, invoke.options, invoke.optionsRoot
# verifies(L2): gcp/apikeys: projects.locations.keys.create, projects.locations.keys.get, projects.locations.keys.list, projects.locations.keys.patch, projects.locations.keys.delete, projects.locations.keys.getKeyString, keys.lookupKey
"""API Gateway and API Keys through the official discovery client; no dedicated client is a test
requirement."""
import base64
import io
import json
import pathlib
import threading
import uuid
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import httplib2
import pytest
import requests
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import functions_v2
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

from conftest import start

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"

FUNCTION = """
import functions_framework

@functions_framework.http
def echo(request):
    return {"method": request.method, "path": request.path, "args": request.args.to_dict(),
            "user": request.headers.get("x-apigateway-api-userinfo"),
            "auth": request.headers.get("authorization", "")[:6]}
"""


def client(base, spec, headers=None):
    http = httplib2.Http()
    if headers:
        send = http.request
        http.request = lambda uri, method="GET", body=None, headers_=None, **kw: send(
            uri, method, body, {**(kw.pop("headers", None) or headers_ or {}), **headers}, **kw)
    doc = (SPECS / spec).read_text()
    return build_from_document(doc, http=http, client_options={"api_endpoint": base + "/"})


def deploy_function(base, project, headers=None):
    c = functions_v2.FunctionServiceClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=base))
    meta = list((headers or {}).items())
    parent = f"projects/{project}/locations/us-central1"
    up = c.generate_upload_url(request={"parent": parent}, metadata=meta)
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("main.py", FUNCTION)
    requests.put(up.upload_url, data=buf.getvalue(), headers={**(headers or {}), "content-type": "application/zip"},
                 timeout=30).raise_for_status()
    fn = c.create_function(parent=parent, function_id="echo", function={
        "build_config": {"runtime": "python312", "entry_point": "echo",
                         "source": {"storage_source": up.storage_source}},
    }, metadata=meta).result()
    return fn.service_config.uri


def spec(paths, **extra):
    doc = {"swagger": "2.0", "info": {"title": "t", "version": "1"}, "paths": paths, **extra}
    return [{"document": {"path": "openapi.json", "contents": base64.b64encode(json.dumps(doc).encode()).decode()}}]


def deploy(api, project, name, documents):
    apis = api.projects().locations().apis()
    parent = f"projects/{project}/locations/global"
    apis.create(parent=parent, apiId=name, body={"displayName": name}).execute()
    apis.configs().create(parent=f"{parent}/apis/{name}", apiConfigId="v1",
                          body={"openapiDocuments": documents}).execute()
    done = api.projects().locations().gateways().create(
        parent=f"projects/{project}/locations/us-central1", gatewayId=name,
        body={"apiConfig": f"{parent}/apis/{name}/configs/v1"}).execute()
    assert done["done"]
    return done["response"]["defaultHostname"]


def call(base, host, path, method="GET", headers=None, **kw):
    return requests.request(method, base + path, headers={"Host": host, **(headers or {})}, timeout=30, **kw)


def status(exc):
    return exc.value.resp.status


class Upstream(BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({"path": self.path}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


@pytest.fixture
def upstream():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{server.server_address[1]}"
    server.shutdown()


def test_control_plane_and_routing(mcle, upstream):
    project = "p" + uuid.uuid4().hex[:8]
    url = deploy_function(mcle, project)
    api = client(mcle, "apigateway.v1.json")
    verbs = {m: {"operationId": m, "responses": {"200": {"description": "ok"}}}
             for m in ("get", "post", "put", "patch", "delete", "head", "options")}
    documents = spec({
        "/": verbs,
        "/items/{id}": {**verbs, "get": {**verbs["get"], "x-google-backend": {"address": url + "/fixed"}}},
        "/local": {"get": {"operationId": "local", "x-google-backend": {
            "address": upstream + "/base", "path_translation": "APPEND_PATH_TO_ADDRESS"}}},
    }, **{"x-google-backend": {"address": url}})
    host = deploy(api, project, "shop", documents)
    assert host.startswith("shop-") and host.endswith(".uc.gateway.dev")

    for method in ("GET", "POST", "PUT", "PATCH", "DELETE"):
        assert call(mcle, host, "/", method).json()["method"] == method
        got = call(mcle, host, "/items/7", method).json()
        assert got["method"] == method and got["auth"] == "Bearer"
        # An operation-level backend has a constant address; the default one appends the path.
        if method == "GET":
            assert got["path"] == "/fixed" and got["args"] == {"id": "7"}
        else:
            assert got["path"] == "/items/7"
    for method in ("HEAD", "OPTIONS"):
        assert call(mcle, host, "/", method).status_code == 200
        assert call(mcle, host, "/items/7", method).status_code == 200
        assert call(mcle, url.removeprefix("https://"), "/x", method).status_code == 200
    assert call(mcle, host, "/local?a=1").json() == {"path": "/base/local?a=1"}
    assert call(mcle, host, "/nope").status_code == 404
    assert call(mcle, host, "/local", "POST").status_code == 405
    assert call(mcle, "nothing-abc.uc.gateway.dev", "/").status_code == 404

    base = f"projects/{project}/locations/global"
    apis = api.projects().locations().apis()
    got = apis.get(name=f"{base}/apis/shop").execute()
    assert got["state"] == "ACTIVE" and got["managedService"].endswith(".cloud.goog")
    assert [a["name"] for a in apis.list(parent=base).execute()["apis"]] == [f"{base}/apis/shop"]
    apis.patch(name=f"{base}/apis/shop", updateMask="displayName", body={"displayName": "Shop"}).execute()
    assert apis.get(name=f"{base}/apis/shop").execute()["displayName"] == "Shop"

    configs = apis.configs()
    name = f"{base}/apis/shop/configs/v1"
    assert "openapiDocuments" not in configs.get(name=name).execute()
    assert configs.get(name=name, view="FULL").execute()["openapiDocuments"] == documents
    assert [c["name"] for c in configs.list(parent=f"{base}/apis/shop").execute()["apiConfigs"]] == [name]
    configs.patch(name=name, updateMask="displayName", body={"displayName": "one"}).execute()

    gateways = api.projects().locations().gateways()
    parent = f"projects/{project}/locations/us-central1"
    gw = f"{parent}/gateways/shop"
    assert gateways.get(name=gw).execute()["apiConfig"] == name
    assert [g["name"] for g in gateways.list(parent=parent).execute()["gateways"]] == [gw]
    gateways.patch(name=gw, updateMask="labels", body={"labels": {"a": "b"}}).execute()

    for res, target in ((apis, f"{base}/apis/shop"), (configs, name), (gateways, gw)):
        policy = {"bindings": [{"role": "roles/owner", "members": ["allUsers"]}]}
        res.setIamPolicy(resource=target, body={"policy": policy}).execute()
        assert res.getIamPolicy(resource=target).execute()["bindings"] == policy["bindings"]
        assert res.testIamPermissions(resource=target, body={"permissions": ["apigateway.apis.get"]}).execute()

    with pytest.raises(HttpError) as e:
        configs.delete(name=name).execute()
    assert status(e) == 400
    with pytest.raises(HttpError) as e:
        apis.delete(name=f"{base}/apis/shop").execute()
    assert status(e) == 400
    gateways.delete(name=gw).execute()
    configs.delete(name=name).execute()
    apis.delete(name=f"{base}/apis/shop").execute()
    with pytest.raises(HttpError) as e:
        apis.get(name=f"{base}/apis/shop").execute()
    assert status(e) == 404


@pytest.mark.parametrize("extra", [
    {"x-google-management": {}},
    {"securityDefinitions": {"b": {"type": "basic"}}, "security": [{"b": []}]},
    {"swagger": "3.0"},
])
def test_unsupported_configs_are_refused(mcle, extra):
    api = client(mcle, "apigateway.v1.json")
    base = f"projects/p{uuid.uuid4().hex[:8]}/locations/global"
    apis = api.projects().locations().apis()
    apis.create(parent=base, apiId="bad", body={}).execute()
    documents = spec({"/a": {"get": {"x-google-backend": {"address": "https://x.a.run.app"}}}}, **extra)
    with pytest.raises(HttpError) as e:
        apis.configs().create(parent=f"{base}/apis/bad", apiConfigId="v1",
                              body={"openapiDocuments": documents}).execute()
    assert status(e) == 400


def test_api_keys_and_jwt(mcle, upstream):
    project = "p" + uuid.uuid4().hex[:8]
    api = client(mcle, "apigateway.v1.json")
    keys = client(mcle, "apikeys.v2.json").projects().locations().keys()
    parent = f"projects/{project}/locations/global"
    documents = spec({
        "/key": {"get": {"security": [{"key": []}]}},
        "/jwt": {"get": {"security": [{"google": []}]}},
    }, **{
        "x-google-backend": {"address": upstream},
        "securityDefinitions": {
            "key": {"type": "apiKey", "name": "key", "in": "query"},
            "google": {"type": "oauth2", "flow": "implicit", "authorizationUrl": "",
                       "x-google-issuer": "https://accounts.google.com",
                       "x-google-jwks_uri": "https://www.googleapis.com/oauth2/v3/certs",
                       "x-google-audiences": "shop"},
        },
    })
    host = deploy(api, project, "secure", documents)

    created = keys.create(parent=parent, keyId="web", body={"displayName": "web"}).execute()["response"]
    string = keys.getKeyString(name=created["name"]).execute()["keyString"]
    assert created["keyString"] == string
    assert "keyString" not in keys.get(name=created["name"]).execute()
    assert [k["displayName"] for k in keys.list(parent=parent).execute()["keys"]] == ["web"]
    looked = client(mcle, "apikeys.v2.json").keys().lookupKey(keyString=string).execute()
    assert looked["name"] == created["name"]

    assert call(mcle, host, "/key").status_code == 401
    assert call(mcle, host, "/key?key=wrong").status_code == 400
    assert call(mcle, host, f"/key?key={string}").status_code == 200
    keys.patch(name=created["name"], updateMask="restrictions",
               body={"restrictions": {"apiTargets": [{"service": "other.example"}]}}).execute()
    assert call(mcle, host, f"/key?key={string}").status_code == 403
    with pytest.raises(HttpError) as e:
        keys.create(parent=parent, body={"restrictions": {"serverKeyRestrictions": {}}}).execute()
    assert status(e) == 400
    keys.delete(name=created["name"]).execute()
    assert call(mcle, host, f"/key?key={string}").status_code == 400

    def token(audience):
        return requests.get(f"{mcle}/computeMetadata/v1/instance/service-accounts/default/identity",
                            params={"audience": audience}, headers={"Metadata-Flavor": "Google"}, timeout=30).text

    def with_token(value):
        return call(mcle, host, "/jwt", headers={"Authorization": f"Bearer {value}"})

    assert call(mcle, host, "/jwt").json()["message"] == "Jwt is missing"
    assert with_token(token("shop")).status_code == 200
    assert with_token(token("other")).status_code == 403
    assert with_token(token("shop")[:-6] + "AAAAAA").status_code == 401


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def jwt(email):
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")
    return f"{part({'alg': 'RS256'})}.{part({'email': email})}.c2ln"


def test_iam_enforce(enforced):
    project = "p" + uuid.uuid4().hex[:8]
    admin = f"admin@{project}.iam.gserviceaccount.com"
    gateway_sa = f"gw@{project}.iam.gserviceaccount.com"
    headers = {"authorization": "Bearer " + jwt(admin)}
    owner = {"role": "roles/owner", "members": [f"serviceAccount:{admin}"]}

    def policy(*bindings):
        requests.post(f"{enforced}/v1/projects/{project}:setIamPolicy", headers=headers, timeout=30,
                      json={"policy": {"bindings": [owner, *bindings]}}).raise_for_status()

    policy()
    url = deploy_function(enforced, project, headers)
    api = client(enforced, "apigateway.v1.json", headers)
    documents = spec({"/a": {"get": {"responses": {}}}}, **{"x-google-backend": {"address": url}})
    apis = api.projects().locations().apis()
    base = f"projects/{project}/locations/global"
    apis.create(parent=base, apiId="locked", body={}).execute()
    apis.configs().create(parent=f"{base}/apis/locked", apiConfigId="v1", body={
        "openapiDocuments": documents, "gatewayServiceAccount": gateway_sa}).execute()
    done = api.projects().locations().gateways().create(
        parent=f"projects/{project}/locations/us-central1", gatewayId="locked",
        body={"apiConfig": f"{base}/apis/locked/configs/v1"}).execute()
    host = done["response"]["defaultHostname"]

    anonymous = client(enforced, "apigateway.v1.json").projects().locations().apis()
    with pytest.raises(HttpError) as e:
        anonymous.get(name=f"{base}/apis/locked").execute()
    assert status(e) == 403
    assert call(enforced, host, "/a").status_code == 403
    policy({"role": "roles/run.invoker", "members": [f"serviceAccount:{gateway_sa}"]})
    assert call(enforced, host, "/a").status_code == 200
