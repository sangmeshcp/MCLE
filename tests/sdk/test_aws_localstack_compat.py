# `--compat localstack`: the health document and LocalStack's wildcard hostnames.
import boto3
import pytest
import requests
from botocore.config import Config

from conftest import start

HOST = "localhost.localstack.cloud"


@pytest.fixture(scope="module")
def compat():
    yield from start(env={"MCLE_COMPAT": "localstack"})


def test_health_lists_aws_services(compat):
    body = requests.get(f"{compat}/_localstack/health").json()
    assert body["services"]["s3"] == "available" and body["services"]["sqs"] == "available"
    assert body["edition"] == "community" and body["version"]


def test_health_is_off_by_default(mcle):
    assert requests.get(f"{mcle}/_localstack/health").status_code == 404


def test_virtual_hosted_bucket_under_localstack_hostname(compat):
    # The name resolves publicly to 127.0.0.1; a proxy keeps the test offline.
    s3 = boto3.client("s3", endpoint_url=f"http://s3.{HOST}:4566", region_name="us-east-1",
                      aws_access_key_id="test", aws_secret_access_key="test",
                      config=Config(proxies={"http": compat}, s3={"addressing_style": "virtual"}))
    s3.create_bucket(Bucket="compat-bucket")
    s3.put_object(Bucket="compat-bucket", Key="a/b.txt", Body=b"hi")
    assert s3.get_object(Bucket="compat-bucket", Key="a/b.txt")["Body"].read() == b"hi"
    assert [b["Name"] for b in s3.list_buckets()["Buckets"]] == ["compat-bucket"]
