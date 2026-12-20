# verifies(L2): aws/lambda: GetRuntimeManagementConfig, GetFunctionRecursionConfig, PutRuntimeManagementConfig, PutFunctionRecursionConfig
import io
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


def test_runtime_management_config(sandbox):
    lam = client(sandbox)
    arn = make(lam, "rt")["FunctionArn"]
    got = lam.get_runtime_management_config(FunctionName="rt")
    assert got["UpdateRuntimeOn"] == "Auto" and got["FunctionArn"].startswith(arn)

    put = lam.put_runtime_management_config(FunctionName="rt", UpdateRuntimeOn="FunctionUpdate")
    assert put["UpdateRuntimeOn"] == "FunctionUpdate" and put["FunctionArn"].startswith(arn)
    assert lam.get_runtime_management_config(FunctionName="rt")["UpdateRuntimeOn"] == "FunctionUpdate"

    version = "arn:aws:lambda:us-east-1::runtime:abcdef"
    lam.put_runtime_management_config(FunctionName="rt", UpdateRuntimeOn="Manual", RuntimeVersionArn=version)
    got = lam.get_runtime_management_config(FunctionName="rt")
    assert got["UpdateRuntimeOn"] == "Manual" and got["RuntimeVersionArn"] == version

    lam.put_runtime_management_config(FunctionName="rt", UpdateRuntimeOn="Auto")
    assert "RuntimeVersionArn" not in lam.get_runtime_management_config(FunctionName="rt")


def test_runtime_management_errors(sandbox):
    lam = client(sandbox)
    make(lam, "rte")
    assert code(lam.get_runtime_management_config, FunctionName="missing") == "ResourceNotFoundException"
    assert code(lam.put_runtime_management_config, FunctionName="missing",
                UpdateRuntimeOn="Auto") == "ResourceNotFoundException"
    assert code(lam.put_runtime_management_config, FunctionName="rte",
                UpdateRuntimeOn="Manual") == "InvalidParameterValueException"


def test_recursion_config(sandbox):
    lam = client(sandbox)
    make(lam, "rec")
    assert lam.get_function_recursion_config(FunctionName="rec")["RecursiveLoop"] == "Terminate"
    assert lam.put_function_recursion_config(FunctionName="rec", RecursiveLoop="Allow")["RecursiveLoop"] == "Allow"
    assert lam.get_function_recursion_config(FunctionName="rec")["RecursiveLoop"] == "Allow"
    lam.put_function_recursion_config(FunctionName="rec", RecursiveLoop="Terminate")
    assert lam.get_function_recursion_config(FunctionName="rec")["RecursiveLoop"] == "Terminate"
    assert code(lam.get_function_recursion_config, FunctionName="missing") == "ResourceNotFoundException"
    assert code(lam.put_function_recursion_config, FunctionName="missing",
                RecursiveLoop="Allow") == "ResourceNotFoundException"
