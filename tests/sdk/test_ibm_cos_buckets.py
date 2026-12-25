# verifies(L2): ibm/cos: create_bucket, head_bucket, delete_bucket, list_buckets, list_buckets_extended
# verifies(L2): ibm/cos: get_bucket_versioning, put_bucket_versioning
"""Buckets through the COS SDK."""
from test_ibm_cos_objects import code, cos, status  # noqa: F401  (fixture and helpers)


def test_buckets(cos, mcle):  # noqa: F811
    crn = None

    def remember(params, **_):
        nonlocal crn
        crn = params["headers"].get("ibm-service-instance-id", crn)

    cos.meta.events.register_last("before-call.s3.CreateBucket", remember)
    for name in ("bkt-c", "bkt-a", "bkt-b"):
        cos.create_bucket(Bucket=name, CreateBucketConfiguration={"LocationConstraint": "us-south-standard"})
    assert code(cos.create_bucket, Bucket="bkt-a") == "BucketAlreadyOwnedByYou"
    assert code(cos.create_bucket, Bucket="No_Good") == "InvalidBucketName"
    assert code(cos.create_bucket, Bucket="bkt-x",
                CreateBucketConfiguration={"LocationConstraint": "us-south-nope"}) == "InvalidLocationConstraint"
    cos.head_bucket(Bucket="bkt-a")
    assert status(cos.head_bucket, Bucket="bkt-none") == 404

    for operation in ("ListBuckets", "ListBucketsExtended"):
        cos.meta.events.register(f"before-call.s3.{operation}",
                                 lambda params, **_: params["headers"].__setitem__("ibm-service-instance-id", crn))
    assert [b["Name"] for b in cos.list_buckets()["Buckets"]] == ["bkt-a", "bkt-b", "bkt-c"]
    first = cos.list_buckets_extended(MaxKeys=2)
    assert [b["Name"] for b in first["Buckets"]] == ["bkt-a", "bkt-b"] and first["IsTruncated"]
    assert first["Buckets"][0]["LocationConstraint"] == "us-south-standard"
    rest = cos.list_buckets_extended(MaxKeys=2, Marker="bkt-b")
    assert [b["Name"] for b in rest["Buckets"]] == ["bkt-c"] and not rest["IsTruncated"]
    assert [b["Name"] for b in cos.list_buckets_extended(Prefix="bkt-c")["Buckets"]] == ["bkt-c"]

    assert "Status" not in cos.get_bucket_versioning(Bucket="bkt-a")
    assert code(cos.put_bucket_versioning, Bucket="bkt-a", VersioningConfiguration={"Status": "Off"}) == "MalformedXML"
    cos.put_bucket_versioning(Bucket="bkt-a", VersioningConfiguration={"Status": "Enabled"})
    assert cos.get_bucket_versioning(Bucket="bkt-a")["Status"] == "Enabled"
    first_version = cos.put_object(Bucket="bkt-a", Key="k", Body=b"1")["VersionId"]
    cos.put_bucket_versioning(Bucket="bkt-a", VersioningConfiguration={"Status": "Suspended"})
    assert cos.get_bucket_versioning(Bucket="bkt-a")["Status"] == "Suspended"

    assert code(cos.delete_bucket, Bucket="bkt-a") == "BucketNotEmpty"
    cos.delete_object(Bucket="bkt-a", Key="k", VersionId=first_version)
    cos.delete_bucket(Bucket="bkt-a")
    cos.delete_bucket(Bucket="bkt-b")
    assert status(cos.head_bucket, Bucket="bkt-a") == 404
    assert code(cos.delete_bucket, Bucket="bkt-a") == "NoSuchBucket"
    assert [b["Name"] for b in cos.list_buckets()["Buckets"]] == ["bkt-c"]
