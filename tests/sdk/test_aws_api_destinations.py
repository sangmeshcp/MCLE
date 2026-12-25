# verifies(L2): aws/events: CreateConnection, DescribeConnection, UpdateConnection, DeleteConnection
# verifies(L2): aws/events: ListConnections, DeauthorizeConnection, CreateApiDestination
# verifies(L2): aws/events: DescribeApiDestination, UpdateApiDestination, DeleteApiDestination, ListApiDestinations
# verifies(L2): aws/events: InvokeApiDestination
import base64
import contextlib
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start

started = contextlib.contextmanager(start)
ROLE = "arn:aws:iam::000000000000:role/r"


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x",
                        config=Config(inject_host_prefix=False, retries={"max_attempts": 1}))


class Server:
    """A local HTTP server that records what it is sent."""

    def __init__(self):
        seen = self.seen = []

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                body = self.rfile.read(int(self.headers.get("content-length", 0))).decode()
                url = urlsplit(self.path)
                seen.append({"path": url.path, "query": parse_qs(url.query),
                             "headers": {k.lower(): v for k, v in self.headers.items()}, "body": body})
                answer = {"access_token": "tok"} if url.path == "/token" else [{"enriched": True}]
                self.send_response(500 if url.path == "/broken" else 200)
                self.end_headers()
                self.wfile.write(json.dumps(answer).encode())

            def log_message(self, *args):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()


@pytest.fixture
def server():
    s = Server()
    yield s
    s.server.shutdown()


def eventually(what, seconds=20):
    deadline = time.time() + seconds
    while True:
        value = what()
        if value:
            return value
        assert time.time() < deadline
        time.sleep(0.05)


def queue(sqs, name):
    url = sqs.create_queue(QueueName=name)["QueueUrl"]
    arn = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    return url, arn


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def connect(events, name="c", **parameters):
    return events.create_connection(Name=name, AuthorizationType="API_KEY", AuthParameters={
        "ApiKeyAuthParameters": {"ApiKeyName": "x-key", "ApiKeyValue": "s3cret"}, **parameters})["ConnectionArn"]


def destination(events, connection, url, name="d"):
    return events.create_api_destination(Name=name, ConnectionArn=connection, InvocationEndpoint=url,
                                         HttpMethod="POST")["ApiDestinationArn"]


def test_connections_and_destinations_hide_secrets(sandbox):
    events = client(sandbox, "events")
    connection = connect(events, InvocationHttpParameters={"HeaderParameters": [
        {"Key": "x-open", "Value": "1", "IsValueSecret": False},
        {"Key": "x-hidden", "Value": "hush", "IsValueSecret": True}]})
    got = events.describe_connection(Name="c")
    assert got["ConnectionState"] == "AUTHORIZED"
    assert got["AuthParameters"]["ApiKeyAuthParameters"] == {"ApiKeyName": "x-key"}
    assert "s3cret" not in str(got) and "hush" not in str(got)
    assert "s3cret" not in str(events.list_connections())

    events.update_connection(Name="c", Description="d", AuthorizationType="BASIC", AuthParameters={
        "BasicAuthParameters": {"Username": "u", "Password": "pw-value"}})
    got = events.describe_connection(Name="c")
    assert got["AuthParameters"]["BasicAuthParameters"] == {"Username": "u"} and "pw-value" not in str(got)

    arn = destination(events, connection, "http://127.0.0.1:1/a")
    assert events.describe_api_destination(Name="d")["ApiDestinationState"] == "ACTIVE"
    events.update_api_destination(Name="d", InvocationRateLimitPerSecond=5)
    assert events.describe_api_destination(Name="d")["InvocationRateLimitPerSecond"] == 5
    assert [d["ApiDestinationArn"] for d in events.list_api_destinations(NamePrefix="d")["ApiDestinations"]] == [arn]

    events.deauthorize_connection(Name="c")
    assert events.describe_api_destination(Name="d")["ApiDestinationState"] == "INACTIVE"
    events.delete_api_destination(Name="d")
    events.delete_connection(Name="c")
    assert error_of(events.describe_connection, Name="c") == "ResourceNotFoundException"
    assert events.list_connections()["Connections"] == []


def test_only_local_addresses_are_accepted(sandbox):
    events = client(sandbox, "events")
    connection = connect(events)
    for url in ["https://example.com/hook", "http://169.254.169.254/", "http://10.0.0.1/",
                "http://localhost@example.com/"]:
        assert error_of(events.create_api_destination, Name="d", ConnectionArn=connection,
                        InvocationEndpoint=url, HttpMethod="POST") == "ValidationException"
    assert error_of(events.create_connection, Name="o", AuthorizationType="OAUTH_CLIENT_CREDENTIALS", AuthParameters={
        "OAuthParameters": {"ClientParameters": {"ClientID": "i", "ClientSecret": "s"}, "HttpMethod": "POST",
                            "AuthorizationEndpoint": "https://auth.example.com/token"}}) == "ValidationException"


