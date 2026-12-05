# verifies(L2): aws/s3: PutObject, GetObject, HeadObject, CopyObject, DeleteObject, DeleteObjects
# verifies(L2): aws/s3: GetObjectTagging, PutObjectTagging, DeleteObjectTagging, ListObjects, ListObjectsV2, ListObjectVersions
# verifies(L2): aws/s3: CreateMultipartUpload, UploadPart, UploadPartCopy, CompleteMultipartUpload, AbortMultipartUpload
# verifies(L2): aws/s3: ListParts, ListMultipartUploads
import hashlib

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

MB = 1024 * 1024


@pytest.fixture(params=["path", "virtual"])
def s3(sandbox, request):
    url, sb = sandbox
    # Virtual-hosted requests name <bucket>.localhost; routing them through the emulator as an
    # HTTP proxy keeps that Host header without needing it to resolve.
    proxies = {"http": url} if request.param == "virtual" else None
    cfg = Config(s3={"addressing_style": request.param}, proxies=proxies)
    return boto3.client("s3", endpoint_url=url, region_name="us-east-1", config=cfg,
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def status(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["ResponseMetadata"]["HTTPStatusCode"]


def test_ranges_and_conditions(s3):
    s3.create_bucket(Bucket="data")
    put = s3.put_object(Bucket="data", Key="a.txt", Body=b"0123456789", ContentType="text/plain",
                        Metadata={"owner": "me"}, Tagging="env=dev")
    etag = put["ETag"]
    assert etag == '"%s"' % hashlib.md5(b"0123456789").hexdigest()

    got = s3.get_object(Bucket="data", Key="a.txt", Range="bytes=2-4")
    assert got["Body"].read() == b"234"
    assert got["ContentRange"] == "bytes 2-4/10"
    assert got["ResponseMetadata"]["HTTPStatusCode"] == 206
    assert s3.get_object(Bucket="data", Key="a.txt", Range="bytes=-3")["Body"].read() == b"789"
    assert code(s3.get_object, Bucket="data", Key="a.txt", Range="bytes=20-") == "InvalidRange"

    head = s3.head_object(Bucket="data", Key="a.txt")
    assert head["ContentLength"] == 10
    assert head["ContentType"] == "text/plain"
    assert head["Metadata"] == {"owner": "me"}
    assert s3.get_object(Bucket="data", Key="a.txt", IfMatch=etag)["Body"].read() == b"0123456789"
    assert code(s3.get_object, Bucket="data", Key="a.txt", IfMatch='"nope"') == "PreconditionFailed"
    assert status(s3.get_object, Bucket="data", Key="a.txt", IfNoneMatch=etag) == 304
    assert status(s3.head_object, Bucket="data", Key="a.txt", IfNoneMatch=etag) == 304

    # Conditional writes: create-only and compare-and-swap.
    assert code(s3.put_object, Bucket="data", Key="a.txt", Body=b"x", IfNoneMatch="*") == "PreconditionFailed"
    s3.put_object(Bucket="data", Key="b.txt", Body=b"x", IfNoneMatch="*")
    assert code(s3.put_object, Bucket="data", Key="a.txt", Body=b"x", IfMatch='"nope"') == "PreconditionFailed"
    s3.put_object(Bucket="data", Key="a.txt", Body=b"new", IfMatch=etag)

    got = s3.get_object(Bucket="data", Key="a.txt", ResponseContentType="application/json",
                        ResponseContentDisposition="attachment")
    assert got["ContentType"] == "application/json"
    assert got["ContentDisposition"] == "attachment"


def test_tagging_copy_and_listing(s3):
    s3.create_bucket(Bucket="docs")
    s3.put_object(Bucket="docs", Key="src", Body=b"hello", Metadata={"a": "1"}, Tagging="k=v")
    s3.put_object_tagging(Bucket="docs", Key="src", Tagging={"TagSet": [{"Key": "t", "Value": "1"}]})
    assert s3.get_object_tagging(Bucket="docs", Key="src")["TagSet"] == [{"Key": "t", "Value": "1"}]

    s3.copy_object(Bucket="docs", Key="dir/copy", CopySource={"Bucket": "docs", "Key": "src"})
    copied = s3.head_object(Bucket="docs", Key="dir/copy")
    assert copied["Metadata"] == {"a": "1"}
    assert s3.get_object_tagging(Bucket="docs", Key="dir/copy")["TagSet"] == [{"Key": "t", "Value": "1"}]
    s3.copy_object(Bucket="docs", Key="dir/sub/replaced", CopySource="docs/src",
                   MetadataDirective="REPLACE", Metadata={"b": "2"}, TaggingDirective="REPLACE", Tagging="x=y")
    assert s3.head_object(Bucket="docs", Key="dir/sub/replaced")["Metadata"] == {"b": "2"}
    assert code(s3.copy_object, Bucket="docs", Key="src", CopySource="docs/src") == "InvalidRequest"
    assert code(s3.copy_object, Bucket="docs", Key="x", CopySource="docs/src",
                CopySourceIfMatch='"nope"') == "PreconditionFailed"
    s3.delete_object_tagging(Bucket="docs", Key="src")
    assert s3.get_object_tagging(Bucket="docs", Key="src")["TagSet"] == []

    top = s3.list_objects_v2(Bucket="docs", Delimiter="/")
    assert [o["Key"] for o in top["Contents"]] == ["src"]
    assert top["CommonPrefixes"] == [{"Prefix": "dir/"}]
    inner = s3.list_objects_v2(Bucket="docs", Prefix="dir/", Delimiter="/")
    assert [o["Key"] for o in inner["Contents"]] == ["dir/copy"]
    assert inner["CommonPrefixes"] == [{"Prefix": "dir/sub/"}]

    # Paging: one key per page, continuation tokens and V1 markers.
    keys, token = [], None
    while True:
        page = s3.list_objects_v2(Bucket="docs", MaxKeys=1, **({"ContinuationToken": token} if token else {}))
        keys += [o["Key"] for o in page.get("Contents", [])]
        if not page["IsTruncated"]:
            break
        token = page["NextContinuationToken"]
    assert keys == ["dir/copy", "dir/sub/replaced", "src"]
    v1 = s3.list_objects(Bucket="docs", Marker="dir/copy")
    assert [o["Key"] for o in v1["Contents"]] == ["dir/sub/replaced", "src"]
    paginator = s3.get_paginator("list_objects_v2")
    assert sum(len(p.get("Contents", [])) for p in paginator.paginate(Bucket="docs", PaginationConfig={"PageSize": 2})) == 3

    deleted = s3.delete_objects(Bucket="docs", Delete={"Objects": [{"Key": "src"}, {"Key": "dir/copy"}]})
    assert sorted(d["Key"] for d in deleted["Deleted"]) == ["dir/copy", "src"]
    assert code(s3.delete_bucket, Bucket="docs") == "BucketNotEmpty"
    s3.delete_object(Bucket="docs", Key="dir/sub/replaced")
    s3.delete_bucket(Bucket="docs")


def test_versioning(s3):
    s3.create_bucket(Bucket="ver")
    s3.put_bucket_versioning(Bucket="ver", VersioningConfiguration={"Status": "Enabled"})
    v1 = s3.put_object(Bucket="ver", Key="k", Body=b"one")["VersionId"]
    v2 = s3.put_object(Bucket="ver", Key="k", Body=b"two")["VersionId"]
    assert v1 != v2
    assert s3.get_object(Bucket="ver", Key="k")["VersionId"] == v2
    assert s3.get_object(Bucket="ver", Key="k", VersionId=v1)["Body"].read() == b"one"

    marker = s3.delete_object(Bucket="ver", Key="k")
    assert marker["DeleteMarker"] is True
    assert code(s3.get_object, Bucket="ver", Key="k") == "NoSuchKey"
    assert status(s3.get_object, Bucket="ver", Key="k", VersionId=marker["VersionId"]) == 405
    assert s3.list_objects_v2(Bucket="ver")["KeyCount"] == 0

    versions = s3.list_object_versions(Bucket="ver")
    assert [v["VersionId"] for v in versions["Versions"]] == [v2, v1]
    assert [v["IsLatest"] for v in versions["Versions"]] == [False, False]
    assert versions["DeleteMarkers"][0]["VersionId"] == marker["VersionId"]
    assert versions["DeleteMarkers"][0]["IsLatest"] is True

    page = s3.list_object_versions(Bucket="ver", MaxKeys=1)
    assert page["IsTruncated"]
    rest = s3.list_object_versions(Bucket="ver", KeyMarker=page["NextKeyMarker"],
                                   VersionIdMarker=page["NextVersionIdMarker"])
    assert [v["VersionId"] for v in rest["Versions"]] == [v2, v1]

    # Removing the delete marker brings the object back; copying an old version restores it.
    s3.delete_object(Bucket="ver", Key="k", VersionId=marker["VersionId"])
    assert s3.get_object(Bucket="ver", Key="k")["Body"].read() == b"two"
    copy = s3.copy_object(Bucket="ver", Key="k", CopySource={"Bucket": "ver", "Key": "k", "VersionId": v1})
    assert copy["CopySourceVersionId"] == v1
    assert s3.get_object(Bucket="ver", Key="k")["Body"].read() == b"one"
    assert code(s3.get_object, Bucket="ver", Key="k", VersionId="missing") == "NoSuchVersion"

    s3.put_bucket_versioning(Bucket="ver", VersioningConfiguration={"Status": "Suspended"})
    assert s3.put_object(Bucket="ver", Key="k", Body=b"null")["VersionId"] == "null"
    assert s3.put_object(Bucket="ver", Key="k", Body=b"null2")["VersionId"] == "null"
    ids = [v["VersionId"] for v in s3.list_object_versions(Bucket="ver")["Versions"]]
    assert ids.count("null") == 1 and len(ids) == 4


def test_multipart(s3):
    s3.create_bucket(Bucket="mp")
    up = s3.create_multipart_upload(Bucket="mp", Key="big", ContentType="application/x-big")["UploadId"]
    p1 = b"a" * (5 * MB)
    p2 = b"b" * 100
    e1 = s3.upload_part(Bucket="mp", Key="big", UploadId=up, PartNumber=1, Body=p1)["ETag"]
    e2 = s3.upload_part(Bucket="mp", Key="big", UploadId=up, PartNumber=2, Body=p2)["ETag"]
    assert [u["UploadId"] for u in s3.list_multipart_uploads(Bucket="mp")["Uploads"]] == [up]
    parts = s3.list_parts(Bucket="mp", Key="big", UploadId=up)["Parts"]
    assert [(p["PartNumber"], p["Size"]) for p in parts] == [(1, 5 * MB), (2, 100)]

    assert code(s3.complete_multipart_upload, Bucket="mp", Key="big", UploadId=up,
                MultipartUpload={"Parts": [{"PartNumber": 2, "ETag": e2}, {"PartNumber": 1, "ETag": e1}]}) == "InvalidPartOrder"
    assert code(s3.complete_multipart_upload, Bucket="mp", Key="big", UploadId=up,
                MultipartUpload={"Parts": [{"PartNumber": 1, "ETag": '"bad"'}]}) == "InvalidPart"
    done = s3.complete_multipart_upload(Bucket="mp", Key="big", UploadId=up,
                                        MultipartUpload={"Parts": [{"PartNumber": 1, "ETag": e1}, {"PartNumber": 2, "ETag": e2}]})
    digest = hashlib.md5(hashlib.md5(p1).digest() + hashlib.md5(p2).digest()).hexdigest()
    assert done["ETag"] == '"%s-2"' % digest
    head = s3.head_object(Bucket="mp", Key="big", PartNumber=2)
    assert head["PartsCount"] == 2 and head["ContentLength"] == 100
    assert s3.head_object(Bucket="mp", Key="big")["ContentType"] == "application/x-big"
    assert code(s3.list_parts, Bucket="mp", Key="big", UploadId=up) == "NoSuchUpload"

    # Small parts other than the last are refused; a copied range can be a part.
    small = s3.create_multipart_upload(Bucket="mp", Key="small")["UploadId"]
    a = s3.upload_part(Bucket="mp", Key="small", UploadId=small, PartNumber=1, Body=b"x")["ETag"]
    b = s3.upload_part_copy(Bucket="mp", Key="small", UploadId=small, PartNumber=2,
                            CopySource="mp/big", CopySourceRange="bytes=0-9")["CopyPartResult"]["ETag"]
    assert b == '"%s"' % hashlib.md5(b"a" * 10).hexdigest()
    assert code(s3.complete_multipart_upload, Bucket="mp", Key="small", UploadId=small,
                MultipartUpload={"Parts": [{"PartNumber": 1, "ETag": a}, {"PartNumber": 2, "ETag": b}]}) == "EntityTooSmall"
    s3.abort_multipart_upload(Bucket="mp", Key="small", UploadId=small)
    assert s3.list_multipart_uploads(Bucket="mp").get("Uploads", []) == []

    # The managed transfer (upload_fileobj) uses multipart above its threshold.
    import io
    from boto3.s3.transfer import TransferConfig
    blob = bytes(range(256)) * (24 * 1024)
    s3.upload_fileobj(io.BytesIO(blob), "mp", "managed", Config=TransferConfig(multipart_threshold=5 * MB, multipart_chunksize=5 * MB))
    out = io.BytesIO()
    s3.download_fileobj("mp", "managed", out, Config=TransferConfig(multipart_threshold=5 * MB, multipart_chunksize=5 * MB))
    assert out.getvalue() == blob
