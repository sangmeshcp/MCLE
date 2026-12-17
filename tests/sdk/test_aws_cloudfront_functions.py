# verifies(L2): aws/cloudfront: CreateFunction, DescribeFunction, GetFunction, UpdateFunction, PublishFunction, DeleteFunction, ListFunctions
# verifies(L2): aws/cloudfront: CreateKeyValueStore, DescribeKeyValueStore, UpdateKeyValueStore, DeleteKeyValueStore, ListKeyValueStores
import uuid

import boto3
import pytest
from botocore.exceptions import ClientError

CODE = b"function handler(event) { return event.request; }"
CODE2 = b"function handler(event) { event.request.uri = '/x'; return event.request; }"


@pytest.fixture
def cf(sandbox):
    url, sb = sandbox
    return boto3.client("cloudfront", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def err(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_function_lifecycle(cf):
    name = "fn-" + uuid.uuid4().hex[:6]
    c = cf.create_function(Name=name, FunctionConfig={"Comment": "v1", "Runtime": "cloudfront-js-2.0"}, FunctionCode=CODE)
    s = c["FunctionSummary"]
    assert s["Name"] == name and s["Status"] and s["FunctionMetadata"]["Stage"] == "DEVELOPMENT"
    assert s["FunctionConfig"]["Runtime"] == "cloudfront-js-2.0" and c["ETag"]
    assert err(cf.create_function, Name=name, FunctionConfig={"Comment": "x", "Runtime": "cloudfront-js-2.0"},
               FunctionCode=CODE) == "FunctionAlreadyExists"

    d = cf.describe_function(Name=name)
    assert d["FunctionSummary"]["FunctionConfig"]["Comment"] == "v1" and d["ETag"]
    g = cf.get_function(Name=name)
    assert g["FunctionCode"].read() == CODE and g["ETag"]

    assert err(cf.update_function, Name=name, IfMatch="stale",
               FunctionConfig={"Comment": "x", "Runtime": "cloudfront-js-2.0"}, FunctionCode=CODE2) == "PreconditionFailed"
    u = cf.update_function(Name=name, IfMatch=d["ETag"], FunctionConfig={"Comment": "v2", "Runtime": "cloudfront-js-2.0"},
                           FunctionCode=CODE2)
    assert u["FunctionSummary"]["FunctionConfig"]["Comment"] == "v2" and u["ETag"] != d["ETag"]
    assert cf.get_function(Name=name)["FunctionCode"].read() == CODE2

    p = cf.publish_function(Name=name, IfMatch=u["ETag"])
    assert p["FunctionSummary"]["FunctionMetadata"]["Stage"] == "LIVE"
    live = cf.get_function(Name=name, Stage="LIVE")
    assert live["FunctionCode"].read() == CODE2
    assert cf.describe_function(Name=name, Stage="LIVE")["FunctionSummary"]["FunctionMetadata"]["Stage"] == "LIVE"

    other = "fn2-" + uuid.uuid4().hex[:6]
    cf.create_function(Name=other, FunctionConfig={"Comment": "o", "Runtime": "cloudfront-js-2.0"}, FunctionCode=CODE)
    items = cf.list_functions()["FunctionList"]["Items"]
    assert {i["Name"] for i in items} == {name, other}

    etag = cf.describe_function(Name=name)["ETag"]
    cf.delete_function(Name=name, IfMatch=etag)
    assert err(cf.describe_function, Name=name) == "NoSuchFunctionExists"
    assert [i["Name"] for i in cf.list_functions()["FunctionList"]["Items"]] == [other]


def test_key_value_store(cf):
    name = "kvs-" + uuid.uuid4().hex[:6]
    k = cf.create_key_value_store(Name=name, Comment="a")["KeyValueStore"]
    assert k["Name"] == name and k["Comment"] == "a" and k["Id"] and k["ARN"].endswith(k["Id"])
    assert err(cf.create_key_value_store, Name=name) == "EntityAlreadyExists"
    d = cf.describe_key_value_store(Name=name)
    assert d["KeyValueStore"]["Id"] == k["Id"] and d["ETag"]
    assert err(cf.update_key_value_store, Name=name, Comment="x", IfMatch="stale") == "PreconditionFailed"
    u = cf.update_key_value_store(Name=name, Comment="b", IfMatch=d["ETag"])
    assert u["KeyValueStore"]["Comment"] == "b"
    cf.create_key_value_store(Name="o-" + uuid.uuid4().hex[:6])
    items = cf.list_key_value_stores()["KeyValueStoreList"]["Items"]
    assert len(items) == 2 and name in {i["Name"] for i in items}
    cf.delete_key_value_store(Name=name, IfMatch=u["ETag"])
    assert err(cf.describe_key_value_store, Name=name) == "EntityNotFound"

