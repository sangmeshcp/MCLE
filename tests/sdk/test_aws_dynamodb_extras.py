# verifies(L2): aws/dynamodb: EnableKinesisStreamingDestination, DisableKinesisStreamingDestination, DescribeKinesisStreamingDestination, UpdateKinesisStreamingDestination
# verifies(L2): aws/dynamodb: CreateGlobalTable, DescribeGlobalTable, UpdateGlobalTable, ListGlobalTables, DescribeLimits, DescribeEndpoints
# verifies(L1): aws/dynamodb: UpdateContributorInsights, DescribeContributorInsights, ListContributorInsights
import json

import boto3
import pytest
from botocore.exceptions import ClientError


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


def client(sandbox, service, region="us-east-1"):
    url, sb = sandbox
    return boto3.client(service, endpoint_url=url, region_name=region, aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def table(ddb, name, stream=False):
    extra = {"StreamSpecification": {"StreamEnabled": True, "StreamViewType": "NEW_AND_OLD_IMAGES"}} if stream else {}
    ddb.create_table(TableName=name, BillingMode="PAY_PER_REQUEST", KeySchema=[{"AttributeName": "id", "KeyType": "HASH"}],
                     AttributeDefinitions=[{"AttributeName": "id", "AttributeType": "S"}], **extra)


def test_kinesis_destination(sandbox):
    ddb, kinesis = client(sandbox, "dynamodb"), client(sandbox, "kinesis")
    table(ddb, "t")
    kinesis.create_stream(StreamName="changes", ShardCount=1)
    arn = kinesis.describe_stream_summary(StreamName="changes")["StreamDescriptionSummary"]["StreamARN"]
    assert code(lambda: ddb.enable_kinesis_streaming_destination(TableName="t", StreamArn=arn + "x")) == "ResourceNotFoundException"
    ddb.put_item(TableName="t", Item={"id": {"S": "before"}})
    assert ddb.enable_kinesis_streaming_destination(TableName="t", StreamArn=arn)["DestinationStatus"] == "ENABLING"
    assert code(lambda: ddb.enable_kinesis_streaming_destination(TableName="t", StreamArn=arn)) == "ResourceInUseException"

    def delivered():
        it = kinesis.get_shard_iterator(StreamName="changes", ShardId="shardId-000000000000", ShardIteratorType="TRIM_HORIZON")
        return [json.loads(r["Data"]) for r in kinesis.get_records(ShardIterator=it["ShardIterator"])["Records"]]

    ddb.put_item(TableName="t", Item={"id": {"S": "a"}, "v": {"N": "1"}})
    ddb.delete_item(TableName="t", Key={"id": {"S": "a"}})
    got = delivered()
    assert [r["eventName"] for r in got] == ["INSERT", "REMOVE"]
    assert got[0]["tableName"] == "t" and got[0]["dynamodb"]["NewImage"]["v"] == {"N": "1"}
    assert got[1]["dynamodb"]["Keys"] == {"id": {"S": "a"}}
    assert "LatestStreamArn" not in ddb.describe_table(TableName="t")["Table"]

    ddb.update_kinesis_streaming_destination(TableName="t", StreamArn=arn,
                                             UpdateKinesisStreamingConfiguration={"ApproximateCreationDateTimePrecision": "MICROSECOND"})
    listed = ddb.describe_kinesis_streaming_destination(TableName="t")["KinesisDataStreamDestinations"]
    assert listed[0]["DestinationStatus"] == "ACTIVE" and listed[0]["ApproximateCreationDateTimePrecision"] == "MICROSECOND"

    # A DynamoDB stream enabled later starts empty.
    ddb.update_table(TableName="t", StreamSpecification={"StreamEnabled": True, "StreamViewType": "KEYS_ONLY"})
    streams = client(sandbox, "dynamodbstreams")
    stream = ddb.describe_table(TableName="t")["Table"]["LatestStreamArn"]
    shard = streams.describe_stream(StreamArn=stream)["StreamDescription"]["Shards"][0]["ShardId"]
    it = streams.get_shard_iterator(StreamArn=stream, ShardId=shard, ShardIteratorType="TRIM_HORIZON")["ShardIterator"]
    assert streams.get_records(ShardIterator=it)["Records"] == []

    ddb.disable_kinesis_streaming_destination(TableName="t", StreamArn=arn)
    ddb.put_item(TableName="t", Item={"id": {"S": "after"}})
    assert len(delivered()) == 2


def test_global_table_2017(sandbox):
    regions = ["us-east-1", "eu-west-1", "ap-south-1"]
    ddb = {r: client(sandbox, "dynamodb", r) for r in regions}
    for r in regions:
        table(ddb[r], "gtb", stream=True)
    here = ddb["us-east-1"]
    assert code(lambda: here.create_global_table(GlobalTableName="none", ReplicationGroup=[{"RegionName": "us-east-1"}])) == "TableNotFoundException"
    made = here.create_global_table(GlobalTableName="gtb", ReplicationGroup=[{"RegionName": "us-east-1"}, {"RegionName": "eu-west-1"}])
    assert made["GlobalTableDescription"]["GlobalTableArn"].endswith("global-table/gtb")
    assert code(lambda: here.create_global_table(GlobalTableName="gtb", ReplicationGroup=[{"RegionName": "us-east-1"}])) == "GlobalTableAlreadyExistsException"
    ddb["eu-west-1"].put_item(TableName="gtb", Item={"id": {"S": "x"}})
    assert here.get_item(TableName="gtb", Key={"id": {"S": "x"}})["Item"]
    assert code(lambda: here.update_global_table(GlobalTableName="gtb", ReplicaUpdates=[{"Delete": {"RegionName": "ap-south-1"}}])) == "ReplicaNotFoundException"
    here.update_global_table(GlobalTableName="gtb", ReplicaUpdates=[{"Delete": {"RegionName": "eu-west-1"}}])
    here.put_item(TableName="gtb", Item={"id": {"S": "y"}})
    assert "Item" not in ddb["eu-west-1"].get_item(TableName="gtb", Key={"id": {"S": "y"}})
    here.delete_item(TableName="gtb", Key={"id": {"S": "x"}})
    here.delete_item(TableName="gtb", Key={"id": {"S": "y"}})
    group = here.describe_global_table(GlobalTableName="gtb")["GlobalTableDescription"]["ReplicationGroup"]
    assert [g["RegionName"] for g in group] == ["us-east-1"]
    grown = here.update_global_table(GlobalTableName="gtb", ReplicaUpdates=[{"Create": {"RegionName": "ap-south-1"}}])
    assert len(grown["GlobalTableDescription"]["ReplicationGroup"]) == 2
    here.put_item(TableName="gtb", Item={"id": {"S": "z"}})
    assert ddb["ap-south-1"].get_item(TableName="gtb", Key={"id": {"S": "z"}})["Item"]
    assert [g["GlobalTableName"] for g in here.list_global_tables()["GlobalTables"]] == ["gtb"]
    assert code(lambda: here.describe_global_table(GlobalTableName="nope")) == "GlobalTableNotFoundException"


def test_limits_endpoints_and_insights(sandbox):
    ddb = client(sandbox, "dynamodb")
    assert ddb.describe_limits()["TableMaxReadCapacityUnits"] == 40000
    assert ddb.describe_endpoints()["Endpoints"][0]["Address"] in sandbox[0]
    table(ddb, "i")
    assert ddb.describe_contributor_insights(TableName="i")["ContributorInsightsStatus"] == "DISABLED"
    assert ddb.update_contributor_insights(TableName="i", ContributorInsightsAction="ENABLE")["ContributorInsightsStatus"] == "ENABLING"
    assert ddb.describe_contributor_insights(TableName="i")["ContributorInsightsStatus"] == "ENABLED"
    assert ddb.list_contributor_insights(TableName="i")["ContributorInsightsSummaries"][0]["ContributorInsightsStatus"] == "ENABLED"
