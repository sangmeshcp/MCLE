# verifies(L2): ibm/cos: put_bucket_protection_configuration, get_bucket_protection_configuration
# verifies(L2): ibm/cos: put_object_lock_configuration, get_object_lock_configuration
"""Immutable Object Storage and Object Lock through the COS SDK."""
from test_ibm_cos_objects import code, cos  # noqa: F401  (fixture and helpers)

PLACE = {"LocationConstraint": "us-south-standard"}


def test_protection_keeps_objects(cos):  # noqa: F811
    cos.create_bucket(Bucket="worm", CreateBucketConfiguration=PLACE)
    cos.put_object(Bucket="worm", Key="old", Body=b"1")
    config = {"Status": "Retention", "MinimumRetention": {"Days": 1}, "DefaultRetention": {"Days": 5},
              "MaximumRetention": {"Days": 9}}
    cos.put_bucket_protection_configuration(Bucket="worm", ProtectionConfiguration=config)
    got = cos.get_bucket_protection_configuration(Bucket="worm")["ProtectionConfiguration"]
    assert got["DefaultRetention"] == {"Days": 5}
    cos.put_object(Bucket="worm", Key="new", Body=b"first write")
    assert code(cos.put_object, Bucket="worm", Key="old", Body=b"2") == "AccessDenied"
    assert code(cos.delete_object, Bucket="worm", Key="old") == "AccessDenied"
    assert code(cos.delete_objects, Bucket="worm", Delete={"Objects": [{"Key": "new"}]}) == "AccessDenied"
    assert cos.get_object(Bucket="worm", Key="old")["Body"].read() == b"1"


def test_object_lock_keeps_versions(cos):  # noqa: F811
    cos.create_bucket(Bucket="locked", CreateBucketConfiguration=PLACE)
    assert code(cos.get_object_lock_configuration, Bucket="locked") == "ObjectLockConfigurationNotFoundError"
    cos.put_bucket_versioning(Bucket="locked", VersioningConfiguration={"Status": "Enabled"})
    rule = {"ObjectLockEnabled": "Enabled", "Rule": {"DefaultRetention": {"Mode": "COMPLIANCE", "Days": 2}}}
    cos.put_object_lock_configuration(Bucket="locked", ObjectLockConfiguration=rule)
    got = cos.get_object_lock_configuration(Bucket="locked")["ObjectLockConfiguration"]
    assert got["Rule"]["DefaultRetention"] == {"Mode": "COMPLIANCE", "Days": 2}
    version = cos.put_object(Bucket="locked", Key="k", Body=b"1")["VersionId"]
    assert code(cos.delete_object, Bucket="locked", Key="k", VersionId=version) == "AccessDenied"
    assert cos.delete_object(Bucket="locked", Key="k")["DeleteMarker"]
