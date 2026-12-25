# verifies(L2): aws/iam: PutUserPolicy
"""A grant on one resource allows it, denies its sibling, and a grant on the parent allows both."""
import json
import uuid

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start

ACCOUNT, REGION = "000000000000", "us-east-1"


@pytest.fixture(scope="module")
def url():
    yield from start({"MCLE_IAM": "enforce"})


def client(url, service, **creds):
    creds = creds or {"aws_access_key_id": "test", "aws_secret_access_key": "test"}
    return boto3.client(service, endpoint_url=url, region_name=REGION,
                        config=Config(retries={"max_attempts": 1}, connect_timeout=5, read_timeout=10), **creds)


def user(url, actions, resources, effect="Allow", extra=()):
    iam, name = client(url, "iam"), f"u{uuid.uuid4().hex[:12]}"
    iam.create_user(UserName=name)
    statements = [{"Effect": effect, "Action": actions, "Resource": resources}, *extra]
    iam.put_user_policy(UserName=name, PolicyName="p",
                        PolicyDocument=json.dumps({"Version": "2012-10-17", "Statement": statements}))
    key = iam.create_access_key(UserName=name)["AccessKey"]
    return {"aws_access_key_id": key["AccessKeyId"], "aws_secret_access_key": key["SecretAccessKey"]}


def allowed(call):
    """Whether IAM let the call through; what the service then answered does not matter."""
    try:
        call()
    except ClientError as e:
        return e.response["Error"]["Code"] not in ("AccessDenied", "AccessDeniedException", "AuthorizationError", "UnauthorizedOperation", "403")
    return True


def arn(service, rest, region=REGION, account=ACCOUNT):
    return f"arn:aws:{service}:{region}:{account}:{rest}"


# (service, method, arguments for a resource name, IAM action, ARN of a name, ARN of every name)
def case(service, method, kwargs, action, resource):
    return pytest.param(service, method, kwargs, action, resource, id=f"{service}-{method}")


