# verifies(L2): aws/apigatewayv2: CreateApi, GetApi, GetApis, UpdateApi, DeleteApi, DeleteCorsConfiguration
# verifies(L2): aws/apigatewayv2: CreateRoute, GetRoute, GetRoutes, UpdateRoute, DeleteRoute
# verifies(L2): aws/apigatewayv2: CreateIntegration, GetIntegration, GetIntegrations, UpdateIntegration, DeleteIntegration
# verifies(L2): aws/apigatewayv2: CreateStage, GetStage, GetStages, UpdateStage, DeleteStage
# verifies(L2): aws/apigatewayv2: CreateDeployment, GetDeployment, GetDeployments, UpdateDeployment, DeleteDeployment
# verifies(L2): aws/apigatewayv2: CreateAuthorizer, GetAuthorizer, GetAuthorizers, UpdateAuthorizer, DeleteAuthorizer
# verifies(L2): aws/apigatewayv2: TagResource, UntagResource, GetTags
# verifies(L2): aws/executeapi: ExecGetRoot, ExecPostRoot, ExecPutRoot, ExecPatchRoot, ExecDeleteRoot, ExecHeadRoot, ExecOptionsRoot
# verifies(L2): aws/executeapi: ExecGetPath, ExecPostPath, ExecPutPath, ExecPatchPath, ExecDeletePath, ExecHeadPath, ExecOptionsPath
import contextlib
import base64
import io
import json
import threading
import time
import uuid
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import boto3
import pytest
import requests
from botocore.exceptions import ClientError
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa

from conftest import start

ROLE = "arn:aws:iam::000000000000:role/fn"

ECHO = """
import json

def handler(event, context):
    return {"statusCode": 200, "headers": {"x-fn": "echo", "access-control-allow-origin": "backend"},
            "body": json.dumps(event)}
"""

ITEMS = """
import json, os
import boto3

def handler(event, context):
    db = boto3.client("dynamodb", endpoint_url=os.environ["AWS_ENDPOINT_URL"])
    if event["requestContext"]["http"]["method"] == "POST":
        item = json.loads(event["body"])
        db.put_item(TableName=os.environ["TABLE"], Item={"id": {"S": item["id"]}, "name": {"S": item["name"]}})
        return {"statusCode": 201, "body": item["id"]}
    got = db.get_item(TableName=os.environ["TABLE"], Key={"id": {"S": event["pathParameters"]["id"]}})
    return {"id": event["pathParameters"]["id"], "name": got["Item"]["name"]["S"]}
"""

AUTHORIZER = """
def handler(event, context):
    token = event["headers"].get("authorization", "")
    if event["version"] == "2.0" and "routeArn" in event and token.startswith("simple-"):
        return {"isAuthorized": token == "simple-yes", "context": {"who": "simple"}}
    if token == "boom":
        raise Exception("broken")
    effect = "Allow" if token == "yes" else "Deny"
    return {"principalId": "me", "context": {"who": "policy"},
            "policyDocument": {"Version": "2012-10-17", "Statement": [
                {"Effect": effect, "Action": "execute-api:Invoke", "Resource": event.get("methodArn", event.get("routeArn"))}]}}
"""


def zipped(src):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("app.py", src)
    return buf.getvalue()


def client(url, name, **creds):
    creds = creds or {"aws_access_key_id": "test", "aws_secret_access_key": "test"}
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", **creds)


def function(lam, src, name=None, env=None):
    name = name or f"apigw-{uuid.uuid4().hex[:8]}"
    return lam.create_function(FunctionName=name, Runtime="python3.12", Role=ROLE, Handler="app.handler",
                               Timeout=20, Environment={"Variables": env or {}},
                               Code={"ZipFile": zipped(src)})["FunctionArn"]


def allow(lam, arn, source="*"):
    lam.add_permission(FunctionName=arn, StatementId=f"apigw-{uuid.uuid4().hex[:8]}", Action="lambda:InvokeFunction",
                       Principal="apigateway.amazonaws.com", SourceArn=source)


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


class Invoke:
    """Calls an API's invoke URL by sending its host name to the emulator."""

    def __init__(self, base, api_id):
        self.base, self.host = base, f"{api_id}.execute-api.us-east-1.amazonaws.com"

    def __call__(self, method, path, headers=None, **kw):
        return requests.request(method, self.base + path, headers={"Host": self.host, **(headers or {})},
                                allow_redirects=False, **kw)