def test_rules_and_pipes_call_destinations(sandbox, server):
    events, sqs, pipes = (client(sandbox, n) for n in ("events", "sqs", "pipes"))
    connection = connect(events, InvocationHttpParameters={
        "QueryStringParameters": [{"Key": "from", "Value": "conn"}],
        "BodyParameters": [{"Key": "extra", "Value": "1"}]})
    hook = destination(events, connection, server.url + "/hook/*")
    events.put_rule(Name="r", EventPattern=json.dumps({"source": ["app"]}))
    events.put_targets(Rule="r", Targets=[{"Id": "1", "Arn": hook, "RoleArn": ROLE, "Input": '{"a": 1}',
                                           "HttpParameters": {"PathParameterValues": ["x y"],
                                                              "HeaderParameters": {"x-rule": "r"}}}])
    events.put_events(Entries=[{"Source": "app", "DetailType": "t", "Detail": "{}"}])
    call = eventually(lambda: server.seen and server.seen[0])
    assert (call["path"], call["query"]) == ("/hook/x%20y", {"from": ["conn"]})
    assert call["headers"]["x-key"] == "s3cret" and call["headers"]["x-rule"] == "r"
    assert json.loads(call["body"]) == {"a": 1, "extra": "1"}

    token = events.create_connection(Name="o", AuthorizationType="OAUTH_CLIENT_CREDENTIALS", AuthParameters={
        "OAuthParameters": {"ClientParameters": {"ClientID": "id", "ClientSecret": "cs"}, "HttpMethod": "POST",
                            "AuthorizationEndpoint": server.url + "/token"}})["ConnectionArn"]
    enrich = destination(events, token, server.url + "/enrich", "e")
    in_url, source = queue(sqs, "in")
    out_url, out = queue(sqs, "out")
    pipes.create_pipe(Name="p", Source=source, Enrichment=enrich, Target=out, RoleArn=ROLE)
    server.seen.clear()
    sqs.send_message(QueueUrl=in_url, MessageBody="m")
    messages = eventually(lambda: sqs.receive_message(QueueUrl=out_url).get("Messages"))
    assert json.loads(messages[0]["Body"]) == {"enriched": True}
    asked, enriched = server.seen
    assert parse_qs(asked["body"])["client_secret"] == ["cs"]
    assert enriched["headers"]["authorization"] == "Bearer tok"


def test_invoking_needs_permission_under_enforce(server):
    with started({"MCLE_IAM": "enforce"}) as url:
        admin = (url, {"access_key": "test"})
        iam, sqs, events, pipes = (client(admin, n) for n in ("iam", "sqs", "events", "pipes"))
        connection = connect(events)
        allowed = destination(events, connection, server.url + "/yes", "yes")
        denied = destination(events, connection, server.url + "/no", "no")
        trust = {"Version": "2012-10-17", "Statement": [{
            "Effect": "Allow", "Principal": {"Service": "pipes.amazonaws.com"}, "Action": "sts:AssumeRole"}]}
        role = iam.create_role(RoleName="p", AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]
        in_url, source = queue(sqs, "in")
        iam.put_role_policy(RoleName="p", PolicyName="p", PolicyDocument=json.dumps({
            "Version": "2012-10-17", "Statement": [
                {"Effect": "Allow", "Action": ["sqs:ReceiveMessage", "sqs:DeleteMessage"], "Resource": source},
                {"Effect": "Allow", "Action": "events:InvokeApiDestination",
                 "Resource": allowed.rsplit("/", 1)[0] + "/*"}]}))
        pipes.create_pipe(Name="p", Source=source, Target=denied, RoleArn=role)
        sqs.send_message(QueueUrl=in_url, MessageBody="1")
        reason = eventually(lambda: pipes.describe_pipe(Name="p").get("StateReason"))
        assert "events:InvokeApiDestination" in reason and not server.seen
        pipes.update_pipe(Name="p", RoleArn=role, Target=allowed)
        sqs.send_message(QueueUrl=in_url, MessageBody="2")
        eventually(lambda: server.seen)
        assert server.seen[0]["path"] == "/yes"

        iam.create_user(UserName="u")
        key = iam.create_access_key(UserName="u")["AccessKey"]
        iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
            "Version": "2012-10-17", "Statement": [{
                "Effect": "Allow", "Action": "events:*",
                "Resource": "arn:aws:events:us-east-1:000000000000:connection/app-*"}]}))
        user = boto3.client("events", endpoint_url=url, region_name="us-east-1",
                            aws_access_key_id=key["AccessKeyId"], aws_secret_access_key=key["SecretAccessKey"])
        connect(user, "app-1")
        assert error_of(connect, events=user, name="web-1") == "AccessDeniedException"
