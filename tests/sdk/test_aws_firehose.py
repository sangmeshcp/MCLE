# verifies(L2): aws/firehose: CreateDeliveryStream, DescribeDeliveryStream, UpdateDestination
# verifies(L2): aws/firehose: DeleteDeliveryStream, ListDeliveryStreams, PutRecord, PutRecordBatch
# verifies(L2): aws/firehose: TagDeliveryStream, UntagDeliveryStream, ListTagsForDeliveryStream
import base64
import contextlib
import gzip
import io
import json
import time
import urllib.request
import zipfile

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start

started = contextlib.contextmanager(start)
FIXED = {"MCLE_CLOCK": "fixed:2030-01-02T03:04:05Z"}
ROLE = "arn:aws:iam::000000000000:role/firehose"
BUCKET = "arn:aws:s3:::out"

CODE = """
import base64

def handler(event, context):
    out = []
    for r in event["records"]:
        text = base64.b64decode(r["data"]).decode()
        result = {"drop": "Dropped", "bad": "ProcessingFailed"}.get(text, "Ok")
        out.append({"recordId": r["recordId"], "result": result,
                    "data": base64.b64encode(text.upper().encode()).decode()})
    return {"records": out}
"""


def client(sandbox, name):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x",
                        config=Config(inject_host_prefix=False, retries={"max_attempts": 1}))


@pytest.fixture
def clocked():
    with started(FIXED) as url:
        sandbox = (url, {"access_key": "test"})
        client(sandbox, "s3").create_bucket(Bucket="out")
        yield sandbox


def advance(sandbox, seconds):
    body = json.dumps({"ms": seconds * 1000}).encode()
    urllib.request.urlopen(urllib.request.Request(sandbox[0] + "/_mcle/clock/advance", data=body,
                                                  headers={"content-type": "application/json"})).read()


def keys(s3):
    return [o["Key"] for o in s3.list_objects_v2(Bucket="out").get("Contents", [])]


def objects(s3, count, seconds=20):
    deadline = time.time() + seconds
    while len(keys(s3)) < count:
        assert time.time() < deadline, keys(s3)
        time.sleep(0.05)
    return {k: s3.get_object(Bucket="out", Key=k)["Body"].read() for k in keys(s3)}


def create(firehose, name="f", role=ROLE, **destination):
    configuration = {"RoleARN": role, "BucketARN": BUCKET,
                     "BufferingHints": {"SizeInMBs": 1, "IntervalInSeconds": 60}, **destination}
    return firehose.create_delivery_stream(DeliveryStreamName=name, ExtendedS3DestinationConfiguration=configuration)


