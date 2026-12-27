# verifies(L2): aws/s3: PutBucketAbac, GetBucketAbac
# verifies(L1): aws/s3: CreateBucketMetadataConfiguration, GetBucketMetadataConfiguration, DeleteBucketMetadataConfiguration
# verifies(L1): aws/s3: UpdateBucketMetadataJournalTableConfiguration, UpdateBucketMetadataInventoryTableConfiguration, UpdateBucketMetadataAnnotationTableConfiguration
import json

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start


def client(url, name, key="test", secret="test"):
    return boto3.client(name, endpoint_url=url, region_name="us-east-1", aws_access_key_id=key,
                        aws_secret_access_key=secret, config=Config(s3={"addressing_style": "path"}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def needs(s3, operation):
    if not hasattr(s3, operation):
        pytest.skip(f"this boto3 has no {operation}")


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


@pytest.mark.parametrize("key", ["aws:ResourceTag/team", "s3:BucketTag/team"])
def test_bucket_tags_decide_access_only_with_abac(enforced, key):
    admin = client(enforced, "s3")
    needs(admin, "put_bucket_abac")
    iam = client(enforced, "iam")
    name = "abac-" + key.split(":")[0]
    admin.create_bucket(Bucket=name)
    admin.put_object(Bucket=name, Key="k", Body=b"v")
    admin.put_bucket_tagging(Bucket=name, Tagging={"TagSet": [{"Key": "team", "Value": "red"}]})
    iam.create_user(UserName=name)
    iam.put_user_policy(UserName=name, PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [
            {"Effect": "Allow", "Action": "s3:GetObject", "Resource": "*",
             "Condition": {"StringEquals": {key: "red"}}}]}))
    access = iam.create_access_key(UserName=name)["AccessKey"]
    user = client(enforced, "s3", access["AccessKeyId"], access["SecretAccessKey"])
    read = lambda: user.get_object(Bucket=name, Key="k")["Body"].read()

    assert admin.get_bucket_abac(Bucket=name)["AbacStatus"] == {"Status": "Disabled"}
    assert code(read) == "AccessDenied"
    admin.put_bucket_abac(Bucket=name, AbacStatus={"Status": "Enabled"})
    assert admin.get_bucket_abac(Bucket=name)["AbacStatus"] == {"Status": "Enabled"}
    assert read() == b"v"

    # With ABAC on, tags change through S3 Control only.
    assert code(admin.put_bucket_tagging, Bucket=name, Tagging={"TagSet": []}) == "InvalidRequest"
    assert code(admin.delete_bucket_tagging, Bucket=name) == "InvalidRequest"
    s3control = boto3.client("s3control", endpoint_url=enforced, region_name="us-east-1",
                             aws_access_key_id="test", aws_secret_access_key="test")

    # The endpoint rules prefix the host with the account ID; the emulator is at plain localhost.
    def unprefix(request, **_):
        request.url = request.url.replace("//000000000000.", "//", 1)

    s3control.meta.events.register("before-send.s3-control", unprefix)
    s3control.tag_resource(AccountId="000000000000", ResourceArn=f"arn:aws:s3:::{name}",
                           Tags=[{"Key": "team", "Value": "blue"}])
    assert code(read) == "AccessDenied"
    admin.put_bucket_abac(Bucket=name, AbacStatus={"Status": "Disabled"})
    admin.delete_bucket_tagging(Bucket=name)


def test_metadata_configuration(sandbox):
    url, sb = sandbox
    s3 = client(url, "s3", sb["access_key"], "x")
    needs(s3, "create_bucket_metadata_configuration")
    s3.create_bucket(Bucket="meta")
    assert code(s3.get_bucket_metadata_configuration, Bucket="meta") == "MetadataConfigurationNotFound"
    journal = {"RecordExpiration": {"Expiration": "DISABLED"}}
    assert code(s3.create_bucket_metadata_configuration, Bucket="meta", MetadataConfiguration={
        "JournalTableConfiguration": {"RecordExpiration": {"Expiration": "ENABLED", "Days": 1}}}) == "InvalidArgument"
    s3.create_bucket_metadata_configuration(Bucket="meta", MetadataConfiguration={
        "JournalTableConfiguration": journal,
        "InventoryTableConfiguration": {"ConfigurationState": "DISABLED"}})
    assert code(s3.create_bucket_metadata_configuration, Bucket="meta", MetadataConfiguration={
        "JournalTableConfiguration": journal}) == "MetadataConfigurationAlreadyExists"

    def config():
        got = s3.get_bucket_metadata_configuration(Bucket="meta")
        return got["GetBucketMetadataConfigurationResult"]["MetadataConfigurationResult"]

    got = config()
    assert got["DestinationResult"]["TableNamespace"] == "b_meta"
    assert got["JournalTableConfigurationResult"]["TableStatus"] == "ACTIVE"
    assert got["JournalTableConfigurationResult"]["RecordExpiration"] == {"Expiration": "DISABLED"}
    assert got["InventoryTableConfigurationResult"] == {"ConfigurationState": "DISABLED"}

    s3.update_bucket_metadata_journal_table_configuration(Bucket="meta", JournalTableConfiguration={
        "RecordExpiration": {"Expiration": "ENABLED", "Days": 30}})
    s3.update_bucket_metadata_inventory_table_configuration(Bucket="meta", InventoryTableConfiguration={
        "ConfigurationState": "ENABLED"})
    got = config()
    assert got["JournalTableConfigurationResult"]["RecordExpiration"] == {"Expiration": "ENABLED", "Days": 30}
    assert got["InventoryTableConfigurationResult"]["TableStatus"] == "ACTIVE"
    if hasattr(s3, "update_bucket_metadata_annotation_table_configuration"):
        s3.update_bucket_metadata_annotation_table_configuration(
            Bucket="meta", AnnotationTableConfiguration={"ConfigurationState": "DISABLED"})
        assert config()["AnnotationTableConfigurationResult"]["ConfigurationState"] == "DISABLED"
    s3.delete_bucket_metadata_configuration(Bucket="meta")
    assert code(s3.delete_bucket_metadata_configuration, Bucket="meta") == "MetadataConfigurationNotFound"
