# verifies(L2): aws/cloudfront: CreateDistribution, GetDistribution, GetDistributionConfig, UpdateDistribution, DeleteDistribution, ListDistributions
# verifies(L2): aws/cloudfront: CreateDistributionWithTags, ListTagsForResource, TagResource, UntagResource
# verifies(L2): aws/cloudfront: CreateInvalidation, GetInvalidation, ListInvalidations
import uuid

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def cf(sandbox):
    url, sb = sandbox
    return boto3.client("cloudfront", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def config(comment="site", enabled=True, ref=None):
    return {
        "CallerReference": ref or uuid.uuid4().hex,
        "Comment": comment,
        "Enabled": enabled,
        "Origins": {"Quantity": 1, "Items": [{
            "Id": "o1", "DomainName": "example.com",
            "CustomOriginConfig": {"HTTPPort": 80, "HTTPSPort": 443, "OriginProtocolPolicy": "https-only"}}]},
        "DefaultCacheBehavior": {
            "TargetOriginId": "o1", "ViewerProtocolPolicy": "redirect-to-https",
            "CachePolicyId": "658327ea-f89d-4fab-a63d-7e88639e58f6"},
    }


def err(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_distribution_lifecycle(cf):
    d = cf.create_distribution(DistributionConfig=config("first"))
    dist = d["Distribution"]
    assert dist["Id"] and dist["ARN"].endswith(f":distribution/{dist['Id']}")
    assert dist["DomainName"].endswith(".cloudfront.net") and dist["DistributionConfig"]["Comment"] == "first"
    assert d["ETag"] and d["Location"].endswith(dist["Id"])

    got = cf.get_distribution(Id=dist["Id"])
    assert got["Distribution"]["Id"] == dist["Id"] and got["ETag"]
    cfg = cf.get_distribution_config(Id=dist["Id"])
    assert cfg["DistributionConfig"]["Comment"] == "first" and cfg["ETag"] == got["ETag"]

    other = cf.create_distribution(DistributionConfig=config("second"))["Distribution"]
    listed = cf.list_distributions()["DistributionList"]
    assert listed["Quantity"] == 2 and {i["Id"] for i in listed["Items"]} == {dist["Id"], other["Id"]}

    new_cfg = cfg["DistributionConfig"]
    new_cfg["Comment"] = "renamed"
    assert err(cf.update_distribution, Id=dist["Id"], DistributionConfig=new_cfg, IfMatch="stale") == "PreconditionFailed"
    upd = cf.update_distribution(Id=dist["Id"], DistributionConfig=new_cfg, IfMatch=cfg["ETag"])
    assert upd["Distribution"]["DistributionConfig"]["Comment"] == "renamed" and upd["ETag"] != cfg["ETag"]
    assert cf.get_distribution_config(Id=dist["Id"])["DistributionConfig"]["Comment"] == "renamed"

    assert err(cf.create_distribution, DistributionConfig=config("dup", ref=new_cfg["CallerReference"])) in (
        "DistributionAlreadyExists", "InvalidArgument")
    assert err(cf.delete_distribution, Id=dist["Id"], IfMatch=upd["ETag"]) == "DistributionNotDisabled"

    new_cfg["Enabled"] = False
    off = cf.update_distribution(Id=dist["Id"], DistributionConfig=new_cfg, IfMatch=upd["ETag"])
    assert err(cf.delete_distribution, Id=dist["Id"], IfMatch="stale") == "PreconditionFailed"
    cf.delete_distribution(Id=dist["Id"], IfMatch=off["ETag"])
    assert err(cf.get_distribution, Id=dist["Id"]) == "NoSuchDistribution"
    assert [i["Id"] for i in cf.list_distributions()["DistributionList"]["Items"]] == [other["Id"]]


def test_tags(cf):
    d = cf.create_distribution_with_tags(DistributionConfigWithTags={
        "DistributionConfig": config("tagged"),
        "Tags": {"Items": [{"Key": "env", "Value": "t"}]}})["Distribution"]
    arn = d["ARN"]
    assert cf.list_tags_for_resource(Resource=arn)["Tags"]["Items"] == [{"Key": "env", "Value": "t"}]
    cf.tag_resource(Resource=arn, Tags={"Items": [{"Key": "team", "Value": "x"}, {"Key": "env", "Value": "p"}]})
    tags = {t["Key"]: t["Value"] for t in cf.list_tags_for_resource(Resource=arn)["Tags"]["Items"]}
    assert tags == {"env": "p", "team": "x"}
    cf.untag_resource(Resource=arn, TagKeys={"Items": ["env"]})
    assert cf.list_tags_for_resource(Resource=arn)["Tags"]["Items"] == [{"Key": "team", "Value": "x"}]


def test_invalidations(cf):
    d = cf.create_distribution(DistributionConfig=config("inv"))["Distribution"]
    batch = {"Paths": {"Quantity": 2, "Items": ["/a/*", "/b"]}, "CallerReference": "r1"}
    inv = cf.create_invalidation(DistributionId=d["Id"], InvalidationBatch=batch)["Invalidation"]
    assert inv["Id"] and inv["Status"] in ("InProgress", "Completed")
    assert inv["InvalidationBatch"]["Paths"]["Items"] == ["/a/*", "/b"]
    got = cf.get_invalidation(DistributionId=d["Id"], Id=inv["Id"])["Invalidation"]
    assert got["Id"] == inv["Id"] and got["InvalidationBatch"]["CallerReference"] == "r1"
    cf.create_invalidation(DistributionId=d["Id"], InvalidationBatch={
        "Paths": {"Quantity": 1, "Items": ["/c"]}, "CallerReference": "r2"})
    listed = cf.list_invalidations(DistributionId=d["Id"])["InvalidationList"]
    assert listed["Quantity"] == 2 and inv["Id"] in {i["Id"] for i in listed["Items"]}
    assert err(cf.get_invalidation, DistributionId=d["Id"], Id="MISSING") == "NoSuchInvalidation"
    assert err(cf.create_invalidation, DistributionId="EMISSING000000", InvalidationBatch=batch) == "NoSuchDistribution"
