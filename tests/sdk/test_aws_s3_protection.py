# verifies(L2): aws/s3: PutObjectRetention, GetObjectRetention, PutObjectLegalHold, GetObjectLegalHold, PutObjectAcl, GetObjectAcl
# verifies(L2): aws/s3: GetObjectAttributes, RestoreObject, RenameObject, GetBucketPolicyStatus
# verifies(L2): aws/s3: CheckBypassGovernance, CheckPutObjectRetention, CheckPutObjectLegalHold
import datetime as dt
import json

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def clients(sandbox, **config):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    return boto3.client("s3", config=Config(**config) if config else None, **kw), kw


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


def later(days):
    return dt.datetime.now(dt.timezone.utc).replace(microsecond=0) + dt.timedelta(days=days)


def test_object_lock(sandbox):
    s3, _ = clients(sandbox)
    s3.create_bucket(Bucket="locked", ObjectLockEnabledForBucket=True)
    assert s3.get_object_lock_configuration(Bucket="locked")["ObjectLockConfiguration"]["ObjectLockEnabled"] == "Enabled"
    assert code(lambda: s3.put_bucket_versioning(Bucket="locked", VersioningConfiguration={"Status": "Suspended"})) == "InvalidBucketState"
    v = s3.put_object(Bucket="locked", Key="a", Body=b"x")["VersionId"]
    assert code(lambda: s3.get_object_retention(Bucket="locked", Key="a")) == "NoSuchObjectLockConfiguration"

    s3.put_object_retention(Bucket="locked", Key="a", Retention={"Mode": "GOVERNANCE", "RetainUntilDate": later(10)})
    r = s3.get_object_retention(Bucket="locked", Key="a")["Retention"]
    assert r["Mode"] == "GOVERNANCE" and r["RetainUntilDate"] > later(9)
    assert s3.head_object(Bucket="locked", Key="a").get("ResponseMetadata")
    assert code(lambda: s3.delete_object(Bucket="locked", Key="a", VersionId=v)) == "AccessDenied"
    errors = s3.delete_objects(Bucket="locked", Delete={"Objects": [{"Key": "a", "VersionId": v}]})["Errors"]
    assert errors[0]["Code"] == "AccessDenied"
    shorter = {"Mode": "GOVERNANCE", "RetainUntilDate": later(1)}
    assert code(lambda: s3.put_object_retention(Bucket="locked", Key="a", Retention=shorter)) == "AccessDenied"
    s3.put_object_retention(Bucket="locked", Key="a", Retention=shorter, BypassGovernanceRetention=True)

    s3.put_object_legal_hold(Bucket="locked", Key="a", LegalHold={"Status": "ON"})
    assert s3.get_object_legal_hold(Bucket="locked", Key="a")["LegalHold"]["Status"] == "ON"
    assert code(lambda: s3.delete_object(Bucket="locked", Key="a", VersionId=v, BypassGovernanceRetention=True)) == "AccessDenied"
    s3.put_object_legal_hold(Bucket="locked", Key="a", LegalHold={"Status": "OFF"})
    # Without a version the delete only adds a marker.
    assert s3.delete_object(Bucket="locked", Key="a")["DeleteMarker"]
    s3.delete_object(Bucket="locked", Key="a", VersionId=v, BypassGovernanceRetention=True)

    s3.put_object_lock_configuration(Bucket="locked", ObjectLockConfiguration={
        "ObjectLockEnabled": "Enabled", "Rule": {"DefaultRetention": {"Mode": "COMPLIANCE", "Days": 2}}})
    v = s3.put_object(Bucket="locked", Key="b", Body=b"y")["VersionId"]
    assert s3.get_object_retention(Bucket="locked", Key="b")["Retention"]["Mode"] == "COMPLIANCE"
    assert code(lambda: s3.delete_object(Bucket="locked", Key="b", VersionId=v, BypassGovernanceRetention=True)) == "AccessDenied"
    held = s3.put_object(Bucket="locked", Key="c", Body=b"z", ObjectLockLegalHoldStatus="ON")["VersionId"]
    assert code(lambda: s3.delete_object(Bucket="locked", Key="c", VersionId=held)) == "AccessDenied"

    s3.create_bucket(Bucket="unlocked")
    s3.put_object(Bucket="unlocked", Key="a", Body=b"x")
    hold = lambda: s3.put_object_legal_hold(Bucket="unlocked", Key="a", LegalHold={"Status": "ON"})
    assert code(hold) == "InvalidRequest"


