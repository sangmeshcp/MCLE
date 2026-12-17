# verifies(L2): aws/s3: CreateBucket, HeadBucket, ListBuckets, DeleteBucket, GetBucketLocation
# verifies(L2): aws/s3: GetBucketAcl, PutBucketAcl
# verifies(L2): aws/s3: GetBucketPolicy, PutBucketPolicy, DeleteBucketPolicy
# verifies(L2): aws/s3: GetBucketTagging, PutBucketTagging, DeleteBucketTagging
# verifies(L2): aws/s3: GetBucketVersioning, PutBucketVersioning
# verifies(L2): aws/s3: GetPublicAccessBlock, PutPublicAccessBlock, DeletePublicAccessBlock
import json

import boto3
import pytest
from botocore.exceptions import ClientError

from conftest import start


@pytest.fixture(scope="module")
def s3():
    for url in start():
        yield boto3.client("s3", endpoint_url=url, region_name="us-east-1",
                           aws_access_key_id="AKIAMCLE", aws_secret_access_key="secret")


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def test_bucket_lifecycle(s3):
    s3.create_bucket(Bucket="core-a")
    s3.head_bucket(Bucket="core-a")
    assert "core-a" in [b["Name"] for b in s3.list_buckets()["Buckets"]]
    assert code(s3.create_bucket, Bucket="core-a") == "BucketAlreadyOwnedByYou"
    assert code(s3.head_bucket, Bucket="core-missing") == "404"
    assert code(s3.create_bucket, Bucket="X") == "InvalidBucketName"

    s3.put_object(Bucket="core-a", Key="k", Body=b"x")
    assert code(s3.delete_bucket, Bucket="core-a") == "BucketNotEmpty"
    s3.delete_object(Bucket="core-a", Key="k")
    s3.delete_bucket(Bucket="core-a")
    assert "core-a" not in [b["Name"] for b in s3.list_buckets()["Buckets"]]
    assert code(s3.delete_bucket, Bucket="core-a") == "NoSuchBucket"
    assert code(s3.head_bucket, Bucket="core-a") == "404"


def test_location(s3):
    s3.create_bucket(Bucket="core-loc")
    assert s3.get_bucket_location(Bucket="core-loc")["LocationConstraint"] in (None, "")
    s3w = boto3.client("s3", endpoint_url=s3.meta.endpoint_url, region_name="eu-west-1",
                       aws_access_key_id="AKIAMCLE", aws_secret_access_key="secret")
    s3w.create_bucket(Bucket="core-loc-eu", CreateBucketConfiguration={"LocationConstraint": "eu-west-1"})
    assert s3w.get_bucket_location(Bucket="core-loc-eu")["LocationConstraint"] == "eu-west-1"
    assert code(s3.get_bucket_location, Bucket="core-nope") == "NoSuchBucket"


def test_acl(s3):
    s3.create_bucket(Bucket="core-acl")
    acl = s3.get_bucket_acl(Bucket="core-acl")
    assert acl["Owner"]["ID"] and acl["Grants"][0]["Permission"] == "FULL_CONTROL"
    s3.put_bucket_acl(Bucket="core-acl", ACL="public-read")
    grants = s3.get_bucket_acl(Bucket="core-acl")["Grants"]
    assert any(g["Grantee"].get("URI", "").endswith("/global/AllUsers") and g["Permission"] == "READ" for g in grants)
    assert code(s3.get_bucket_acl, Bucket="core-nope") == "NoSuchBucket"
    assert code(s3.put_bucket_acl, Bucket="core-nope", ACL="private") == "NoSuchBucket"


def test_policy(s3):
    s3.create_bucket(Bucket="core-pol")
    assert code(s3.get_bucket_policy, Bucket="core-pol") == "NoSuchBucketPolicy"
    doc = {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": "*",
           "Action": "s3:GetObject", "Resource": "arn:aws:s3:::core-pol/*"}]}
    s3.put_bucket_policy(Bucket="core-pol", Policy=json.dumps(doc))
    assert json.loads(s3.get_bucket_policy(Bucket="core-pol")["Policy"]) == doc
    s3.delete_bucket_policy(Bucket="core-pol")
    assert code(s3.get_bucket_policy, Bucket="core-pol") == "NoSuchBucketPolicy"
    assert code(s3.put_bucket_policy, Bucket="core-nope", Policy=json.dumps(doc)) == "NoSuchBucket"
    assert code(s3.get_bucket_policy, Bucket="core-nope") == "NoSuchBucket"


def test_tagging(s3):
    s3.create_bucket(Bucket="core-tag")
    assert code(s3.get_bucket_tagging, Bucket="core-tag") == "NoSuchTagSet"
    s3.put_bucket_tagging(Bucket="core-tag", Tagging={"TagSet": [{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}]})
    tags = s3.get_bucket_tagging(Bucket="core-tag")["TagSet"]
    assert sorted((t["Key"], t["Value"]) for t in tags) == [("a", "1"), ("b", "2")]
    s3.put_bucket_tagging(Bucket="core-tag", Tagging={"TagSet": [{"Key": "c", "Value": "3"}]})
    assert [(t["Key"], t["Value"]) for t in s3.get_bucket_tagging(Bucket="core-tag")["TagSet"]] == [("c", "3")]
    s3.delete_bucket_tagging(Bucket="core-tag")
    assert code(s3.get_bucket_tagging, Bucket="core-tag") == "NoSuchTagSet"
    assert code(s3.get_bucket_tagging, Bucket="core-nope") == "NoSuchBucket"


def test_versioning(s3):
    s3.create_bucket(Bucket="core-ver")
    assert "Status" not in s3.get_bucket_versioning(Bucket="core-ver")
    s3.put_bucket_versioning(Bucket="core-ver", VersioningConfiguration={"Status": "Enabled"})
    assert s3.get_bucket_versioning(Bucket="core-ver")["Status"] == "Enabled"
    v1 = s3.put_object(Bucket="core-ver", Key="k", Body=b"1")["VersionId"]
    v2 = s3.put_object(Bucket="core-ver", Key="k", Body=b"2")["VersionId"]
    assert v1 != v2
    s3.put_bucket_versioning(Bucket="core-ver", VersioningConfiguration={"Status": "Suspended"})
    assert s3.get_bucket_versioning(Bucket="core-ver")["Status"] == "Suspended"
    assert code(s3.get_bucket_versioning, Bucket="core-nope") == "NoSuchBucket"
    assert code(s3.put_bucket_versioning, Bucket="core-nope", VersioningConfiguration={"Status": "Enabled"}) == "NoSuchBucket"


def test_public_access_block(s3):
    s3.create_bucket(Bucket="core-pab")
    assert code(s3.get_public_access_block, Bucket="core-pab") == "NoSuchPublicAccessBlockConfiguration"
    s3.put_public_access_block(Bucket="core-pab", PublicAccessBlockConfiguration={
        "BlockPublicAcls": True, "IgnorePublicAcls": True, "BlockPublicPolicy": False, "RestrictPublicBuckets": False})
    cfg = s3.get_public_access_block(Bucket="core-pab")["PublicAccessBlockConfiguration"]
    assert cfg == {"BlockPublicAcls": True, "IgnorePublicAcls": True, "BlockPublicPolicy": False, "RestrictPublicBuckets": False}
    s3.delete_public_access_block(Bucket="core-pab")
    assert code(s3.get_public_access_block, Bucket="core-pab") == "NoSuchPublicAccessBlockConfiguration"
    assert code(s3.get_public_access_block, Bucket="core-nope") == "NoSuchBucket"
