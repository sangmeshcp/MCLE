# verifies(L2): aws/kinesis: CreateStream, DeleteStream, DescribeStream, DescribeStreamSummary, ListStreams, ListShards
# verifies(L2): aws/kinesis: PutRecord, PutRecords, GetShardIterator, GetRecords
# verifies(L2): aws/kinesis: IncreaseStreamRetentionPeriod, DecreaseStreamRetentionPeriod, UpdateStreamMode, DescribeLimits
# verifies(L2): aws/kinesis: AddTagsToStream, RemoveTagsFromStream, ListTagsForStream, TagResource, UntagResource, ListTagsForResource
# verifies(L2): aws/kinesis: SplitShard, MergeShards, UpdateShardCount, StartStreamEncryption, StopStreamEncryption
# verifies(L2): aws/kinesis: EnableEnhancedMonitoring, DisableEnhancedMonitoring, PutResourcePolicy, GetResourcePolicy, DeleteResourcePolicy
# verifies(L2): aws/kinesis: RegisterStreamConsumer, DescribeStreamConsumer, DeregisterStreamConsumer, ListStreamConsumers
import json
import time

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def kin(sandbox):
    url, sb = sandbox
    return boto3.client("kinesis", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="test")


def code(e):
    return e.value.response["Error"]["Code"]


def read_all(kin, stream, shard, kind="TRIM_HORIZON", **kw):
    it = kin.get_shard_iterator(StreamName=stream, ShardId=shard, ShardIteratorType=kind, **kw)["ShardIterator"]
    out = []
    while it:
        r = kin.get_records(ShardIterator=it, Limit=2)
        out += r["Records"]
        if not r["Records"]:
            break
        it = r.get("NextShardIterator")
    return out


def test_stream_put_and_read(kin):
    kin.create_stream(StreamName="orders", ShardCount=2)
    kin.get_waiter("stream_exists").wait(StreamName="orders", WaiterConfig={"Delay": 0.1})
    with pytest.raises(ClientError) as e:
        kin.create_stream(StreamName="orders", ShardCount=2)
    assert code(e) == "ResourceInUseException"
    d = kin.describe_stream(StreamName="orders")["StreamDescription"]
    assert d["StreamStatus"] == "ACTIVE" and len(d["Shards"]) == 2 and d["RetentionPeriodHours"] == 24
    assert d["StreamARN"].endswith(":stream/orders")
    assert kin.describe_stream_summary(StreamARN=d["StreamARN"])["StreamDescriptionSummary"]["OpenShardCount"] == 2
    assert "orders" in kin.list_streams()["StreamNames"]

    seqs = {}
    for i in range(6):
        r = kin.put_record(StreamName="orders", Data=f"r{i}".encode(), PartitionKey=f"pk{i % 3}")
        seqs.setdefault(r["ShardId"], []).append(r["SequenceNumber"])
    batch = kin.put_records(StreamName="orders", Records=[
        {"Data": b"b1", "PartitionKey": "x"}, {"Data": b"b2", "PartitionKey": "x"}])
    assert batch["FailedRecordCount"] == 0
    shard = batch["Records"][0]["ShardId"]
    assert batch["Records"][1]["SequenceNumber"] > batch["Records"][0]["SequenceNumber"]

    got = read_all(kin, "orders", shard)
    assert [x["Data"] for x in got][-2:] == [b"b1", b"b2"] and got[-1]["PartitionKey"] == "x"
    after = read_all(kin, "orders", shard, "AFTER_SEQUENCE_NUMBER",
                     StartingSequenceNumber=batch["Records"][0]["SequenceNumber"])
    assert [x["Data"] for x in after] == [b"b2"]
    at = read_all(kin, "orders", shard, "AT_SEQUENCE_NUMBER",
                  StartingSequenceNumber=batch["Records"][0]["SequenceNumber"])
    assert [x["Data"] for x in at] == [b"b1", b"b2"]
    assert read_all(kin, "orders", shard, "LATEST") == []
    total = sum(len(read_all(kin, "orders", s["ShardId"])) for s in kin.list_shards(StreamName="orders")["Shards"])
    assert total == 8
    ts = read_all(kin, "orders", shard, "AT_TIMESTAMP", Timestamp=time.time() + 60)
    assert ts == []

    explicit = kin.put_record(StreamName="orders", Data=b"e", PartitionKey="k", ExplicitHashKey="0")
    assert explicit["ShardId"] == "shardId-000000000000"
    with pytest.raises(ClientError) as e:
        kin.get_records(ShardIterator="bogus")
    assert code(e) == "InvalidArgumentException"
    with pytest.raises(ClientError) as e:
        kin.put_record(StreamName="missing", Data=b"x", PartitionKey="k")
    assert code(e) == "ResourceNotFoundException"
    kin.delete_stream(StreamName="orders")
    with pytest.raises(ClientError) as e:
        kin.describe_stream(StreamName="orders")
    assert code(e) == "ResourceNotFoundException"


