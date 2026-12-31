"""Injected faults, seen through official SDKs."""
import io
import json
import time
import urllib.request
import zipfile

import boto3
import pytest
from azure.core.credentials import AccessToken
from azure.core.exceptions import HttpResponseError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.network import NetworkManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient
from botocore.config import Config
from botocore.exceptions import ClientError, ConnectionError as BotoConnectionError, HTTPClientError
from kafka import KafkaAdminClient
from kafka.errors import KafkaError

SUB = "00000000-0000-0000-0000-000000000000"
ROLE = "arn:aws:iam::000000000000:role/fn"


def faults(url, rules):
    req = urllib.request.Request(f"{url}/_mcle/faults", data=json.dumps(rules).encode(), method="PUT")
    urllib.request.urlopen(req)


@pytest.fixture
def inject(mcle):
    yield lambda rules: faults(mcle, rules)
    faults(mcle, [])


def client(sandbox, service, attempts=1):
    url, sb = sandbox
    return boto3.client(service, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x",
                        config=Config(retries={"total_max_attempts": attempts, "mode": "standard"}))


def test_connection_reset(sandbox, inject):
    sqs = client(sandbox, "sqs")
    inject([{"service": "sqs", "op": "ListQueues", "reset": True}])
    with pytest.raises((BotoConnectionError, HTTPClientError)):
        sqs.list_queues()
    inject([{"service": "sqs", "op": "ListQueues", "reset": True, "times": 1}])
    assert "Error" not in client(sandbox, "sqs", attempts=3).list_queues()


def test_resource_glob(sandbox, inject):
    ddb = client(sandbox, "dynamodb")
    for name in ("hit-a", "miss-b"):
        ddb.create_table(TableName=name, KeySchema=[{"AttributeName": "k", "KeyType": "HASH"}],
                         AttributeDefinitions=[{"AttributeName": "k", "AttributeType": "S"}],
                         BillingMode="PAY_PER_REQUEST")
    inject([{"service": "dynamodb", "op": "DescribeTable", "resource": "*hit-*",
             "error": {"code": "ThrottlingException", "status": 400}}])
    with pytest.raises(ClientError, match="ThrottlingException"):
        ddb.describe_table(TableName="hit-a")
    ddb.describe_table(TableName="miss-b")
    inject([{"service": "dynamodb", "principal": "nobody", "error": {"code": "ThrottlingException"}}])
    ddb.describe_table(TableName="hit-a")


def test_truncated_pagination(sandbox, inject):
    ddb, s3 = client(sandbox, "dynamodb"), client(sandbox, "s3")
    s3.create_bucket(Bucket="paged")
    for i in range(3):
        s3.put_object(Bucket="paged", Key=f"k{i}", Body=b"x")
        ddb.create_table(TableName=f"page-{i}", KeySchema=[{"AttributeName": "k", "KeyType": "HASH"}],
                         AttributeDefinitions=[{"AttributeName": "k", "AttributeType": "S"}],
                         BillingMode="PAY_PER_REQUEST")
    inject([{"service": "dynamodb", "op": "ListTables", "truncate_page": {"param": "Limit"}},
            {"service": "s3", "op": "ListObjectsV2", "truncate_page": {"param": "max-keys"}}])
    first = ddb.list_tables()
    assert len(first["TableNames"]) == 1 and first["LastEvaluatedTableName"]
    pages = ddb.get_paginator("list_tables").paginate()
    assert [t for p in pages for t in p["TableNames"]] == ["page-0", "page-1", "page-2"]
    first = s3.list_objects_v2(Bucket="paged")
    assert first["IsTruncated"] and first["KeyCount"] == 1
    keys = [o["Key"] for p in s3.get_paginator("list_objects_v2").paginate(Bucket="paged") for o in p["Contents"]]
    assert keys == ["k0", "k1", "k2"]


def function(lam, name):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("app.py", "def handler(e, c): return 1\n")
    lam.create_function(FunctionName=name, Runtime="python3.12", Role=ROLE, Handler="app.handler",
                        Code={"ZipFile": buf.getvalue()})


def test_function_timeout_and_throttle(sandbox, inject):
    lam = client(sandbox, "lambda")
    function(lam, "faulty")
    inject([{"function": "timeout", "resource": "*:faulty", "times": 1},
            {"function": "throttle", "resource": "*:faulty", "times": 1}])
    for kind in ("Sandbox.Timedout", "TooManyRequestsException"):
        out = lam.invoke(FunctionName="faulty")
        assert out["FunctionError"] == "Unhandled"
        assert json.load(out["Payload"])["errorType"] == kind
    assert json.load(lam.invoke(FunctionName="faulty")["Payload"]) == 1


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *a, **k):
        return AccessToken("unused", int(time.time()) + 3600)


def test_long_running_operation_failure(mcle, inject):
    kw = dict(base_url=mcle, authentication_policy=_Bearer(), polling_interval=0)
    ResourceManagementClient(_Unused(), SUB, **kw).resource_groups.create_or_update("rg-lro", {"location": "eastus"})
    net = NetworkManagementClient(_Unused(), SUB, **kw)
    body = {"location": "eastus", "address_space": {"address_prefixes": ["10.0.0.0/16"]}}
    inject([{"cloud": "azure", "lro_error": {"code": "InternalServerError", "message": "injected"}, "times": 1}])
    with pytest.raises(HttpResponseError, match="injected"):
        net.virtual_networks.begin_create_or_update("rg-lro", "v1", body).result()
    net.virtual_networks.begin_create_or_update("rg-lro", "v2", body).result()


def test_kafka_broker_unavailable(mcle, inject):
    info = json.load(urllib.request.urlopen(f"{mcle}/_mcle/info"))
    bootstrap = f"127.0.0.1:{info['ports']['kafka']}"
    admin = KafkaAdminClient(bootstrap_servers=bootstrap)
    inject([{"broker_down": True, "op": "Metadata"}])
    with pytest.raises(KafkaError):
        KafkaAdminClient(bootstrap_servers=bootstrap, request_timeout_ms=2000, api_version_auto_timeout_ms=2000,
                         bootstrap_timeout_ms=3000).list_topics()
    inject([])
    admin.list_topics()
    admin.close()
