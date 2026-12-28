# verifies(L2): aws/route53: ListHostedZonesByName, GetHostedZoneCount, ListHostedZonesByVPC, GetHostedZoneLimit, GetAccountLimit
# verifies(L2): aws/route53: CreateHealthCheck, GetHealthCheck, ListHealthChecks, UpdateHealthCheck, DeleteHealthCheck, GetHealthCheckCount
# verifies(L2): aws/route53: CreateReusableDelegationSet, GetReusableDelegationSet, ListReusableDelegationSets, DeleteReusableDelegationSet
# verifies(L2): aws/route53: CreateQueryLoggingConfig, GetQueryLoggingConfig, ListQueryLoggingConfigs, DeleteQueryLoggingConfig
# verifies(L2): aws/route53: AssociateVPCWithHostedZone, DisassociateVPCFromHostedZone
import uuid

from test_aws_cognito import client, error, url  # noqa: F401
from test_aws_iam_resources import ACCOUNT, user


def ref():
    return uuid.uuid4().hex


def test_zones_checks_sets_and_logging(mcle):
    r53 = client(mcle, "route53")
    before = r53.get_hosted_zone_count()["HostedZoneCount"]
    tld = ref()[:8]
    delegation = r53.create_reusable_delegation_set(CallerReference=ref())["DelegationSet"]
    assert len(delegation["NameServers"]) == 4
    zone = r53.create_hosted_zone(Name=f"b.{tld}", CallerReference=ref(), DelegationSetId=delegation["Id"])
    assert zone["DelegationSet"]["NameServers"] == delegation["NameServers"]
    public = zone["HostedZone"]["Id"].split("/")[-1]
    r53.create_hosted_zone(Name=f"a.{tld}", CallerReference=ref())
    assert r53.get_hosted_zone_count()["HostedZoneCount"] == before + 2
    by_name = r53.list_hosted_zones_by_name(DNSName=f"a.{tld}", MaxItems="1")
    assert by_name["HostedZones"][0]["Name"] == f"a.{tld}." and by_name["NextDNSName"] == f"b.{tld}."
    assert error(r53.delete_reusable_delegation_set, Id=delegation["Id"]) == "DelegationSetInUse"
    assert r53.get_reusable_delegation_set(Id=delegation["Id"])["DelegationSet"]["Id"] == delegation["Id"]
    assert delegation["Id"] in [d["Id"] for d in r53.list_reusable_delegation_sets()["DelegationSets"]]

    vpc = {"VPCRegion": "us-east-1", "VPCId": "vpc-1"}
    private = r53.create_hosted_zone(Name=f"p.{tld}", CallerReference=ref(), VPC=vpc)["HostedZone"]["Id"]
    second = {"VPCRegion": "us-east-1", "VPCId": f"vpc-{tld}"}
    r53.associate_vpc_with_hosted_zone(HostedZoneId=private, VPC=second)
    found = r53.list_hosted_zones_by_vpc(VPCId=second["VPCId"], VPCRegion="us-east-1")["HostedZoneSummaries"]
    assert [f["Name"] for f in found] == [f"p.{tld}."]
    r53.disassociate_vpc_from_hosted_zone(HostedZoneId=private, VPC=second)
    assert error(r53.disassociate_vpc_from_hosted_zone, HostedZoneId=private, VPC=vpc) == "LastVPCAssociation"
    assert error(r53.associate_vpc_with_hosted_zone, HostedZoneId=public, VPC=vpc) == "PublicZoneVPCAssociation"

    config = {"Type": "HTTP", "FullyQualifiedDomainName": "example.com", "Port": 80, "ResourcePath": "/"}
    caller = ref()
    check = r53.create_health_check(CallerReference=caller, HealthCheckConfig=config)["HealthCheck"]
    again = r53.create_health_check(CallerReference=caller, HealthCheckConfig=config)["HealthCheck"]
    assert again["Id"] == check["Id"]
    updated = r53.update_health_check(HealthCheckId=check["Id"], Port=8080, HealthCheckVersion=1)["HealthCheck"]
    assert updated["HealthCheckConfig"]["Port"] == 8080 and updated["HealthCheckVersion"] == 2
    assert error(r53.update_health_check, HealthCheckId=check["Id"], Port=1,
                 HealthCheckVersion=1) == "HealthCheckVersionMismatch"
    r53.change_tags_for_resource(ResourceType="healthcheck", ResourceId=check["Id"],
                                 AddTags=[{"Key": "Name", "Value": "web"}])
    tags = r53.list_tags_for_resource(ResourceType="healthcheck", ResourceId=check["Id"])
    assert tags["ResourceTagSet"]["Tags"] == [{"Key": "Name", "Value": "web"}]
    assert r53.get_health_check(HealthCheckId=check["Id"])["HealthCheck"]["HealthCheckConfig"]["Port"] == 8080
    assert check["Id"] in [h["Id"] for h in r53.list_health_checks()["HealthChecks"]]
    assert r53.get_health_check_count()["HealthCheckCount"] >= 1
    assert r53.get_account_limit(Type="MAX_HEALTH_CHECKS_BY_OWNER")["Count"] >= 1
    r53.delete_health_check(HealthCheckId=check["Id"])
    assert error(r53.get_health_check, HealthCheckId=check["Id"]) == "NoSuchHealthCheck"
    assert r53.get_hosted_zone_limit(Type="MAX_RRSETS_BY_ZONE", HostedZoneId=public)["Count"] == 2

    group = f"arn:aws:logs:us-east-1:{ACCOUNT}:log-group:/aws/route53/{tld}"
    logging = r53.create_query_logging_config(HostedZoneId=public, CloudWatchLogsLogGroupArn=group)
    logging = logging["QueryLoggingConfig"]
    assert error(r53.create_query_logging_config, HostedZoneId=public,
                 CloudWatchLogsLogGroupArn=group) == "QueryLoggingConfigAlreadyExists"
    assert r53.get_query_logging_config(Id=logging["Id"])["QueryLoggingConfig"] == logging
    assert r53.list_query_logging_configs(HostedZoneId=public)["QueryLoggingConfigs"] == [logging]
    r53.delete_query_logging_config(Id=logging["Id"])
    r53.delete_hosted_zone(Id=public)
    r53.delete_reusable_delegation_set(Id=delegation["Id"])


def test_new_operations_are_authorized(url):
    nobody = client(url, "route53", **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(nobody.get_hosted_zone_count) == "AccessDenied"
    allowed = client(url, "route53", **user(url, ["route53:GetHostedZoneCount"], ["*"]))
    assert allowed.get_hosted_zone_count()["HostedZoneCount"] >= 0