def test_resharding_and_settings(kin):
    kin.create_stream(StreamName="s", ShardCount=1, Tags={"team": "a"})
    shard = kin.list_shards(StreamName="s")["Shards"][0]
    kin.put_record(StreamName="s", Data=b"before", PartitionKey="k")
    mid = str(int(shard["HashKeyRange"]["EndingHashKey"]) // 2)
    kin.split_shard(StreamName="s", ShardToSplit=shard["ShardId"], NewStartingHashKey=mid)
    shards = kin.list_shards(StreamName="s")["Shards"]
    assert len(shards) == 3 and "EndingSequenceNumber" in shards[0]["SequenceNumberRange"]
    assert shards[1]["ParentShardId"] == shard["ShardId"]
    it = kin.get_shard_iterator(StreamName="s", ShardId=shard["ShardId"], ShardIteratorType="TRIM_HORIZON")["ShardIterator"]
    r = kin.get_records(ShardIterator=it)
    assert [x["Data"] for x in r["Records"]] == [b"before"]
    assert "NextShardIterator" not in r and len(r["ChildShards"]) == 2
    assert len(kin.list_shards(StreamName="s", ShardFilter={"Type": "AT_LATEST"})["Shards"]) == 2
    kin.merge_shards(StreamName="s", ShardToMerge=shards[1]["ShardId"], AdjacentShardToMerge=shards[2]["ShardId"])
    assert len(kin.list_shards(StreamName="s", ShardFilter={"Type": "AT_LATEST"})["Shards"]) == 1
    up = kin.update_shard_count(StreamName="s", TargetShardCount=4, ScalingType="UNIFORM_SCALING")
    assert (up["CurrentShardCount"], up["TargetShardCount"]) == (1, 4)
    assert kin.describe_stream_summary(StreamName="s")["StreamDescriptionSummary"]["OpenShardCount"] == 4
    page = kin.list_shards(StreamName="s", MaxResults=3)
    assert len(page["Shards"]) == 3 and len(kin.list_shards(NextToken=page["NextToken"])["Shards"]) == 5

    kin.increase_stream_retention_period(StreamName="s", RetentionPeriodHours=48)
    with pytest.raises(ClientError) as e:
        kin.increase_stream_retention_period(StreamName="s", RetentionPeriodHours=30)
    assert code(e) == "InvalidArgumentException"
    kin.decrease_stream_retention_period(StreamName="s", RetentionPeriodHours=24)
    kin.start_stream_encryption(StreamName="s", EncryptionType="KMS", KeyId="alias/aws/kinesis")
    assert kin.describe_stream_summary(StreamName="s")["StreamDescriptionSummary"]["EncryptionType"] == "KMS"
    kin.stop_stream_encryption(StreamName="s", EncryptionType="KMS", KeyId="alias/aws/kinesis")
    m = kin.enable_enhanced_monitoring(StreamName="s", ShardLevelMetrics=["IncomingBytes"])
    assert m["DesiredShardLevelMetrics"] == ["IncomingBytes"]
    assert kin.disable_enhanced_monitoring(StreamName="s", ShardLevelMetrics=["ALL"])["DesiredShardLevelMetrics"] == []
    kin.update_stream_mode(StreamARN=kin.describe_stream_summary(StreamName="s")["StreamDescriptionSummary"]["StreamARN"],
                           StreamModeDetails={"StreamMode": "ON_DEMAND"})
    assert kin.describe_limits()["OnDemandStreamCount"] == 1

    kin.add_tags_to_stream(StreamName="s", Tags={"env": "dev"})
    kin.remove_tags_from_stream(StreamName="s", TagKeys=["team"])
    assert kin.list_tags_for_stream(StreamName="s")["Tags"] == [{"Key": "env", "Value": "dev"}]
    arn = kin.describe_stream_summary(StreamName="s")["StreamDescriptionSummary"]["StreamARN"]
    kin.tag_resource(ResourceARN=arn, Tags={"x": "1"})
    kin.untag_resource(ResourceARN=arn, TagKeys=["env"])
    assert kin.list_tags_for_resource(ResourceARN=arn)["Tags"] == [{"Key": "x", "Value": "1"}]
    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    kin.put_resource_policy(ResourceARN=arn, Policy=policy)
    assert kin.get_resource_policy(ResourceARN=arn)["Policy"] == policy
    kin.delete_resource_policy(ResourceARN=arn)

    c = kin.register_stream_consumer(StreamARN=arn, ConsumerName="efo")["Consumer"]
    assert c["ConsumerARN"].startswith(arn + "/consumer/efo:")
    assert kin.describe_stream_consumer(ConsumerARN=c["ConsumerARN"])["ConsumerDescription"]["ConsumerStatus"] == "ACTIVE"
    assert [x["ConsumerName"] for x in kin.list_stream_consumers(StreamARN=arn)["Consumers"]] == ["efo"]
    with pytest.raises(ClientError) as e:
        kin.delete_stream(StreamName="s")
    assert code(e) == "ResourceInUseException"
    kin.deregister_stream_consumer(StreamARN=arn, ConsumerName="efo")
    kin.delete_stream(StreamName="s")
