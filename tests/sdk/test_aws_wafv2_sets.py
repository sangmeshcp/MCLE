# verifies(L2): aws/wafv2: CreateIPSet, GetIPSet, UpdateIPSet, DeleteIPSet, ListIPSets
# verifies(L2): aws/wafv2: CreateRegexPatternSet, GetRegexPatternSet, UpdateRegexPatternSet, DeleteRegexPatternSet, ListRegexPatternSets
# verifies(L2): aws/wafv2: TagResource, UntagResource, ListTagsForResource
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def waf(sandbox):
    url, sb = sandbox
    return boto3.client("wafv2", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_ip_set_lifecycle_and_locking(waf):
    s = waf.create_ip_set(Name="ips", Scope="REGIONAL", IPAddressVersion="IPV4", Addresses=["10.0.0.0/8"],
                          Description="d", Tags=[{"Key": "env", "Value": "t"}])["Summary"]
    assert s["Name"] == "ips" and s["Id"] and s["LockToken"] and ":regional/ipset/ips/" in s["ARN"]
    got = waf.get_ip_set(Name="ips", Scope="REGIONAL", Id=s["Id"])
    assert got["IPSet"]["Addresses"] == ["10.0.0.0/8"] and got["IPSet"]["IPAddressVersion"] == "IPV4"
    assert got["IPSet"]["Description"] == "d" and got["LockToken"] == s["LockToken"]

    assert code(waf.create_ip_set, Name="ips", Scope="REGIONAL", IPAddressVersion="IPV4", Addresses=[]) == "WAFDuplicateItemException"
    waf.create_ip_set(Name="other", Scope="CLOUDFRONT", IPAddressVersion="IPV4", Addresses=[])
    assert [x["Name"] for x in waf.list_ip_sets(Scope="REGIONAL")["IPSets"]] == ["ips"]
    assert [x["Name"] for x in waf.list_ip_sets(Scope="CLOUDFRONT")["IPSets"]] == ["other"]

    nxt = waf.update_ip_set(Name="ips", Scope="REGIONAL", Id=s["Id"], Addresses=["192.0.2.0/24", "10.1.0.0/16"],
                            LockToken=s["LockToken"])["NextLockToken"]
    assert nxt != s["LockToken"]
    assert code(waf.update_ip_set, Name="ips", Scope="REGIONAL", Id=s["Id"], Addresses=[], LockToken=s["LockToken"]) == "WAFOptimisticLockException"
    cur = waf.get_ip_set(Name="ips", Scope="REGIONAL", Id=s["Id"])
    assert cur["IPSet"]["Addresses"] == ["192.0.2.0/24", "10.1.0.0/16"] and cur["LockToken"] == nxt

    assert code(waf.delete_ip_set, Name="ips", Scope="REGIONAL", Id=s["Id"], LockToken=s["LockToken"]) == "WAFOptimisticLockException"
    waf.delete_ip_set(Name="ips", Scope="REGIONAL", Id=s["Id"], LockToken=nxt)
    assert code(waf.get_ip_set, Name="ips", Scope="REGIONAL", Id=s["Id"]) == "WAFNonexistentItemException"
    assert waf.list_ip_sets(Scope="REGIONAL")["IPSets"] == []


def test_regex_pattern_set_lifecycle(waf):
    s = waf.create_regex_pattern_set(Name="rx", Scope="REGIONAL", RegularExpressionList=[{"RegexString": "^a+$"}])["Summary"]
    assert ":regional/regexpatternset/rx/" in s["ARN"]
    got = waf.get_regex_pattern_set(Name="rx", Scope="REGIONAL", Id=s["Id"])
    assert got["RegexPatternSet"]["RegularExpressionList"] == [{"RegexString": "^a+$"}]
    assert [x["Name"] for x in waf.list_regex_pattern_sets(Scope="REGIONAL")["RegexPatternSets"]] == ["rx"]
    nxt = waf.update_regex_pattern_set(Name="rx", Scope="REGIONAL", Id=s["Id"], Description="u",
                                       RegularExpressionList=[{"RegexString": "b"}], LockToken=s["LockToken"])["NextLockToken"]
    cur = waf.get_regex_pattern_set(Name="rx", Scope="REGIONAL", Id=s["Id"])
    assert cur["RegexPatternSet"]["RegularExpressionList"] == [{"RegexString": "b"}] and cur["RegexPatternSet"]["Description"] == "u"
    assert code(waf.get_regex_pattern_set, Name="wrong", Scope="REGIONAL", Id=s["Id"]) == "WAFNonexistentItemException"
    assert code(waf.delete_regex_pattern_set, Name="rx", Scope="REGIONAL", Id=s["Id"], LockToken="stale") == "WAFOptimisticLockException"
    waf.delete_regex_pattern_set(Name="rx", Scope="REGIONAL", Id=s["Id"], LockToken=nxt)
    assert waf.list_regex_pattern_sets(Scope="REGIONAL")["RegexPatternSets"] == []


def test_invalid_scope_and_tagging(waf):
    s = waf.create_ip_set(Name="t", Scope="REGIONAL", IPAddressVersion="IPV4", Addresses=[], Tags=[{"Key": "a", "Value": "1"}])["Summary"]
    arn = s["ARN"]
    assert waf.list_tags_for_resource(ResourceARN=arn)["TagInfoForResource"]["TagList"] == [{"Key": "a", "Value": "1"}]
    waf.tag_resource(ResourceARN=arn, Tags=[{"Key": "b", "Value": "2"}, {"Key": "a", "Value": "9"}])
    tags = {t["Key"]: t["Value"] for t in waf.list_tags_for_resource(ResourceARN=arn)["TagInfoForResource"]["TagList"]}
    assert tags == {"a": "9", "b": "2"}
    waf.untag_resource(ResourceARN=arn, TagKeys=["a"])
    assert waf.list_tags_for_resource(ResourceARN=arn)["TagInfoForResource"]["TagList"] == [{"Key": "b", "Value": "2"}]
    assert code(waf.list_tags_for_resource, ResourceARN="arn:aws:wafv2:us-east-1:000000000000:regional/ipset/x/y") == "WAFNonexistentItemException"
    waf.delete_ip_set(Name="t", Scope="REGIONAL", Id=s["Id"], LockToken=waf.get_ip_set(Name="t", Scope="REGIONAL", Id=s["Id"])["LockToken"])
    assert code(waf.list_tags_for_resource, ResourceARN=arn) == "WAFNonexistentItemException"
