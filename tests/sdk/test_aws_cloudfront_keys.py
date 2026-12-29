# verifies(L2): aws/cloudfront: CreatePublicKey, GetPublicKey, GetPublicKeyConfig, UpdatePublicKey, DeletePublicKey, ListPublicKeys
# verifies(L2): aws/cloudfront: CreateKeyGroup, GetKeyGroup, GetKeyGroupConfig, UpdateKeyGroup, DeleteKeyGroup, ListKeyGroups
# verifies(L2): aws/cloudfront: CreateMonitoringSubscription, GetMonitoringSubscription, DeleteMonitoringSubscription
# verifies(L2): aws/cloudfront: ListDistributionsByCachePolicyId, ListDistributionsByOriginRequestPolicyId
# verifies(L2): aws/cloudfront: ListDistributionsByResponseHeadersPolicyId, ListDistributionsByKeyGroup
import uuid

from test_aws_cognito import client, error, url  # noqa: F401
from test_aws_iam_resources import user

PEM = "-----BEGIN PUBLIC KEY-----\nMIIB\n-----END PUBLIC KEY-----\n"


def test_keys_groups_and_subscriptions(mcle):
    cf = client(mcle, "cloudfront")
    name = f"k{uuid.uuid4().hex[:8]}"
    config = {"CallerReference": name, "Name": name, "EncodedKey": PEM}
    made = cf.create_public_key(PublicKeyConfig=config)
    key = made["PublicKey"]["Id"]
    assert cf.get_public_key(Id=key)["PublicKey"]["PublicKeyConfig"]["EncodedKey"].startswith("-----BEGIN")
    assert error(cf.create_public_key, PublicKeyConfig=config) == "PublicKeyAlreadyExists"
    etag = cf.get_public_key_config(Id=key)["ETag"]
    cf.update_public_key(Id=key, IfMatch=etag, PublicKeyConfig={**config, "Comment": "c"})
    assert key in [k["Id"] for k in cf.list_public_keys()["PublicKeyList"]["Items"]]

    group = cf.create_key_group(KeyGroupConfig={"Name": name, "Items": [key]})["KeyGroup"]["Id"]
    assert cf.get_key_group(Id=group)["KeyGroup"]["KeyGroupConfig"]["Items"] == [key]
    etag = cf.get_key_group_config(Id=group)["ETag"]
    cf.update_key_group(Id=group, IfMatch=etag, KeyGroupConfig={"Name": name, "Items": [key], "Comment": "c"})
    listed = cf.list_key_groups()["KeyGroupList"]["Items"]
    assert group in [g["KeyGroup"]["Id"] for g in listed]
    etag = cf.get_public_key(Id=key)["ETag"]
    assert error(cf.delete_public_key, Id=key, IfMatch=etag) == "PublicKeyInUse"

    distribution = cf.create_distribution(DistributionConfig={
        "CallerReference": name, "Comment": "", "Enabled": True,
        "Origins": {"Quantity": 1, "Items": [{"Id": "o", "DomainName": "example.com",
                                              "CustomOriginConfig": {"HTTPPort": 80, "HTTPSPort": 443,
                                                                     "OriginProtocolPolicy": "https-only"}}]},
        "DefaultCacheBehavior": {"TargetOriginId": "o", "ViewerProtocolPolicy": "allow-all",
                                 "CachePolicyId": "658327ea-f89d-4fab-a63d-7e88639e58f6",
                                 "TrustedKeyGroups": {"Enabled": True, "Quantity": 1, "Items": [group]}},
    })["Distribution"]["Id"]
    by_group = cf.list_distributions_by_key_group(KeyGroupId=group)["DistributionIdList"]
    assert by_group["Items"] == [distribution]
    by_policy = cf.list_distributions_by_cache_policy_id(CachePolicyId="658327ea-f89d-4fab-a63d-7e88639e58f6")
    assert distribution in by_policy["DistributionIdList"]["Items"]
    none = cf.list_distributions_by_origin_request_policy_id(OriginRequestPolicyId="x")["DistributionIdList"]
    assert none["Quantity"] == 0
    assert cf.list_distributions_by_response_headers_policy_id(
        ResponseHeadersPolicyId="x")["DistributionIdList"]["Quantity"] == 0

    subscription = {"RealtimeMetricsSubscriptionConfig": {"RealtimeMetricsSubscriptionStatus": "Enabled"}}
    cf.create_monitoring_subscription(DistributionId=distribution, MonitoringSubscription=subscription)
    got = cf.get_monitoring_subscription(DistributionId=distribution)
    assert got["MonitoringSubscription"] == subscription
    cf.delete_monitoring_subscription(DistributionId=distribution)
    assert error(cf.get_monitoring_subscription,
                 DistributionId=distribution) == "NoSuchMonitoringSubscription"

    spare = cf.create_key_group(KeyGroupConfig={"Name": name + "b", "Items": [key]})
    cf.delete_key_group(Id=spare["KeyGroup"]["Id"], IfMatch=spare["ETag"])
    etag = cf.get_key_group(Id=group)["ETag"]
    assert error(cf.delete_key_group, Id=group, IfMatch=etag) == "ResourceInUse"


def test_new_operations_are_authorized(url):
    nobody = client(url, "cloudfront", **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(nobody.list_public_keys) == "AccessDenied"
    allowed = client(url, "cloudfront", **user(url, ["cloudfront:ListPublicKeys"], ["*"]))
    assert allowed.list_public_keys()["PublicKeyList"]["Quantity"] >= 0
