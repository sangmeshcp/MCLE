# verifies(L2): aws/apigatewayv2: CreateRouteResponse, GetRouteResponse, GetRouteResponses, UpdateRouteResponse, DeleteRouteResponse
# verifies(L2): aws/apigatewaymanagementapi: PostToConnection, GetConnection, DeleteConnection
"""API Gateway WebSocket APIs: boto3 for the control plane and the management API, and a small
standard-library client for the connection itself."""
import base64
import hashlib
import json
import os
import socket
import ssl
import struct
import time
import uuid

import pytest
import requests
from botocore.auth import SigV4Auth
from botocore.awsrequest import AWSRequest
from botocore.credentials import Credentials
from botocore.exceptions import ClientError

from conftest import start
from test_aws_apigatewayv2 import allow, client, code, function, new_functions_removed, zipped

TEXT, CLOSE, PING, PONG = 1, 8, 9, 10

CONNECT = """
import json, os
import boto3

def handler(event, context):
    ctx = event["requestContext"]
    query = event.get("queryStringParameters") or {}
    if query.get("status"):
        return {"statusCode": int(query["status"])}
    if query.get("boom"):
        raise Exception("broken")
    db = boto3.client("dynamodb", endpoint_url=os.environ["AWS_ENDPOINT_URL"])
    db.put_item(TableName=os.environ["TABLE"], Item={"id": {"S": ctx["connectionId"] + "/" + ctx["eventType"]},
                                                     "event": {"S": json.dumps(event)}})
    offered = {k.lower(): v for k, v in (event.get("headers") or {}).items()}.get("sec-websocket-protocol")
    if offered:
        return {"statusCode": 200, "headers": {"Sec-WebSocket-Protocol": offered.split(",")[-1].strip()}}
    return {"statusCode": 200}
"""

# Answers through the management API while the message is still being handled.
SEND = """
import json, os
import boto3

def handler(event, context):
    ctx = event["requestContext"]
    url = f"{os.environ['AWS_ENDPOINT_URL']}/_aws-exec/{ctx['domainName']}/{ctx['stage']}"
    api = boto3.client("apigatewaymanagementapi", endpoint_url=url)
    api.post_to_connection(ConnectionId=ctx["connectionId"], Data=json.loads(event["body"])["text"].encode())
    return {"statusCode": 200, "body": "not sent: the route has no response"}
"""

ECHO = """
import json

def handler(event, context):
    if event["body"] == "boom":
        raise Exception("broken")
    return {"statusCode": 200, "body": json.dumps(event)}
"""

AUTHORIZER = """
def handler(event, context):
    token = event["queryStringParameters"]["token"]
    effect = "Allow" if token == "yes" else "Deny"
    return {"principalId": "me", "context": {"who": "them", "n": 1},
            "policyDocument": {"Version": "2012-10-17", "Statement": [
                {"Effect": effect, "Action": "execute-api:Invoke", "Resource": event["methodArn"]}]}}
"""

RECORD = """
import json, os
import boto3

def handler(event, context):
    ctx = event["requestContext"]
    db = boto3.client("dynamodb", endpoint_url=os.environ["AWS_ENDPOINT_URL"])
    db.put_item(TableName=os.environ["TABLE"], Item={"id": {"S": ctx["connectionId"] + "/" + ctx["routeKey"]},
                                                     "event": {"S": json.dumps(event)}})
    return {"statusCode": 200, "body": ctx["routeKey"] + " " + ctx["connectionId"]}
"""


class Refused(Exception):
    def __init__(self, status):
        super().__init__(status)
        self.status = status


