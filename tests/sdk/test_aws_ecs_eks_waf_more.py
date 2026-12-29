# verifies(L2): aws/ecs: PutAccountSetting, PutAccountSettingDefault, DeleteAccountSetting, ListAccountSettings
# verifies(L2): aws/eks: DescribeClusterVersions
# verifies(L2): aws/wafv2: ListResourcesForWebACL, ListLoggingConfigurations, ListAvailableManagedRuleGroups
import uuid

from test_aws_cognito import client, error, url  # noqa: F401
from test_aws_iam_resources import arn, user


def test_account_settings_and_versions(mcle):
    ecs = client(mcle, "ecs")
    made = ecs.put_account_setting_default(name="containerInsights", value="enabled")["setting"]
    assert made["value"] == "enabled" and made["principalArn"].endswith(":root")
    ecs.put_account_setting(name="awsvpcTrunking", value="enabled")
    names = {s["name"] for s in ecs.list_account_settings()["settings"]}
    assert {"containerInsights", "awsvpcTrunking"} <= names
    assert ecs.list_account_settings(name="awsvpcTrunking", value="disabled")["settings"] == []
    ecs.delete_account_setting(name="awsvpcTrunking")
    assert error(ecs.delete_account_setting, name="awsvpcTrunking") == "InvalidParameterException"
    assert error(ecs.put_account_setting, name="nope", value="x") == "InvalidParameterException"

    eks = client(mcle, "eks")
    versions = eks.describe_cluster_versions()["clusterVersions"]
    assert len(versions) == 4
    [default] = eks.describe_cluster_versions(defaultOnly=True)["clusterVersions"]
    assert default["defaultVersion"] is True


def test_web_acl_listings(mcle):
    waf = client(mcle, "wafv2")
    name = f"w{uuid.uuid4().hex[:8]}"
    visibility = {"SampledRequestsEnabled": False, "CloudWatchMetricsEnabled": False, "MetricName": "m"}
    acl = waf.create_web_acl(Name=name, Scope="REGIONAL", DefaultAction={"Allow": {}},
                             VisibilityConfig=visibility)["Summary"]["ARN"]
    balancer = arn("elasticloadbalancing", f"loadbalancer/app/{name}/1")
    waf.associate_web_acl(WebACLArn=acl, ResourceArn=balancer)
    assert waf.list_resources_for_web_acl(WebACLArn=acl)["ResourceArns"] == [balancer]
    assert waf.list_resources_for_web_acl(WebACLArn=acl, ResourceType="API_GATEWAY")["ResourceArns"] == []
    group = arn("logs", f"log-group:aws-waf-logs-{name}")
    waf.put_logging_configuration(LoggingConfiguration={"ResourceArn": acl, "LogDestinationConfigs": [group]})
    listed = waf.list_logging_configurations(Scope="REGIONAL")["LoggingConfigurations"]
    assert acl in [c["ResourceArn"] for c in listed]
    assert acl not in [c["ResourceArn"] for c in
                       waf.list_logging_configurations(Scope="CLOUDFRONT")["LoggingConfigurations"]]
    groups = waf.list_available_managed_rule_groups(Scope="REGIONAL")["ManagedRuleGroups"]
    assert "AWSManagedRulesCommonRuleSet" in [g["Name"] for g in groups]


def test_new_operations_are_authorized(url):
    nobody = client(url, "ecs", **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(nobody.list_account_settings) == "AccessDeniedException"
    allowed = client(url, "ecs", **user(url, ["ecs:ListAccountSettings"], ["*"]))
    assert allowed.list_account_settings()["settings"] == []
