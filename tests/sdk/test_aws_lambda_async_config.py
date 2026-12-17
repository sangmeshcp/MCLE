# verifies(L2): aws/lambda: PutFunctionEventInvokeConfig, UpdateFunctionEventInvokeConfig, GetFunctionEventInvokeConfig, DeleteFunctionEventInvokeConfig, ListFunctionEventInvokeConfigs
# verifies(L2): aws/lambda: GetFunctionConcurrency, AddPermission
import io
import json
import zipfile

import boto3
import pytest
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/fn"


def client(sandbox):
    url, sb = sandbox
    return boto3.client("lambda", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def make(lam, name):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("app.py", "def handler(e, c): return 1\n")
    return lam.create_function(FunctionName=name, Runtime="python3.12", Role=ROLE, Handler="app.handler",
                               Code={"ZipFile": buf.getvalue()})


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def test_event_invoke_config_lifecycle(sandbox):
    lam = client(sandbox)
    fn = make(lam, "evt")
    arn = fn["FunctionArn"]
    assert code(lam.get_function_event_invoke_config, FunctionName="evt") == "ResourceNotFoundException"
    assert code(lam.update_function_event_invoke_config, FunctionName="evt",
                MaximumRetryAttempts=1) == "ResourceNotFoundException"
    assert code(lam.put_function_event_invoke_config, FunctionName="nope",
                MaximumRetryAttempts=1) == "ResourceNotFoundException"
    assert lam.list_function_event_invoke_configs(FunctionName="evt")["FunctionEventInvokeConfigs"] == []

    put = lam.put_function_event_invoke_config(
        FunctionName="evt", MaximumRetryAttempts=2, MaximumEventAgeInSeconds=300,
        DestinationConfig={"OnFailure": {"Destination": "arn:aws:sqs:us-east-1:000000000000:dlq"}})
    assert put["MaximumRetryAttempts"] == 2 and put["FunctionArn"].startswith(arn)

    upd = lam.update_function_event_invoke_config(FunctionName="evt", MaximumRetryAttempts=0)
    assert upd["MaximumRetryAttempts"] == 0
    assert upd["MaximumEventAgeInSeconds"] == 300
    assert upd["DestinationConfig"]["OnFailure"]["Destination"].endswith(":dlq")

    got = lam.get_function_event_invoke_config(FunctionName="evt")
    assert got["MaximumRetryAttempts"] == 0 and got["MaximumEventAgeInSeconds"] == 300

    v1 = lam.publish_version(FunctionName="evt")["Version"]
    assert code(lam.get_function_event_invoke_config, FunctionName="evt", Qualifier=v1) == "ResourceNotFoundException"
    lam.put_function_event_invoke_config(FunctionName="evt", Qualifier=v1, MaximumRetryAttempts=1)
    listed = lam.list_function_event_invoke_configs(FunctionName="evt")["FunctionEventInvokeConfigs"]
    assert len(listed) == 2
    assert {c["MaximumRetryAttempts"] for c in listed} == {0, 1}
    assert lam.get_function_event_invoke_config(FunctionName="evt", Qualifier=v1)["MaximumRetryAttempts"] == 1

    lam.delete_function_event_invoke_config(FunctionName="evt")
    assert code(lam.get_function_event_invoke_config, FunctionName="evt") == "ResourceNotFoundException"
    assert code(lam.delete_function_event_invoke_config, FunctionName="evt") == "ResourceNotFoundException"
    assert len(lam.list_function_event_invoke_configs(FunctionName="evt")["FunctionEventInvokeConfigs"]) == 1
    assert code(lam.list_function_event_invoke_configs, FunctionName="nope") == "ResourceNotFoundException"


def test_concurrency_and_permission_edges(sandbox):
    lam = client(sandbox)
    make(lam, "c")
    assert "ReservedConcurrentExecutions" not in lam.get_function_concurrency(FunctionName="c")
    lam.put_function_concurrency(FunctionName="c", ReservedConcurrentExecutions=5)
    assert lam.get_function_concurrency(FunctionName="c")["ReservedConcurrentExecutions"] == 5
    lam.delete_function_concurrency(FunctionName="c")
    assert "ReservedConcurrentExecutions" not in lam.get_function_concurrency(FunctionName="c")
    assert code(lam.get_function_concurrency, FunctionName="nope") == "ResourceNotFoundException"

    out = lam.add_permission(FunctionName="c", StatementId="a", Action="lambda:InvokeFunction",
                             Principal="123456789012", SourceAccount="123456789012")
    stmt = json.loads(out["Statement"])
    assert stmt["Principal"] == {"AWS": "123456789012"}
    assert stmt["Condition"]["StringEquals"]["AWS:SourceAccount"] == "123456789012"
    assert code(lam.add_permission, FunctionName="c", StatementId="a", Action="lambda:InvokeFunction",
                Principal="*") == "ResourceConflictException"
    assert code(lam.add_permission, FunctionName="nope", StatementId="a", Action="lambda:InvokeFunction",
                Principal="*") == "ResourceNotFoundException"
    lam.add_permission(FunctionName="c", StatementId="b", Action="lambda:InvokeFunction", Principal="*")
    sids = [s["Sid"] for s in json.loads(lam.get_policy(FunctionName="c")["Policy"])["Statement"]]
    assert sids == ["a", "b"]
