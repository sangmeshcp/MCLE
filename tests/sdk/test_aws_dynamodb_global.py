# verifies(L2): aws/dynamodb: UpdateTable, DescribeTable
import boto3
import pytest
from botocore.exceptions import ClientError


def client(url, name, key, region):
    return boto3.client(name, endpoint_url=url, region_name=region, aws_access_key_id=key,
                        aws_secret_access_key="x")


@pytest.fixture
def regions(sandbox):
    url, sb = sandbox
    make = lambda name, region: client(url, name, sb["access_key"], region)
    east, west, eu = (make("dynamodb", r) for r in ("us-east-1", "us-west-2", "eu-west-1"))
    return east, west, eu, make


def error(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def create(db, **extra):
    db.create_table(TableName="g", BillingMode="PAY_PER_REQUEST",
                    KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}],
                    AttributeDefinitions=[{"AttributeName": "id", "AttributeType": "S"}], **extra)


def item(db, key):
    return db.get_item(TableName="g", Key={"id": {"S": key}}, ConsistentRead=True).get("Item")


def put(db, key, value):
    db.put_item(TableName="g", Item={"id": {"S": key}, "v": {"S": value}})


def replicas(db):
    return [r["RegionName"] for r in db.describe_table(TableName="g")["Table"].get("Replicas", [])]


def records(db, make, region):
    arn = db.describe_table(TableName="g")["Table"]["LatestStreamArn"]
    streams = make("dynamodbstreams", region)
    shard = streams.describe_stream(StreamArn=arn)["StreamDescription"]["Shards"][0]["ShardId"]
    at = streams.get_shard_iterator(StreamArn=arn, ShardId=shard, ShardIteratorType="TRIM_HORIZON")
    return [(r["eventName"], r["dynamodb"]["Keys"]["id"]["S"], "userIdentity" in r)
            for r in streams.get_records(ShardIterator=at["ShardIterator"])["Records"]]


def test_replicas_hold_the_same_items(regions):
    east, west, eu, make = regions
    create(east)
    put(east, "before", "1")
    east.update_table(TableName="g", ReplicaUpdates=[{"Create": {"RegionName": "us-west-2"}}])
    table = east.describe_table(TableName="g")["Table"]
    assert table["GlobalTableVersion"] == "2019.11.21"
    assert [(r["RegionName"], r["ReplicaStatus"]) for r in table["Replicas"]] == [("us-west-2", "ACTIVE")]
    assert table["StreamSpecification"] == {"StreamEnabled": True, "StreamViewType": "NEW_AND_OLD_IMAGES"}
    other = west.describe_table(TableName="g")["Table"]
    assert other["TableArn"] == table["TableArn"].replace("us-east-1", "us-west-2")
    assert replicas(west) == ["us-east-1"] and west.list_tables()["TableNames"] == ["g"]
    assert item(west, "before")["v"] == {"S": "1"}

    # A third replica, added from the second, joins the whole group.
    west.update_table(TableName="g", ReplicaUpdates=[{"Create": {"RegionName": "eu-west-1"}}])
    assert sorted(replicas(east)) == ["eu-west-1", "us-west-2"]
    put(eu, "from-eu", "2")
    west.update_item(TableName="g", Key={"id": {"S": "before"}}, UpdateExpression="SET v = :v",
                     ExpressionAttributeValues={":v": {"S": "3"}})
    for db in (east, west, eu):
        assert item(db, "from-eu")["v"] == {"S": "2"} and item(db, "before")["v"] == {"S": "3"}
    east.delete_item(TableName="g", Key={"id": {"S": "from-eu"}})
    assert item(west, "from-eu") is None and item(eu, "from-eu") is None
    # Conditions see the replicated item.
    assert error(eu.put_item, TableName="g", Item={"id": {"S": "before"}},
                 ConditionExpression="attribute_not_exists(id)") == "ConditionalCheckFailedException"
    assert records(west, make, "us-west-2") == [
        ("INSERT", "from-eu", False), ("MODIFY", "before", False), ("REMOVE", "from-eu", False)]

    east.update_table(TableName="g", ReplicaUpdates=[{"Delete": {"RegionName": "us-west-2"}}])
    assert replicas(east) == ["eu-west-1"] and replicas(eu) == ["us-east-1"]
    assert error(west.describe_table, TableName="g") == "ResourceNotFoundException"
    assert error(east.update_table, TableName="g",
                 ReplicaUpdates=[{"Delete": {"RegionName": "us-west-2"}}]) == "ValidationException"
    eu.delete_table(TableName="g")
    table = east.describe_table(TableName="g")["Table"]
    assert "Replicas" not in table and "GlobalTableVersion" not in table
    put(east, "alone", "4")
    assert item(east, "alone")


