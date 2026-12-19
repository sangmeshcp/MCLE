# verifies(L2): aws/dynamodb: DescribeContinuousBackups, UpdateContinuousBackups
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def ddb(sandbox):
    url, sb = sandbox
    return boto3.client("dynamodb", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def table(ddb, name):
    ddb.create_table(TableName=name, BillingMode="PAY_PER_REQUEST",
                     AttributeDefinitions=[{"AttributeName": "id", "AttributeType": "S"}],
                     KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}])


def test_continuous_backups_follow_updates(ddb):
    table(ddb, "cb")
    d = ddb.describe_continuous_backups(TableName="cb")["ContinuousBackupsDescription"]
    assert d["ContinuousBackupsStatus"] == "ENABLED"
    assert d["PointInTimeRecoveryDescription"]["PointInTimeRecoveryStatus"] == "DISABLED"

    up = ddb.update_continuous_backups(TableName="cb", PointInTimeRecoverySpecification={
        "PointInTimeRecoveryEnabled": True, "RecoveryPeriodInDays": 7})["ContinuousBackupsDescription"]
    assert up["PointInTimeRecoveryDescription"]["PointInTimeRecoveryStatus"] == "ENABLED"
    p = ddb.describe_continuous_backups(TableName="cb")["ContinuousBackupsDescription"]["PointInTimeRecoveryDescription"]
    assert p["PointInTimeRecoveryStatus"] == "ENABLED" and p["RecoveryPeriodInDays"] == 7
    assert "EarliestRestorableDateTime" in p and "LatestRestorableDateTime" in p

    ddb.update_continuous_backups(TableName="cb", PointInTimeRecoverySpecification={"PointInTimeRecoveryEnabled": False})
    p = ddb.describe_continuous_backups(TableName="cb")["ContinuousBackupsDescription"]["PointInTimeRecoveryDescription"]
    assert p["PointInTimeRecoveryStatus"] == "DISABLED"


def test_continuous_backups_errors(ddb):
    assert code(ddb.describe_continuous_backups, TableName="missing") == "TableNotFoundException"
    assert code(ddb.update_continuous_backups, TableName="missing",
                PointInTimeRecoverySpecification={"PointInTimeRecoveryEnabled": True}) == "TableNotFoundException"
    table(ddb, "cbe")
    assert code(ddb.update_continuous_backups, TableName="cbe", PointInTimeRecoverySpecification={
        "PointInTimeRecoveryEnabled": True, "RecoveryPeriodInDays": 99}) == "ValidationException"