class WebSocket:
    """Enough of RFC 6455 for short text messages, pings and closing."""

    def __init__(self, base, host, path="/prod", headers=None, tls=None):
        port = int(base.rsplit(":", 1)[1])
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=30)
        if tls:
            self.sock = tls.wrap_socket(self.sock, server_hostname=host)
        self.file = self.sock.makefile("rb")
        key = base64.b64encode(os.urandom(16)).decode()
        head = {"Host": host, "Connection": "Upgrade", "Upgrade": "websocket",
                "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": key, **(headers or {})}
        lines = "".join(f"{k}: {v}\r\n" for k, v in head.items())
        self.sock.sendall(f"GET {path} HTTP/1.1\r\n{lines}\r\n".encode())
        status = int(self.file.readline().split()[1])
        self.headers = {}
        while (line := self.file.readline()) not in (b"\r\n", b""):
            name, _, value = line.decode().partition(":")
            self.headers[name.lower()] = value.strip()
        if status != 101:
            self.sock.close()
            raise Refused(status)
        accept = hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
        assert self.headers["sec-websocket-accept"] == base64.b64encode(accept).decode()

    def frame(self, opcode, payload):
        mask = os.urandom(4)
        n = len(payload)
        length = bytes([0x80 | n]) if n < 126 else bytes([0x80 | 126]) + struct.pack(">H", n)
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(bytes([0x80 | opcode]) + length + mask + masked)

    def send(self, text):
        self.frame(TEXT, text.encode())

    def read(self):
        first, second = self.file.read(2)
        n = second & 0x7F
        if n == 126:
            n = struct.unpack(">H", self.file.read(2))[0]
        elif n == 127:
            n = struct.unpack(">Q", self.file.read(8))[0]
        return first & 0x0F, self.file.read(n)

    def receive(self):
        opcode, payload = self.read()
        assert opcode == TEXT, (opcode, payload)
        return payload.decode()

    def closed(self):
        opcode, payload = self.read()
        assert opcode == CLOSE, (opcode, payload)
        return struct.unpack(">H", payload[:2])[0]

    def close(self, status=1000):
        self.frame(CLOSE, struct.pack(">H", status))
        got = self.closed()
        self.sock.close()
        return got


@pytest.fixture
def aws(mcle):
    with new_functions_removed(mcle) as lam:
        yield client(mcle, "apigatewayv2"), lam


def make_api(gw, **kw):
    api = gw.create_api(Name=f"ws-{uuid.uuid4().hex[:6]}", ProtocolType="WEBSOCKET",
                        RouteSelectionExpression="$request.body.action", **kw)
    return api["ApiId"], f"{api['ApiId']}.execute-api.localhost"


def lambda_route(gw, lam, api, arn, key, **route):
    integ = gw.create_integration(ApiId=api, IntegrationType="AWS_PROXY", IntegrationUri=arn)["IntegrationId"]
    allow(lam, arn)
    return gw.create_route(ApiId=api, RouteKey=key, Target=f"integrations/{integ}", **route)["RouteId"]


def deploy(gw, api):
    gw.create_stage(ApiId=api, StageName="prod")
    gw.create_deployment(ApiId=api, StageName="prod")


def table(db):
    name = f"ws-{uuid.uuid4().hex[:8]}"
    db.create_table(TableName=name, BillingMode="PAY_PER_REQUEST", KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}],
                    AttributeDefinitions=[{"AttributeName": "id", "AttributeType": "S"}])
    return name


def stored(db, name, key, wait=10):
    deadline = time.time() + wait
    while True:
        item = db.get_item(TableName=name, Key={"id": {"S": key}}).get("Item")
        if item:
            return json.loads(item["event"]["S"])
        assert time.time() < deadline, f"no record of {key}"
        time.sleep(0.05)


def management(mcle, api, **creds):
    url = f"{mcle}/_aws-exec/{api}.execute-api.us-east-1.amazonaws.com/prod"
    return client(url, "apigatewaymanagementapi", **creds)