@contextlib.contextmanager
def new_functions_removed(url):
    """Other tests on the shared instance list every function."""
    lam = client(url, "lambda")
    names = lambda: {f["FunctionName"] for p in lam.get_paginator("list_functions").paginate() for f in p["Functions"]}
    before = names()
    yield lam
    for name in names() - before:
        lam.delete_function(FunctionName=name)


@pytest.fixture
def aws(mcle):
    with new_functions_removed(mcle) as lam:
        yield client(mcle, "apigatewayv2"), lam


def make_api(gw, base, **kw):
    api = gw.create_api(Name=f"api-{uuid.uuid4().hex[:6]}", ProtocolType="HTTP", **kw)
    return api["ApiId"], Invoke(base, api["ApiId"])


def lambda_route(gw, api, arn, key, version="2.0", **route):
    integ = gw.create_integration(ApiId=api, IntegrationType="AWS_PROXY", IntegrationUri=arn,
                                  PayloadFormatVersion=version)["IntegrationId"]
    return gw.create_route(ApiId=api, RouteKey=key, Target=f"integrations/{integ}", **route)["RouteId"], integ


def test_control_plane(mcle, aws):
    gw, _ = aws
    api = gw.create_api(Name="crud", ProtocolType="HTTP", Description="d", Tags={"a": "1"},
                        CorsConfiguration={"AllowOrigins": ["*"]})
    api_id = api["ApiId"]
    assert api["ApiEndpoint"] == f"http://{api_id}.execute-api.localhost:{mcle.rsplit(':', 1)[1]}"
    assert gw.get_api(ApiId=api_id)["CorsConfiguration"] == {"AllowOrigins": ["*"]}
    assert api_id in [a["ApiId"] for a in gw.get_apis()["Items"]]
    assert gw.update_api(ApiId=api_id, Name="crud2", Version="2")["Name"] == "crud2"
    gw.delete_cors_configuration(ApiId=api_id)
    assert "CorsConfiguration" not in gw.get_api(ApiId=api_id)

    integ = gw.create_integration(ApiId=api_id, IntegrationType="HTTP_PROXY", IntegrationUri="http://localhost:1/",
                                  IntegrationMethod="ANY", PayloadFormatVersion="1.0")["IntegrationId"]
    assert gw.get_integration(ApiId=api_id, IntegrationId=integ)["TimeoutInMillis"] == 30000
    assert gw.update_integration(ApiId=api_id, IntegrationId=integ, Description="x")["Description"] == "x"
    assert [i["IntegrationId"] for i in gw.get_integrations(ApiId=api_id)["Items"]] == [integ]
    route = gw.create_route(ApiId=api_id, RouteKey="GET /a", Target=f"integrations/{integ}")["RouteId"]
    assert gw.get_route(ApiId=api_id, RouteId=route)["AuthorizationType"] == "NONE"
    assert gw.update_route(ApiId=api_id, RouteId=route, RouteKey="GET /b")["RouteKey"] == "GET /b"
    assert [r["RouteId"] for r in gw.get_routes(ApiId=api_id)["Items"]] == [route]
    assert code(lambda: gw.create_route(ApiId=api_id, RouteKey="GET /b")) == "ConflictException"
    assert code(lambda: gw.delete_integration(ApiId=api_id, IntegrationId=integ)) == "ConflictException"

    dep = gw.create_deployment(ApiId=api_id, Description="one")
    assert dep["DeploymentStatus"] == "DEPLOYED"
    d = dep["DeploymentId"]
    assert gw.get_deployment(ApiId=api_id, DeploymentId=d)["Description"] == "one"
    assert gw.update_deployment(ApiId=api_id, DeploymentId=d, Description="two")["Description"] == "two"
    assert len(gw.get_deployments(ApiId=api_id)["Items"]) == 1
    gw.create_stage(ApiId=api_id, StageName="dev", DeploymentId=d, StageVariables={"k": "v"})
    assert gw.get_stage(ApiId=api_id, StageName="dev")["StageVariables"] == {"k": "v"}
    assert gw.update_stage(ApiId=api_id, StageName="dev", Description="s")["Description"] == "s"
    assert [s["StageName"] for s in gw.get_stages(ApiId=api_id)["Items"]] == ["dev"]
    assert code(lambda: gw.delete_deployment(ApiId=api_id, DeploymentId=d)) == "ConflictException"

    auth = gw.create_authorizer(ApiId=api_id, Name="jwt", AuthorizerType="JWT", IdentitySource=["$request.header.Authorization"],
                                JwtConfiguration={"Issuer": "http://localhost:1", "Audience": ["x"]})["AuthorizerId"]
    assert gw.get_authorizer(ApiId=api_id, AuthorizerId=auth)["Name"] == "jwt"
    assert gw.update_authorizer(ApiId=api_id, AuthorizerId=auth, Name="j2")["Name"] == "j2"
    assert len(gw.get_authorizers(ApiId=api_id)["Items"]) == 1

    arn = f"arn:aws:apigateway:us-east-1::/apis/{api_id}"
    gw.tag_resource(ResourceArn=arn, Tags={"b": "2"})
    assert gw.get_tags(ResourceArn=arn)["Tags"] == {"a": "1", "b": "2"}
    gw.untag_resource(ResourceArn=arn, TagKeys=["a"])
    assert gw.get_tags(ResourceArn=arn)["Tags"] == {"b": "2"}
    gw.tag_resource(ResourceArn=f"{arn}/stages/dev", Tags={"s": "1"})
    assert gw.get_stage(ApiId=api_id, StageName="dev")["Tags"] == {"s": "1"}

    gw.delete_authorizer(ApiId=api_id, AuthorizerId=auth)
    gw.delete_stage(ApiId=api_id, StageName="dev")
    gw.delete_deployment(ApiId=api_id, DeploymentId=d)
    gw.delete_route(ApiId=api_id, RouteId=route)
    gw.delete_integration(ApiId=api_id, IntegrationId=integ)
    gw.delete_api(ApiId=api_id)
    assert code(lambda: gw.get_api(ApiId=api_id)) == "NotFoundException"