def test_acl_attributes_restore(sandbox):
    s3, _ = clients(sandbox)
    s3.create_bucket(Bucket="things")
    s3.put_object(Bucket="things", Key="a", Body=b"hello", ACL="public-read")
    grants = s3.get_object_acl(Bucket="things", Key="a")["Grants"]
    assert [g["Permission"] for g in grants] == ["FULL_CONTROL", "READ"]
    assert grants[1]["Grantee"]["URI"].endswith("AllUsers")
    s3.put_object_acl(Bucket="things", Key="a", ACL="private")
    assert len(s3.get_object_acl(Bucket="things", Key="a")["Grants"]) == 1

    got = s3.get_object_attributes(Bucket="things", Key="a", ObjectAttributes=["ETag", "ObjectSize", "StorageClass"])
    assert got["ObjectSize"] == 5 and got["StorageClass"] == "STANDARD"
    assert got["ETag"] == "5d41402abc4b2a76b9719d911017c592"

    up = s3.create_multipart_upload(Bucket="things", Key="big")["UploadId"]
    parts = []
    for n, size in ((1, 5 * 1024 * 1024), (2, 10)):
        etag = s3.upload_part(Bucket="things", Key="big", UploadId=up, PartNumber=n, Body=b"a" * size)["ETag"]
        parts.append({"PartNumber": n, "ETag": etag})
    s3.complete_multipart_upload(Bucket="things", Key="big", UploadId=up, MultipartUpload={"Parts": parts})
    got = s3.get_object_attributes(Bucket="things", Key="big", ObjectAttributes=["ObjectParts"], MaxParts=1)
    assert got["ObjectParts"]["TotalPartsCount"] == 2 and got["ObjectParts"]["IsTruncated"]

    s3.put_object(Bucket="things", Key="cold", Body=b"ice", StorageClass="GLACIER")
    assert code(lambda: s3.get_object(Bucket="things", Key="cold")) == "InvalidObjectState"
    assert code(lambda: s3.copy_object(Bucket="things", Key="warm", CopySource="things/cold")) == "InvalidObjectState"
    assert code(lambda: s3.restore_object(Bucket="things", Key="a", RestoreRequest={"Days": 1})) == "InvalidObjectState"
    first = s3.restore_object(Bucket="things", Key="cold", RestoreRequest={"Days": 1})
    assert first["ResponseMetadata"]["HTTPStatusCode"] == 202
    again = s3.restore_object(Bucket="things", Key="cold", RestoreRequest={"Days": 2})
    assert again["ResponseMetadata"]["HTTPStatusCode"] == 200
    got = s3.get_object(Bucket="things", Key="cold")
    assert got["Body"].read() == b"ice" and 'ongoing-request="false"' in got["Restore"]


def test_policy_status_and_rename(sandbox):
    s3, _ = clients(sandbox)
    s3.create_bucket(Bucket="open")
    assert code(lambda: s3.get_bucket_policy_status(Bucket="open")) == "NoSuchBucketPolicy"
    statement = {"Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::open/*"}
    s3.put_bucket_policy(Bucket="open", Policy=json.dumps({"Version": "2012-10-17", "Statement": [statement]}))
    assert s3.get_bucket_policy_status(Bucket="open")["PolicyStatus"]["IsPublic"]
    assert code(lambda: s3.rename_object(Bucket="open", Key="b", RenameSource="a")) == "InvalidRequest"

    express, _ = clients(sandbox, s3={"disable_s3_express_session_auth": True, "addressing_style": "path"})
    bucket = "fast--use1-az4--x-s3"

    # The endpoint rules put a directory bucket in the host name; the emulator is at plain localhost.
    def to_path(request, **_):
        request.url = request.url.replace(f"//{bucket}.", "//", 1).replace("localhost:", "localhost:", 1)
        head, _, tail = request.url.partition("//")
        host, _, rest = tail.partition("/")
        if not rest.startswith(bucket):
            request.url = f"{head}//{host}/{bucket}/{rest}".rstrip("/")

    express.meta.events.register("before-send.s3", to_path)
    express.create_bucket(Bucket=bucket)
    express.put_object(Bucket=bucket, Key="a", Body=b"1")
    express.put_object(Bucket=bucket, Key="b", Body=b"2")
    keep = lambda: express.rename_object(Bucket=bucket, Key="b", RenameSource="a", DestinationIfNoneMatch="*")
    assert code(keep) == "PreconditionFailed"
    express.rename_object(Bucket=bucket, Key="c", RenameSource="a")
    assert express.get_object(Bucket=bucket, Key="c")["Body"].read() == b"1"
    assert code(lambda: express.head_object(Bucket=bucket, Key="a")) == "404"
