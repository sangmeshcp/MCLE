# verifies(L2): aws/dynamodb: CreateBackup, DescribeBackup, ListBackups, DeleteBackup, RestoreTableFromBackup
# verifies(L2): aws/dynamodb: RestoreTableToPointInTime, PutResourcePolicy, GetResourcePolicy, DeleteResourcePolicy
import json

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code


def table(ddb, name):
    ddb.create_table(
        TableName=name, BillingMode="PAY_PER_REQUEST",
        KeySchema=[{"AttributeName": "k", "KeyType": "HASH"}],
        AttributeDefinitions=[{"AttributeName": "k", "AttributeType": "S"},
                              {"AttributeName": "g", "AttributeType": "S"}],
        GlobalSecondaryIndexes=[{"IndexName": "byg", "KeySchema": [{"AttributeName": "g", "KeyType": "HASH"}],
                                 "Projection": {"ProjectionType": "ALL"}}])


def test_backup_and_restore(sandbox):
    url, sb = sandbox
    ddb = client(url, "dynamodb", sb["access_key"])
    table(ddb, "src")
    for i in range(3):
        ddb.put_item(TableName="src", Item={"k": {"S": str(i)}, "g": {"S": "x"}})
    made = ddb.create_backup(TableName="src", BackupName="nightly")["BackupDetails"]
    arn = made["BackupArn"]
    ddb.delete_item(TableName="src", Key={"k": {"S": "0"}})
    assert ddb.describe_backup(BackupArn=arn)["BackupDescription"]["SourceTableDetails"]["ItemCount"] == 3
    assert [b["BackupName"] for b in ddb.list_backups(TableName="src")["BackupSummaries"]] == ["nightly"]

    out = ddb.restore_table_from_backup(TargetTableName="copy", BackupArn=arn)["TableDescription"]
    assert out["RestoreSummary"]["SourceBackupArn"] == arn
    ddb.get_waiter("table_exists").wait(TableName="copy")
    assert ddb.scan(TableName="copy")["Count"] == 3
    assert ddb.query(TableName="copy", IndexName="byg", KeyConditionExpression="g = :g",
                     ExpressionAttributeValues={":g": {"S": "x"}})["Count"] == 3
    with pytest.raises(ClientError) as e:
        ddb.restore_table_from_backup(TargetTableName="copy", BackupArn=arn)
    assert code(e) == "TableAlreadyExistsException"

    with pytest.raises(ClientError) as e:
        ddb.restore_table_to_point_in_time(SourceTableName="src", TargetTableName="pit",
                                           UseLatestRestorableTime=True)
    assert code(e) == "PointInTimeRecoveryUnavailableException"
    ddb.update_continuous_backups(TableName="src", PointInTimeRecoverySpecification={
        "PointInTimeRecoveryEnabled": True})
    ddb.restore_table_to_point_in_time(SourceTableName="src", TargetTableName="pit",
                                       UseLatestRestorableTime=True, GlobalSecondaryIndexOverride=[])
    assert ddb.scan(TableName="pit")["Count"] == 2
    assert "GlobalSecondaryIndexes" not in ddb.describe_table(TableName="pit")["Table"]

    ddb.delete_backup(BackupArn=arn)
    with pytest.raises(ClientError) as e:
        ddb.describe_backup(BackupArn=arn)
    assert code(e) == "BackupNotFoundException"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_resource_policy_is_judged(enforcing):
    admin = client(enforcing, "dynamodb")
    table(admin, "shared")
    arn = admin.describe_table(TableName="shared")["Table"]["TableArn"]
    with pytest.raises(ClientError) as e:
        admin.get_resource_policy(ResourceArn=arn)
    assert code(e) == "PolicyNotFoundException"

    iam = client(enforcing, "iam")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    user = client(enforcing, "dynamodb", key["AccessKeyId"], key["SecretAccessKey"])
    with pytest.raises(ClientError) as e:
        user.scan(TableName="shared")
    assert code(e) == "AccessDeniedException"
    policy = json.dumps({"Version": "2012-10-17", "Statement": [
        {"Effect": "Allow", "Principal": {"AWS": "arn:aws:iam::000000000000:user/u"},
         "Action": "dynamodb:Scan", "Resource": arn}]})
    revision = admin.put_resource_policy(ResourceArn=arn, Policy=policy)["RevisionId"]
    assert admin.get_resource_policy(ResourceArn=arn)["RevisionId"] == revision
    assert user.scan(TableName="shared")["Count"] == 0
    with pytest.raises(ClientError) as e:
        user.get_item(TableName="shared", Key={"k": {"S": "1"}})
    assert code(e) == "AccessDeniedException"
    admin.delete_resource_policy(ResourceArn=arn)
    with pytest.raises(ClientError) as e:
        user.scan(TableName="shared")
    assert code(e) == "AccessDeniedException"