def test_unsupported_options_are_rejected(mcle, aws):
    gw, _ = aws
    assert code(lambda: gw.create_api(Name="ws", ProtocolType="WEBSOCKET", RouteSelectionExpression="$request.header.a")) == "BadRequestException"
    api, _ = make_api(gw, mcle)
    bad = [
        dict(IntegrationType="HTTP_PROXY", IntegrationUri="http://example.com/"),
        dict(IntegrationType="HTTP_PROXY", IntegrationUri="http://169.254.169.254/latest/meta-data"),
        dict(IntegrationType="HTTP_PROXY", IntegrationUri="http://localhost/", ConnectionType="VPC_LINK", ConnectionId="v"),
        dict(IntegrationType="HTTP_PROXY", IntegrationUri="http://localhost/", TlsConfig={"ServerNameToVerify": "x"}),
        dict(IntegrationType="HTTP_PROXY", IntegrationUri="http://localhost/", RequestParameters={"append:header.a": "b"}),
        dict(IntegrationType="MOCK"),
    ]
    for kw in bad:
        kw.setdefault("PayloadFormatVersion", "1.0")
        assert code(lambda: gw.create_integration(ApiId=api, **kw)) == "BadRequestException", kw
    assert code(lambda: gw.create_route(ApiId=api, RouteKey="GET /x", AuthorizationType="AWS_IAM")) == "BadRequestException"
    assert code(lambda: gw.create_stage(ApiId=api, StageName="a", AccessLogSettings={"DestinationArn": "arn:x", "Format": "$context.requestId"})) == "BadRequestException"
    with pytest.raises(ClientError) as e:
        gw.create_domain_name(DomainName="api.example.com")
    assert e.value.response["ResponseMetadata"]["HTTPStatusCode"] == 501


def test_api_to_lambda_to_dynamodb(mcle, aws):
    gw, lam = aws
    db = client(mcle, "dynamodb")
    table = f"items-{uuid.uuid4().hex[:6]}"
    db.create_table(TableName=table, BillingMode="PAY_PER_REQUEST", KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}],
                    AttributeDefinitions=[{"AttributeName": "id", "AttributeType": "S"}])
    fn = function(lam, ITEMS, env={"TABLE": table})
    api, invoke = make_api(gw, mcle)
    lambda_route(gw, api, fn, "POST /items")
    lambda_route(gw, api, fn, "GET /items/{id}")
    gw.create_stage(ApiId=api, StageName="$default", AutoDeploy=True)
    allow(lam, fn)
    r = invoke("POST", "/items", json={"id": "1", "name": "tea"})
    assert (r.status_code, r.text) == (201, "1"), r.text
    r = invoke("GET", "/items/1")
    assert r.status_code == 200 and r.json() == {"id": "1", "name": "tea"}
    assert invoke("GET", "/nope").json() == {"message": "Not Found"}


