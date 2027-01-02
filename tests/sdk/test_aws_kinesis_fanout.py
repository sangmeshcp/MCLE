# verifies(L1): aws/kinesis: SubscribeToShard
# verifies(L2): aws/kinesis: DescribeAccountSettings, UpdateAccountSettings, UpdateMaxRecordSize, UpdateStreamWarmThroughput, UpdateStreamRecordDistributionStrategy
import boto3
import pytest
from botocore.exceptions import ClientError


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


def client(sandbox):
    url, sb = sandbox
    return boto3.client("kinesis", endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def read(kinesis, consumer, position):
    stream = kinesis.subscribe_to_shard(ConsumerARN=consumer, ShardId="shardId-000000000000", StartingPosition=position)
    events = [e["SubscribeToShardEvent"] for e in stream["EventStream"] if "SubscribeToShardEvent" in e]
    return [r["Data"] for e in events for r in e["Records"]], events[-1]["ContinuationSequenceNumber"]


def test_subscribe_to_shard(sandbox):
    kinesis = client(sandbox)
    kinesis.create_stream(StreamName="fan", ShardCount=1)
    arn = kinesis.describe_stream_summary(StreamName="fan")["StreamDescriptionSummary"]["StreamARN"]
    consumer = kinesis.register_stream_consumer(StreamARN=arn, ConsumerName="c")["Consumer"]["ConsumerARN"]
    _, start = read(kinesis, consumer, {"Type": "TRIM_HORIZON"})
    kinesis.put_record(StreamName="fan", PartitionKey="k", Data=b"one")
    for kind in ("AFTER_SEQUENCE_NUMBER", "AT_SEQUENCE_NUMBER"):
        data, after = read(kinesis, consumer, {"Type": kind, "SequenceNumber": start})
        assert data == [b"one"]
    kinesis.put_record(StreamName="fan", PartitionKey="k", Data=b"two")
    assert read(kinesis, consumer, {"Type": "AFTER_SEQUENCE_NUMBER", "SequenceNumber": after})[0] == [b"two"]
    assert read(kinesis, consumer, {"Type": "LATEST"})[0] == []
    assert code(lambda: read(kinesis, consumer.replace("/consumer/c", "/consumer/no"), {"Type": "LATEST"})) == "ResourceNotFoundException"


def test_stream_settings(sandbox):
    kinesis = client(sandbox)
    kinesis.create_stream(StreamName="od", StreamModeDetails={"StreamMode": "ON_DEMAND"})
    summary = lambda: kinesis.describe_stream_summary(StreamName="od")["StreamDescriptionSummary"]
    arn = summary()["StreamARN"]
    big = b"x" * (2 * 1024 * 1024)
    assert code(lambda: kinesis.put_record(StreamName="od", PartitionKey="k", Data=big)) in ("InvalidArgumentException", "ValidationException")
    kinesis.update_max_record_size(StreamARN=arn, MaxRecordSizeInKiB=4096)
    kinesis.put_record(StreamName="od", PartitionKey="k", Data=big)
    got = kinesis.update_stream_warm_throughput(StreamARN=arn, WarmThroughputMiBps=8)
    assert got["WarmThroughput"]["TargetMiBps"] == 8
    assert summary()["MaxRecordSizeInKiB"] == 4096
    # Older boto3 releases lack this operation.
    if hasattr(kinesis, "update_stream_record_distribution_strategy"):
        kinesis.update_stream_record_distribution_strategy(StreamARN=arn, RecordDistributionStrategy="AUTO")
        assert summary()["RecordDistributionStrategy"] == "AUTO"
        shards = {kinesis.put_record(StreamName="od", PartitionKey="same", Data=b"d")["ShardId"] for _ in range(8)}
        assert len(shards) == 4

    settings = lambda: kinesis.describe_account_settings()["MinimumThroughputBillingCommitment"]["Status"]
    assert settings() == "DISABLED"
    kinesis.update_account_settings(MinimumThroughputBillingCommitment={"Status": "ENABLED"})
    assert settings() == "ENABLED"
    kinesis.update_account_settings(MinimumThroughputBillingCommitment={"Status": "DISABLED"})
    assert settings() == "ENABLED_UNTIL_EARLIEST_ALLOWED_END"