CASES = [
    case("dynamodb", "get_item", lambda n: {"TableName": n, "Key": {"k": {"S": "1"}}},
         "dynamodb:GetItem", lambda n: arn("dynamodb", f"table/{n}")),
    case("dynamodb", "put_item", lambda n: {"TableName": n, "Item": {"k": {"S": "1"}}},
         "dynamodb:PutItem", lambda n: arn("dynamodb", f"table/{n}")),
    case("dynamodb", "describe_table", lambda n: {"TableName": arn("dynamodb", f"table/{n}")},
         "dynamodb:DescribeTable", lambda n: arn("dynamodb", f"table/{n}")),
    case("dynamodb", "query",
         lambda n: {"TableName": n, "IndexName": "idx", "KeyConditionExpression": "k = :k",
                    "ExpressionAttributeValues": {":k": {"S": "1"}}},
         "dynamodb:Query", lambda n: arn("dynamodb", f"table/{n}/index/idx")),
    case("dynamodbstreams", "describe_stream",
         lambda n: {"StreamArn": arn("dynamodb", f"table/{n}/stream/2026-01-01T00:00:00.000")},
         "dynamodb:DescribeStream", lambda n: arn("dynamodb", f"table/{n}/stream/*")),
    case("secretsmanager", "get_secret_value", lambda n: {"SecretId": n},
         "secretsmanager:GetSecretValue", lambda n: arn("secretsmanager", f"secret:{n}-??????")),
    case("secretsmanager", "describe_secret", lambda n: {"SecretId": n},
         "secretsmanager:DescribeSecret", lambda n: arn("secretsmanager", f"secret:{n}-*")),
    case("kinesis", "put_record", lambda n: {"StreamName": n, "Data": b"x", "PartitionKey": "p"},
         "kinesis:PutRecord", lambda n: arn("kinesis", f"stream/{n}")),
    case("kinesis", "describe_stream_summary", lambda n: {"StreamARN": arn("kinesis", f"stream/{n}")},
         "kinesis:DescribeStreamSummary", lambda n: arn("kinesis", f"stream/{n}")),
    case("ecr", "describe_images", lambda n: {"repositoryName": n},
         "ecr:DescribeImages", lambda n: arn("ecr", f"repository/{n}")),
    case("ecr", "put_image", lambda n: {"repositoryName": n, "imageManifest": "{}"},
         "ecr:PutImage", lambda n: arn("ecr", f"repository/{n}")),
    case("logs", "create_log_stream", lambda n: {"logGroupName": n, "logStreamName": "s"},
         "logs:CreateLogStream", lambda n: arn("logs", f"log-group:{n}:*")),
    case("logs", "delete_log_group", lambda n: {"logGroupName": n},
         "logs:DeleteLogGroup", lambda n: arn("logs", f"log-group:{n}")),
    case("logs", "put_retention_policy", lambda n: {"logGroupName": n, "retentionInDays": 1},
         "logs:PutRetentionPolicy", lambda n: arn("logs", f"log-group:{n}:*")),
    case("logs", "put_log_events",
         lambda n: {"logGroupName": n, "logStreamName": "s", "logEvents": [{"timestamp": 1, "message": "m"}]},
         "logs:PutLogEvents", lambda n: arn("logs", f"log-group:{n}:log-stream:s")),
    case("logs", "get_log_events", lambda n: {"logGroupName": n, "logStreamName": "s"},
         "logs:GetLogEvents", lambda n: arn("logs", f"log-group:{n}:*")),
    case("s3", "get_object", lambda n: {"Bucket": n, "Key": "k"}, "s3:GetObject", lambda n: f"arn:aws:s3:::{n}/*"),
    case("s3", "list_objects_v2", lambda n: {"Bucket": n}, "s3:ListBucket", lambda n: f"arn:aws:s3:::{n}"),
    case("s3", "list_objects", lambda n: {"Bucket": n}, "s3:ListBucket", lambda n: f"arn:aws:s3:::{n}"),
    case("s3", "delete_objects", lambda n: {"Bucket": n, "Delete": {"Objects": [{"Key": "k"}]}},
         "s3:DeleteObject", lambda n: f"arn:aws:s3:::{n}/*"),
    case("sqs", "send_message", lambda n: {"QueueUrl": f"http://localhost/{ACCOUNT}/{n}", "MessageBody": "m"},
         "sqs:SendMessage", lambda n: arn("sqs", n)),
    case("sns", "publish", lambda n: {"TopicArn": arn("sns", n), "Message": "m"}, "sns:Publish", lambda n: arn("sns", n)),
    case("ssm", "get_parameter", lambda n: {"Name": f"/{n}"}, "ssm:GetParameter", lambda n: arn("ssm", f"parameter/{n}")),
    case("kms", "describe_key", lambda n: {"KeyId": n}, "kms:DescribeKey", lambda n: arn("kms", f"key/{n}")),
    case("lambda", "get_function", lambda n: {"FunctionName": n}, "lambda:GetFunction",
         lambda n: arn("lambda", f"function:{n}")),
    case("iam", "get_user", lambda n: {"UserName": n}, "iam:GetUser", lambda n: f"arn:aws:iam::{ACCOUNT}:user/{n}"),
    case("iam", "get_role", lambda n: {"RoleName": n}, "iam:GetRole", lambda n: f"arn:aws:iam::{ACCOUNT}:role/{n}"),
    case("sts", "assume_role",
         lambda n: {"RoleArn": f"arn:aws:iam::{ACCOUNT}:role/{n}", "RoleSessionName": "session"},
         "sts:AssumeRole", lambda n: f"arn:aws:iam::{ACCOUNT}:role/{n}"),
    case("events", "describe_rule", lambda n: {"Name": n}, "events:DescribeRule", lambda n: arn("events", f"rule/{n}")),
    case("ecs", "delete_cluster", lambda n: {"cluster": n}, "ecs:DeleteCluster", lambda n: arn("ecs", f"cluster/{n}")),
    case("eks", "describe_cluster", lambda n: {"name": n}, "eks:DescribeCluster", lambda n: arn("eks", f"cluster/{n}")),
    case("eks", "describe_nodegroup", lambda n: {"clusterName": n, "nodegroupName": "g"}, "eks:DescribeNodegroup",
         lambda n: arn("eks", f"nodegroup/{n}/g/*")),
    case("rds", "delete_db_instance", lambda n: {"DBInstanceIdentifier": n, "SkipFinalSnapshot": True},
         "rds:DeleteDBInstance", lambda n: arn("rds", f"db:{n}")),
    case("elasticache", "delete_cache_cluster", lambda n: {"CacheClusterId": n}, "elasticache:DeleteCacheCluster",
         lambda n: arn("elasticache", f"cluster:{n}")),
    case("dax", "delete_cluster", lambda n: {"ClusterName": n}, "dax:DeleteCluster", lambda n: arn("dax", f"cache/{n}")),
    case("autoscaling", "delete_auto_scaling_group", lambda n: {"AutoScalingGroupName": n},
         "autoscaling:DeleteAutoScalingGroup",
         lambda n: arn("autoscaling", f"autoScalingGroup:*:autoScalingGroupName/{n}")),
    case("cloudwatch", "set_alarm_state", lambda n: {"AlarmName": n, "StateValue": "OK", "StateReason": "r"},
         "cloudwatch:SetAlarmState", lambda n: arn("cloudwatch", f"alarm:{n}")),
    case("elbv2", "delete_load_balancer",
         lambda n: {"LoadBalancerArn": arn("elasticloadbalancing", f"loadbalancer/app/{n}/1")},
         "elasticloadbalancing:DeleteLoadBalancer",
         lambda n: arn("elasticloadbalancing", f"loadbalancer/app/{n}/1")),
    case("ec2", "terminate_instances", lambda n: {"InstanceIds": [f"i-{n}"]}, "ec2:TerminateInstances",
         lambda n: arn("ec2", "instance/*")),
    case("ec2", "delete_vpc", lambda n: {"VpcId": f"vpc-{n}"}, "ec2:DeleteVpc", lambda n: arn("ec2", f"vpc/vpc-{n}")),
    case("acm", "describe_certificate", lambda n: {"CertificateArn": arn("acm", f"certificate/{n}")},
         "acm:DescribeCertificate", lambda n: arn("acm", f"certificate/{n}")),
    case("appconfig", "get_application", lambda n: {"ApplicationId": n}, "appconfig:GetApplication",
         lambda n: arn("appconfig", f"application/{n}")),
    case("apigateway", "get_rest_api", lambda n: {"restApiId": n}, "apigateway:GET",
         lambda n: f"arn:aws:apigateway:{REGION}::/restapis/{n}"),
    case("cloudfront", "get_distribution", lambda n: {"Id": n}, "cloudfront:GetDistribution",
         lambda n: f"arn:aws:cloudfront::{ACCOUNT}:distribution/{n}"),
    case("route53", "get_hosted_zone", lambda n: {"Id": n}, "route53:GetHostedZone",
         lambda n: f"arn:aws:route53:::hostedzone/{n}"),
    case("wafv2", "get_web_acl", lambda n: {"Name": n, "Scope": "REGIONAL", "Id": str(uuid.UUID(int=1))},
         "wafv2:GetWebACL", lambda n: arn("wafv2", f"regional/webacl/{n}/*")),
]
# A list of instances is judged as all instances.
NO_SIBLING = {"ec2-terminate_instances"}