def test_events_routing_stages_and_variables(mcle, aws):
    gw, lam = aws
    fn = function(lam, ECHO)
    allow(lam, fn)
    api, invoke = make_api(gw, mcle)
    lambda_route(gw, api, "${stageVariables.fn}", "ANY /pets/{id}")
    lambda_route(gw, api, fn, "GET /pets/dog", version="1.0")
    lambda_route(gw, api, fn, "$default")
    lambda_route(gw, api, fn, "ANY /")
    assert invoke("GET", "/dev/pets/1").status_code == 404
    dep = gw.create_deployment(ApiId=api)["DeploymentId"]
    gw.create_stage(ApiId=api, StageName="dev", DeploymentId=dep, StageVariables={"fn": fn})
    gw.create_stage(ApiId=api, StageName="$default", AutoDeploy=True, StageVariables={"fn": fn})

    e = invoke("POST", "/dev/pets/7?q=1&q=2", json={"a": 1}, cookies={"c": "3"}).json()
    assert (e["version"], e["routeKey"], e["rawPath"], e["rawQueryString"]) == ("2.0", "ANY /pets/{id}", "/dev/pets/7", "q=1&q=2")
    assert e["pathParameters"] == {"id": "7"} and e["queryStringParameters"] == {"q": "1,2"}
    assert e["stageVariables"] == {"fn": fn} and e["cookies"] == ["c=3"] and json.loads(e["body"]) == {"a": 1}
    assert e["requestContext"]["stage"] == "dev" and e["requestContext"]["http"]["method"] == "POST"
    assert e["requestContext"]["domainName"] == invoke.host

    one = invoke("GET", "/pets/dog?x=1").json()
    assert (one["version"], one["resource"], one["httpMethod"], one["path"]) == ("1.0", "/pets/dog", "GET", "/pets/dog")
    assert one["multiValueQueryStringParameters"] == {"x": ["1"]} and one["body"] is None
    assert invoke("GET", "/other").json()["routeKey"] == "$default"
    for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]:
        assert invoke(method, "/").status_code == 200, method
        assert invoke(method, "/pets/2").status_code == 200, method

    # A deployment is a snapshot: routes added later are not served by `dev`.
    lambda_route(gw, api, fn, "GET /later")
    assert invoke("GET", "/later").json()["routeKey"] == "GET /later"
    assert invoke("GET", "/dev/later").json()["routeKey"] == "$default"

    # The invoke URL also works by name under .localhost and in the path form.
    for r in [requests.get(f"{mcle}/pets/3", headers={"Host": f"{api}.execute-api.localhost"}),
              requests.get(f"{mcle}/_aws-exec/{api}.execute-api.us-east-1.amazonaws.com/pets/3")]:
        assert r.json()["pathParameters"] == {"id": "3"}

    gw.update_api(ApiId=api, DisableExecuteApiEndpoint=True)
    assert invoke("GET", "/pets/1").status_code == 404


def test_quick_create_and_cors(mcle, aws):
    gw, lam = aws
    fn = function(lam, ECHO)
    allow(lam, fn)
    api = gw.create_api(Name="quick", ProtocolType="HTTP", Target=fn, CorsConfiguration={
        "AllowOrigins": ["https://app.test"], "AllowMethods": ["GET", "POST"], "AllowHeaders": ["content-type"],
        "ExposeHeaders": ["x-fn"], "MaxAge": 60, "AllowCredentials": True})["ApiId"]
    invoke = Invoke(mcle, api)
    r = invoke("OPTIONS", "/x", headers={"Origin": "https://app.test", "Access-Control-Request-Method": "POST"})
    assert r.status_code == 204
    assert r.headers["access-control-allow-origin"] == "https://app.test"
    assert r.headers["access-control-allow-methods"] == "GET,POST" and r.headers["access-control-max-age"] == "60"
    r = invoke("GET", "/x", headers={"Origin": "https://app.test"})
    assert r.headers["access-control-allow-origin"] == "https://app.test"
    assert r.headers["access-control-expose-headers"] == "x-fn" and r.headers["x-fn"] == "echo"
    r = invoke("GET", "/x", headers={"Origin": "https://evil.test"})
    assert "access-control-allow-origin" not in r.headers


