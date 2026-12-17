# verifies(L2): aws/route53: UpdateHostedZoneComment, ChangeTagsForResource, ListTagsForResource
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def r53(sandbox):
    url, sb = sandbox
    return boto3.client("route53", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def zone(r53, name="tags.example.com", **cfg):
    out = r53.create_hosted_zone(Name=name, CallerReference=f"ref-{name}", HostedZoneConfig=cfg or {})
    return out["HostedZone"]["Id"].split("/")[-1]


def test_zone_comment(r53):
    zid = zone(r53, Comment="first")
    assert r53.get_hosted_zone(Id=zid)["HostedZone"]["Config"]["Comment"] == "first"

    out = r53.update_hosted_zone_comment(Id=zid, Comment="second")["HostedZone"]
    assert out["Config"]["Comment"] == "second" and out["Name"] == "tags.example.com."
    assert r53.get_hosted_zone(Id=zid)["HostedZone"]["Config"]["Comment"] == "second"

    r53.update_hosted_zone_comment(Id=zid, Comment="")
    assert r53.get_hosted_zone(Id=zid)["HostedZone"]["Config"].get("Comment", "") == ""
    assert code(r53.update_hosted_zone_comment, Id="Z0000000000000", Comment="x") == "NoSuchHostedZone"


def test_zone_tags(r53):
    zid = zone(r53)
    assert r53.list_tags_for_resource(ResourceType="hostedzone", ResourceId=zid)["ResourceTagSet"]["Tags"] == []

    r53.change_tags_for_resource(ResourceType="hostedzone", ResourceId=zid,
                                 AddTags=[{"Key": "env", "Value": "dev"}, {"Key": "team", "Value": "a"}])
    got = r53.list_tags_for_resource(ResourceType="hostedzone", ResourceId=zid)["ResourceTagSet"]
    assert got["ResourceId"] == zid and got["ResourceType"] == "hostedzone"
    assert {t["Key"]: t["Value"] for t in got["Tags"]} == {"env": "dev", "team": "a"}

    r53.change_tags_for_resource(ResourceType="hostedzone", ResourceId=zid,
                                 AddTags=[{"Key": "env", "Value": "prod"}], RemoveTagKeys=["team"])
    assert r53.list_tags_for_resource(ResourceType="hostedzone", ResourceId=zid)["ResourceTagSet"]["Tags"] == [
        {"Key": "env", "Value": "prod"}]

    other = zone(r53, "other.example.com")
    assert r53.list_tags_for_resource(ResourceType="hostedzone", ResourceId=other)["ResourceTagSet"]["Tags"] == []

    assert code(r53.list_tags_for_resource, ResourceType="hostedzone", ResourceId="Z0000000000000") == "NoSuchHostedZone"
    assert code(r53.change_tags_for_resource, ResourceType="hostedzone", ResourceId="Z0000000000000",
                AddTags=[{"Key": "a", "Value": "b"}]) == "NoSuchHostedZone"