def test_chat_with_lambda_and_the_management_api(mcle, aws):
    gw, lam = aws
    db = client(mcle, "dynamodb")
    name = table(db)
    connect = function(lam, CONNECT, env={"TABLE": name})
    api, host = make_api(gw)
    lambda_route(gw, lam, api, connect, "$connect")
    lambda_route(gw, lam, api, connect, "$disconnect")
    lambda_route(gw, lam, api, function(lam, SEND), "send")
    default = lambda_route(gw, lam, api, function(lam, ECHO), "$default", RouteResponseSelectionExpression="$default")
    gw.create_route_response(ApiId=api, RouteId=default, RouteResponseKey="$default")
    deploy(gw, api)

    ws = WebSocket(mcle, host, "/prod?room=1", {"Sec-WebSocket-Protocol": "v1, v2"})
    assert ws.headers["sec-websocket-protocol"] == "v2"

    event = json.loads((ws.send(json.dumps({"action": "other", "n": 1})), ws.receive())[1])
    ctx = event["requestContext"]
    assert (ctx["routeKey"], ctx["eventType"], ctx["apiId"], ctx["stage"]) == ("$default", "MESSAGE", api, "prod")
    assert json.loads(event["body"]) == {"action": "other", "n": 1} and event["isBase64Encoded"] is False
    connection = ctx["connectionId"]
    connected = stored(db, name, f"{connection}/CONNECT")
    assert connected["requestContext"]["routeKey"] == "$connect"
    assert connected["queryStringParameters"] == {"room": "1"} and connected["headers"]["host"] == host

    ws.send(json.dumps({"action": "send", "text": "through the management API"}))
    assert ws.receive() == "through the management API"

    ws.send("boom")
    failed = json.loads(ws.receive())
    assert (failed["message"], failed["connectionId"]) == ("Internal server error", connection)

    ws.frame(PING, b"still there")
    assert ws.read() == (PONG, b"still there")

    api_client = management(mcle, api)
    api_client.post_to_connection(ConnectionId=connection, Data=b"pushed")
    assert ws.receive() == "pushed"
    info = api_client.get_connection(ConnectionId=connection)
    assert info["Identity"]["SourceIp"] == "127.0.0.1" and info["ConnectedAt"] <= info["LastActiveAt"]
    with pytest.raises(ClientError) as e:
        api_client.post_to_connection(ConnectionId=connection, Data=b"x" * (128 * 1024 + 1))
    assert e.value.response["ResponseMetadata"]["HTTPStatusCode"] == 413

    api_client.delete_connection(ConnectionId=connection)
    assert ws.closed() == 1000
    ws.frame(CLOSE, struct.pack(">H", 1000))
    gone = stored(db, name, f"{connection}/DISCONNECT")
    assert gone["requestContext"]["disconnectStatusCode"] == 1000
    for call in (api_client.get_connection, api_client.delete_connection):
        with pytest.raises(api_client.exceptions.GoneException) as e:
            call(ConnectionId=connection)
        assert e.value.response["ResponseMetadata"]["HTTPStatusCode"] == 410

    # A client that closes reports its own code to $disconnect.
    ws = WebSocket(mcle, host)
    ws.send(json.dumps({"action": "x"}))
    connection = json.loads(ws.receive())["requestContext"]["connectionId"]
    assert ws.close(4001) == 4001
    assert stored(db, name, f"{connection}/DISCONNECT")["requestContext"]["disconnectStatusCode"] == 4001


def test_refusals_and_the_request_authorizer(mcle, aws):
    gw, lam = aws
    db = client(mcle, "dynamodb")
    name = table(db)
    api, host = make_api(gw)
    fn = function(lam, AUTHORIZER)
    allow(lam, fn)
    authorizer = gw.create_authorizer(ApiId=api, Name="a", AuthorizerType="REQUEST", AuthorizerUri=fn,
                                      IdentitySource=["route.request.querystring.token"])["AuthorizerId"]
    lambda_route(gw, lam, api, function(lam, CONNECT, env={"TABLE": name}), "$connect",
                 AuthorizationType="CUSTOM", AuthorizerId=authorizer)
    default = lambda_route(gw, lam, api, function(lam, ECHO), "$default", RouteResponseSelectionExpression="$default")
    gw.create_route_response(ApiId=api, RouteId=default, RouteResponseKey="$default")
    deploy(gw, api)

    def refused(path):
        with pytest.raises(Refused) as e:
            WebSocket(mcle, host, path)
        return e.value.status

    assert refused("/prod") == 401
    assert refused("/prod?token=no") == 403
    assert refused("/prod?token=yes&status=409") == 409
    assert refused("/prod?token=yes&boom=1") == 502
    assert refused("/nostage?token=yes") == 403

    ws = WebSocket(mcle, host, "/prod?token=yes")
    ws.send("plain text")
    event = json.loads(ws.receive())
    assert event["requestContext"]["authorizer"] == {"who": "them", "n": "1", "principalId": "me"}
    ws.close()


