# verifies(L2): aws/dynamodbstreams: ListStreams, DescribeStream, GetShardIterator, GetRecords
# verifies(L2): aws/dynamodb: CreateTable, DescribeTable, UpdateTable, DeleteTable, UpdateTimeToLive, DescribeTimeToLive
# verifies(L2): aws/dynamodb: PutItem, GetItem, UpdateItem, DeleteItem, Query, Scan
# verifies(L2): aws/dynamodb: BatchGetItem, BatchWriteItem, TransactWriteItems, TransactGetItems
from decimal import Decimal

import boto3
import pytest
from boto3.dynamodb.conditions import Attr, Key
from botocore.exceptions import ClientError


@pytest.fixture
def ddb(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
              aws_secret_access_key="x")
    return boto3.client("dynamodb", **kw), boto3.resource("dynamodb", **kw)


def code(e):
    return e.value.response["Error"]["Code"]


def make(c, name="orders", **kw):
    c.create_table(
        TableName=name, BillingMode="PAY_PER_REQUEST",
        KeySchema=[{"AttributeName": "pk", "KeyType": "HASH"}, {"AttributeName": "sk", "KeyType": "RANGE"}],
        AttributeDefinitions=[{"AttributeName": "pk", "AttributeType": "S"}, {"AttributeName": "sk", "AttributeType": "N"},
                              {"AttributeName": "status", "AttributeType": "S"}],
        GlobalSecondaryIndexes=[{"IndexName": "by-status", "KeySchema": [{"AttributeName": "status", "KeyType": "HASH"},
                                                                         {"AttributeName": "sk", "KeyType": "RANGE"}],
                                 "Projection": {"ProjectionType": "KEYS_ONLY"}}],
        **kw)


def test_item_writes_conditions_and_updates(ddb):
    c, _ = ddb
    make(c)
    c.put_item(TableName="orders", Item={"pk": {"S": "u1"}, "sk": {"N": "1"}, "total": {"N": "10.5"},
                                         "tags": {"SS": ["a"]}, "lines": {"L": [{"S": "x"}]}})
    with pytest.raises(ClientError) as e:
        c.put_item(TableName="orders", Item={"pk": {"S": "u1"}, "sk": {"N": "1"}},
                   ConditionExpression="attribute_not_exists(pk)", ReturnValuesOnConditionCheckFailure="ALL_OLD")
    assert code(e) == "ConditionalCheckFailedException"
    assert e.value.response["Item"]["total"] == {"N": "10.5"}

    got = c.get_item(TableName="orders", Key={"pk": {"S": "u1"}, "sk": {"N": "1"}},
                     ProjectionExpression="#t, lines[0]", ExpressionAttributeNames={"#t": "total"})["Item"]
    assert got == {"total": {"N": "10.5"}, "lines": {"L": [{"S": "x"}]}}
    assert "Item" not in c.get_item(TableName="orders", Key={"pk": {"S": "u1"}, "sk": {"N": "2"}})

    out = c.update_item(
        TableName="orders", Key={"pk": {"S": "u1"}, "sk": {"N": "1"}},
        UpdateExpression="SET #t = #t + :inc, lines = list_append(lines, :more), seen = if_not_exists(seen, :zero) "
                         "ADD tags :tag, visits :one REMOVE gone",
        ConditionExpression="#t > :min AND contains(tags, :a)",
        ExpressionAttributeNames={"#t": "total"},
        ExpressionAttributeValues={":inc": {"N": "0.25"}, ":more": {"L": [{"S": "y"}]}, ":zero": {"N": "0"},
                                   ":tag": {"SS": ["b"]}, ":one": {"N": "1"}, ":min": {"N": "10"}, ":a": {"S": "a"}},
        ReturnValues="ALL_NEW")["Attributes"]
    assert out["total"] == {"N": "10.75"} and out["visits"] == {"N": "1"} and out["seen"] == {"N": "0"}
    assert sorted(out["tags"]["SS"]) == ["a", "b"] and out["lines"]["L"] == [{"S": "x"}, {"S": "y"}]
    old = c.update_item(TableName="orders", Key={"pk": {"S": "u1"}, "sk": {"N": "1"}},
                        UpdateExpression="DELETE tags :a", ExpressionAttributeValues={":a": {"SS": ["a"]}},
                        ReturnValues="UPDATED_OLD")["Attributes"]
    assert sorted(old["tags"]["SS"]) == ["a", "b"]

    with pytest.raises(ClientError) as e:
        c.update_item(TableName="orders", Key={"pk": {"S": "u1"}, "sk": {"N": "1"}},
                      UpdateExpression="SET pk = :v", ExpressionAttributeValues={":v": {"S": "z"}})
    assert code(e) == "ValidationException" and "part of the key" in e.value.response["Error"]["Message"]
    with pytest.raises(ClientError) as e:
        c.get_item(TableName="orders", Key={"pk": {"S": "u1"}})
    assert code(e) == "ValidationException"
    with pytest.raises(ClientError) as e:
        c.put_item(TableName="orders", Item={"pk": {"S": "u1"}, "sk": {"S": "1"}})
    assert code(e) == "ValidationException"
    with pytest.raises(ClientError) as e:
        c.get_item(TableName="missing", Key={"pk": {"S": "u1"}})
    assert code(e) == "ResourceNotFoundException"

    old = c.delete_item(TableName="orders", Key={"pk": {"S": "u1"}, "sk": {"N": "1"}},
                        ConditionExpression="attribute_exists(visits)", ReturnValues="ALL_OLD")["Attributes"]
    assert old["visits"] == {"N": "1"}
    assert c.describe_table(TableName="orders")["Table"]["ItemCount"] == 0


