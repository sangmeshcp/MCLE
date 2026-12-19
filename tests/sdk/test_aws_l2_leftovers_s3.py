# verifies(L2): aws/s3: PutBucketLogging
import uuid

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def s3(sandbox):
    url, sb = sandbox
    return boto3.client("s3", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def test_put_bucket_logging_validates_target(s3):
    src = "src-" + uuid.uuid4().hex[:10]
    dst = "dst-" + uuid.uuid4().hex[:10]
    s3.create_bucket(Bucket=src)
    cfg = {"LoggingEnabled": {"TargetBucket": dst, "TargetPrefix": "logs/"}}
    assert code(s3.put_bucket_logging, Bucket=src, BucketLoggingStatus=cfg) == "InvalidTargetBucketForLogging"
    assert "LoggingEnabled" not in s3.get_bucket_logging(Bucket=src)

    s3.create_bucket(Bucket=dst)
    s3.put_bucket_logging(Bucket=src, BucketLoggingStatus=cfg)
    assert s3.get_bucket_logging(Bucket=src)["LoggingEnabled"] == {"TargetBucket": dst, "TargetPrefix": "logs/"}

    s3.put_bucket_logging(Bucket=src, BucketLoggingStatus={})
    assert "LoggingEnabled" not in s3.get_bucket_logging(Bucket=src)


def test_put_bucket_logging_missing_source(s3):
    assert code(s3.put_bucket_logging, Bucket="nope-" + uuid.uuid4().hex[:10],
                BucketLoggingStatus={}) == "NoSuchBucket"