class Backend(BaseHTTPRequestHandler):
    keys = {}

    def log_message(self, *args):
        pass

    def reply(self, status, body, headers=()):
        self.send_response(status)
        for k, v in headers:
            self.send_header(k, v)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def do(self):
        base = f"http://localhost:{self.server.server_port}"
        if self.path == "/issuer/.well-known/openid-configuration":
            return self.reply(200, json.dumps({"issuer": f"{base}/issuer", "jwks_uri": f"{base}/jwks"}).encode())
        if self.path == "/jwks":
            return self.reply(200, json.dumps(self.keys).encode())
        if self.path.startswith("/go"):
            return self.reply(302, b"", [("location", "http://example.com/")])
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        self.reply(203, json.dumps({"method": self.command, "path": self.path, "body": body.decode(),
                                    "host": self.headers["host"], "x": self.headers.get("x-test")}).encode(),
                   [("content-type", "application/json"), ("x-backend", "1")])

    do_GET = do_POST = do_PUT = do_HEAD = do_DELETE = do


@pytest.fixture(scope="module")
def backend():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield f"http://localhost:{server.server_port}"
    server.shutdown()


def test_http_proxy(mcle, aws, backend):
    gw, _ = aws
    api, invoke = make_api(gw, mcle)
    for key, uri in [("ANY /api/{proxy+}", "/base/{proxy}"), ("GET /go", "/go"), ("GET /var", "/${stageVariables.p}")]:
        integ = gw.create_integration(ApiId=api, IntegrationType="HTTP_PROXY", IntegrationUri=backend + uri,
                                      IntegrationMethod="ANY", PayloadFormatVersion="1.0")["IntegrationId"]
        gw.create_route(ApiId=api, RouteKey=key, Target=f"integrations/{integ}")
    gw.create_stage(ApiId=api, StageName="$default", AutoDeploy=True, StageVariables={"p": "fromstage"})
    r = invoke("PUT", "/api/a/b?c=d", data="hi", headers={"x-test": "y"})
    assert r.status_code == 203 and r.headers["x-backend"] == "1", r.text
    got = r.json()
    assert (got["method"], got["path"], got["body"], got["x"]) == ("PUT", "/base/a/b?c=d", "hi", "y")
    assert got["host"] == backend.split("//")[1]
    r = invoke("GET", "/go")
    assert (r.status_code, r.headers["location"]) == (302, "http://example.com/")
    assert invoke("GET", "/var").json()["path"] == "/fromstage"

    integ = gw.create_integration(ApiId=api, IntegrationType="HTTP_PROXY", IntegrationUri="http://${stageVariables.h}/",
                                  IntegrationMethod="ANY", PayloadFormatVersion="1.0")["IntegrationId"]
    gw.create_route(ApiId=api, RouteKey="GET /out", Target=f"integrations/{integ}")
    gw.update_stage(ApiId=api, StageName="$default", StageVariables={"p": "fromstage", "h": "example.com"})
    r = invoke("GET", "/out")
    assert r.status_code == 502 and "not allowed" in r.json()["message"]


def test_lambda_authorizers(mcle, aws):
    gw, lam = aws
    fn = function(lam, ECHO)
    authz = function(lam, AUTHORIZER)
    allow(lam, fn)
    allow(lam, authz)
    api, invoke = make_api(gw, mcle)
    make = lambda name, **kw: gw.create_authorizer(
        ApiId=api, Name=name, AuthorizerType="REQUEST", AuthorizerUri=authz,
        IdentitySource=["$request.header.Authorization"], **kw)["AuthorizerId"]
    simple = make("simple", AuthorizerPayloadFormatVersion="2.0", EnableSimpleResponses=True)
    policy = make("policy", AuthorizerPayloadFormatVersion="1.0")
    lambda_route(gw, api, fn, "GET /simple", AuthorizationType="CUSTOM", AuthorizerId=simple)
    lambda_route(gw, api, fn, "GET /policy", AuthorizationType="CUSTOM", AuthorizerId=policy)
    gw.create_stage(ApiId=api, StageName="$default", AutoDeploy=True)

    assert invoke("GET", "/simple").status_code == 401
    r = invoke("GET", "/simple", headers={"Authorization": "simple-yes"})
    assert r.status_code == 200, r.text
    assert r.json()["requestContext"]["authorizer"] == {"lambda": {"who": "simple"}}
    assert invoke("GET", "/simple", headers={"Authorization": "simple-no"}).status_code == 403
    r = invoke("GET", "/policy", headers={"Authorization": "yes"})
    assert r.json()["requestContext"]["authorizer"]["lambda"]["who"] == "policy", r.text
    assert invoke("GET", "/policy", headers={"Authorization": "no"}).status_code == 403
    assert invoke("GET", "/policy", headers={"Authorization": "boom"}).status_code == 500