@pytest.mark.parametrize("service,method,kwargs,action,resource", CASES)
def test_resource_grant(url, request, service, method, kwargs, action, resource):
    admin = client(url, service)
    a, b = "alpha-res", "bravo-res"
    for name in (a, b):
        if service == "secretsmanager":
            try:
                admin.create_secret(Name=name, SecretString="v")
            except admin.exceptions.ResourceExistsException:
                pass

    def call(creds, name):
        return lambda: getattr(client(url, service, **creds), method)(**kwargs(name))

    one = user(url, action, resource(a))
    assert allowed(call(one, a)), "denied on the granted resource"
    if request.node.callspec.id not in NO_SIBLING:
        assert not allowed(call(one, b)), "allowed on a sibling"
    parent = user(url, action, [resource("*")])
    assert allowed(call(parent, a)) and allowed(call(parent, b)), "denied under a grant on the parent"
    assert allowed(call(user(url, action, "*"), b))
    # A deny on one resource stops that one only.
    but = user(url, action, "*", extra=[{"Effect": "Deny", "Action": action, "Resource": resource(a)}])
    assert not allowed(call(but, a)), "a deny on the resource did not apply"


def test_action_names_are_aws_ones(url):
    """A deny written with AWS's action name stops the operation."""
    calls = {
        "cloudwatch:PutMetricData": ("cloudwatch", "put_metric_data",
                                     {"Namespace": "n", "MetricData": [{"MetricName": "m", "Value": 1.0}]}),
        "sqs:SendMessage": ("sqs", "send_message_batch",
                            {"QueueUrl": f"http://localhost/{ACCOUNT}/q", "Entries": [{"Id": "1", "MessageBody": "m"}]}),
        "sns:Publish": ("sns", "publish_batch",
                        {"TopicArn": arn("sns", "t"), "PublishBatchRequestEntries": [{"Id": "1", "Message": "m"}]}),
        "lambda:InvokeFunction": ("lambda", "invoke", {"FunctionName": "f"}),
    }
    for action, (service, method, kwargs) in calls.items():
        def call(creds):
            return lambda: getattr(client(url, service, **creds), method)(**kwargs)

        assert allowed(call(user(url, action, "*"))), action
        deny = [{"Effect": "Deny", "Action": action, "Resource": "*"}]
        assert not allowed(call(user(url, "*", "*", extra=deny))), action


