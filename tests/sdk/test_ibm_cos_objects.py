# verifies(L2): ibm/cos: put_object, get_object, head_object, delete_object, delete_objects, list_objects, list_object_versions
# verifies(L2): ibm/cos: get_object_tagging, put_object_tagging, delete_object_tagging
# verifies(L2): ibm/cos: create_multipart_upload, upload_part, complete_multipart_upload, abort_multipart_upload, list_parts, list_multipart_uploads
import hashlib
import io

import ibm_boto3
import pytest
from ibm_botocore.client import Config
from ibm_botocore.exceptions import ClientError
from ibm_platform_services import ResourceControllerV2
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator

MB = 1024 * 1024
COS = "http://s3.us-south.cloud-object-storage.appdomain.cloud"


@pytest.fixture
def cos(mcle):
    rc = ResourceControllerV2(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    rc.set_service_url(mcle)
    crn = rc.create_resource_instance(
        name="cos", target="crn:v1:bluemix:public:globalcatalog::::deployment:cloud-object-storage-standard-global",
        resource_group="rg1", resource_plan_id="standard").get_result()["id"]
    # HMAC credentials; the emulator is the HTTP proxy, so requests keep the COS host name.
    client = ibm_boto3.client("s3", endpoint_url=COS, aws_access_key_id="hmac", aws_secret_access_key="x",
                              config=Config(proxies={"http": mcle}, signature_version="s3v4"))
    client.meta.events.register("before-call.s3.CreateBucket",
                                lambda params, **_: params["headers"].__setitem__("ibm-service-instance-id", crn))
    return client


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def status(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["ResponseMetadata"]["HTTPStatusCode"]


def test_objects_ranges_conditions_and_listing(cos):
    cos.create_bucket(Bucket="cos-data")
    etag = cos.put_object(Bucket="cos-data", Key="a/1.txt", Body=b"0123456789", ContentType="text/plain",
                          Metadata={"owner": "me"})["ETag"]
    assert etag == '"%s"' % hashlib.md5(b"0123456789").hexdigest()
    got = cos.get_object(Bucket="cos-data", Key="a/1.txt", Range="bytes=2-4")
    assert got["Body"].read() == b"234" and got["ResponseMetadata"]["HTTPStatusCode"] == 206
    head = cos.head_object(Bucket="cos-data", Key="a/1.txt")
    assert head["ContentLength"] == 10 and head["Metadata"] == {"owner": "me"}
    assert status(cos.get_object, Bucket="cos-data", Key="a/1.txt", IfNoneMatch=etag) == 304
    assert code(cos.get_object, Bucket="cos-data", Key="a/1.txt", IfMatch='"x"') == "PreconditionFailed"
    assert code(cos.get_object, Bucket="cos-data", Key="missing") == "NoSuchKey"

    cos.copy_object(Bucket="cos-data", Key="a/2.txt", CopySource="cos-data/a/1.txt")
    cos.put_object(Bucket="cos-data", Key="top", Body=b"t")
    cos.put_object_tagging(Bucket="cos-data", Key="top", Tagging={"TagSet": [{"Key": "k", "Value": "v"}]})
    assert cos.get_object_tagging(Bucket="cos-data", Key="top")["TagSet"] == [{"Key": "k", "Value": "v"}]
    cos.delete_object_tagging(Bucket="cos-data", Key="top")
    assert cos.get_object_tagging(Bucket="cos-data", Key="top")["TagSet"] == []

    listed = cos.list_objects(Bucket="cos-data", Delimiter="/")
    assert [o["Key"] for o in listed["Contents"]] == ["top"]
    assert listed["CommonPrefixes"] == [{"Prefix": "a/"}]
    v2 = cos.list_objects_v2(Bucket="cos-data", Prefix="a/", MaxKeys=1)
    assert v2["IsTruncated"] and [o["Key"] for o in v2["Contents"]] == ["a/1.txt"]

    assert code(cos.delete_bucket, Bucket="cos-data") == "BucketNotEmpty"
    gone = cos.delete_objects(Bucket="cos-data", Delete={"Objects": [{"Key": "a/1.txt"}, {"Key": "a/2.txt"}]})
    assert sorted(d["Key"] for d in gone["Deleted"]) == ["a/1.txt", "a/2.txt"]
    cos.delete_object(Bucket="cos-data", Key="top")
    cos.delete_bucket(Bucket="cos-data")


def test_versions(cos):
    cos.create_bucket(Bucket="cos-ver")
    cos.put_bucket_versioning(Bucket="cos-ver", VersioningConfiguration={"Status": "Enabled"})
    v1 = cos.put_object(Bucket="cos-ver", Key="k", Body=b"one")["VersionId"]
    v2 = cos.put_object(Bucket="cos-ver", Key="k", Body=b"two")["VersionId"]
    assert cos.get_object(Bucket="cos-ver", Key="k", VersionId=v1)["Body"].read() == b"one"
    marker = cos.delete_object(Bucket="cos-ver", Key="k")
    assert marker["DeleteMarker"] is True
    assert code(cos.get_object, Bucket="cos-ver", Key="k") == "NoSuchKey"
    versions = cos.list_object_versions(Bucket="cos-ver")
    assert [v["VersionId"] for v in versions["Versions"]] == [v2, v1]
    assert versions["DeleteMarkers"][0]["VersionId"] == marker["VersionId"]


def test_multipart(cos):
    cos.create_bucket(Bucket="cos-mp")
    up = cos.create_multipart_upload(Bucket="cos-mp", Key="big")["UploadId"]
    p1, p2 = b"a" * (5 * MB), b"b" * 10
    e1 = cos.upload_part(Bucket="cos-mp", Key="big", UploadId=up, PartNumber=1, Body=p1)["ETag"]
    e2 = cos.upload_part(Bucket="cos-mp", Key="big", UploadId=up, PartNumber=2, Body=p2)["ETag"]
    assert [u["UploadId"] for u in cos.list_multipart_uploads(Bucket="cos-mp")["Uploads"]] == [up]
    assert [p["Size"] for p in cos.list_parts(Bucket="cos-mp", Key="big", UploadId=up)["Parts"]] == [5 * MB, 10]
    done = cos.complete_multipart_upload(Bucket="cos-mp", Key="big", UploadId=up,
                                         MultipartUpload={"Parts": [{"PartNumber": 1, "ETag": e1}, {"PartNumber": 2, "ETag": e2}]})
    assert done["ETag"].endswith('-2"')
    assert cos.head_object(Bucket="cos-mp", Key="big")["ContentLength"] == 5 * MB + 10

    other = cos.create_multipart_upload(Bucket="cos-mp", Key="tmp")["UploadId"]
    cos.abort_multipart_upload(Bucket="cos-mp", Key="tmp", UploadId=other)
    assert code(cos.list_parts, Bucket="cos-mp", Key="tmp", UploadId=other) == "NoSuchUpload"

    from ibm_boto3.s3.transfer import TransferConfig
    blob = bytes(range(256)) * (24 * 1024)
    cfg = TransferConfig(multipart_threshold=5 * MB, multipart_chunksize=5 * MB)
    cos.upload_fileobj(io.BytesIO(blob), "cos-mp", "managed", Config=cfg)
    out = io.BytesIO()
    cos.download_fileobj("cos-mp", "managed", out, Config=cfg)
    assert out.getvalue() == blob
