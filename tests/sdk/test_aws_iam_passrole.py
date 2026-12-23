# verifies(L2): aws/iam: PutUserPolicy
"""Handing a role to a service needs iam:PassRole on that role, and requests AWS asks more than one
permission for need each of them."""
import json
import uuid

import boto3
import pytest
from botocore.exceptions import ClientError

from test_aws_iam_resources import ACCOUNT, allowed, arn, client, url, user  # noqa: F401

ROLE = f"arn:aws:iam::{ACCOUNT}:role/"
GOOD, BAD = ROLE + "given", ROLE + "other"


def case(service, method, kwargs, action, passed_to):
    return pytest.param(service, method, kwargs, action, passed_to, id=f"{service}-{method}")


V1_INTEGRATION = {"restApiId": "a", "resourceId": "r", "httpMethod": "GET", "type": "AWS_PROXY",
                  "integrationHttpMethod": "POST", "uri": "arn:aws:apigateway:us-east-1:lambda:path/x"}
CASES = [
    case("lambda", "create_function",
         lambda r: {"FunctionName": "f", "Role": r, "Runtime": "python3.12", "Handler": "a.b", "Code": {"ZipFile": b"x"}},
         "lambda:CreateFunction", "lambda.amazonaws.com"),
    case("lambda", "update_function_configuration", lambda r: {"FunctionName": "f", "Role": r},
         "lambda:UpdateFunctionConfiguration", "lambda.amazonaws.com"),
    case("apigateway", "put_integration", lambda r: {**V1_INTEGRATION, "credentials": r},
         "apigateway:PUT", "apigateway.amazonaws.com"),
    case("apigateway", "create_authorizer",
         lambda r: {"restApiId": "a", "name": "n", "type": "TOKEN", "authorizerCredentials": r},
         "apigateway:POST", "apigateway.amazonaws.com"),
    case("apigatewayv2", "create_integration",
         lambda r: {"ApiId": "a", "IntegrationType": "AWS_PROXY", "CredentialsArn": r},
         "apigateway:POST", "apigateway.amazonaws.com"),
    case("apigatewayv2", "create_authorizer",
         lambda r: {"ApiId": "a", "Name": "n", "AuthorizerType": "REQUEST", "IdentitySource": ["x"],
                    "AuthorizerCredentialsArn": r},
         "apigateway:POST", "apigateway.amazonaws.com"),
    case("appconfig", "create_configuration_profile",
         lambda r: {"ApplicationId": "a", "Name": "n", "LocationUri": "hosted", "RetrievalRoleArn": r},
         "appconfig:CreateConfigurationProfile", "appconfig.amazonaws.com"),
    case("application-autoscaling", "register_scalable_target",
         lambda r: {"ServiceNamespace": "ecs", "ResourceId": "service/c/s", "ScalableDimension": "ecs:service:DesiredCount",
                    "RoleARN": r}, "application-autoscaling:RegisterScalableTarget", "application-autoscaling.amazonaws.com"),
    case("autoscaling", "put_lifecycle_hook",
         lambda r: {"AutoScalingGroupName": "g", "LifecycleHookName": "h", "RoleARN": r},
         "autoscaling:PutLifecycleHook", "autoscaling.amazonaws.com"),
    case("dax", "create_cluster",
         lambda r: {"ClusterName": "c", "NodeType": "dax.r4.large", "ReplicationFactor": 1, "IamRoleArn": r},
         "dax:CreateCluster", "dax.amazonaws.com"),
    case("ecs", "register_task_definition",
         lambda r: {"family": "t", "containerDefinitions": [{"name": "c", "image": "i", "memory": 64}], "taskRoleArn": r},
         "ecs:RegisterTaskDefinition", "ecs-tasks.amazonaws.com"),
    case("eks", "create_cluster", lambda r: {"name": "c", "roleArn": r, "resourcesVpcConfig": {}},
         "eks:CreateCluster", "eks.amazonaws.com"),
    case("eks", "create_nodegroup", lambda r: {"clusterName": "c", "nodegroupName": "g", "nodeRole": r, "subnets": ["s"]},
         "eks:CreateNodegroup", "eks.amazonaws.com"),
    case("eks", "create_fargate_profile",
         lambda r: {"clusterName": "c", "fargateProfileName": "p", "podExecutionRoleArn": r},
         "eks:CreateFargateProfile", "eks.amazonaws.com"),
    case("eks", "create_addon", lambda r: {"clusterName": "c", "addonName": "vpc-cni", "serviceAccountRoleArn": r},
         "eks:CreateAddon", "pods.eks.amazonaws.com"),
    case("eks", "create_pod_identity_association",
         lambda r: {"clusterName": "c", "namespace": "n", "serviceAccount": "s", "roleArn": r},
         "eks:CreatePodIdentityAssociation", "pods.eks.amazonaws.com"),
    case("events", "put_rule", lambda r: {"Name": "n", "ScheduleExpression": "rate(1 day)", "RoleArn": r},
         "events:PutRule", "events.amazonaws.com"),
    case("logs", "put_subscription_filter",
         lambda r: {"logGroupName": "g", "filterName": "f", "filterPattern": "", "destinationArn": arn("kinesis", "stream/s"),
                    "roleArn": r}, "logs:PutSubscriptionFilter", "logs.amazonaws.com"),
    case("rds", "create_db_instance",
         lambda r: {"DBInstanceIdentifier": "d", "DBInstanceClass": "db.t3.micro", "Engine": "postgres",
                    "MonitoringRoleArn": r}, "rds:CreateDBInstance", "monitoring.rds.amazonaws.com"),
]