def test_query_scan_and_indexes(ddb):
    c, res = ddb
    make(c)
    t = res.Table("orders")
    with t.batch_writer() as w:
        for i in range(1, 11):
            w.put_item(Item={"pk": "u1" if i <= 7 else "u2", "sk": i, "status": "open" if i % 2 else "done",
                             "amount": Decimal(i) * 10})

    r = t.query(KeyConditionExpression=Key("pk").eq("u1") & Key("sk").between(2, 5))
    assert [i["sk"] for i in r["Items"]] == [2, 3, 4, 5]
    r = t.query(KeyConditionExpression=Key("pk").eq("u1") & Key("sk").gt(3), ScanIndexForward=False, Limit=2)
    assert [i["sk"] for i in r["Items"]] == [7, 6] and r["LastEvaluatedKey"] == {"pk": "u1", "sk": 6}
    r = t.query(KeyConditionExpression=Key("pk").eq("u1") & Key("sk").gt(3), ScanIndexForward=False,
                ExclusiveStartKey=r["LastEvaluatedKey"])
    assert [i["sk"] for i in r["Items"]] == [5, 4] and "LastEvaluatedKey" not in r
    r = t.query(KeyConditionExpression=Key("pk").eq("u1"), FilterExpression=Attr("amount").gte(50))
    assert (r["Count"], r["ScannedCount"]) == (3, 7)
    assert t.query(KeyConditionExpression=Key("pk").eq("u1"), Select="COUNT")["Count"] == 7

    r = t.query(IndexName="by-status", KeyConditionExpression=Key("status").eq("open"))
    assert [i["sk"] for i in r["Items"]] == [1, 3, 5, 7, 9]
    assert set(r["Items"][0]) == {"pk", "sk", "status"}
    with pytest.raises(ClientError) as e:
        t.query(KeyConditionExpression=Key("sk").eq(1))
    assert code(e) == "ValidationException"

    s = t.scan(FilterExpression=Attr("status").eq("done") & Attr("amount").between(20, 60))
    assert sorted(i["sk"] for i in s["Items"]) == [2, 4, 6]
    segs = [t.scan(Segment=n, TotalSegments=3)["Items"] for n in range(3)]
    assert sorted(i["sk"] for seg in segs for i in seg) == list(range(1, 11))
    page = t.scan(Limit=4)
    assert page["Count"] == 4 and "LastEvaluatedKey" in page

    c.update_table(TableName="orders", AttributeDefinitions=[{"AttributeName": "amount", "AttributeType": "N"}],
                   GlobalSecondaryIndexUpdates=[{"Create": {"IndexName": "by-amount",
                                                            "KeySchema": [{"AttributeName": "amount", "KeyType": "HASH"}],
                                                            "Projection": {"ProjectionType": "ALL"}}}])
    assert t.query(IndexName="by-amount", KeyConditionExpression=Key("amount").eq(30))["Items"][0]["sk"] == 3
    desc = c.describe_table(TableName="orders")["Table"]
    assert desc["ItemCount"] == 10
    assert {g["IndexName"]: g["IndexStatus"] for g in desc["GlobalSecondaryIndexes"]} == {"by-status": "ACTIVE",
                                                                                          "by-amount": "ACTIVE"}
    c.delete_table(TableName="orders")
    make(c)
    assert c.scan(TableName="orders")["Count"] == 0


