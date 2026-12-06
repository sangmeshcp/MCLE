# verifies(L2): ibm/cos: put_bucket_lifecycle_configuration, get_bucket_lifecycle_configuration, delete_bucket_lifecycle
import ibm_boto3
import pytest
import requests
from ibm_botocore.client import Config
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2

from conftest import start

COS = "http://s3.us-south.cloud-object-storage.appdomain.cloud"


@pytest.fixture(scope="module")
def url():
    yield from start({"MCLE_CLOCK": "fixed:2026-01-01T10:00:00Z"})


@pytest.fixture
def cos(url):
    rc = ResourceControllerV2(authenticator=IAMAuthenticator("any-api-key", url=url))
    rc.set_service_url(url)
    crn = rc.create_resource_instance(
        name="cos", target="crn:v1:bluemix:public:globalcatalog::::deployment:cloud-object-storage-standard-global",
        resource_group="rg1", resource_plan_id="standard").get_result()["id"]
    client = ibm_boto3.client("s3", endpoint_url=COS, aws_access_key_id="hmac", aws_secret_access_key="x",
                              config=Config(proxies={"http": url}, signature_version="s3v4"))
    client.meta.events.register("before-call.s3.CreateBucket",
                                lambda params, **_: params["headers"].__setitem__("ibm-service-instance-id", crn))
    return client


def test_expiration_rules(cos, url):
    cos.create_bucket(Bucket="cos-aging")
    cos.put_bucket_lifecycle_configuration(Bucket="cos-aging", LifecycleConfiguration={"Rules": [
        {"ID": "logs", "Status": "Enabled", "Filter": {"Prefix": "logs/"}, "Expiration": {"Days": 1}},
        {"ID": "mpu", "Status": "Enabled", "Filter": {"Prefix": ""},
         "AbortIncompleteMultipartUpload": {"DaysAfterInitiation": 3}},
    ]})
    assert [r["ID"] for r in cos.get_bucket_lifecycle_configuration(Bucket="cos-aging")["Rules"]] == ["logs", "mpu"]
    cos.put_object(Bucket="cos-aging", Key="logs/a", Body=b"1")
    cos.put_object(Bucket="cos-aging", Key="data/b", Body=b"1")
    cos.create_multipart_upload(Bucket="cos-aging", Key="big")

    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 39 * 3600 * 1000})
    assert [o["Key"] for o in cos.list_objects_v2(Bucket="cos-aging")["Contents"]] == ["data/b"]
    assert len(cos.list_multipart_uploads(Bucket="cos-aging").get("Uploads", [])) == 1
    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 2 * 86400 * 1000})
    assert cos.list_multipart_uploads(Bucket="cos-aging").get("Uploads", []) == []

    cos.delete_bucket_lifecycle(Bucket="cos-aging")
    cos.put_object(Bucket="cos-aging", Key="logs/c", Body=b"1")
    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 5 * 86400 * 1000})
    assert sorted(o["Key"] for o in cos.list_objects_v2(Bucket="cos-aging")["Contents"]) == ["data/b", "logs/c"]
