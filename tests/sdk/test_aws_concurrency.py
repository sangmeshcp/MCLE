# verifies(L2): aws/sns: TagResource, ListTagsForResource
# verifies(L2): aws/route53: ChangeTagsForResource, ListTagsForResource
# verifies(L2): aws/logs: TagLogGroup, ListTagsLogGroup
# verifies(L2): aws/dynamodb: TagResource, ListTagsOfResource
# verifies(L2): aws/stepfunctions: TagResource, ListTagsForResource
# verifies(L2): aws/elbv2: AddTags, DescribeTags
# verifies(L2): aws/sqs: TagQueue, ListQueueTags
# verifies(L2): aws/secretsmanager: TagResource, DescribeSecret
# verifies(L2): aws/cloudwatch: TagResource, ListTagsForResource
# verifies(L2): aws/ecs: TagResource, ListTagsForResource
# verifies(L2): aws/cognitoidp: AdminAddUserToGroup, AdminListGroupsForUser
"""Clients change the parts of one resource at the same time; none of the changes may be lost."""
import uuid
from concurrent.futures import ThreadPoolExecutor

import boto3
import pytest
from botocore.config import Config

from conftest import start

N = 16
ROUNDS = 10
# Long values make each rewrite of the record slow enough for requests to overlap.
VALUE = "v" * 200


@pytest.fixture(scope="module")
def mcle():
    # An emulator of its own: what these tests leave behind would show in others' listings.
    yield from start()


def client(mcle, service):
    return boto3.client(service, endpoint_url=mcle, region_name="us-east-1", aws_access_key_id="test",
                        aws_secret_access_key="x", config=Config(max_pool_connections=N))


def at_once(change, items):
    with ThreadPoolExecutor(N) as pool:
        list(pool.map(change, items))


def name():
    return "c" + uuid.uuid4().hex[:10]


def pairs(k, key="Key", value="Value"):
    return [{key: k, value: VALUE}]


def topic(c):
    r = c.create_topic(Name=name())["TopicArn"]
    return (lambda k: c.tag_resource(ResourceArn=r, Tags=pairs(k)),
            lambda: [t["Key"] for t in c.list_tags_for_resource(ResourceArn=r)["Tags"]])


def zone(c):
    z = c.create_hosted_zone(Name=name() + ".test.", CallerReference=name())["HostedZone"]["Id"].split("/")[-1]
    kw = dict(ResourceType="hostedzone", ResourceId=z)
    return (lambda k: c.change_tags_for_resource(AddTags=pairs(k), **kw),
            lambda: [t["Key"] for t in c.list_tags_for_resource(**kw)["ResourceTagSet"]["Tags"]])


def log_group(c):
    g = name()
    c.create_log_group(logGroupName=g)
    return (lambda k: c.tag_log_group(logGroupName=g, tags={k: VALUE}),
            lambda: c.list_tags_log_group(logGroupName=g)["tags"])


def table(c):
    a = c.create_table(TableName=name(), KeySchema=[{"AttributeName": "k", "KeyType": "HASH"}],
                       AttributeDefinitions=[{"AttributeName": "k", "AttributeType": "S"}],
                       BillingMode="PAY_PER_REQUEST")["TableDescription"]["TableArn"]
    return (lambda k: c.tag_resource(ResourceArn=a, Tags=pairs(k)),
            lambda: [t["Key"] for t in c.list_tags_of_resource(ResourceArn=a)["Tags"]])


def state_machine(c):
    a = c.create_state_machine(name=name(), roleArn="arn:aws:iam::000000000000:role/r",
                               definition='{"StartAt":"a","States":{"a":{"Type":"Succeed"}}}')["stateMachineArn"]
    return (lambda k: c.tag_resource(resourceArn=a, tags=pairs(k, "key", "value")),
            lambda: [t["key"] for t in c.list_tags_for_resource(resourceArn=a)["tags"]])


def target_group(c):
    a = c.create_target_group(Name=name(), Protocol="HTTP", Port=80, VpcId="vpc-1")["TargetGroups"][0]["TargetGroupArn"]
    return (lambda k: c.add_tags(ResourceArns=[a], Tags=pairs(k)),
            lambda: [t["Key"] for t in c.describe_tags(ResourceArns=[a])["TagDescriptions"][0]["Tags"]])


def queue(c):
    u = c.create_queue(QueueName=name())["QueueUrl"]
    return (lambda k: c.tag_queue(QueueUrl=u, Tags={k: VALUE}),
            lambda: c.list_queue_tags(QueueUrl=u)["Tags"])


def secret(c):
    a = c.create_secret(Name=name(), SecretString="x")["ARN"]
    return (lambda k: c.tag_resource(SecretId=a, Tags=pairs(k)),
            lambda: [t["Key"] for t in c.describe_secret(SecretId=a)["Tags"]])


def alarm(c):
    n = name()
    c.put_metric_alarm(AlarmName=n, MetricName="m", Namespace="n", Statistic="Sum", Period=60,
                       EvaluationPeriods=1, Threshold=1, ComparisonOperator="GreaterThanThreshold")
    a = f"arn:aws:cloudwatch:us-east-1:000000000000:alarm:{n}"
    return (lambda k: c.tag_resource(ResourceARN=a, Tags=pairs(k)),
            lambda: [t["Key"] for t in c.list_tags_for_resource(ResourceARN=a)["Tags"]])


def cluster(c):
    a = c.create_cluster(clusterName=name())["cluster"]["clusterArn"]
    return (lambda k: c.tag_resource(resourceArn=a, tags=pairs(k, "key", "value")),
            lambda: [t["key"] for t in c.list_tags_for_resource(resourceArn=a)["tags"]])


@pytest.mark.parametrize("service,make", [
    ("sns", topic), ("route53", zone), ("logs", log_group), ("dynamodb", table), ("stepfunctions", state_machine),
    ("elbv2", target_group), ("sqs", queue), ("secretsmanager", secret), ("cloudwatch", alarm), ("ecs", cluster),
])
def test_tags_added_at_once(mcle, service, make):
    c = client(mcle, service)
    for _ in range(ROUNDS):
        add, listed = make(c)
        keys = [f"t{i}" for i in range(N)]
        at_once(add, keys)
        assert set(keys) - set(listed()) == set()


def test_groups_a_user_joins_at_once(mcle):
    c = client(mcle, "cognito-idp")
    pool = c.create_user_pool(PoolName=name())["UserPool"]["Id"]
    for r in range(ROUNDS):
        user = name()
        c.admin_create_user(UserPoolId=pool, Username=user)
        groups = [f"g{r}-{i}" for i in range(N)]
        for g in groups:
            c.create_group(UserPoolId=pool, GroupName=g)
        at_once(lambda g: c.admin_add_user_to_group(UserPoolId=pool, Username=user, GroupName=g), groups)
        got = c.admin_list_groups_for_user(UserPoolId=pool, Username=user, Limit=60)["Groups"]
        assert set(groups) - {g["GroupName"] for g in got} == set()
