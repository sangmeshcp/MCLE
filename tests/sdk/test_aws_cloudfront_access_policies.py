# verifies(L2): aws/cloudfront: CreateCloudFrontOriginAccessIdentity, GetCloudFrontOriginAccessIdentity, GetCloudFrontOriginAccessIdentityConfig, UpdateCloudFrontOriginAccessIdentity, DeleteCloudFrontOriginAccessIdentity, ListCloudFrontOriginAccessIdentities
# verifies(L2): aws/cloudfront: CreateOriginAccessControl, GetOriginAccessControl, GetOriginAccessControlConfig, UpdateOriginAccessControl, DeleteOriginAccessControl, ListOriginAccessControls
# verifies(L2): aws/cloudfront: CreateCachePolicy, GetCachePolicy, GetCachePolicyConfig, UpdateCachePolicy, DeleteCachePolicy, ListCachePolicies
# verifies(L2): aws/cloudfront: CreateOriginRequestPolicy, GetOriginRequestPolicy, GetOriginRequestPolicyConfig, UpdateOriginRequestPolicy, DeleteOriginRequestPolicy, ListOriginRequestPolicies
# verifies(L2): aws/cloudfront: CreateResponseHeadersPolicy, GetResponseHeadersPolicy, GetResponseHeadersPolicyConfig, UpdateResponseHeadersPolicy, DeleteResponseHeadersPolicy, ListResponseHeadersPolicies
import uuid

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def cf(sandbox):
    url, sb = sandbox
    return boto3.client("cloudfront", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def err(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_origin_access_identity(cf):
    o = cf.create_cloud_front_origin_access_identity(CloudFrontOriginAccessIdentityConfig={
        "CallerReference": uuid.uuid4().hex, "Comment": "one"})
    oai = o["CloudFrontOriginAccessIdentity"]
    assert oai["Id"] and oai["S3CanonicalUserId"] and o["ETag"]
    got = cf.get_cloud_front_origin_access_identity(Id=oai["Id"])
    assert got["CloudFrontOriginAccessIdentity"]["CloudFrontOriginAccessIdentityConfig"]["Comment"] == "one"
    cfg = cf.get_cloud_front_origin_access_identity_config(Id=oai["Id"])
    ref = cfg["CloudFrontOriginAccessIdentityConfig"]["CallerReference"]
    cf.create_cloud_front_origin_access_identity(CloudFrontOriginAccessIdentityConfig={
        "CallerReference": uuid.uuid4().hex, "Comment": "two"})
    listed = cf.list_cloud_front_origin_access_identities()["CloudFrontOriginAccessIdentityList"]
    assert listed["Quantity"] == 2 and oai["Id"] in {i["Id"] for i in listed["Items"]}

    assert err(cf.update_cloud_front_origin_access_identity, Id=oai["Id"], IfMatch="stale",
               CloudFrontOriginAccessIdentityConfig={"CallerReference": ref, "Comment": "x"}) == "PreconditionFailed"
    upd = cf.update_cloud_front_origin_access_identity(
        Id=oai["Id"], IfMatch=cfg["ETag"],
        CloudFrontOriginAccessIdentityConfig={"CallerReference": ref, "Comment": "renamed"})
    assert upd["CloudFrontOriginAccessIdentity"]["CloudFrontOriginAccessIdentityConfig"]["Comment"] == "renamed"
    cf.delete_cloud_front_origin_access_identity(Id=oai["Id"], IfMatch=upd["ETag"])
    assert err(cf.get_cloud_front_origin_access_identity, Id=oai["Id"]) == "NoSuchCloudFrontOriginAccessIdentity"


def test_origin_access_control(cf):
    cfg = {"Name": "oac-" + uuid.uuid4().hex[:6], "SigningProtocol": "sigv4", "SigningBehavior": "always",
           "OriginAccessControlOriginType": "s3"}
    o = cf.create_origin_access_control(OriginAccessControlConfig=cfg)
    oac = o["OriginAccessControl"]
    assert oac["Id"] and oac["OriginAccessControlConfig"]["Name"] == cfg["Name"] and o["ETag"]
    assert cf.get_origin_access_control(Id=oac["Id"])["OriginAccessControl"]["Id"] == oac["Id"]
    got = cf.get_origin_access_control_config(Id=oac["Id"])
    assert got["OriginAccessControlConfig"]["SigningBehavior"] == "always"
    cf.create_origin_access_control(OriginAccessControlConfig={**cfg, "Name": "other-" + uuid.uuid4().hex[:6]})
    listed = cf.list_origin_access_controls()["OriginAccessControlList"]
    assert listed["Quantity"] == 2 and oac["Id"] in {i["Id"] for i in listed["Items"]}

    new = {**cfg, "SigningBehavior": "never"}
    assert err(cf.update_origin_access_control, Id=oac["Id"], OriginAccessControlConfig=new,
               IfMatch="stale") == "PreconditionFailed"
    upd = cf.update_origin_access_control(Id=oac["Id"], OriginAccessControlConfig=new, IfMatch=got["ETag"])
    assert upd["OriginAccessControl"]["OriginAccessControlConfig"]["SigningBehavior"] == "never"
    cf.delete_origin_access_control(Id=oac["Id"], IfMatch=upd["ETag"])
    assert err(cf.get_origin_access_control, Id=oac["Id"]) == "NoSuchOriginAccessControl"


def cache_cfg(name, ttl=60):
    return {"Name": name, "MinTTL": 1, "DefaultTTL": ttl, "MaxTTL": 3600,
            "ParametersInCacheKeyAndForwardedToOrigin": {
                "EnableAcceptEncodingGzip": True,
                "HeadersConfig": {"HeaderBehavior": "none"},
                "CookiesConfig": {"CookieBehavior": "none"},
                "QueryStringsConfig": {"QueryStringBehavior": "none"}}}


def test_cache_policy(cf):
    name = "cp-" + uuid.uuid4().hex[:6]
    c = cf.create_cache_policy(CachePolicyConfig=cache_cfg(name))
    p = c["CachePolicy"]
    assert p["Id"] and p["CachePolicyConfig"]["DefaultTTL"] == 60 and c["ETag"]
    assert cf.get_cache_policy(Id=p["Id"])["CachePolicy"]["CachePolicyConfig"]["Name"] == name
    cfg = cf.get_cache_policy_config(Id=p["Id"])
    assert cfg["CachePolicyConfig"]["MaxTTL"] == 3600
    custom = cf.list_cache_policies(Type="custom")["CachePolicyList"]
    assert p["Id"] in {i["CachePolicy"]["Id"] for i in custom["Items"]}
    managed = cf.list_cache_policies(Type="managed")["CachePolicyList"]
    assert managed["Quantity"] > 0

    assert err(cf.update_cache_policy, Id=p["Id"], CachePolicyConfig=cache_cfg(name, 90), IfMatch="stale") == "PreconditionFailed"
    upd = cf.update_cache_policy(Id=p["Id"], CachePolicyConfig=cache_cfg(name, 90), IfMatch=cfg["ETag"])
    assert upd["CachePolicy"]["CachePolicyConfig"]["DefaultTTL"] == 90
    cf.delete_cache_policy(Id=p["Id"], IfMatch=upd["ETag"])
    assert err(cf.get_cache_policy, Id=p["Id"]) == "NoSuchCachePolicy"


def orp_cfg(name, header="X-A"):
    return {"Name": name, "HeadersConfig": {"HeaderBehavior": "whitelist", "Headers": {"Quantity": 1, "Items": [header]}},
            "CookiesConfig": {"CookieBehavior": "none"}, "QueryStringsConfig": {"QueryStringBehavior": "none"}}


def test_origin_request_policy(cf):
    name = "orp-" + uuid.uuid4().hex[:6]
    c = cf.create_origin_request_policy(OriginRequestPolicyConfig=orp_cfg(name))
    p = c["OriginRequestPolicy"]
    assert p["Id"] and p["OriginRequestPolicyConfig"]["HeadersConfig"]["Headers"]["Items"] == ["X-A"]
    assert cf.get_origin_request_policy(Id=p["Id"])["OriginRequestPolicy"]["Id"] == p["Id"]
    cfg = cf.get_origin_request_policy_config(Id=p["Id"])
    assert cfg["OriginRequestPolicyConfig"]["Name"] == name
    custom = cf.list_origin_request_policies(Type="custom")["OriginRequestPolicyList"]
    assert p["Id"] in {i["OriginRequestPolicy"]["Id"] for i in custom["Items"]}
    assert err(cf.update_origin_request_policy, Id=p["Id"], OriginRequestPolicyConfig=orp_cfg(name, "X-B"),
               IfMatch="stale") == "PreconditionFailed"
    upd = cf.update_origin_request_policy(Id=p["Id"], OriginRequestPolicyConfig=orp_cfg(name, "X-B"), IfMatch=cfg["ETag"])
    assert upd["OriginRequestPolicy"]["OriginRequestPolicyConfig"]["HeadersConfig"]["Headers"]["Items"] == ["X-B"]
    cf.delete_origin_request_policy(Id=p["Id"], IfMatch=upd["ETag"])
    assert err(cf.get_origin_request_policy, Id=p["Id"]) == "NoSuchOriginRequestPolicy"


def rhp_cfg(name, value="DENY"):
    return {"Name": name, "SecurityHeadersConfig": {"FrameOptions": {"Override": True, "FrameOption": value}}}


def test_response_headers_policy(cf):
    name = "rhp-" + uuid.uuid4().hex[:6]
    c = cf.create_response_headers_policy(ResponseHeadersPolicyConfig=rhp_cfg(name))
    p = c["ResponseHeadersPolicy"]
    assert p["Id"] and p["ResponseHeadersPolicyConfig"]["SecurityHeadersConfig"]["FrameOptions"]["FrameOption"] == "DENY"
    assert cf.get_response_headers_policy(Id=p["Id"])["ResponseHeadersPolicy"]["Id"] == p["Id"]
    cfg = cf.get_response_headers_policy_config(Id=p["Id"])
    assert cfg["ResponseHeadersPolicyConfig"]["Name"] == name
    custom = cf.list_response_headers_policies(Type="custom")["ResponseHeadersPolicyList"]
    assert p["Id"] in {i["ResponseHeadersPolicy"]["Id"] for i in custom["Items"]}
    assert err(cf.update_response_headers_policy, Id=p["Id"], ResponseHeadersPolicyConfig=rhp_cfg(name, "SAMEORIGIN"),
               IfMatch="stale") == "PreconditionFailed"
    upd = cf.update_response_headers_policy(Id=p["Id"], ResponseHeadersPolicyConfig=rhp_cfg(name, "SAMEORIGIN"),
                                            IfMatch=cfg["ETag"])
    assert upd["ResponseHeadersPolicy"]["ResponseHeadersPolicyConfig"]["SecurityHeadersConfig"]["FrameOptions"]["FrameOption"] == "SAMEORIGIN"
    cf.delete_response_headers_policy(Id=p["Id"], IfMatch=upd["ETag"])
    assert err(cf.get_response_headers_policy, Id=p["Id"]) == "NoSuchResponseHeadersPolicy"
