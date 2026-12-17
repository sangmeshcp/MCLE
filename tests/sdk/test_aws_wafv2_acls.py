# verifies(L2): aws/wafv2: CreateWebACL, GetWebACL, UpdateWebACL, DeleteWebACL, ListWebACLs, CheckCapacity
# verifies(L2): aws/wafv2: CreateRuleGroup, GetRuleGroup, UpdateRuleGroup, DeleteRuleGroup, ListRuleGroups
# verifies(L2): aws/wafv2: AssociateWebACL, DisassociateWebACL, GetWebACLForResource
# verifies(L2): aws/wafv2: PutLoggingConfiguration, GetLoggingConfiguration, DeleteLoggingConfiguration
import boto3
import pytest
from botocore.exceptions import ClientError

VIS = {"SampledRequestsEnabled": True, "CloudWatchMetricsEnabled": True, "MetricName": "m"}
LB = "arn:aws:elasticloadbalancing:us-east-1:000000000000:loadbalancer/app/lb/1"


@pytest.fixture
def waf(sandbox):
    url, sb = sandbox
    return boto3.client("wafv2", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def rule(name, priority):
    return {"Name": name, "Priority": priority, "Action": {"Block": {}}, "VisibilityConfig": {**VIS, "MetricName": name},
            "Statement": {"GeoMatchStatement": {"CountryCodes": ["US"]}}}


def web_acl(waf, name="acl", **kw):
    return waf.create_web_acl(Name=name, Scope="REGIONAL", DefaultAction={"Allow": {}}, VisibilityConfig=VIS, **kw)["Summary"]


def test_web_acl_lifecycle(waf):
    s = web_acl(waf, Rules=[rule("r1", 0)], Description="d", Tags=[{"Key": "k", "Value": "v"}])
    assert ":regional/webacl/acl/" in s["ARN"] and s["LockToken"]
    got = waf.get_web_acl(Name="acl", Scope="REGIONAL", Id=s["Id"])
    acl = got["WebACL"]
    assert acl["DefaultAction"] == {"Allow": {}} and [r["Name"] for r in acl["Rules"]] == ["r1"]
    assert acl["Capacity"] == 1 and acl["ARN"] == s["ARN"] and got["LockToken"] == s["LockToken"]
    assert code(waf.create_web_acl, Name="acl", Scope="REGIONAL", DefaultAction={"Allow": {}},
                VisibilityConfig=VIS) == "WAFDuplicateItemException"
    assert [x["Name"] for x in waf.list_web_acls(Scope="REGIONAL")["WebACLs"]] == ["acl"]
    assert waf.list_web_acls(Scope="CLOUDFRONT")["WebACLs"] == []

    nxt = waf.update_web_acl(Name="acl", Scope="REGIONAL", Id=s["Id"], DefaultAction={"Block": {}}, VisibilityConfig=VIS,
                             Rules=[rule("r1", 0), rule("r2", 1)], LockToken=s["LockToken"])["NextLockToken"]
    cur = waf.get_web_acl(Name="acl", Scope="REGIONAL", Id=s["Id"])
    assert cur["WebACL"]["DefaultAction"] == {"Block": {}} and cur["WebACL"]["Capacity"] == 2 and cur["LockToken"] == nxt
    assert code(waf.update_web_acl, Name="acl", Scope="REGIONAL", Id=s["Id"], DefaultAction={"Allow": {}},
                VisibilityConfig=VIS, LockToken=s["LockToken"]) == "WAFOptimisticLockException"
    waf.delete_web_acl(Name="acl", Scope="REGIONAL", Id=s["Id"], LockToken=nxt)
    assert code(waf.get_web_acl, Name="acl", Scope="REGIONAL", Id=s["Id"]) == "WAFNonexistentItemException"


def test_check_capacity(waf):
    assert waf.check_capacity(Scope="REGIONAL", Rules=[rule("a", 0), rule("b", 1), rule("c", 2)])["Capacity"] == 3
    assert waf.check_capacity(Scope="REGIONAL", Rules=[])["Capacity"] == 0


def test_rule_group_lifecycle(waf):
    s = waf.create_rule_group(Name="rg", Scope="REGIONAL", Capacity=10, VisibilityConfig=VIS, Rules=[rule("x", 0)])["Summary"]
    assert ":regional/rulegroup/rg/" in s["ARN"]
    got = waf.get_rule_group(Name="rg", Scope="REGIONAL", Id=s["Id"])
    assert got["RuleGroup"]["Capacity"] == 10 and [r["Name"] for r in got["RuleGroup"]["Rules"]] == ["x"]
    assert got["RuleGroup"]["LabelNamespace"].startswith("awswaf:") and got["LockToken"] == s["LockToken"]
    assert [x["Name"] for x in waf.list_rule_groups(Scope="REGIONAL")["RuleGroups"]] == ["rg"]
    nxt = waf.update_rule_group(Name="rg", Scope="REGIONAL", Id=s["Id"], VisibilityConfig=VIS,
                                Rules=[rule("x", 0), rule("y", 1)], LockToken=s["LockToken"])["NextLockToken"]
    assert [r["Name"] for r in waf.get_rule_group(Name="rg", Scope="REGIONAL", Id=s["Id"])["RuleGroup"]["Rules"]] == ["x", "y"]
    assert code(waf.delete_rule_group, Name="rg", Scope="REGIONAL", Id=s["Id"], LockToken=s["LockToken"]) == "WAFOptimisticLockException"
    waf.delete_rule_group(Name="rg", Scope="REGIONAL", Id=s["Id"], LockToken=nxt)
    assert waf.list_rule_groups(Scope="REGIONAL")["RuleGroups"] == []


def test_association_and_logging(waf):
    s = web_acl(waf)
    assert "WebACL" not in waf.get_web_acl_for_resource(ResourceArn=LB)
    waf.associate_web_acl(WebACLArn=s["ARN"], ResourceArn=LB)
    assert waf.get_web_acl_for_resource(ResourceArn=LB)["WebACL"]["ARN"] == s["ARN"]
    assert code(waf.associate_web_acl, WebACLArn=s["ARN"].replace("acl/", "acl/zz"), ResourceArn=LB) == "WAFNonexistentItemException"
    assert code(waf.delete_web_acl, Name="acl", Scope="REGIONAL", Id=s["Id"], LockToken=s["LockToken"]) == "WAFAssociatedItemException"

    dest = "arn:aws:logs:us-east-1:000000000000:log-group:aws-waf-logs-x"
    cfg = waf.put_logging_configuration(LoggingConfiguration={"ResourceArn": s["ARN"], "LogDestinationConfigs": [dest]})["LoggingConfiguration"]
    assert cfg["ResourceArn"] == s["ARN"] and cfg["LogDestinationConfigs"] == [dest]
    assert waf.get_logging_configuration(ResourceArn=s["ARN"])["LoggingConfiguration"]["LogDestinationConfigs"] == [dest]
    waf.delete_logging_configuration(ResourceArn=s["ARN"])
    assert code(waf.get_logging_configuration, ResourceArn=s["ARN"]) == "WAFNonexistentItemException"
    assert code(waf.delete_logging_configuration, ResourceArn=s["ARN"]) == "WAFNonexistentItemException"

    waf.disassociate_web_acl(ResourceArn=LB)
    assert "WebACL" not in waf.get_web_acl_for_resource(ResourceArn=LB)
    waf.delete_web_acl(Name="acl", Scope="REGIONAL", Id=s["Id"], LockToken=s["LockToken"])
