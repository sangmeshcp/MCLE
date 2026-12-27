# verifies(L2): aws/dynamodb: ListTables, ListTagsOfResource, TagResource
from concurrent.futures import ThreadPoolExecutor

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


def make(c, name, **kw):
    return c.create_table(TableName=name, BillingMode="PAY_PER_REQUEST",
                          KeySchema=[{"AttributeName": "pk", "KeyType": "HASH"}],
                          AttributeDefinitions=[{"AttributeName": "pk", "AttributeType": "S"}], **kw)["TableDescription"]


def test_list_tables_paging(ddb):
    assert ddb.list_tables()["TableNames"] == []
    for n in ("delta", "alpha", "charlie", "bravo"):
        make(ddb, n)
    assert ddb.list_tables()["TableNames"] == ["alpha", "bravo", "charlie", "delta"]

    page = ddb.list_tables(Limit=2)
    assert page["TableNames"] == ["alpha", "bravo"] and page["LastEvaluatedTableName"] == "bravo"
    rest = ddb.list_tables(ExclusiveStartTableName=page["LastEvaluatedTableName"], Limit=5)
    assert rest["TableNames"] == ["charlie", "delta"] and "LastEvaluatedTableName" not in rest
    assert "LastEvaluatedTableName" not in ddb.list_tables(Limit=4)

    ddb.delete_table(TableName="bravo")
    assert ddb.list_tables()["TableNames"] == ["alpha", "charlie", "delta"]


def test_table_tags(ddb):
    arn = make(ddb, "tagged", Tags=[{"Key": "env", "Value": "dev"}])["TableArn"]
    assert ddb.list_tags_of_resource(ResourceArn=arn)["Tags"] == [{"Key": "env", "Value": "dev"}]

    ddb.tag_resource(ResourceArn=arn, Tags=[{"Key": "team", "Value": "a"}, {"Key": "env", "Value": "prod"}])
    tags = {t["Key"]: t["Value"] for t in ddb.list_tags_of_resource(ResourceArn=arn)["Tags"]}
    assert tags == {"env": "prod", "team": "a"}
    ddb.tag_resource(ResourceArn=arn, Tags=[{"Key": "owner", "Value": "x"}])
    tags = {t["Key"]: t["Value"] for t in ddb.list_tags_of_resource(ResourceArn=arn)["Tags"]}
    assert tags == {"env": "prod", "team": "a", "owner": "x"}

    missing = arn.replace("tagged", "missing")
    assert code(ddb.tag_resource, ResourceArn=missing, Tags=[{"Key": "a", "Value": "b"}]) == "ResourceNotFoundException"
    assert code(ddb.list_tags_of_resource, ResourceArn=missing) == "ResourceNotFoundException"


def test_warm_throughput(ddb):
    def index(name, **kw):
        return {"IndexName": name, "KeySchema": [{"AttributeName": "pk", "KeyType": "HASH"}],
                "Projection": {"ProjectionType": "ALL"}, **kw}

    def warm(d):
        w = d["WarmThroughput"]
        return w["ReadUnitsPerSecond"], w["WriteUnitsPerSecond"], w["Status"]

    made = make(ddb, "demand", GlobalSecondaryIndexes=[
        index("plain"), index("ready", WarmThroughput={"ReadUnitsPerSecond": 15000, "WriteUnitsPerSecond": 5000})])
    assert warm(made) == (12000, 4000, "ACTIVE")
    assert [warm(i) for i in made["GlobalSecondaryIndexes"]] == [(12000, 4000, "ACTIVE"), (15000, 5000, "ACTIVE")]

    units = {"ReadCapacityUnits": 3, "WriteCapacityUnits": 2}
    ddb.create_table(TableName="fixed", ProvisionedThroughput=units,
                     KeySchema=[{"AttributeName": "pk", "KeyType": "HASH"}],
                     AttributeDefinitions=[{"AttributeName": "pk", "AttributeType": "S"}])
    added = ddb.update_table(TableName="fixed", GlobalSecondaryIndexUpdates=[
        {"Create": index("late", ProvisionedThroughput=units)}])["TableDescription"]
    assert warm(added) == (3, 2, "ACTIVE") and warm(added["GlobalSecondaryIndexes"][0]) == (3, 2, "ACTIVE")
    ddb.update_table(TableName="fixed", WarmThroughput={"ReadUnitsPerSecond": 100, "WriteUnitsPerSecond": 50})
    assert warm(ddb.describe_table(TableName="fixed")["Table"]) == (100, 50, "ACTIVE")


def test_changes_made_at_once_are_all_kept(ddb):
    make(ddb, "busy")
    names = [f"idx{n}" for n in range(8)]

    def at_once(change):
        with ThreadPoolExecutor(8) as pool:
            list(pool.map(lambda n: ddb.update_table(
                TableName="busy", GlobalSecondaryIndexUpdates=[change(n)],
                AttributeDefinitions=[{"AttributeName": n, "AttributeType": "S"}]), names))
        return {i["IndexName"] for i in ddb.describe_table(TableName="busy")["Table"].get("GlobalSecondaryIndexes", [])}

    assert at_once(lambda n: {"Create": {
        "IndexName": n, "KeySchema": [{"AttributeName": n, "KeyType": "HASH"}],
        "Projection": {"ProjectionType": "ALL"}}}) == set(names)
    assert at_once(lambda n: {"Delete": {"IndexName": n}}) == set()


def test_strongly_consistent_replicas_are_refused(ddb):
    # Eventually consistent replicas are covered in test_aws_dynamodb_global.py.
    make(ddb, "global")
    assert code(ddb.update_table, TableName="global", MultiRegionConsistency="STRONG",
                ReplicaUpdates=[{"Create": {"RegionName": "eu-west-1"}}]) == "NotImplementedException"
    assert "Replicas" not in ddb.describe_table(TableName="global")["Table"]