def test_copy_needs_read_of_the_source(url):
    s3 = client(url, "s3")
    for bucket in ("copy-src", "copy-dst"):
        s3.create_bucket(Bucket=bucket)
    s3.put_object(Bucket="copy-src", Key="k", Body=b"secret")

    def copy(creds):
        return lambda: client(url, "s3", **creds).copy_object(Bucket="copy-dst", Key="k", CopySource="copy-src/k")

    write = {"Effect": "Allow", "Action": "s3:PutObject", "Resource": "arn:aws:s3:::copy-dst/*"}
    assert not allowed(copy(user(url, "s3:GetObject", "arn:aws:s3:::copy-dst/*", extra=[write])))
    assert allowed(copy(user(url, "s3:GetObject", "*", extra=[write])))
    assert not allowed(copy(user(url, "s3:GetObject", "*")))


def test_unknown_conditions_never_allow(url):
    sqs = client(url, "sqs")
    queue = sqs.create_queue(QueueName="cond")["QueueUrl"]
    send = lambda creds: lambda: client(url, "sqs", **creds).send_message(QueueUrl=queue, MessageBody="m")
    allow = {"Effect": "Allow", "Action": "sqs:SendMessage", "Resource": "*"}
    for condition in ({"IpAddress": {"aws:SourceIp": "10.0.0.0/8"}}, {"Bool": {"aws:MultiFactorAuthPresent": "true"}},
                      {"StringNotEquals": {"aws:SourceVpc": "v"}}):
        for effect in ("Allow", "Deny"):
            statements = [{**allow, "Effect": effect, "Condition": condition}] + ([allow] if effect == "Deny" else [])
            assert not allowed(send(user(url, "sqs:ListQueues", "*", extra=statements))), (effect, condition)


def test_a_name_in_another_region_brings_no_resource_policy(url):
    """Secret names and key aliases are unique only within a region."""
    name, iam = f"twin-{uuid.uuid4().hex[:8]}", client(url, "iam")
    creds = user(url, "sqs:ListQueues", "*")
    who = client(url, "sts", **creds).get_caller_identity()["Arn"]
    grant = {"Effect": "Allow", "Principal": {"AWS": who}, "Resource": "*"}
    there = {"endpoint_url": url, "region_name": "eu-west-1", "aws_access_key_id": "test",
             "aws_secret_access_key": "test"}
    here = {s: client(url, s) for s in ("secretsmanager", "kms")}
    far = {s: boto3.client(s, **there) for s in ("secretsmanager", "kms")}
    far["secretsmanager"].create_secret(Name=name, SecretString="x")
    far["secretsmanager"].put_resource_policy(SecretId=name, ResourcePolicy=json.dumps(
        {"Version": "2012-10-17", "Statement": [{**grant, "Action": "secretsmanager:DescribeSecret"}]}))
    here["secretsmanager"].create_secret(Name=name, SecretString="x")
    for c, statements in ((far["kms"], [{**grant, "Action": "kms:DescribeKey"}]), (here["kms"], [])):
        root = {"Effect": "Allow", "Principal": {"AWS": f"arn:aws:iam::{ACCOUNT}:root"},
                "Action": "kms:*", "Resource": "*"}
        key = c.create_key(Policy=json.dumps({"Version": "2012-10-17", "Statement": [root, *statements]}))
        c.create_alias(AliasName=f"alias/{name}", TargetKeyId=key["KeyMetadata"]["KeyId"])
    secrets, keys = client(url, "secretsmanager", **creds), client(url, "kms", **creds)
    assert not allowed(lambda: secrets.describe_secret(SecretId=name))
    assert not allowed(lambda: keys.describe_key(KeyId=f"alias/{name}"))