def error_of(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_buffers_by_time_and_names_by_timestamp(clocked):
    firehose, s3 = client(clocked, "firehose"), client(clocked, "s3")
    create(firehose, Prefix="data/!{timestamp:yyyy/MM}/")
    firehose.put_record(DeliveryStreamName="f", Record={"Data": b"a\n"})
    out = firehose.put_record_batch(DeliveryStreamName="f", Records=[{"Data": b"b\n"}, {"Data": b"c\n"}])
    assert out["FailedPutCount"] == 0 and len(out["RequestResponses"]) == 2
    time.sleep(0.5)
    assert keys(s3) == []
    advance(clocked, 61)
    [(key, body)] = objects(s3, 1).items()
    assert key.startswith("data/2030/01/f-1-2030-01-02-03-04-05-") and body == b"a\nb\nc\n"


def test_size_compression_and_update(clocked):
    firehose, s3 = client(clocked, "firehose"), client(clocked, "s3")
    create(firehose, CompressionFormat="GZIP")
    for _ in range(2):
        firehose.put_record(DeliveryStreamName="f", Record={"Data": b"x" * 600_000})
    [(key, body)] = objects(s3, 1).items()
    assert key.startswith("2030/01/02/03/f-1-") and key.endswith(".gz")
    assert gzip.decompress(body) == b"x" * 1_200_000

    got = firehose.describe_delivery_stream(DeliveryStreamName="f")["DeliveryStreamDescription"]
    assert got["VersionId"] == "1" and got["DeliveryStreamStatus"] == "ACTIVE"
    update = dict(DeliveryStreamName="f", DestinationId=got["Destinations"][0]["DestinationId"],
                  ExtendedS3DestinationUpdate={"Prefix": "new/", "CompressionFormat": "UNCOMPRESSED",
                                               "BufferingHints": {"IntervalInSeconds": 0, "SizeInMBs": 1},
                                               "ProcessingConfiguration": {"Enabled": True, "Processors": [
                                                   {"Type": "AppendDelimiterToRecord"}]}})
    assert error_of(firehose.update_destination, CurrentDeliveryStreamVersionId="7",
                    **update) == "ConcurrentModificationException"
    firehose.update_destination(CurrentDeliveryStreamVersionId="1", **update)
    firehose.put_record(DeliveryStreamName="f", Record={"Data": b"y"})
    later = objects(s3, 2)
    assert [v for k, v in later.items() if k.startswith("new/")] == [b"y\n"]

    firehose.tag_delivery_stream(DeliveryStreamName="f", Tags=[{"Key": "a", "Value": "1"}])
    assert firehose.list_tags_for_delivery_stream(DeliveryStreamName="f")["Tags"] == [{"Key": "a", "Value": "1"}]
    firehose.untag_delivery_stream(DeliveryStreamName="f", TagKeys=["a"])
    assert firehose.list_tags_for_delivery_stream(DeliveryStreamName="f")["Tags"] == []
    assert firehose.list_delivery_streams()["DeliveryStreamNames"] == ["f"]
    firehose.delete_delivery_stream(DeliveryStreamName="f")
    assert error_of(firehose.describe_delivery_stream, DeliveryStreamName="f") == "ResourceNotFoundException"


def test_the_time_zone_is_described_as_sent(clocked):
    firehose = client(clocked, "firehose")
    zone = lambda: firehose.describe_delivery_stream(DeliveryStreamName="f")["DeliveryStreamDescription"][
        "Destinations"][0]["ExtendedS3DestinationDescription"].get("CustomTimeZone")
    create(firehose)
    assert zone() is None
    update = {"DeliveryStreamName": "f", "DestinationId": "destinationId-000000000001"}
    for version, change in enumerate(({"CustomTimeZone": "UTC"}, {"Prefix": "p/"}), 1):
        firehose.update_destination(CurrentDeliveryStreamVersionId=str(version), ExtendedS3DestinationUpdate=change, **update)
        assert zone() == "UTC"


def test_kinesis_source_and_lambda_transform(clocked):
    firehose, s3, kinesis = (client(clocked, n) for n in ("firehose", "s3", "kinesis"))
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("app.py", CODE)
    function = client(clocked, "lambda").create_function(
        FunctionName="t", Runtime="python3.12", Role=ROLE, Handler="app.handler",
        Code={"ZipFile": buf.getvalue()})["FunctionArn"]
    kinesis.create_stream(StreamName="in", ShardCount=2)
    source = kinesis.describe_stream(StreamName="in")["StreamDescription"]["StreamARN"]
    firehose.create_delivery_stream(
        DeliveryStreamName="f", DeliveryStreamType="KinesisStreamAsSource",
        KinesisStreamSourceConfiguration={"KinesisStreamARN": source, "RoleARN": ROLE},
        ExtendedS3DestinationConfiguration={
            "RoleARN": ROLE, "BucketARN": BUCKET, "Prefix": "ok/",
            "ErrorOutputPrefix": "failed/!{firehose:error-output-type}/",
            "BufferingHints": {"SizeInMBs": 1, "IntervalInSeconds": 30},
            "ProcessingConfiguration": {"Enabled": True, "Processors": [
                {"Type": "Lambda", "Parameters": [{"ParameterName": "LambdaArn", "ParameterValue": function}]}]}})
    assert error_of(firehose.put_record, DeliveryStreamName="f",
                    Record={"Data": b"x"}) == "InvalidArgumentException"
    for text in ("one", "drop", "bad"):
        kinesis.put_record(StreamName="in", Data=text.encode(), PartitionKey=text)
    time.sleep(1)
    advance(clocked, 31)
    out = objects(s3, 2)
    assert [v for k, v in out.items() if k.startswith("ok/")] == [b"ONE"]
    [failed] = [v for k, v in out.items() if k.startswith("failed/processing-failed/")]
    failed = json.loads(failed)
    assert base64.b64decode(failed["rawData"]) == b"bad" and failed["lambdaArn"] == function


def test_a_missing_bucket_keeps_the_records(clocked):
    firehose, s3 = client(clocked, "firehose"), client(clocked, "s3")
    create(firehose, BucketARN="arn:aws:s3:::later", BufferingHints={"SizeInMBs": 1, "IntervalInSeconds": 0})
    firehose.put_record(DeliveryStreamName="f", Record={"Data": b"kept"})
    time.sleep(0.5)
    s3.create_bucket(Bucket="later")
    deadline = time.time() + 20
    while not s3.list_objects_v2(Bucket="later").get("Contents"):
        assert time.time() < deadline
        advance(clocked, 61)
        time.sleep(0.2)


def test_unsupported_options_are_rejected(clocked):
    firehose = client(clocked, "firehose")
    for bad in [
        {"CompressionFormat": "Snappy"},
        {"Prefix": "!{partitionKeyFromQuery:id}/"},
        {"S3BackupMode": "Enabled"},
        {"DynamicPartitioningConfiguration": {"Enabled": True}},
        {"BufferingHints": {"SizeInMBs": 500, "IntervalInSeconds": 60}},
        {"CustomTimeZone": "Asia/Kolkata"},
    ]:
        assert error_of(create, firehose=firehose, **bad) == "InvalidArgumentException"
    assert error_of(firehose.create_delivery_stream, DeliveryStreamName="h",
                    HttpEndpointDestinationConfiguration={"EndpointConfiguration": {"Url": "https://x"},
                                                          "S3Configuration": {"RoleARN": ROLE, "BucketARN": BUCKET}})


def test_roles_and_names_under_enforce():
    with started({"MCLE_IAM": "enforce", **FIXED}) as url:
        admin = (url, {"access_key": "test"})
        iam, s3, firehose = (client(admin, n) for n in ("iam", "s3", "firehose"))
        s3.create_bucket(Bucket="out")

        def role(name):
            trust = {"Version": "2012-10-17", "Statement": [{
                "Effect": "Allow", "Principal": {"Service": "firehose.amazonaws.com"}, "Action": "sts:AssumeRole"}]}
            return iam.create_role(RoleName=name, AssumeRolePolicyDocument=json.dumps(trust))["Role"]["Arn"]

        writer, idle = role("writer"), role("idle")
        iam.put_role_policy(RoleName="writer", PolicyName="p", PolicyDocument=json.dumps({
            "Version": "2012-10-17",
            "Statement": [{"Effect": "Allow", "Action": "s3:PutObject", "Resource": "arn:aws:s3:::out/yes/*"}]}))
        now = {"SizeInMBs": 1, "IntervalInSeconds": 0}
        create(firehose, "no", role=idle, Prefix="no/", BufferingHints=now)
        create(firehose, "yes", role=writer, Prefix="yes/", BufferingHints=now)
        firehose.put_record(DeliveryStreamName="no", Record={"Data": b"n"})
        firehose.put_record(DeliveryStreamName="yes", Record={"Data": b"y"})
        assert list(objects(s3, 1).values()) == [b"y"]

        iam.create_user(UserName="u")
        key = iam.create_access_key(UserName="u")["AccessKey"]
        arn = "arn:aws:firehose:us-east-1:000000000000:deliverystream/app-*"
        iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
            "Version": "2012-10-17", "Statement": [
                {"Effect": "Allow", "Action": "firehose:*", "Resource": arn},
                {"Effect": "Deny", "Action": "firehose:PutRecord", "Resource": arn[:-1] + "locked"},
                {"Effect": "Allow", "Action": "iam:PassRole", "Resource": writer}]}))
        user = boto3.client("firehose", endpoint_url=url, region_name="us-east-1",
                            aws_access_key_id=key["AccessKeyId"], aws_secret_access_key=key["SecretAccessKey"])
        create(user, "app-1", role=writer)
        create(user, "app-locked", role=writer)
        user.put_record(DeliveryStreamName="app-1", Record={"Data": b"1"})
        assert error_of(create, firehose=user, name="web-1", role=writer) == "AccessDeniedException"
        assert error_of(create, firehose=user, name="app-2", role=idle) == "AccessDeniedException"
        assert error_of(user.put_record, DeliveryStreamName="yes", Record={"Data": b"1"}) == "AccessDeniedException"
        assert error_of(user.put_record, DeliveryStreamName="app-locked",
                        Record={"Data": b"1"}) == "AccessDeniedException"
