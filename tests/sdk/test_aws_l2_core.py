# verifies(L2): aws/sns: CreateTopic, GetTopicAttributes, ListTopics, DeleteTopic
# verifies(L2): aws/secretsmanager: PutResourcePolicy, GetResourcePolicy, DeleteResourcePolicy
# verifies(L2): aws/lambda: GetFunctionCodeSigningConfig
# verifies(L2): aws/events: InvokeApiDestination
"""Core operations: what each does beyond storing, and who may call it."""
import io
import json
import time
import uuid
import zipfile

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start
from test_aws_api_destinations import ROLE, Server, connect, destination, eventually

ACCOUNT, REGION = "000000000000", "us-east-1"


@pytest.fixture(scope="module")
def url():
    yield from start({"MCLE_IAM": "enforce"})


def client(url, service, creds=None):
    creds = creds or {"aws_access_key_id": "test", "aws_secret_access_key": "test"}
    return boto3.client(service, endpoint_url=url, region_name=REGION,
                        config=Config(inject_host_prefix=False, retries={"max_attempts": 1}), **creds)


def unique(prefix):
    return f"{prefix}{uuid.uuid4().hex[:8]}"


def document(*statements):
    return json.dumps({"Version": "2012-10-17", "Statement": list(statements)})


def user(url, *statements):
    iam, name = client(url, "iam"), unique("u")
    arn = iam.create_user(UserName=name)["User"]["Arn"]
    if statements:
        iam.put_user_policy(UserName=name, PolicyName="p", PolicyDocument=document(*statements))
    key = iam.create_access_key(UserName=name)["AccessKey"]
    return arn, {"aws_access_key_id": key["AccessKeyId"], "aws_secret_access_key": key["SecretAccessKey"]}


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


def test_topics(url):
    sns, sqs = client(url, "sns"), client(url, "sqs")
    name = unique("t")
    arn = sns.create_topic(Name=name, Attributes={"DisplayName": "d"})["TopicArn"]
    assert sns.create_topic(Name=name)["TopicArn"] == arn
    assert code(lambda: sns.create_topic(Name=name, Attributes={"DisplayName": "e"})) == "InvalidParameter"
    assert code(lambda: sns.create_topic(Name="a b")) == "InvalidParameter"
    assert code(lambda: sns.create_topic(Name=name, Attributes={"FifoTopic": "true"})) == "InvalidParameter"
    queue = sqs.create_queue(QueueName=name)["QueueUrl"]
    queue_arn = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    sns.subscribe(TopicArn=arn, Protocol="sqs", Endpoint=queue_arn)
    attributes = sns.get_topic_attributes(TopicArn=arn)["Attributes"]
    assert attributes["DisplayName"] == "d" and attributes["SubscriptionsConfirmed"] == "1"

    for i in range(105):
        sns.create_topic(Name=f"{name}-{i}")
    first = sns.list_topics()
    assert len(first["Topics"]) == 100
    rest = sns.list_topics(NextToken=first["NextToken"])
    assert "NextToken" not in rest
    listed = [t["TopicArn"] for t in first["Topics"] + rest["Topics"]]
    assert len(listed) == len(set(listed)) and arn in listed

    sns.delete_topic(TopicArn=arn)
    sns.delete_topic(TopicArn=arn)
    assert code(lambda: sns.get_topic_attributes(TopicArn=arn)) == "NotFound"
    assert all(s["TopicArn"] != arn for s in sns.list_subscriptions()["Subscriptions"])


@pytest.mark.parametrize("method,action", [
    ("get_topic_attributes", "sns:GetTopicAttributes"), ("delete_topic", "sns:DeleteTopic")])
def test_topic_grants(url, method, action):
    admin = client(url, "sns")
    mine, sibling = (admin.create_topic(Name=unique("g"))["TopicArn"] for _ in range(2))
    _, allowed = user(url, {"Effect": "Allow", "Action": action, "Resource": mine})
    getattr(client(url, "sns", allowed), method)(TopicArn=mine)
    assert code(lambda: getattr(client(url, "sns", allowed), method)(TopicArn=sibling)) in ("AuthorizationError", "AccessDenied")
    _, denied = user(url, {"Effect": "Allow", "Action": "sns:*", "Resource": "*"},
                     {"Effect": "Deny", "Action": action, "Resource": mine})
    assert code(lambda: getattr(client(url, "sns", denied), method)(TopicArn=mine)) in ("AuthorizationError", "AccessDenied")


