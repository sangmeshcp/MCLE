# Operations of the JSON-protocol services that Terraform fixtures don't reach.
# verifies(L1): aws/kms: DisableKeyRotation, EnableKeyRotation, ListKeys, PutKeyPolicy, TagResource, UpdateAlias, UpdateKeyDescription
# verifies(L1): aws/logs: DeleteRetentionPolicy, ListTagsLogGroup, TagLogGroup, TagResource
# verifies(L1): aws/sqs: GetQueueUrl, ListQueues, TagQueue
# verifies(L1): aws/ssm: AddTagsToResource
# verifies(L1): aws/dynamodb: ListTables, TagResource, UpdateTable
# verifies(L1): aws/events: ListRules, TagResource
import json

import boto3


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def test_kms(sandbox):
    kms = client(sandbox, "kms")
    key = kms.create_key(Description="d")["KeyMetadata"]
    kid = key["KeyId"]
    assert key["KeyState"] == "Enabled" and key["Arn"].endswith(f":key/{kid}")
    assert [k["KeyId"] for k in kms.list_keys()["Keys"]] == [kid]
    kms.enable_key_rotation(KeyId=kid)
    assert kms.get_key_rotation_status(KeyId=kid)["KeyRotationEnabled"] is True
    kms.disable_key_rotation(KeyId=kid)
    assert kms.get_key_rotation_status(KeyId=kid)["KeyRotationEnabled"] is False
    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    kms.put_key_policy(KeyId=kid, PolicyName="default", Policy=policy)
    assert kms.get_key_policy(KeyId=kid, PolicyName="default")["Policy"] == policy
    kms.tag_resource(KeyId=kid, Tags=[{"TagKey": "a", "TagValue": "1"}])
    assert kms.list_resource_tags(KeyId=kid)["Tags"] == [{"TagKey": "a", "TagValue": "1"}]
    kms.update_key_description(KeyId=kid, Description="d2")
    assert kms.describe_key(KeyId=kid)["KeyMetadata"]["Description"] == "d2"
    other = kms.create_key()["KeyMetadata"]["KeyId"]
    kms.create_alias(AliasName="alias/x", TargetKeyId=kid)
    kms.update_alias(AliasName="alias/x", TargetKeyId=other)
    assert [a["TargetKeyId"] for a in kms.list_aliases()["Aliases"]] == [other]


def test_logs_sqs_ssm(sandbox):
    logs = client(sandbox, "logs")
    logs.create_log_group(logGroupName="g")
    logs.put_retention_policy(logGroupName="g", retentionInDays=7)
    assert logs.describe_log_groups()["logGroups"][0]["retentionInDays"] == 7
    logs.delete_retention_policy(logGroupName="g")
    assert "retentionInDays" not in logs.describe_log_groups()["logGroups"][0]
    logs.tag_log_group(logGroupName="g", tags={"a": "1"})
    arn = logs.describe_log_groups()["logGroups"][0]["logGroupArn"]
    logs.tag_resource(resourceArn=arn, tags={"b": "2"})
    assert logs.list_tags_log_group(logGroupName="g")["tags"] == {"a": "1", "b": "2"}

    sqs = client(sandbox, "sqs")
    url = sqs.create_queue(QueueName="q")["QueueUrl"]
    assert sqs.get_queue_url(QueueName="q")["QueueUrl"] == url
    assert sqs.list_queues()["QueueUrls"] == [url]
    sqs.tag_queue(QueueUrl=url, Tags={"a": "1"})
    assert sqs.list_queue_tags(QueueUrl=url)["Tags"] == {"a": "1"}

    ssm = client(sandbox, "ssm")
    ssm.put_parameter(Name="p", Value="v", Type="String")
    ssm.add_tags_to_resource(ResourceType="Parameter", ResourceId="p", Tags=[{"Key": "a", "Value": "1"}])
    assert ssm.list_tags_for_resource(ResourceType="Parameter", ResourceId="p")["TagList"] == [{"Key": "a", "Value": "1"}]


def test_dynamodb_and_events(sandbox):
    ddb = client(sandbox, "dynamodb")
    arn = ddb.create_table(TableName="t", BillingMode="PAY_PER_REQUEST", KeySchema=[{"AttributeName": "pk", "KeyType": "HASH"}],
                           AttributeDefinitions=[{"AttributeName": "pk", "AttributeType": "S"}])["TableDescription"]["TableArn"]
    assert ddb.list_tables()["TableNames"] == ["t"]
    ddb.tag_resource(ResourceArn=arn, Tags=[{"Key": "a", "Value": "1"}])
    assert ddb.list_tags_of_resource(ResourceArn=arn)["Tags"] == [{"Key": "a", "Value": "1"}]
    ddb.update_table(TableName="t", BillingMode="PROVISIONED", ProvisionedThroughput={"ReadCapacityUnits": 5, "WriteCapacityUnits": 5})
    assert ddb.describe_table(TableName="t")["Table"]["ProvisionedThroughput"]["ReadCapacityUnits"] == 5

    ev = client(sandbox, "events")
    rule = ev.put_rule(Name="r", ScheduleExpression="rate(1 minute)")
    assert [r["Name"] for r in ev.list_rules()["Rules"]] == ["r"]
    rarn = ev.describe_rule(Name="r")["Arn"]
    ev.tag_resource(ResourceARN=rarn, Tags=[{"Key": "a", "Value": "1"}])
    assert ev.list_tags_for_resource(ResourceARN=rarn)["Tags"] == [{"Key": "a", "Value": "1"}]