def test_batches_and_transactions(ddb):
    c, _ = ddb
    make(c)
    item = lambda pk, sk, **kw: {"pk": {"S": pk}, "sk": {"N": str(sk)}, **kw}
    c.batch_write_item(RequestItems={"orders": [{"PutRequest": {"Item": item("a", 1, qty={"N": "5"})}},
                                                {"PutRequest": {"Item": item("a", 2)}}]})
    got = c.batch_get_item(RequestItems={"orders": {"Keys": [item("a", 1), item("a", 2), item("a", 3)]}})
    assert len(got["Responses"]["orders"]) == 2 and got["UnprocessedKeys"] == {}
    with pytest.raises(ClientError) as e:
        c.batch_get_item(RequestItems={"orders": {"Keys": [item("a", 1), item("a", 1)]}})
    assert code(e) == "ValidationException"

    c.transact_write_items(TransactItems=[
        {"Update": {"TableName": "orders", "Key": item("a", 1), "UpdateExpression": "SET qty = qty - :n",
                    "ConditionExpression": "qty >= :n", "ExpressionAttributeValues": {":n": {"N": "2"}}}},
        {"Put": {"TableName": "orders", "Item": item("b", 1, qty={"N": "2"})}},
        {"ConditionCheck": {"TableName": "orders", "Key": item("a", 2), "ConditionExpression": "attribute_exists(pk)"}},
    ])
    with pytest.raises(ClientError) as e:
        c.transact_write_items(TransactItems=[
            {"Update": {"TableName": "orders", "Key": item("a", 1), "UpdateExpression": "SET qty = qty - :n",
                        "ConditionExpression": "qty >= :n", "ExpressionAttributeValues": {":n": {"N": "10"}},
                        "ReturnValuesOnConditionCheckFailure": "ALL_OLD"}},
            {"Delete": {"TableName": "orders", "Key": item("b", 1)}},
        ])
    assert code(e) == "TransactionCanceledException"
    reasons = e.value.response["CancellationReasons"]
    assert [r["Code"] for r in reasons] == ["ConditionalCheckFailed", "None"]
    assert reasons[0]["Item"]["qty"] == {"N": "3"}
    got = c.transact_get_items(TransactItems=[{"Get": {"TableName": "orders", "Key": item("a", 1)}},
                                              {"Get": {"TableName": "orders", "Key": item("b", 1)}},
                                              {"Get": {"TableName": "orders", "Key": item("z", 9)}}])["Responses"]
    assert got[0]["Item"]["qty"] == {"N": "3"} and got[1]["Item"]["qty"] == {"N": "2"} and got[2] == {}
    with pytest.raises(ClientError) as e:
        c.transact_write_items(TransactItems=[{"Put": {"TableName": "orders", "Item": item("c", 1)}},
                                              {"Delete": {"TableName": "orders", "Key": item("c", 1)}}])
    assert code(e) == "ValidationException"


def test_time_to_live(ddb):
    c, _ = ddb
    make(c)
    assert c.describe_time_to_live(TableName="orders")["TimeToLiveDescription"]["TimeToLiveStatus"] == "DISABLED"
    c.put_item(TableName="orders", Item={"pk": {"S": "a"}, "sk": {"N": "1"}, "exp": {"N": "1000"}})
    c.put_item(TableName="orders", Item={"pk": {"S": "a"}, "sk": {"N": "2"}, "exp": {"N": "99999999999"}})
    c.update_time_to_live(TableName="orders", TimeToLiveSpecification={"Enabled": True, "AttributeName": "exp"})
    assert c.describe_time_to_live(TableName="orders")["TimeToLiveDescription"] == {
        "TimeToLiveStatus": "ENABLED", "AttributeName": "exp"}
    assert [i["sk"]["N"] for i in c.scan(TableName="orders")["Items"]] == ["2"]
    with pytest.raises(ClientError) as e:
        c.update_time_to_live(TableName="orders", TimeToLiveSpecification={"Enabled": True, "AttributeName": "exp"})
    assert code(e) == "ValidationException"