def test_route_responses_and_rejected_options(mcle, aws):
    gw, _ = aws
    api, _ = make_api(gw)
    assert gw.get_api(ApiId=api)["ApiEndpoint"] == f"ws://{api}.execute-api.localhost:{mcle.rsplit(':', 1)[1]}"
    mock = gw.create_integration(ApiId=api, IntegrationType="MOCK",
                                 RequestTemplates={"200": '{"statusCode": 200}'})["IntegrationId"]
    route = gw.create_route(ApiId=api, RouteKey="$default", Target=f"integrations/{mock}",
                            RouteResponseSelectionExpression="$default")["RouteId"]
    made = gw.create_route_response(ApiId=api, RouteId=route, RouteResponseKey="$default")["RouteResponseId"]
    args = dict(ApiId=api, RouteId=route, RouteResponseId=made)
    assert gw.get_route_response(**args)["RouteResponseKey"] == "$default"
    assert gw.update_route_response(**args, RouteResponseKey="$default")["RouteResponseId"] == made
    assert [r["RouteResponseId"] for r in gw.get_route_responses(ApiId=api, RouteId=route)["Items"]] == [made]
    assert "routeResponses" not in gw.get_route(ApiId=api, RouteId=route)
    assert code(lambda: gw.create_route_response(ApiId=api, RouteId=route, RouteResponseKey="$default")) == "ConflictException"
    gw.delete_route_response(**args)
    assert code(lambda: gw.get_route_response(**args)) == "NotFoundException"

    rejected = [
        lambda: gw.create_route(ApiId=api, RouteKey="other", AuthorizationType="AWS_IAM"),
        lambda: gw.create_route(ApiId=api, RouteKey="$nope"),
        lambda: gw.create_stage(ApiId=api, StageName="$default"),
        lambda: gw.create_stage(ApiId=api, StageName="auto", AutoDeploy=True),
        lambda: gw.create_api(Name="q", ProtocolType="WEBSOCKET", RouteSelectionExpression="$request.header.a"),
        lambda: gw.create_authorizer(ApiId=api, Name="j", AuthorizerType="JWT", IdentitySource=["route.request.header.a"],
                                     JwtConfiguration={"Issuer": "http://localhost:1", "Audience": ["x"]}),
    ]
    for call in rejected:
        assert code(call) == "BadRequestException"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def signed(url, access_key, secret):
    request = AWSRequest(method="GET", url=url)
    SigV4Auth(Credentials(access_key, secret), "execute-api", "us-east-1").add_auth(request)
    return dict(request.headers)


def test_iam_and_lambda_permission_under_enforce(enforcing):
    gw, lam = client(enforcing, "apigatewayv2"), client(enforcing, "lambda")
    iam = client(enforcing, "iam")
    api, host = make_api(gw)
    fn = function(lam, ECHO)
    integ = gw.create_integration(ApiId=api, IntegrationType="AWS_PROXY", IntegrationUri=fn)["IntegrationId"]
    gw.create_route(ApiId=api, RouteKey="$connect", Target=f"integrations/{integ}", AuthorizationType="AWS_IAM")
    deploy(gw, api)

    name = f"ws-{uuid.uuid4().hex[:8]}"
    iam.create_user(UserName=name)
    arn = f"arn:aws:execute-api:us-east-1:000000000000:{api}/prod/$connect"
    iam.put_user_policy(UserName=name, PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "execute-api:Invoke", "Resource": arn}]}))
    key = iam.create_access_key(UserName=name)["AccessKey"]

    def status(headers):
        try:
            WebSocket(enforcing, host, headers=headers).close()
        except Refused as e:
            return e.status
        return 101

    headers = lambda: signed(f"http://{host}/prod", key["AccessKeyId"], key["SecretAccessKey"])
    assert status({}) == 403
    # The function has not yet let API Gateway invoke it.
    assert status(headers()) == 500
    allow(lam, fn)
    # ECHO answers a $connect event, which has no body, with a failure.
    assert status(headers()) == 502
    lam.update_function_code(FunctionName=fn, ZipFile=zipped('def handler(event, context):\n    return {"statusCode": 200}\n'))
    assert status(headers()) == 101