def passing(role, service):
    return {"Effect": "Allow", "Action": "iam:PassRole", "Resource": role,
            "Condition": {"StringEquals": {"iam:PassedToService": service}}}


@pytest.mark.parametrize("service,method,kwargs,action,passed_to", CASES)
def test_passing_a_role(url, service, method, kwargs, action, passed_to):
    def call(statements, role):
        creds = user(url, action, "*", extra=statements)
        return allowed(lambda: getattr(client(url, service, **creds), method)(**kwargs(role)))

    assert not call([], GOOD), "passed a role without iam:PassRole"
    assert call([passing(GOOD, passed_to)], GOOD)
    assert not call([passing(GOOD, passed_to)], BAD), "passed another role"
    assert not call([passing(GOOD, "other.amazonaws.com")], GOOD), "passed to another service"
    deny = {"Effect": "Deny", "Action": "iam:PassRole", "Resource": GOOD}
    assert not call([passing("*", passed_to), deny], GOOD)


def test_no_role_needs_no_pass_and_the_error_names_the_role(url):
    creds = user(url, "lambda:UpdateFunctionConfiguration", arn("lambda", "function:f"))
    lam = client(url, "lambda", **creds)
    assert allowed(lambda: lam.update_function_configuration(FunctionName="f", Timeout=3))
    with pytest.raises(ClientError) as e:
        lam.update_function_configuration(FunctionName="f", Role=GOOD)
    message = e.value.response["Error"]["Message"]
    assert "perform: iam:PassRole" in message and GOOD in message
    # A name that looks like the evaluator's own notation changes nothing.
    sqs = client(url, "sqs", **user(url, "sqs:GetQueueUrl", arn("sqs", "q")))
    assert not allowed(lambda: sqs.get_queue_url(QueueName=f"passing x {GOOD} for q"))
    assert not allowed(lambda: client(url, "lambda", **user(url, "lambda:CreateFunction", arn("lambda", "function:ok*"),
                                                            extra=[passing(GOOD, "lambda.amazonaws.com")])).create_function(
        FunctionName="ok", Role=f"{GOOD} for ok", Runtime="python3.12", Handler="a.b", Code={"ZipFile": b"x"}))


def test_transactions_and_reencryption(url):
    table = arn("dynamodb", "table/*")
    put = {"Put": {"TableName": "t", "Item": {"k": {"S": "1"}}}}
    writes = ["dynamodb:PutItem", "dynamodb:UpdateItem", "dynamodb:DeleteItem"]

    def write(actions, extra=()):
        creds = user(url, actions, table, extra=extra)
        return allowed(lambda: client(url, "dynamodb", **creds).transact_write_items(TransactItems=[put]))

    assert write(writes) and not write("dynamodb:PutItem")
    assert not write(writes, [{"Effect": "Deny", "Action": "dynamodb:ConditionCheckItem", "Resource": "*"}])

    def read(action):
        creds = user(url, action, table)
        get = {"Get": {"TableName": "t", "Key": {"k": {"S": "1"}}}}
        return allowed(lambda: client(url, "dynamodb", **creds).transact_get_items(TransactItems=[get]))

    assert read("dynamodb:GetItem") and not read("dynamodb:Query")

    def reencrypt(statements):
        creds = user(url, "kms:DescribeKey", "*", extra=statements)
        return allowed(lambda: client(url, "kms", **creds).re_encrypt(
            CiphertextBlob=b"x", SourceKeyId="src", DestinationKeyId="dst"))

    source = {"Effect": "Allow", "Action": "kms:ReEncryptFrom", "Resource": arn("kms", "key/src")}
    target = {"Effect": "Allow", "Action": "kms:ReEncryptTo", "Resource": arn("kms", "key/dst")}
    assert reencrypt([source, target]) and not reencrypt([target]) and not reencrypt([source])


