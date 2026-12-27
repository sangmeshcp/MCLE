# verifies(L2): aws/lambda: Invoke
"""A function's own calls are made, and judged, as its execution role."""
import io
import json
import urllib.request
import zipfile

import boto3
import pytest

CODE = '''
import boto3
def handler(event, context):
    who = boto3.client("sts").get_caller_identity()["Arn"]
    try:
        boto3.client("s3").get_object(Bucket=event["bucket"], Key="k")
        return {"who": who, "read": "ok"}
    except Exception as error:
        return {"who": who, "read": type(error).__name__ + " " + error.response["Error"]["Code"]}
'''


@pytest.fixture(params=["default", "sandbox"])
def clients(request, mcle):
    key = "test"
    if request.param == "sandbox":
        key = "MCLESBXLAMBDAROLE"
        urllib.request.urlopen(urllib.request.Request(
            f"{mcle}/_mcle/sandboxes", data=b'{"id": "lambdarole"}', method="POST"))

    def client(service):
        return boto3.client(service, endpoint_url=mcle, region_name="us-east-1",
                            aws_access_key_id=key, aws_secret_access_key="test")

    urllib.request.urlopen(urllib.request.Request(f"{mcle}/_mcle/iam/mode", data=b'{"mode": "enforce"}', method="POST"))
    yield client, request.param
    urllib.request.urlopen(urllib.request.Request(f"{mcle}/_mcle/iam/mode", data=b'{"mode": "audit"}', method="POST"))


def test_function_uses_its_execution_role(clients):
    client, sandbox = clients
    iam, s3, fn = client("iam"), client("s3"), client("lambda")
    name = f"role-{sandbox}"
    s3.create_bucket(Bucket=name)
    s3.put_object(Bucket=name, Key="k", Body=b"v")
    role = iam.create_role(RoleName=name, AssumeRolePolicyDocument=json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Principal": {"Service": "lambda.amazonaws.com"}, "Action": "sts:AssumeRole"}]}))["Role"]
    code = io.BytesIO()
    with zipfile.ZipFile(code, "w") as z:
        z.writestr("handler.py", CODE)
    fn.create_function(FunctionName=name, Runtime="python3.12", Handler="handler.handler", Role=role["Arn"],
                       Code={"ZipFile": code.getvalue()}, Timeout=30)

    def invoke():
        out = fn.invoke(FunctionName=name, Payload=json.dumps({"bucket": name}))
        return json.load(out["Payload"])

    refused = invoke()
    assert f"assumed-role/{name}/{name}" in refused["who"], refused
    assert refused["read"].endswith(" AccessDenied"), refused
    iam.put_role_policy(RoleName=name, PolicyName="read", PolicyDocument=json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Action": "s3:GetObject", "Resource": f"arn:aws:s3:::{name}/*"}]}))
    assert invoke()["read"] == "ok"
    # The default sandbox is shared by the whole session.
    fn.delete_function(FunctionName=name)
    s3.delete_object(Bucket=name, Key="k")
    s3.delete_bucket(Bucket=name)