def test_streams(ddb, sandbox):
    url, sb = sandbox
    c, _ = ddb
    s = boto3.client("dynamodbstreams", endpoint_url=url, region_name="us-east-1",
                     aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    make(c, StreamSpecification={"StreamEnabled": True, "StreamViewType": "NEW_AND_OLD_IMAGES"})
    arn = c.describe_table(TableName="orders")["Table"]["LatestStreamArn"]
    assert [x["StreamArn"] for x in s.list_streams(TableName="orders")["Streams"]] == [arn]
    c.put_item(TableName="orders", Item={"pk": {"S": "a"}, "sk": {"N": "1"}, "v": {"N": "1"}})
    c.update_item(TableName="orders", Key={"pk": {"S": "a"}, "sk": {"N": "1"}}, UpdateExpression="SET v = :v",
                  ExpressionAttributeValues={":v": {"N": "2"}})
    c.delete_item(TableName="orders", Key={"pk": {"S": "a"}, "sk": {"N": "1"}})

    desc = s.describe_stream(StreamArn=arn)["StreamDescription"]
    assert desc["StreamStatus"] == "ENABLED" and desc["StreamViewType"] == "NEW_AND_OLD_IMAGES"
    shard = desc["Shards"][0]["ShardId"]
    it = s.get_shard_iterator(StreamArn=arn, ShardId=shard, ShardIteratorType="TRIM_HORIZON")["ShardIterator"]
    out = s.get_records(ShardIterator=it)
    recs = out["Records"]
    assert [r["eventName"] for r in recs] == ["INSERT", "MODIFY", "REMOVE"]
    assert recs[0]["dynamodb"]["Keys"] == {"pk": {"S": "a"}, "sk": {"N": "1"}}
    assert recs[1]["dynamodb"]["OldImage"]["v"] == {"N": "1"} and recs[1]["dynamodb"]["NewImage"]["v"] == {"N": "2"}
    assert "NewImage" not in recs[2]["dynamodb"]
    assert s.get_records(ShardIterator=out["NextShardIterator"])["Records"] == []
    after = s.get_shard_iterator(StreamArn=arn, ShardId=shard, ShardIteratorType="AFTER_SEQUENCE_NUMBER",
                                 SequenceNumber=recs[1]["dynamodb"]["SequenceNumber"])["ShardIterator"]
    assert [r["eventName"] for r in s.get_records(ShardIterator=after)["Records"]] == ["REMOVE"]

    c.update_table(TableName="orders", StreamSpecification={"StreamEnabled": False})
    assert s.describe_stream(StreamArn=arn)["StreamDescription"]["StreamStatus"] == "DISABLED"


def test_deeply_nested_expressions_and_items_are_refused(ddb):
    c, _ = ddb
    make(c)
    key = {"pk": {"S": "u1"}, "sk": {"N": "1"}}
    c.put_item(TableName="orders", Item={**key, "m": {"M": {}}})
    n = 30000
    for expression in ["(" * n + "pk = :v" + ")" * n, "NOT " * n + "pk = :v"]:
        with pytest.raises(ClientError) as e:
            c.scan(TableName="orders", FilterExpression=expression, ExpressionAttributeValues={":v": {"S": "u1"}})
        assert code(e) == "ValidationException"

    # An update that copies an attribute into itself grows the item by one level each time.
    for _ in range(40):
        try:
            c.update_item(TableName="orders", Key=key, UpdateExpression="SET m.m = m")
        except ClientError as e:
            assert e.response["Error"]["Code"] == "ValidationException"
            break
    else:
        pytest.fail("the item grew past 32 levels")
    assert c.get_item(TableName="orders", Key=key)["Item"]["pk"] == {"S": "u1"}