def test_wss_on_the_same_port(mcle_https, aws):
    base, bundle = mcle_https
    gw, _ = aws
    api, host = make_api(gw)
    mock = gw.create_integration(ApiId=api, IntegrationType="MOCK")["IntegrationId"]
    gw.create_route(ApiId=api, RouteKey="$connect", Target=f"integrations/{mock}")
    deploy(gw, api)
    tls = ssl.create_default_context(cafile=bundle)
    tls.minimum_version = ssl.TLSVersion.TLSv1_2
    ws = WebSocket(base, host, tls=tls)
    ws.frame(PING, b"secure")
    assert ws.read() == (PONG, b"secure")
    ws.send("anyone there")
    assert json.loads(ws.receive())["message"] == "Forbidden"
    ws.close()


def recording_routes(gw, lam, db):
    """An API whose routes each write their events to a table and answer the route key."""
    name = table(db)
    fn = function(lam, RECORD, env={"TABLE": name})
    api, host = make_api(gw)
    integ = gw.create_integration(ApiId=api, IntegrationType="AWS_PROXY", IntegrationUri=fn)["IntegrationId"]
    for key in ("$default", "a", "b", "$disconnect"):
        route = gw.create_route(ApiId=api, RouteKey=key, Target=f"integrations/{integ}",
                                RouteResponseSelectionExpression="$default")["RouteId"]
        gw.create_route_response(ApiId=api, RouteId=route, RouteResponseKey="$default")
    deploy(gw, api)
    return api, host, fn, name


def test_every_route_needs_the_lambda_permission(enforcing):
    gw, lam, db = (client(enforcing, s) for s in ("apigatewayv2", "lambda", "dynamodb"))
    api, host, fn, name = recording_routes(gw, lam, db)
    arn = f"arn:aws:execute-api:us-east-1:000000000000:{api}/prod"
    allow(lam, fn, f"{arn}/a")

    ws = WebSocket(enforcing, host)
    ws.send(json.dumps({"action": "a"}))
    connection = ws.receive().split()[1]
    for action in ("b", "unknown"):
        ws.send(json.dumps({"action": action}))
        answer = json.loads(ws.receive())
        assert sorted(answer) == ["connectionId", "message", "requestId"]
        assert (answer["message"], answer["connectionId"]) == ("Internal server error", connection)
    ws.send(json.dumps({"action": "a"}))
    assert ws.receive() == f"a {connection}"
    ws.close()
    # Only the permitted route ran; `$disconnect` was skipped.
    time.sleep(1)
    assert [i["id"]["S"] for i in db.scan(TableName=name)["Items"]] == [f"{connection}/a"]

    allow(lam, fn, f"{arn}/$disconnect")
    ws = WebSocket(enforcing, host)
    ws.send(json.dumps({"action": "a"}))
    connection = ws.receive().split()[1]
    ws.close()
    stored(db, name, f"{connection}/$disconnect")


def test_audit_records_a_missing_permission_and_runs_the_function(mcle, aws):
    gw, lam = aws
    api, host, _, _ = recording_routes(gw, lam, client(mcle, "dynamodb"))
    ws = WebSocket(mcle, host)
    ws.send(json.dumps({"action": "a"}))
    assert ws.receive().startswith("a ")
    ws.close()
    log = requests.get(f"{mcle}/_mcle/requests", timeout=10).json()
    entries = log["requests"] if isinstance(log, dict) else log
    mine = [e for e in entries if (e.get("via") or "").endswith(f"{api}/prod/a")]
    assert mine, entries[-3:]
    explained = requests.get(f"{mcle}/_mcle/iam/explain", params={"request_id": mine[0]["request_id"]}, timeout=10)
    assert explained.json()["outcome"]["label"] == "would-deny", explained.text
