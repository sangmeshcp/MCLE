# verifies(L2): aws/iam: PutUserPolicy
"""Handing a role to a service needs iam:PassRole on that role, and requests AWS asks more than one
permission for need each of them."""
import json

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
