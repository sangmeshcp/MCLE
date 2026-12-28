# verifies(L2): aws/acm: GetAccountConfiguration, PutAccountConfiguration, ListTagsForResource, TagResource, UntagResource
import boto3
import pytest

from test_aws_cognito import client, error, url  # noqa: F401
from test_aws_iam_resources import user


def test_account_configuration_and_resource_tags(mcle):
    acm = client(mcle, "acm")
    acm.put_account_configuration(ExpiryEvents={"DaysBeforeExpiry": 30}, IdempotencyToken="t")
    assert acm.get_account_configuration()["ExpiryEvents"] == {"DaysBeforeExpiry": 30}
    assert error(acm.put_account_configuration, ExpiryEvents={"DaysBeforeExpiry": 90},
                 IdempotencyToken="t") == "ValidationException"
    if "TagResource" not in acm.meta.service_model.operation_names:
        pytest.skip(f"boto3 {boto3.__version__} has no ACM TagResource")
    arn = acm.request_certificate(DomainName="example.org")["CertificateArn"]
    acm.tag_resource(ResourceArn=arn, Tags=[{"Key": "a", "Value": "1"}])
    assert acm.list_tags_for_resource(ResourceArn=arn)["Tags"] == [{"Key": "a", "Value": "1"}]
    assert acm.list_tags_for_certificate(CertificateArn=arn)["Tags"] == [{"Key": "a", "Value": "1"}]
    acm.untag_resource(ResourceArn=arn, TagKeys=["a"])
    assert acm.list_tags_for_resource(ResourceArn=arn)["Tags"] == []


def test_new_operations_are_authorized(url):
    nobody = client(url, "acm", **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(nobody.get_account_configuration) == "AccessDeniedException"
    allowed = client(url, "acm", **user(url, ["acm:GetAccountConfiguration"], ["*"]))
    assert allowed.get_account_configuration()["ExpiryEvents"]
