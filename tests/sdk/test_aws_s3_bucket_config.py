# verifies(L2): aws/s3: GetBucketEncryption, PutBucketEncryption, DeleteBucketEncryption
# verifies(L2): aws/s3: GetBucketCors, PutBucketCors, DeleteBucketCors
# verifies(L2): aws/s3: GetBucketWebsite, PutBucketWebsite, DeleteBucketWebsite
# verifies(L2): aws/s3: GetBucketReplication, PutBucketReplication, DeleteBucketReplication
# verifies(L2): aws/s3: GetObjectLockConfiguration, PutObjectLockConfiguration
# verifies(L2): aws/s3: GetBucketAccelerateConfiguration, PutBucketAccelerateConfiguration
# verifies(L2): aws/s3: GetBucketRequestPayment, PutBucketRequestPayment, GetBucketLogging
# verifies(L2): aws/s3: GetBucketOwnershipControls, PutBucketOwnershipControls, DeleteBucketOwnershipControls
# verifies(L2): aws/s3: PutBucketMetricsConfiguration, GetBucketMetricsConfiguration
# verifies(L2): aws/s3: ListBucketMetricsConfigurations, DeleteBucketMetricsConfiguration
import uuid

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def s3(sandbox):
    url, sb = sandbox
    return boto3.client("s3", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


@pytest.fixture
def bucket(s3):
    name = "cfg-" + uuid.uuid4().hex[:10]
    s3.create_bucket(Bucket=name)
    return name


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def test_encryption(s3, bucket):
    assert code(s3.get_bucket_encryption, Bucket="nope-" + bucket) == "NoSuchBucket"
    rules = [{"ApplyServerSideEncryptionByDefault": {"SSEAlgorithm": "aws:kms", "KMSMasterKeyID": "alias/k"},
              "BucketKeyEnabled": True}]
    s3.put_bucket_encryption(Bucket=bucket, ServerSideEncryptionConfiguration={"Rules": rules})
    got = s3.get_bucket_encryption(Bucket=bucket)["ServerSideEncryptionConfiguration"]["Rules"]
    assert got == rules
    s3.delete_bucket_encryption(Bucket=bucket)
    default = s3.get_bucket_encryption(Bucket=bucket)["ServerSideEncryptionConfiguration"]["Rules"]
    assert default[0]["ApplyServerSideEncryptionByDefault"] == {"SSEAlgorithm": "AES256"}
    assert code(s3.put_bucket_encryption, Bucket="nope-" + bucket,
                ServerSideEncryptionConfiguration={"Rules": rules}) == "NoSuchBucket"


def test_cors(s3, bucket):
    assert code(s3.get_bucket_cors, Bucket=bucket) == "NoSuchCORSConfiguration"
    rules = [{"AllowedMethods": ["GET", "PUT"], "AllowedOrigins": ["https://a.example"],
              "AllowedHeaders": ["*"], "ExposeHeaders": ["ETag"], "MaxAgeSeconds": 300, "ID": "r1"},
             {"AllowedMethods": ["HEAD"], "AllowedOrigins": ["*"]}]
    s3.put_bucket_cors(Bucket=bucket, CORSConfiguration={"CORSRules": rules})
    got = s3.get_bucket_cors(Bucket=bucket)["CORSRules"]
    assert [r["AllowedMethods"] for r in got] == [["GET", "PUT"], ["HEAD"]]
    assert got[0]["AllowedOrigins"] == ["https://a.example"] and got[0]["MaxAgeSeconds"] == 300
    assert got[0]["ExposeHeaders"] == ["ETag"] and got[0]["ID"] == "r1"
    s3.put_bucket_cors(Bucket=bucket, CORSConfiguration={"CORSRules": rules[1:]})
    assert len(s3.get_bucket_cors(Bucket=bucket)["CORSRules"]) == 1
    s3.delete_bucket_cors(Bucket=bucket)
    assert code(s3.get_bucket_cors, Bucket=bucket) == "NoSuchCORSConfiguration"
    assert code(s3.get_bucket_cors, Bucket="nope-" + bucket) == "NoSuchBucket"


def test_website(s3, bucket):
    assert code(s3.get_bucket_website, Bucket=bucket) == "NoSuchWebsiteConfiguration"
    s3.put_bucket_website(Bucket=bucket, WebsiteConfiguration={
        "IndexDocument": {"Suffix": "index.html"}, "ErrorDocument": {"Key": "err.html"},
        "RoutingRules": [{"Condition": {"HttpErrorCodeReturnedEquals": "404"},
                          "Redirect": {"ReplaceKeyWith": "x.html"}}]})
    got = s3.get_bucket_website(Bucket=bucket)
    assert got["IndexDocument"] == {"Suffix": "index.html"} and got["ErrorDocument"] == {"Key": "err.html"}
    assert got["RoutingRules"][0]["Redirect"]["ReplaceKeyWith"] == "x.html"
    s3.put_bucket_website(Bucket=bucket, WebsiteConfiguration={
        "RedirectAllRequestsTo": {"HostName": "example.com", "Protocol": "https"}})
    got = s3.get_bucket_website(Bucket=bucket)
    assert got["RedirectAllRequestsTo"] == {"HostName": "example.com", "Protocol": "https"}
    assert "IndexDocument" not in got
    s3.delete_bucket_website(Bucket=bucket)
    assert code(s3.get_bucket_website, Bucket=bucket) == "NoSuchWebsiteConfiguration"


REPL = {"Role": "arn:aws:iam::000000000000:role/repl", "Rules": [{
    "ID": "all", "Status": "Enabled", "Priority": 1, "Filter": {"Prefix": "logs/"},
    "DeleteMarkerReplication": {"Status": "Disabled"},
    "Destination": {"Bucket": "arn:aws:s3:::dest-bucket", "StorageClass": "STANDARD_IA"}}]}


def test_replication(s3, bucket):
    assert code(s3.get_bucket_replication, Bucket=bucket) == "ReplicationConfigurationNotFoundError"
    assert code(s3.put_bucket_replication, Bucket=bucket, ReplicationConfiguration=REPL) == "InvalidRequest"
    s3.put_bucket_versioning(Bucket=bucket, VersioningConfiguration={"Status": "Enabled"})
    s3.put_bucket_replication(Bucket=bucket, ReplicationConfiguration=REPL)
    got = s3.get_bucket_replication(Bucket=bucket)["ReplicationConfiguration"]
    assert got["Role"] == REPL["Role"]
    r = got["Rules"][0]
    assert r["ID"] == "all" and r["Status"] == "Enabled" and r["Priority"] == 1
    assert r["Filter"] == {"Prefix": "logs/"}
    assert r["Destination"] == {"Bucket": "arn:aws:s3:::dest-bucket", "StorageClass": "STANDARD_IA"}
    s3.delete_bucket_replication(Bucket=bucket)
    assert code(s3.get_bucket_replication, Bucket=bucket) == "ReplicationConfigurationNotFoundError"


def test_object_lock(s3, bucket):
    assert code(s3.get_object_lock_configuration, Bucket=bucket) == "ObjectLockConfigurationNotFoundError"
    cfg = {"ObjectLockEnabled": "Enabled",
           "Rule": {"DefaultRetention": {"Mode": "GOVERNANCE", "Days": 3}}}
    assert code(s3.put_object_lock_configuration, Bucket=bucket, ObjectLockConfiguration=cfg) == "InvalidBucketState"
    s3.put_bucket_versioning(Bucket=bucket, VersioningConfiguration={"Status": "Enabled"})
    s3.put_object_lock_configuration(Bucket=bucket, ObjectLockConfiguration=cfg)
    assert s3.get_object_lock_configuration(Bucket=bucket)["ObjectLockConfiguration"] == cfg
    assert code(s3.put_object_lock_configuration, Bucket="nope-" + bucket, ObjectLockConfiguration=cfg) == "NoSuchBucket"


def test_object_lock_bucket_created_with_lock(s3, bucket):
    locked = bucket + "-lock"
    s3.create_bucket(Bucket=locked, ObjectLockEnabledForBucket=True)
    assert s3.get_bucket_versioning(Bucket=locked)["Status"] == "Enabled"
    cfg = {"ObjectLockEnabled": "Enabled", "Rule": {"DefaultRetention": {"Mode": "COMPLIANCE", "Days": 1}}}
    s3.put_object_lock_configuration(Bucket=locked, ObjectLockConfiguration=cfg)
    assert s3.get_object_lock_configuration(Bucket=locked)["ObjectLockConfiguration"] == cfg


def test_accelerate_payment_logging(s3, bucket):
    assert "Status" not in s3.get_bucket_accelerate_configuration(Bucket=bucket)
    s3.put_bucket_accelerate_configuration(Bucket=bucket, AccelerateConfiguration={"Status": "Enabled"})
    assert s3.get_bucket_accelerate_configuration(Bucket=bucket)["Status"] == "Enabled"
    s3.put_bucket_accelerate_configuration(Bucket=bucket, AccelerateConfiguration={"Status": "Suspended"})
    assert s3.get_bucket_accelerate_configuration(Bucket=bucket)["Status"] == "Suspended"

    assert s3.get_bucket_request_payment(Bucket=bucket)["Payer"] == "BucketOwner"
    s3.put_bucket_request_payment(Bucket=bucket, RequestPaymentConfiguration={"Payer": "Requester"})
    assert s3.get_bucket_request_payment(Bucket=bucket)["Payer"] == "Requester"

    assert "LoggingEnabled" not in s3.get_bucket_logging(Bucket=bucket)
    s3.create_bucket(Bucket="logs-bucket")
    s3.put_bucket_logging(Bucket=bucket, BucketLoggingStatus={"LoggingEnabled": {
        "TargetBucket": "logs-bucket", "TargetPrefix": "access/"}})
    assert s3.get_bucket_logging(Bucket=bucket)["LoggingEnabled"] == {
        "TargetBucket": "logs-bucket", "TargetPrefix": "access/"}
    s3.put_bucket_logging(Bucket=bucket, BucketLoggingStatus={})
    assert "LoggingEnabled" not in s3.get_bucket_logging(Bucket=bucket)
    assert code(s3.get_bucket_logging, Bucket="nope-" + bucket) == "NoSuchBucket"


def test_ownership_controls(s3, bucket):
    assert code(s3.get_bucket_ownership_controls, Bucket=bucket) == "OwnershipControlsNotFoundError"
    s3.put_bucket_ownership_controls(Bucket=bucket, OwnershipControls={
        "Rules": [{"ObjectOwnership": "BucketOwnerEnforced"}]})
    got = s3.get_bucket_ownership_controls(Bucket=bucket)["OwnershipControls"]
    assert got["Rules"] == [{"ObjectOwnership": "BucketOwnerEnforced"}]
    s3.put_bucket_ownership_controls(Bucket=bucket, OwnershipControls={
        "Rules": [{"ObjectOwnership": "BucketOwnerPreferred"}]})
    assert s3.get_bucket_ownership_controls(Bucket=bucket)["OwnershipControls"]["Rules"] == [
        {"ObjectOwnership": "BucketOwnerPreferred"}]
    s3.delete_bucket_ownership_controls(Bucket=bucket)
    assert code(s3.get_bucket_ownership_controls, Bucket=bucket) == "OwnershipControlsNotFoundError"


def test_metrics_configurations(s3, bucket):
    assert s3.list_bucket_metrics_configurations(Bucket=bucket).get("MetricsConfigurationList", []) == []
    assert code(s3.get_bucket_metrics_configuration, Bucket=bucket, Id="m1") == "NoSuchConfiguration"
    for i in ("m2", "m1", "m3"):
        s3.put_bucket_metrics_configuration(Bucket=bucket, Id=i, MetricsConfiguration={
            "Id": i, "Filter": {"Prefix": "p-" + i}})
    got = s3.get_bucket_metrics_configuration(Bucket=bucket, Id="m1")["MetricsConfiguration"]
    assert got == {"Id": "m1", "Filter": {"Prefix": "p-m1"}}
    listed = s3.list_bucket_metrics_configurations(Bucket=bucket)
    assert sorted(c["Id"] for c in listed["MetricsConfigurationList"]) == ["m1", "m2", "m3"]
    assert listed["IsTruncated"] is False
    s3.put_bucket_metrics_configuration(Bucket=bucket, Id="m1", MetricsConfiguration={"Id": "m1"})
    assert s3.get_bucket_metrics_configuration(Bucket=bucket, Id="m1")["MetricsConfiguration"] == {"Id": "m1"}
    s3.delete_bucket_metrics_configuration(Bucket=bucket, Id="m2")
    assert code(s3.delete_bucket_metrics_configuration, Bucket=bucket, Id="m2") == "NoSuchConfiguration"
    assert sorted(c["Id"] for c in s3.list_bucket_metrics_configurations(Bucket=bucket)["MetricsConfigurationList"]) == ["m1", "m3"]