def b64(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def token(key, claims, alg="RS256"):
    head = b64(json.dumps({"alg": alg, "kid": "k1", "typ": "JWT"}).encode())
    body = f"{head}.{b64(json.dumps(claims).encode())}"
    if alg == "none":
        return body + "."
    return f"{body}.{b64(key.sign(body.encode(), padding.PKCS1v15(), hashes.SHA256()))}"


def test_jwt_authorizer(mcle, aws, backend):
    gw, lam = aws
    fn = function(lam, ECHO)
    allow(lam, fn)
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    n = key.public_key().public_numbers()
    Backend.keys = {"keys": [{"kty": "RSA", "kid": "k1", "alg": "RS256",
                              "n": b64(n.n.to_bytes(256, "big")), "e": b64(n.e.to_bytes(3, "big"))}]}
    issuer = f"{backend}/issuer"
    api, invoke = make_api(gw, mcle)
    jwt = gw.create_authorizer(ApiId=api, Name="j", AuthorizerType="JWT", IdentitySource=["$request.header.Authorization"],
                               JwtConfiguration={"Issuer": issuer, "Audience": ["app"]})["AuthorizerId"]
    lambda_route(gw, api, fn, "GET /me", AuthorizationType="JWT", AuthorizerId=jwt, AuthorizationScopes=["read"])
    gw.create_stage(ApiId=api, StageName="$default", AutoDeploy=True)
    good = {"iss": issuer, "aud": "app", "sub": "u1", "scope": "read write", "exp": int(time.time()) + 600}

    def call(claims, alg="RS256", signer=key):
        return invoke("GET", "/me", headers={"Authorization": "Bearer " + token(signer, claims, alg)})

    r = call(good)
    assert r.status_code == 200, (r.text, r.headers)
    jwt_ctx = r.json()["requestContext"]["authorizer"]["jwt"]
    assert jwt_ctx["claims"]["sub"] == "u1" and jwt_ctx["scopes"] == ["read", "write"]
    other = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    for bad in [{**good, "exp": int(time.time()) - 5}, {**good, "aud": "else"}, {**good, "iss": "http://localhost:1"},
                {k: v for k, v in good.items() if k != "exp"}]:
        assert call(bad).status_code == 401, bad
    assert call(good, alg="none").status_code == 401
    assert call(good, signer=other).status_code == 401
    assert call({**good, "scope": "write"}).status_code == 403
    assert invoke("GET", "/me").status_code == 401


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforcing):
    gw, lam, iam = (client(enforcing, n) for n in ["apigatewayv2", "lambda", "iam"])
    fn = function(lam, ECHO)
    api, invoke = make_api(gw, enforcing)
    lambda_route(gw, api, fn, "GET /hello")
    gw.create_stage(ApiId=api, StageName="$default", AutoDeploy=True)

    r = invoke("GET", "/hello")
    assert (r.status_code, r.json()) == (500, {"message": "Internal Server Error"})
    allow(lam, fn, f"arn:aws:execute-api:us-east-1:000000000000:other/*")
    assert invoke("GET", "/hello").status_code == 500
    allow(lam, fn, f"arn:aws:execute-api:us-east-1:000000000000:{api}/$default/GET/hello")
    assert invoke("GET", "/hello").status_code == 200

    iam.create_user(UserName="ro")
    iam.put_user_policy(UserName="ro", PolicyName="p", PolicyDocument=json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Action": "apigateway:GET", "Resource": "arn:aws:apigateway:us-east-1::/apis*"}]}))
    key = iam.create_access_key(UserName="ro")["AccessKey"]
    ro = client(enforcing, "apigatewayv2", aws_access_key_id=key["AccessKeyId"], aws_secret_access_key=key["SecretAccessKey"])
    assert ro.get_api(ApiId=api)["ApiId"] == api
    assert code(lambda: ro.delete_api(ApiId=api)) == "AccessDeniedException"
    assert code(lambda: ro.create_api(Name="n", ProtocolType="HTTP")) == "AccessDeniedException"