@pytest.mark.parametrize("granted,sent", [
    ("ok{n}", "ok{n}|*/admin{n}"),
    ("ok{n}*", "ok{n}/admin{n}"),
])
def test_a_role_is_judged_as_the_one_that_will_be_used(url, granted, sent):
    """Services find a role by the name its ARN ends in, so that role has to be the one allowed."""
    n = uuid.uuid4().hex[:8]
    prefix = "arn:aws:iam::000000000000:role/"
    client(url, "iam").create_role(RoleName=f"admin{n}", AssumeRolePolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": {"Service": "states.amazonaws.com"},
                                                 "Action": "sts:AssumeRole"}]}))
    mine = client(url, "stepfunctions", **user(url, "sts:GetCallerIdentity", "*", extra=[
        {"Effect": "Allow", "Action": "states:CreateStateMachine", "Resource": "*"},
        {"Effect": "Allow", "Action": "iam:PassRole", "Resource": prefix + granted.format(n=n)}]))
    with pytest.raises(ClientError) as e:
        mine.create_state_machine(
            name=f"m{n}", roleArn=prefix + sent.format(n=n),
            definition=json.dumps({"StartAt": "A", "States": {"A": {"Type": "Pass", "End": True}}}))
    assert e.value.response["Error"]["Code"] == "AccessDeniedException"


def test_a_role_of_another_account_stays_in_that_account(url):
    n = uuid.uuid4().hex[:8]
    other = "111111111111"
    boto3.client("iam", endpoint_url=url, region_name="us-east-1", aws_access_key_id=other,
                 aws_secret_access_key="x").create_role(
        RoleName=f"admin{n}", AssumeRolePolicyDocument=json.dumps({
            "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": {"Service": "states.amazonaws.com"},
                                                     "Action": "sts:AssumeRole"}]}))
    mine = client(url, "stepfunctions", **user(url, "sts:GetCallerIdentity", "*", extra=[
        {"Effect": "Allow", "Action": "states:CreateStateMachine", "Resource": "*"},
        {"Effect": "Allow", "Action": "iam:PassRole", "Resource": "arn:aws:iam::000000000000:role/*"}]))
    for name in (f"admin{n}", f"alias/admin{n}"):
        assert not allowed(lambda: mine.create_state_machine(
            name=f"m{n}", roleArn=f"arn:aws:iam::{other}:role/{name}",
            definition=json.dumps({"StartAt": "A", "States": {"A": {"Type": "Pass", "End": True}}}))), name


def test_uploads_and_copies(url):
    """Uploading needs no read access, a copy does, and a key is judged as sent."""
    bucket = f"b{uuid.uuid4().hex[:8]}"
    root = client(url, "s3")
    root.create_bucket(Bucket=bucket)
    root.put_object(Bucket=bucket, Key="secret", Body=b"s")
    write = {"Effect": "Allow", "Action": "s3:PutObject", "Resource": f"arn:aws:s3:::{bucket}/ok"}
    mine = client(url, "s3", **user(url, "sts:GetCallerIdentity", "*", extra=[write]))
    mine.put_object(Bucket=bucket, Key="ok", Body=b"1")
    assert not allowed(lambda: mine.put_object(Bucket=bucket, Key="ok|*other", Body=b"1"))
    upload = root.create_multipart_upload(Bucket=bucket, Key="ok")["UploadId"]
    part = {"Bucket": bucket, "Key": "ok", "UploadId": upload, "PartNumber": 1}
    mine.upload_part(**part, Body=b"1")
    source = f"{bucket}/secret"
    assert not allowed(lambda: mine.copy_object(Bucket=bucket, Key="ok", CopySource=source))
    assert not allowed(lambda: mine.upload_part_copy(**part, CopySource=source))
    for extra in ("?tagging&partNumber=1&uploadId=", "?tagging&partNumber=1&%75ploadId="):
        def to_part(params, extra=extra, **_):
            params["url"] = params["url"].split("?")[0] + extra + upload

        mine.meta.events.register("before-call.s3.UploadPartCopy", to_part, unique_id="to-part")
        assert not allowed(lambda: mine.upload_part_copy(**part, CopySource=source)), extra
        mine.meta.events.unregister("before-call.s3.UploadPartCopy", unique_id="to-part")
    read = {"Effect": "Allow", "Action": "s3:GetObject", "Resource": "*"}
    both = client(url, "s3", **user(url, "sts:GetCallerIdentity", "*", extra=[write, read]))
    both.copy_object(Bucket=bucket, Key="ok", CopySource=source)
    both.upload_part_copy(**part, CopySource=source)


def test_a_copy_header_does_not_change_what_a_subresource_request_is(url):
    bucket = f"b{uuid.uuid4().hex[:8]}"
    s3 = client(url, "s3")
    s3.create_bucket(Bucket=bucket)
    s3.put_object(Bucket=bucket, Key="other", Body=b"other")
    s3.put_object(Bucket=bucket, Key="k", Body=b"mine")
    s3.meta.events.register("before-call.s3.PutObjectTagging", lambda params, **_: params["headers"].update(
        {"x-amz-copy-source": f"{bucket}/other"}))
    s3.put_object_tagging(Bucket=bucket, Key="k", Tagging={"TagSet": [{"Key": "a", "Value": "b"}]})
    assert s3.get_object(Bucket=bucket, Key="k")["Body"].read() == b"mine"
    assert s3.get_object_tagging(Bucket=bucket, Key="k")["TagSet"] == [{"Key": "a", "Value": "b"}]