def test_settings_are_shared_and_refusals(regions):
    east, west, _, make = regions
    create(east, StreamSpecification={"StreamEnabled": True, "StreamViewType": "KEYS_ONLY"})
    add = [{"Create": {"RegionName": "us-west-2"}}]
    assert error(east.update_table, TableName="g", ReplicaUpdates=add) == "ValidationException"
    east.delete_table(TableName="g")
    create(east)
    create(west)
    assert error(east.update_table, TableName="g", ReplicaUpdates=add) == "ValidationException"
    west.delete_table(TableName="g")
    assert error(east.update_table, TableName="g",
                 ReplicaUpdates=[{"Create": {"RegionName": "us-east-1"}}]) == "ValidationException"
    east.update_table(TableName="g", ReplicaUpdates=add)
    assert error(east.update_table, TableName="g",
                 StreamSpecification={"StreamEnabled": False}) == "ValidationException"

    # An index and time to live set on one replica apply on all of them.
    put(east, "a", "x")
    west.update_table(TableName="g", AttributeDefinitions=[{"AttributeName": "v", "AttributeType": "S"}],
                      GlobalSecondaryIndexUpdates=[{"Create": {
                          "IndexName": "byv", "KeySchema": [{"AttributeName": "v", "KeyType": "HASH"}],
                          "Projection": {"ProjectionType": "ALL"}}}])
    found = east.query(TableName="g", IndexName="byv", KeyConditionExpression="v = :v",
                       ExpressionAttributeValues={":v": {"S": "x"}})
    assert found["Count"] == 1
    west.update_time_to_live(TableName="g", TimeToLiveSpecification={"AttributeName": "ttl", "Enabled": True})
    assert east.describe_time_to_live(TableName="g")["TimeToLiveDescription"]["TimeToLiveStatus"] == "ENABLED"
    east.put_item(TableName="g", Item={"id": {"S": "gone"}, "v": {"S": "y"}, "ttl": {"N": "1"}})
    assert item(east, "gone") is None and item(west, "gone") is None
    # Only the region that expired the item says the service removed it.
    assert records(east, make, "us-east-1")[-1] == ("REMOVE", "gone", True)
    assert records(west, make, "us-west-2")[-1] == ("REMOVE", "gone", False)


def test_a_refused_update_changes_nothing(sandbox):
    url, sb = sandbox
    ddb = boto3.client("dynamodb", endpoint_url=url, region_name="us-east-1",
                       aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    ddb.create_table(TableName="atomic", BillingMode="PAY_PER_REQUEST",
                     AttributeDefinitions=[{"AttributeName": "k", "AttributeType": "S"}],
                     KeySchema=[{"AttributeName": "k", "KeyType": "HASH"}])
    add = {"Create": {"RegionName": "eu-west-1"}}
    for extra in ({"BillingMode": "PAY_PER_REQUEST"}, {"DeletionProtectionEnabled": True},
                  {"StreamSpecification": {"StreamEnabled": False}}):
        with pytest.raises(ClientError) as e:
            ddb.update_table(TableName="atomic", ReplicaUpdates=[add], **extra)
        assert e.value.response["Error"]["Code"] == "ValidationException"
    with pytest.raises(ClientError):
        ddb.update_table(TableName="atomic",
                         ReplicaUpdates=[add, {"Delete": {"RegionName": "ap-south-1"}}])
    table = ddb.describe_table(TableName="atomic")["Table"]
    assert "Replicas" not in table and "StreamSpecification" not in table
    assert not table.get("DeletionProtectionEnabled")
