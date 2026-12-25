"""An SQS event source mapping reads its queue as the function's execution role."""
import io
import json
import time
import zipfile

import boto3
import pytest

from conftest import start

ALLOW = ["sqs:ReceiveMessage", "sqs:DeleteMessage", "sqs:GetQueueAttributes"]


@pytest.fixture(scope="module")
def url():
    yield from start({"MCLE_IAM": "enforce"})


def client(url, service):
    return boto3.client(service, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id="test", aws_secret_access_key="test")


def policy(effect, actions, resource):
    return json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": effect, "Action": actions, "Resource": resource}]})


def wait_for(check):
    deadline = time.time() + 30
    while time.time() < deadline:
        if (got := check()):
            return got
        time.sleep(0.2)
    raise AssertionError("timed out")


# verifies(L2): aws/lambda: CreateEventSourceMapping, GetEventSourceMapping
@pytest.mark.parametrize("name,grant", [("granted", "own"), ("sibling", "other"), ("denied", "deny")])
def test_mapping_acts_as_the_execution_role(url, name, grant):
    iam, lam, sqs = (client(url, s) for s in ("iam", "lambda", "sqs"))
    q = sqs.create_queue(QueueName=name)["QueueUrl"]
    qarn = sqs.get_queue_attributes(QueueUrl=q, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    role = iam.create_role(RoleName=name, AssumeRolePolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{
            "Effect": "Allow", "Principal": {"Service": "lambda.amazonaws.com"},
            "Action": "sts:AssumeRole"}]}))["Role"]["Arn"]
    resource = qarn if grant != "other" else qarn + "-other"
    iam.put_role_policy(RoleName=name, PolicyName="allow", PolicyDocument=policy("Allow", ALLOW, resource))
    if grant == "deny":
        iam.put_role_policy(RoleName=name, PolicyName="deny",
                            PolicyDocument=policy("Deny", "sqs:ReceiveMessage", qarn))
    code = io.BytesIO()
    with zipfile.ZipFile(code, "w") as z:
        z.writestr("app.py", "def handler(event, context):\n    return {}\n")
    lam.create_function(FunctionName=name, Runtime="python3.12", Role=role, Handler="app.handler",
                        Code={"ZipFile": code.getvalue()}, Timeout=30)
    esm = lam.create_event_source_mapping(EventSourceArn=qarn, FunctionName=name)["UUID"]
    sqs.send_message(QueueUrl=q, MessageBody="hello")

    def result():
        return lam.get_event_source_mapping(UUID=esm).get("LastProcessingResult")

    def depth():
        a = sqs.get_queue_attributes(QueueUrl=q, AttributeNames=["All"])["Attributes"]
        return int(a["ApproximateNumberOfMessages"]), int(a["ApproximateNumberOfMessagesNotVisible"])

    wait_for(result)
    if grant == "own":
        assert result() == "OK" and depth() == (0, 0)
    else:
        assert result().startswith("PROBLEM:") and depth() == (1, 0)
    lam.delete_event_source_mapping(UUID=esm)