def test_secret_resource_policy_grants_and_denies(url):
    sm = client(url, "secretsmanager")
    name, other = unique("s"), unique("s")
    arn = sm.create_secret(Name=name, SecretString="v")["ARN"]
    sm.create_secret(Name=other, SecretString="v")
    principal, creds = user(url)
    reader = client(url, "secretsmanager", creds)
    assert "ResourcePolicy" not in sm.get_resource_policy(SecretId=name)
    assert code(lambda: sm.put_resource_policy(SecretId=name, ResourcePolicy="nope")) == \
        "MalformedPolicyDocumentException"

    def statement(effect):
        return {"Effect": effect, "Principal": {"AWS": principal},
                "Action": "secretsmanager:GetSecretValue", "Resource": "*"}

    policy = document(statement("Allow"))
    sm.put_resource_policy(SecretId=name, ResourcePolicy=policy)
    got = sm.get_resource_policy(SecretId=name)
    assert got["ResourcePolicy"] == policy and got["ARN"] == arn and got["Name"] == name
    assert reader.get_secret_value(SecretId=name)["SecretString"] == "v"
    assert code(lambda: reader.get_secret_value(SecretId=other)) == "AccessDeniedException"
    sm.put_resource_policy(SecretId=name, ResourcePolicy=document(statement("Allow"), statement("Deny")))
    assert code(lambda: reader.get_secret_value(SecretId=name)) == "AccessDeniedException"
    sm.delete_resource_policy(SecretId=name)
    assert "ResourcePolicy" not in sm.get_resource_policy(SecretId=name)
    assert code(lambda: reader.get_secret_value(SecretId=name)) == "AccessDeniedException"

    # The policy operations are themselves granted per secret.
    _, scoped = user(url, {"Effect": "Allow", "Action": "secretsmanager:*ResourcePolicy", "Resource": arn})
    client(url, "secretsmanager", scoped).get_resource_policy(SecretId=name)
    assert code(lambda: client(url, "secretsmanager", scoped).get_resource_policy(SecretId=other)) == \
        "AccessDeniedException"


def test_function_has_no_code_signing_config(url):
    iam, lam = client(url, "iam"), client(url, "lambda")
    name = unique("f")
    role = iam.create_role(RoleName=name, AssumeRolePolicyDocument=document(
        {"Effect": "Allow", "Principal": {"Service": "lambda.amazonaws.com"},
         "Action": "sts:AssumeRole"}))["Role"]["Arn"]
    body = io.BytesIO()
    with zipfile.ZipFile(body, "w") as z:
        z.writestr("app.py", "def handler(e, c):\n    return {}\n")
    arn = lam.create_function(FunctionName=name, Runtime="python3.12", Role=role, Handler="app.handler",
                              Code={"ZipFile": body.getvalue()})["FunctionArn"]
    assert not lam.get_function_code_signing_config(FunctionName=name).get("CodeSigningConfigArn")
    assert code(lambda: lam.get_function_code_signing_config(FunctionName="absent")) == \
        "ResourceNotFoundException"
    _, scoped = user(url, {"Effect": "Allow", "Action": "lambda:GetFunctionCodeSigningConfig", "Resource": arn})
    client(url, "lambda", scoped).get_function_code_signing_config(FunctionName=name)
    assert code(lambda: client(url, "lambda", scoped).get_function_code_signing_config(
        FunctionName="absent")) == "AccessDeniedException"


@pytest.mark.parametrize("grant", ["own", "sibling", "denied"])
def test_a_rule_calls_a_destination_only_with_permission(url, grant):
    iam, events = client(url, "iam"), client(url, "events")
    server, name = Server(), unique("d")
    connection = connect(events, name=name)
    target = destination(events, connection, server.url + "/in", name=name)
    role = iam.create_role(RoleName=name, AssumeRolePolicyDocument=document(
        {"Effect": "Allow", "Principal": {"Service": "events.amazonaws.com"},
         "Action": "sts:AssumeRole"}))["Role"]["Arn"]
    action = "events:InvokeApiDestination"
    statements = [{"Effect": "Allow", "Action": action,
                   "Resource": target if grant != "sibling" else target + "x"}]
    if grant == "denied":
        statements.append({"Effect": "Deny", "Action": action, "Resource": target})
    iam.put_role_policy(RoleName=name, PolicyName="p", PolicyDocument=document(*statements))
    events.put_rule(Name=name, EventPattern=json.dumps({"source": [name]}))
    events.put_targets(Rule=name, Targets=[{"Id": "d", "Arn": target, "RoleArn": role}])
    events.put_events(Entries=[{"Source": name, "DetailType": "t", "Detail": "{}"}])
    try:
        if grant == "own":
            eventually(lambda: server.seen)
        else:
            time.sleep(1)
            assert server.seen == []
    finally:
        server.server.shutdown()
