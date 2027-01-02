# verifies(L2): aws/shield: CreateSubscription, UpdateSubscription, DescribeSubscription, GetSubscriptionState
# verifies(L2): aws/shield: CreateProtection, DescribeProtection, ListProtections, DeleteProtection
# verifies(L2): aws/shield: EnableApplicationLayerAutomaticResponse, UpdateApplicationLayerAutomaticResponse, DisableApplicationLayerAutomaticResponse
# verifies(L2): aws/shield: TagResource, UntagResource, ListTagsForResource
import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

CDN = "arn:aws:cloudfront::000000000000:distribution/E1"


def client(sandbox):
    url, sb = sandbox
    return boto3.client("shield", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_subscription_and_protections(sandbox):
    s = client(sandbox)
    assert s.get_subscription_state()["SubscriptionState"] == "INACTIVE"
    assert code(s.create_protection, Name="p", ResourceArn=CDN) == "ResourceNotFoundException"
    s.create_subscription()
    assert code(s.create_subscription) == "ResourceAlreadyExistsException"
    s.update_subscription(AutoRenew="DISABLED")
    assert s.describe_subscription()["Subscription"]["AutoRenew"] == "DISABLED"
    assert code(s.create_protection, Name="p",
                ResourceArn="arn:aws:s3:::bucket") == "InvalidResourceException"
    pid = s.create_protection(Name="p", ResourceArn=CDN, Tags=[{"Key": "a", "Value": "1"}])["ProtectionId"]
    assert code(s.create_protection, Name="q", ResourceArn=CDN) == "ResourceAlreadyExistsException"
    got = s.describe_protection(ProtectionId=pid)["Protection"]
    assert got["ResourceArn"] == CDN and s.describe_protection(ResourceArn=CDN)["Protection"]["Id"] == pid
    assert len(s.list_protections(InclusionFilters={"ResourceTypes": ["CLOUDFRONT_DISTRIBUTION"]})
               ["Protections"]) == 1
    assert code(s.update_application_layer_automatic_response, ResourceArn=CDN,
                Action={"Count": {}}) == "InvalidOperationException"
    s.enable_application_layer_automatic_response(ResourceArn=CDN, Action={"Block": {}})
    s.update_application_layer_automatic_response(ResourceArn=CDN, Action={"Count": {}})
    conf = s.describe_protection(ProtectionId=pid)["Protection"]["ApplicationLayerAutomaticResponseConfiguration"]
    assert conf == {"Status": "ENABLED", "Action": {"Count": {}}}
    s.disable_application_layer_automatic_response(ResourceArn=CDN)
    arn = got["ProtectionArn"]
    s.tag_resource(ResourceARN=arn, Tags=[{"Key": "b", "Value": "2"}])
    s.untag_resource(ResourceARN=arn, TagKeys=["a"])
    assert s.list_tags_for_resource(ResourceARN=arn)["Tags"] == [{"Key": "b", "Value": "2"}]
    s.delete_protection(ProtectionId=pid)
    assert code(s.describe_protection, ProtectionId=pid) == "ResourceNotFoundException"
